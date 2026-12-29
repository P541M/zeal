//! One page of a browser: its setup, its state, and the operations on it.

use crate::BrowserError;
use crate::cdp::CdpClient;
use crate::logs::PageLog;
use crate::snapshot::render_tree;
use crate::url_policy::{Origin, display_url, parse_page_url};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use tokio::sync::{mpsc, watch};
use zeal_protocol::{
    BrowserInput, BrowserKey, BrowserLogEntry, BrowserMouseKind, BrowserPhase, redact_secrets,
};

const SNAPSHOT_CHARS: usize = 40_000;
const EVAL_CHARS: usize = 20_000;
const SCREENSHOT_QUALITY: u8 = 60;

/// An operation of an agent on a page.
#[derive(Clone, PartialEq, Eq)]
pub enum PageAction {
    Snapshot,
    Screenshot,
    Click {
        r#ref: i64,
    },
    Type {
        r#ref: i64,
        text: String,
        submit: bool,
    },
    Scroll {
        dy: i32,
        r#ref: Option<i64>,
    },
    Eval {
        expression: String,
    },
    Console,
    Requests,
}

// Typed text and expressions must not reach logs.
impl fmt::Debug for PageAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::Snapshot => "Snapshot",
            Self::Screenshot => "Screenshot",
            Self::Click { .. } => "Click",
            Self::Type { .. } => "Type",
            Self::Scroll { .. } => "Scroll",
            Self::Eval { .. } => "Eval",
            Self::Console => "Console",
            Self::Requests => "Requests",
        };
        f.write_str(name)
    }
}

/// Result of opening an address.
#[derive(Clone)]
pub struct OpenResult {
    /// The address without its query and fragment.
    pub url: String,
    pub title: String,
    /// The page did not finish loading in time.
    pub loading: bool,
    pub errors: Vec<BrowserLogEntry>,
}

impl fmt::Debug for OpenResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenResult")
            .field("loading", &self.loading)
            .field("errors", &self.errors.len())
            .finish_non_exhaustive()
    }
}

/// Result of a [`PageAction`]. All text comes from the page and is untrusted.
#[derive(Clone)]
pub struct ActionResult {
    pub text: String,
    /// Media type and base64 data.
    pub image: Option<(String, String)>,
    pub errors: Vec<BrowserLogEntry>,
}

impl ActionResult {
    fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            image: None,
            errors: Vec::new(),
        }
    }
}

impl fmt::Debug for ActionResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ActionResult")
            .field("text_bytes", &self.text.len())
            .field(
                "image_bytes",
                &self.image.as_ref().map(|(_, data)| data.len()),
            )
            .field("errors", &self.errors.len())
            .finish()
    }
}

/// Whether the document at `url` may run content of a public site. Only addresses that
/// are known to be harmless count as not public.
pub(crate) fn is_public(url: &str) -> bool {
    if url.starts_with("about:") || url.starts_with("chrome-error:") {
        return false;
    }
    !parse_page_url(url).is_ok_and(|page| page.local)
}

pub(crate) fn origin_of(url: &str) -> Option<Origin> {
    parse_page_url(url).ok().map(|page| page.origin)
}

/// What is known about a page from the events of the browser.
#[derive(Default)]
pub(crate) struct PageState {
    /// Address of the committed document.
    pub url: String,
    /// Address of a top-level request that was let through and has not committed.
    pub pending: Option<String>,
    /// Network id of that request, once it is known.
    pub pending_request: Option<String>,
    /// Clean-ups that must finish before the page counts as not public.
    pub sealing: u32,
    /// Such a clean-up failed, so the page stays counted as public.
    pub unsealed: bool,
    /// Unique id and origin of the script context of the latest document.
    pub context: Option<(String, String)>,
    pub title: String,
    /// Elements of the latest snapshot.
    pub refs: HashSet<i64>,
    pub log: PageLog,
    pub loads: u64,
    /// Why the last top-level request was refused.
    pub blocked: Option<String>,
    pub navigation_by_user: bool,
    /// Where the agent clicked last on the page as it is now.
    pub click: Option<(i32, i32)>,
    /// The phase that was reported last.
    pub phase: Option<BrowserPhase>,
    /// Addresses of running requests, for failures, which name none.
    pub requests: HashMap<String, String>,
}

impl PageState {
    pub(crate) fn public(&self) -> bool {
        self.sealing > 0 || is_public(&self.url) || self.pending.as_deref().is_some_and(is_public)
    }
}

pub(crate) struct Page {
    /// The Zeal session that owns the page.
    pub session: String,
    pub cdp_session: String,
    pub target: String,
    pub client: CdpClient,
    pub state: Mutex<PageState>,
    /// Signals every change of `state`.
    pub changed: watch::Sender<()>,
    /// Set while the user has control. Shared with the session.
    pub taken_over: Arc<AtomicBool>,
    /// Makes the actions of the agent run one after another. No event needs it.
    pub turn: tokio::sync::Mutex<()>,
    /// Keeps the order of the input of the user.
    pub input_turn: tokio::sync::Mutex<()>,
    /// The zoom of the viewport that the page has.
    pub zoom: AtomicU16,
    pub main_frame: OnceLock<String>,
    /// Frames to acknowledge.
    pub acks: mpsc::UnboundedSender<Value>,
    pub frames: AtomicU64,
    /// Shared with the browser: it could not clean up, and the local gate stays closed.
    pub stuck: Arc<AtomicBool>,
}

impl Page {
    pub(crate) fn state(&self) -> MutexGuard<'_, PageState> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    /// Changes the state and wakes whoever waits for it.
    pub(crate) fn update<T>(&self, change: impl FnOnce(&mut PageState) -> T) -> T {
        let result = change(&mut self.state());
        self.changed.send_replace(());
        result
    }

    pub(crate) async fn call(&self, method: &str, params: Value) -> Result<Value, BrowserError> {
        self.client
            .call(Some(&self.cdp_session), method, params)
            .await
    }

    /// Sends a command without waiting for it, for the loop that reads the events.
    pub(crate) fn send(&self, method: &'static str, params: Value) {
        let client = self.client.clone();
        let session = self.cdp_session.clone();
        tokio::spawn(async move {
            if let Err(err) = client.call(Some(&session), method, params).await {
                tracing::debug!(method, error = %err, "browser command failed");
            }
        });
    }

    /// Prepares a new page before its first navigation.
    pub(crate) async fn setup(&self, mobile: bool, zoom_percent: u16) -> Result<(), BrowserError> {
        self.zoom.store(zoom_percent, Ordering::SeqCst);
        let commands = [
            ("Runtime.runIfWaitingForDebugger", json!({})),
            (
                "Fetch.enable",
                json!({ "patterns": [{
                    "urlPattern": "*", "resourceType": "Document", "requestStage": "Request"
                }] }),
            ),
            ("Page.enable", json!({})),
            ("Runtime.enable", json!({})),
            ("Network.enable", json!({})),
            ("Log.enable", json!({})),
            // Reports a crash of the page.
            ("Inspector.enable", json!({})),
            (
                "Emulation.setDeviceMetricsOverride",
                device_metrics(mobile, zoom_percent),
            ),
            (
                "Emulation.setTouchEmulationEnabled",
                json!({ "enabled": mobile }),
            ),
            (
                "Page.setInterceptFileChooserDialog",
                json!({ "enabled": true, "cancel": true }),
            ),
        ];
        for (method, params) in commands {
            // Before the events about script contexts, which name their frame.
            if method == "Runtime.enable" {
                let tree = self.call("Page.getFrameTree", json!({})).await?;
                if let Some(id) = tree.pointer("/frameTree/frame/id").and_then(Value::as_str) {
                    let _ = self.main_frame.set(id.to_string());
                }
            }
            self.call(method, params).await?;
        }
        Ok(())
    }

    fn check_takeover(&self) -> Result<(), BrowserError> {
        if self.taken_over.load(Ordering::SeqCst) {
            return Err(BrowserError::TakenOver);
        }
        Ok(())
    }

    /// Asks the browser for the address of the page, and checks takeover and origin.
    /// Nothing may wait between this check and the input that it allows.
    async fn guard(&self, expected: &Origin) -> Result<(), BrowserError> {
        self.check_takeover()?;
        let tree = self.call("Page.getFrameTree", json!({})).await?;
        let url = tree.pointer("/frameTree/frame/url").and_then(Value::as_str);
        self.check_takeover()?;
        if url.and_then(origin_of).as_ref() != Some(expected) {
            return Err(BrowserError::PageChanged);
        }
        let state = self.state();
        match &state.pending {
            Some(next) if origin_of(next).as_ref() != Some(expected) => {
                Err(BrowserError::PageChanged)
            }
            _ => Ok(()),
        }
    }

    /// The script context of the document at `expected`. A call in it runs nowhere else:
    /// once the page shows another document, the context is gone and the call fails.
    fn context_of(&self, expected: &Origin) -> Result<String, BrowserError> {
        let state = self.state();
        let Some((id, origin)) = &state.context else {
            return Err(BrowserError::PageChanged);
        };
        // A document without an origin of its own, as a blank page, has "://".
        let matches = match origin_of(origin) {
            Some(origin) => origin == *expected,
            None => expected.as_str() == "about:blank",
        };
        if matches {
            Ok(id.clone())
        } else {
            Err(BrowserError::PageChanged)
        }
    }

    /// The state while its log is that of `expected`.
    fn log_of(&self, expected: &Origin) -> Result<MutexGuard<'_, PageState>, BrowserError> {
        let state = self.state();
        if origin_of(&state.url).as_ref() == Some(expected) {
            Ok(state)
        } else {
            Err(BrowserError::PageChanged)
        }
    }

    fn check_ref(&self, element: i64) -> Result<(), BrowserError> {
        if self.state().refs.contains(&element) {
            Ok(())
        } else {
            Err(BrowserError::PageChanged)
        }
    }

    /// Scrolls the element into view and returns its middle.
    async fn locate(&self, element: i64) -> Result<(i64, i64), BrowserError> {
        let node = json!({ "backendNodeId": element });
        self.call("DOM.scrollIntoViewIfNeeded", node.clone())
            .await?;
        let model = self.call("DOM.getBoxModel", node).await?;
        let quad: Vec<f64> = model
            .pointer("/model/content")
            .and_then(Value::as_array)
            .map(|points| points.iter().filter_map(Value::as_f64).collect())
            .unwrap_or_default();
        if quad.len() != 8 {
            return Err(BrowserError::PageChanged);
        }
        let middle = |offset: usize| {
            let sum: f64 = quad.iter().skip(offset).step_by(2).sum();
            (sum / 4.0).round() as i64
        };
        Ok((middle(0), middle(1)))
    }

    /// Runs one action of the agent. The caller holds `turn`.
    pub(crate) async fn act(
        &self,
        expected: &Origin,
        action: PageAction,
        mobile: bool,
    ) -> Result<ActionResult, BrowserError> {
        self.guard(expected).await?;
        match action {
            PageAction::Snapshot => {
                let tree = self.call("Accessibility.getFullAXTree", json!({})).await?;
                self.guard(expected).await?;
                let refs = tree
                    .get("nodes")
                    .and_then(Value::as_array)
                    .map(|nodes| {
                        nodes
                            .iter()
                            .filter_map(|node| node.get("backendDOMNodeId")?.as_i64())
                            .collect()
                    })
                    .unwrap_or_default();
                let text = render_tree(&tree, SNAPSHOT_CHARS);
                self.state().refs = refs;
                Ok(ActionResult::text(text))
            }
            PageAction::Screenshot => {
                let shot = self
                    .call(
                        "Page.captureScreenshot",
                        json!({ "format": "jpeg", "quality": SCREENSHOT_QUALITY }),
                    )
                    .await?;
                self.guard(expected).await?;
                let data = shot
                    .get("data")
                    .and_then(Value::as_str)
                    .ok_or_else(|| BrowserError::Cdp("the screenshot is empty".to_string()))?;
                let url = display_url(&self.state().url);
                Ok(ActionResult {
                    image: Some(("image/jpeg".to_string(), data.to_string())),
                    ..ActionResult::text(format!("screenshot of {url}"))
                })
            }
            PageAction::Click { r#ref } => {
                self.check_ref(r#ref)?;
                let (x, y) = self.locate(r#ref).await?;
                self.guard(expected).await?;
                self.check_ref(r#ref)?;
                self.mouse("mouseMoved", x, y, "none", 0).await?;
                self.guard(expected).await?;
                // Before the click, which may lead to another page.
                let side = |at| i32::try_from(at).unwrap_or_default();
                self.update(|state| state.click = Some((side(x), side(y))));
                self.mouse("mousePressed", x, y, "left", 1).await?;
                // No check: a button that was pressed is released.
                self.mouse("mouseReleased", x, y, "left", 1).await?;
                Ok(ActionResult::text("clicked"))
            }
            PageAction::Type {
                r#ref,
                text,
                submit,
            } => {
                self.check_ref(r#ref)?;
                self.call("DOM.focus", json!({ "backendNodeId": r#ref }))
                    .await?;
                self.guard(expected).await?;
                self.check_ref(r#ref)?;
                self.call("Input.insertText", json!({ "text": text }))
                    .await?;
                if submit {
                    self.guard(expected).await?;
                    self.press(BrowserKey::Enter, false).await?;
                }
                Ok(ActionResult::text("typed"))
            }
            PageAction::Scroll { dy, r#ref } => {
                let (x, y) = match r#ref {
                    Some(element) => {
                        self.check_ref(element)?;
                        self.locate(element).await?
                    }
                    None => {
                        let (width, height, _) =
                            viewport(mobile, self.zoom.load(Ordering::SeqCst));
                        (i64::from(width / 2), i64::from(height / 2))
                    }
                };
                self.guard(expected).await?;
                self.update(|state| state.click = None);
                self.call(
                    "Input.dispatchMouseEvent",
                    json!({ "type": "mouseWheel", "x": x, "y": y, "deltaX": 0, "deltaY": dy }),
                )
                .await?;
                Ok(ActionResult::text("scrolled"))
            }
            PageAction::Eval { expression } => {
                let context = self.context_of(expected)?;
                let reply = self
                    .call(
                        "Runtime.evaluate",
                        json!({ "expression": expression, "returnByValue": true,
                                "awaitPromise": true, "uniqueContextId": context }),
                    )
                    .await?;
                Ok(ActionResult::text(eval_text(&reply)))
            }
            PageAction::Console => {
                let lines: Vec<String> = self
                    .log_of(expected)?
                    .log
                    .console()
                    .iter()
                    .map(|entry| format!("{}: {} {}", entry.level, entry.text, entry.url))
                    .collect();
                Ok(ActionResult::text(lines.join("\n")))
            }
            PageAction::Requests => {
                let lines: Vec<String> = self
                    .log_of(expected)?
                    .log
                    .requests()
                    .iter()
                    .map(|entry| {
                        let status = entry
                            .status
                            .map_or_else(|| "failed".to_string(), |status| status.to_string());
                        format!("{status} {} {}", entry.url, entry.text)
                    })
                    .collect();
                Ok(ActionResult::text(lines.join("\n")))
            }
        }
    }

    async fn mouse(
        &self,
        kind: &str,
        x: i64,
        y: i64,
        button: &str,
        clicks: u8,
    ) -> Result<(), BrowserError> {
        let params = json!({ "type": kind, "x": x, "y": y, "button": button,
                             "clickCount": clicks });
        self.call("Input.dispatchMouseEvent", params).await?;
        Ok(())
    }

    async fn press(&self, key: BrowserKey, shift: bool) -> Result<(), BrowserError> {
        let (name, code, virtual_code) = key_codes(key);
        let mut modifiers = if shift { 8 } else { 0 };
        let mut down = json!({ "key": name, "code": code, "windowsVirtualKeyCode": virtual_code });
        let up = down.clone();
        down["type"] = json!("rawKeyDown");
        match key {
            BrowserKey::Enter => {
                down["type"] = json!("keyDown");
                down["text"] = json!("\r");
            }
            BrowserKey::SelectAll => {
                modifiers |= if cfg!(target_os = "macos") { 4 } else { 2 };
                down["commands"] = json!(["selectAll"]);
            }
            _ => {}
        }
        down["modifiers"] = json!(modifiers);
        self.call("Input.dispatchKeyEvent", down).await?;
        let mut up = up;
        up["type"] = json!("keyUp");
        up["modifiers"] = json!(modifiers);
        self.call("Input.dispatchKeyEvent", up).await?;
        Ok(())
    }

    /// Sends pointer, text or key input of the user. Moves in the history are not handled
    /// here: they pass the network gate.
    pub(crate) async fn input(&self, input: BrowserInput) -> Result<(), BrowserError> {
        match input {
            BrowserInput::Mouse {
                kind,
                x,
                y,
                click_count,
            } => {
                let (kind, button) = match kind {
                    BrowserMouseKind::Move => ("mouseMoved", "none"),
                    BrowserMouseKind::Down => ("mousePressed", "left"),
                    BrowserMouseKind::Up => ("mouseReleased", "left"),
                };
                self.mouse(kind, x.into(), y.into(), button, click_count)
                    .await?;
            }
            BrowserInput::Wheel { x, y, dy } => {
                self.call(
                    "Input.dispatchMouseEvent",
                    json!({ "type": "mouseWheel", "x": x, "y": y, "deltaX": 0, "deltaY": dy }),
                )
                .await?;
            }
            BrowserInput::Text { text } => {
                self.call("Input.insertText", json!({ "text": text.expose() }))
                    .await?;
            }
            BrowserInput::Key { key, shift } => self.press(key, shift).await?,
            BrowserInput::Back | BrowserInput::Forward | BrowserInput::Reload => {}
        }
        Ok(())
    }
}

/// Width, height and scale of the viewport without zoom.
pub(crate) fn base_viewport(mobile: bool) -> (u32, u32, u32) {
    if mobile {
        (390, 844, 3)
    } else {
        (1280, 800, 1)
    }
}

/// CSS size and device scale of the viewport. Zoom shows the same area with fewer or more
/// CSS pixels.
fn viewport(mobile: bool, zoom_percent: u16) -> (u32, u32, f64) {
    let (width, height, scale) = base_viewport(mobile);
    let zoom = u32::from(zoom_percent.max(1));
    // Rounded to the nearest pixel.
    let side = |base: u32| (base * 100 + zoom / 2) / zoom;
    (
        side(width),
        side(height),
        f64::from(scale * zoom) / 100.0,
    )
}

/// The parameters of `Emulation.setDeviceMetricsOverride`.
pub(crate) fn device_metrics(mobile: bool, zoom_percent: u16) -> Value {
    let (width, height, scale) = viewport(mobile, zoom_percent);
    json!({ "width": width, "height": height, "deviceScaleFactor": scale, "mobile": mobile })
}

fn key_codes(key: BrowserKey) -> (&'static str, &'static str, u32) {
    match key {
        BrowserKey::Enter => ("Enter", "Enter", 13),
        BrowserKey::Tab => ("Tab", "Tab", 9),
        BrowserKey::Escape => ("Escape", "Escape", 27),
        BrowserKey::Backspace => ("Backspace", "Backspace", 8),
        BrowserKey::Delete => ("Delete", "Delete", 46),
        BrowserKey::Left => ("ArrowLeft", "ArrowLeft", 37),
        BrowserKey::Right => ("ArrowRight", "ArrowRight", 39),
        BrowserKey::Up => ("ArrowUp", "ArrowUp", 38),
        BrowserKey::Down => ("ArrowDown", "ArrowDown", 40),
        BrowserKey::Home => ("Home", "Home", 36),
        BrowserKey::End => ("End", "End", 35),
        BrowserKey::PageUp => ("PageUp", "PageUp", 33),
        BrowserKey::PageDown => ("PageDown", "PageDown", 34),
        BrowserKey::SelectAll => ("a", "KeyA", 65),
    }
}

/// The value or the error of an evaluation, redacted and bounded.
fn eval_text(reply: &Value) -> String {
    let text = if let Some(details) = reply.get("exceptionDetails") {
        let reason = details
            .pointer("/exception/description")
            .or_else(|| details.get("text"))
            .and_then(Value::as_str)
            .unwrap_or("evaluation failed");
        format!("error: {reason}")
    } else {
        match reply.pointer("/result/value") {
            Some(value) => value.to_string(),
            None => reply
                .pointer("/result/description")
                .or_else(|| reply.pointer("/result/type"))
                .and_then(Value::as_str)
                .unwrap_or("undefined")
                .to_string(),
        }
    };
    redact_secrets(&text).chars().take(EVAL_CHARS).collect()
}

#[cfg(test)]
mod viewport_tests {
    use super::viewport;

    #[test]
    fn zoom_divides_the_size_and_multiplies_the_scale() {
        for (mobile, zoom, expected) in [
            (false, 100, (1280, 800, 1.0)),
            (false, 125, (1024, 640, 1.25)),
            (false, 50, (2560, 1600, 0.5)),
            (false, 200, (640, 400, 2.0)),
            (true, 100, (390, 844, 3.0)),
            (true, 150, (260, 563, 4.5)),
        ] {
            assert_eq!(viewport(mobile, zoom), expected, "{mobile} {zoom}");
        }
    }
}
