//! State of the Browser tab and the pure rules for showing a page and passing input to it.
//!
//! Everything here that comes from a page is untrusted: it is shortened, shown as plain
//! text and left out of `Debug` output.

use crate::actions::sanitize_single_line;
use base64::Engine as _;
use std::collections::VecDeque;
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};
use zeal_protocol::{
    BrowserInput, BrowserKey, BrowserLogEntry, BrowserLogKind, BrowserPhase, SecretText,
    ServerEvent,
};

/// Default home page opened when a user opens a fresh Browser tab.
pub const DEFAULT_BROWSER_HOME_URL: &str = zeal_core::DEFAULT_NEW_TAB_URL;
/// Console and network entries kept for each list.
pub const MAX_LOG_ENTRIES: usize = 200;
/// Largest picture of a page that is decoded.
pub const MAX_FRAME_BYTES: usize = 1024 * 1024;
/// Largest width or height of a picture that is decoded.
const MAX_PICTURE_SIDE: u32 = 4096;
/// Largest width or height of a page, in page pixels.
const MAX_PAGE_SIDE: u32 = 8192;
const MAX_URL_CHARS: usize = 2048;
const MAX_TITLE_CHARS: usize = 200;
const MAX_TEXT_CHARS: usize = 500;
const MAX_LEVEL_CHARS: usize = 16;
/// Longest text that one paste sends to a page.
pub const MAX_PASTE_CHARS: usize = 64 * 1024;
/// Longest time between the two presses of `Escape` that give control back.
const ESCAPE_TWICE: Duration = Duration::from_secs(1);

/// The list shown below the URL bar.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum BrowserSubTab {
    #[default]
    Page,
    Console,
    Network,
}

/// What Enter in the URL bar asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddressEntry {
    Open(SecretText),
    Search(SecretText),
}

/// Tells an address from a search. A local path, a local address and text that can hold
/// credentials are never searched: the text would reach the search engine.
#[must_use]
pub fn parse_address(typed: &str) -> Option<AddressEntry> {
    let entered = typed.trim();
    // A copied path often comes in quotes.
    let typed = ['"', '\'']
        .iter()
        .find_map(|&quote| entered.strip_prefix(quote)?.strip_suffix(quote))
        .map_or(entered, str::trim);
    if typed.is_empty() {
        return None;
    }
    let open = |url: String| Some(AddressEntry::Open(url.into()));
    if typed.contains("://") || typed.starts_with("about:") {
        return open(typed.to_string());
    }
    let drive = matches!(typed.as_bytes(), [letter, b':', b'\\' | b'/', ..]
        if letter.is_ascii_alphabetic());
    let variable = typed
        .strip_prefix('%')
        .is_some_and(|rest| rest.find('%').is_some_and(|end| end > 0));
    let scheme = ["file:", "http:", "https:"].iter().any(|scheme| {
        typed
            .get(..scheme.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(scheme))
    });
    if drive
        || variable
        || scheme
        || typed.contains('\\')
        || ["/", "./", "../", "~/"]
            .iter()
            .any(|start| typed.starts_with(start))
    {
        return open(typed.to_string());
    }
    let first = typed.split_whitespace().next().unwrap_or_default();
    let authority = first.split(['/', '?', '#']).next().unwrap_or_default();
    // `user:password@host`, also with spaces or slashes in the password.
    let credentials = typed
        .split_once(':')
        .is_some_and(|(_, rest)| rest.contains('@'));
    let port_and_path = first.len() > authority.len()
        && authority.rsplit_once(':').is_some_and(|(host, port)| {
            !host.is_empty() && !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit())
        });
    if is_local_or_ip(authority) || credentials || port_and_path {
        return open(complete_url(typed));
    }
    if typed.contains(char::is_whitespace) {
        return Some(AddressEntry::Search(entered.into()));
    }
    if typed.contains([':', '/', '@']) || authority.trim_matches('.').contains('.') {
        return open(complete_url(typed));
    }
    Some(AddressEntry::Search(entered.into()))
}

/// Whether `authority` names this computer or is an IP address, with or without a port.
fn is_local_or_ip(authority: &str) -> bool {
    let host = match authority.strip_prefix('[') {
        Some(rest) => rest.split(']').next().unwrap_or_default(),
        None => match authority.rsplit_once(':') {
            // More than one colon is an IPv6 address without a port.
            Some((host, port))
                if !host.contains(':') && port.bytes().all(|b| b.is_ascii_digit()) =>
            {
                host
            }
            _ => authority,
        },
    }
    .trim_end_matches('.')
    .to_ascii_lowercase();
    host == "localhost" || host.ends_with(".localhost") || host.parse::<std::net::IpAddr>().is_ok()
}

/// High-level visual state of the Browser page area.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserDisplayState {
    Page,
    Loading,
    Blocked,
    Offline,
    Failed,
    NoBrowser,
    Empty,
}

/// The newest picture of the page.
#[derive(Clone)]
pub struct FrameImage {
    pub seq: u64,
    /// Size of the page in page pixels, which pointer positions refer to.
    pub width: u32,
    pub height: u32,
    pub jpeg: Arc<Vec<u8>>,
}

impl fmt::Debug for FrameImage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FrameImage")
            .field("seq", &self.seq)
            .field("width", &self.width)
            .field("height", &self.height)
            .finish_non_exhaustive()
    }
}

/// The Browser tab of the active session, as the daemon last reported it.
#[derive(Clone)]
pub struct BrowserView {
    pub phase: BrowserPhase,
    pub url: String,
    pub title: String,
    /// Whether the daemon says that the user has control.
    pub taken_over: bool,
    pub message: Option<String>,
    /// Page point of the agent's last click.
    pub click: Option<(i32, i32)>,
    pub frame: Option<FrameImage>,
    pub console: VecDeque<BrowserLogEntry>,
    pub requests: VecDeque<BrowserLogEntry>,
    pub sub_tab: BrowserSubTab,
    /// The daemon found no installed browser.
    pub no_browser: bool,
    /// Whether the browser toolbar overflow popover is open.
    pub overflow_open: bool,
    /// Whether this tab has already navigated (user, agent, restored, or default home).
    pub home_navigated: bool,
    /// What the user last asked this tab to load, for Retry. The URL bar cannot tell: the
    /// daemon redacts it.
    pub last_request: Option<AddressEntry>,
    /// What the user typed into the URL bar. `None` shows the URL of the page.
    address: Option<SecretText>,
    last_escape: Option<Instant>,
}

impl Default for BrowserView {
    fn default() -> Self {
        Self {
            phase: BrowserPhase::Closed,
            url: String::new(),
            title: String::new(),
            taken_over: false,
            message: None,
            click: None,
            frame: None,
            console: VecDeque::new(),
            requests: VecDeque::new(),
            sub_tab: BrowserSubTab::Page,
            no_browser: false,
            overflow_open: false,
            home_navigated: false,
            last_request: None,
            address: None,
            last_escape: None,
        }
    }
}

impl fmt::Debug for BrowserView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BrowserView")
            .field("phase", &self.phase)
            .field("taken_over", &self.taken_over)
            .field("frame", &self.frame)
            .field("console", &self.console.len())
            .field("requests", &self.requests.len())
            .field("sub_tab", &self.sub_tab)
            .finish_non_exhaustive()
    }
}

fn shown_text(text: &str, limit: usize) -> String {
    let start: String = text.chars().take(limit).collect();
    sanitize_single_line(&start)
}

impl BrowserView {
    /// Takes over what `event` says about the page of this session. Returns whether
    /// something changed.
    pub fn apply(&mut self, event: &ServerEvent) -> bool {
        match event {
            ServerEvent::BrowserStatus {
                phase,
                url,
                title,
                taken_over,
                message,
                click,
                ..
            } => {
                if *phase == BrowserPhase::Starting {
                    self.console.clear();
                    self.requests.clear();
                }
                // A page that is gone has no picture, and the next one counts its frames
                // from the start.
                if matches!(phase, BrowserPhase::Starting | BrowserPhase::Closed) {
                    self.frame = None;
                }
                self.phase = *phase;
                self.url = shown_text(url.expose(), MAX_URL_CHARS);
                if !self.url.is_empty() {
                    self.home_navigated = true;
                }
                if matches!(
                    phase,
                    BrowserPhase::Starting | BrowserPhase::Loading | BrowserPhase::Ready
                ) {
                    self.home_navigated = true;
                }
                self.title = shown_text(title.expose(), MAX_TITLE_CHARS);
                self.taken_over = *taken_over;
                self.click = *click;
                if !taken_over {
                    self.last_escape = None;
                }
                self.message = message
                    .as_deref()
                    .map(|message| shown_text(message, MAX_TEXT_CHARS));
                true
            }
            ServerEvent::BrowserFrame {
                frame_seq,
                width,
                height,
                data,
                ..
            } => {
                if self.frame.as_ref().is_some_and(|own| *frame_seq <= own.seq) {
                    return false;
                }
                let page = 1..=MAX_PAGE_SIDE;
                if !page.contains(width) || !page.contains(height) {
                    return false;
                }
                let Some(jpeg) = decode_jpeg(data.expose()) else {
                    return false;
                };
                if self
                    .frame
                    .as_ref()
                    .is_some_and(|own| (own.width, own.height) != (*width, *height))
                {
                    self.click = None;
                }
                self.frame = Some(FrameImage {
                    seq: *frame_seq,
                    width: *width,
                    height: *height,
                    jpeg: Arc::new(jpeg),
                });
                true
            }
            ServerEvent::BrowserConsoleEvent { entry, .. } => {
                let entry = BrowserLogEntry {
                    seq: entry.seq,
                    kind: entry.kind,
                    level: shown_text(&entry.level, MAX_LEVEL_CHARS),
                    text: shown_text(&entry.text, MAX_TEXT_CHARS),
                    url: shown_text(&entry.url, MAX_TEXT_CHARS),
                    status: entry.status,
                };
                let list = if entry.kind == BrowserLogKind::Request {
                    &mut self.requests
                } else {
                    &mut self.console
                };
                if list.len() >= MAX_LOG_ENTRIES {
                    list.pop_front();
                }
                list.push_back(entry);
                true
            }
            ServerEvent::BrowserInfo { detected, .. } => {
                self.no_browser = detected.is_empty();
                true
            }
            _ => false,
        }
    }

    /// The text of the URL bar.
    #[must_use]
    pub fn address_text(&self) -> &str {
        self.address.as_ref().map_or(&self.url, SecretText::expose)
    }

    /// Adds typed text to the URL bar. The first text replaces the URL of the page.
    pub fn address_type(&mut self, text: &str) {
        let mut typed = self
            .address
            .take()
            .map_or_else(String::new, |t| t.into_inner());
        let room = MAX_URL_CHARS.saturating_sub(typed.chars().count());
        typed.extend(text.chars().filter(|c| !c.is_control()).take(room));
        self.address = Some(typed.into());
    }

    /// Removes the last character of the URL bar.
    pub fn address_backspace(&mut self) {
        let mut typed = self.address_text().to_string();
        typed.pop();
        self.address = Some(typed.into());
    }

    /// Shows the URL of the page again.
    pub fn address_reset(&mut self) {
        self.address = None;
    }

    /// Takes the typed text out of the URL bar, if the user typed something.
    pub fn take_address(&mut self) -> Option<SecretText> {
        self.address.take()
    }

    /// Whether a page is open or visible in the Browser tab.
    #[must_use]
    pub fn has_page(&self) -> bool {
        self.frame.is_some() || matches!(self.phase, BrowserPhase::Ready | BrowserPhase::Loading)
    }

    /// Classifies the current Browser page area into a display state.
    #[must_use]
    pub fn display_state(&self) -> BrowserDisplayState {
        if self.frame.is_some() {
            return BrowserDisplayState::Page;
        }
        if self.phase == BrowserPhase::Closed && self.no_browser {
            return BrowserDisplayState::NoBrowser;
        }
        if let Some(kind) = self.message.as_deref().and_then(classify_browser_message)
            && !matches!(self.phase, BrowserPhase::Starting | BrowserPhase::Loading)
        {
            return kind;
        }
        match self.phase {
            BrowserPhase::Starting | BrowserPhase::Loading | BrowserPhase::Ready => {
                BrowserDisplayState::Loading
            }
            BrowserPhase::Failed => BrowserDisplayState::Failed,
            BrowserPhase::Closed if self.message.is_some() => BrowserDisplayState::Failed,
            BrowserPhase::Closed => BrowserDisplayState::Empty,
        }
    }

    /// Records a press of a key while the user has control. Returns `true` for the second
    /// `Escape` in a row, which gives control back.
    pub fn escape_twice(&mut self, escape: bool, held: bool, now: Instant) -> bool {
        if held {
            return false;
        }
        if !escape {
            self.last_escape = None;
            return false;
        }
        let second = self
            .last_escape
            .take()
            .is_some_and(|first| now.saturating_duration_since(first) <= ESCAPE_TWICE);
        if !second {
            self.last_escape = Some(now);
        }
        second
    }
}

fn classify_browser_message(message: &str) -> Option<BrowserDisplayState> {
    let lower = message.to_ascii_lowercase();
    if [
        "err_internet_disconnected",
        "err_name_not_resolved",
        "err_network_changed",
        "err_connection_refused",
        "err_connection_reset",
        "err_connection_closed",
        "err_connection_timed_out",
        "err_address_unreachable",
        "offline",
        "disconnected",
        "unreachable",
        "no internet",
        "timed out",
        "network error",
        "dns",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
    {
        return Some(BrowserDisplayState::Offline);
    }
    if [
        "is not allowed",
        "not allowed",
        "blocked",
        "policy",
        "denied",
        "refused",
        "forbidden",
        "permission",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
    {
        return Some(BrowserDisplayState::Blocked);
    }
    None
}

/// The bytes of a frame, if they can be a JPEG of a size that is safe to decode.
fn decode_jpeg(data: &str) -> Option<Vec<u8>> {
    if data.len() > MAX_FRAME_BYTES.div_ceil(3) * 4 {
        return None;
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .ok()?;
    if bytes.len() > MAX_FRAME_BYTES || !bytes.ends_with(&[0xFF, 0xD9]) {
        return None;
    }
    let (width, height) = jpeg_size(&bytes)?;
    let side = 1..=MAX_PICTURE_SIDE;
    (side.contains(&width) && side.contains(&height)).then_some(bytes)
}

/// Width and height from the frame header of a JPEG.
fn jpeg_size(bytes: &[u8]) -> Option<(u32, u32)> {
    let mut rest = bytes.strip_prefix(&[0xFF, 0xD8])?;
    loop {
        let [0xFF, marker, tail @ ..] = rest else {
            return None;
        };
        // Fill bytes before a marker.
        if *marker == 0xFF {
            rest = &rest[1..];
            continue;
        }
        let length = usize::from(u16::from_be_bytes([*tail.first()?, *tail.get(1)?]));
        match marker {
            // Start of frame. C4, C8 and CC are tables, not frames.
            0xC0..=0xCF if !matches!(marker, 0xC4 | 0xC8 | 0xCC) => {
                let side = |at| {
                    Some(u32::from(u16::from_be_bytes([
                        *tail.get(at)?,
                        *tail.get(at + 1)?,
                    ])))
                };
                return Some((side(5)?, side(3)?));
            }
            // Picture data without a frame header before it.
            0xDA | 0xD9 => return None,
            _ => rest = tail.get(length..)?,
        }
    }
}

/// Logical size and display scale percent of the Browser page area. `None` while the
/// area has no usable size.
#[must_use]
pub fn pane_size(width: f32, height: f32, scale: f32) -> Option<(u32, u32, u16)> {
    if !width.is_finite() || !height.is_finite() || !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    let width = width.floor();
    let height = height.floor();
    if width < 1.0 || height < 1.0 {
        return None;
    }
    let scale_percent = (scale * 100.0).round().clamp(1.0, f32::from(u16::MAX)) as u16;
    Some((width as u32, height as u32, scale_percent))
}

/// The page pixel under `at`, for a page of size `frame` that is centred in `pane`
/// (`x`, `y`, `width`, `height`) with its proportions kept. `None` outside of the page.
#[must_use]
pub fn to_page_point(
    pane: (f32, f32, f32, f32),
    frame: (u32, u32),
    at: (f32, f32),
) -> Option<(i32, i32)> {
    let (left, top, width, height) = pane;
    let (page_width, page_height) = (frame.0 as f32, frame.1 as f32);
    if page_width <= 0.0 || page_height <= 0.0 {
        return None;
    }
    let scale = (width / page_width).min(height / page_height);
    if !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    let x = (at.0 - left - (width - page_width * scale) / 2.0) / scale;
    let y = (at.1 - top - (height - page_height * scale) / 2.0) / scale;
    let inside = (0.0..page_width).contains(&x) && (0.0..page_height).contains(&y);
    inside.then_some((x as i32, y as i32))
}

/// The place of the page pixel `point` on the screen: the reverse of [`to_page_point`].
/// `None` if the page does not show it.
#[must_use]
pub fn from_page_point(
    pane: (f32, f32, f32, f32),
    frame: (u32, u32),
    point: (i32, i32),
) -> Option<(f32, f32)> {
    let (page_width, page_height) = (frame.0 as f32, frame.1 as f32);
    // The middle of the pixel.
    let (x, y) = (point.0 as f32 + 0.5, point.1 as f32 + 0.5);
    if !(0.0..page_width).contains(&x) || !(0.0..page_height).contains(&y) {
        return None;
    }
    let (left, top, width, height) = pane;
    let scale = (width / page_width).min(height / page_height);
    (scale.is_finite() && scale > 0.0).then_some((
        left + (width - page_width * scale) / 2.0 + x * scale,
        top + (height - page_height * scale) / 2.0 + y * scale,
    ))
}

/// The input for a pressed key, with the names of `gpui`. `None` for keys that do not reach
/// a page, and for paste, which needs the clipboard.
#[must_use]
pub fn key_to_input(
    key: &str,
    key_char: Option<&str>,
    ctrl: bool,
    shift: bool,
) -> Option<BrowserInput> {
    if ctrl {
        return key.eq_ignore_ascii_case("a").then_some(BrowserInput::Key {
            key: BrowserKey::SelectAll,
            shift: false,
        });
    }
    let named = match key {
        "enter" => BrowserKey::Enter,
        "tab" => BrowserKey::Tab,
        "escape" => BrowserKey::Escape,
        "backspace" => BrowserKey::Backspace,
        "delete" => BrowserKey::Delete,
        "left" => BrowserKey::Left,
        "right" => BrowserKey::Right,
        "up" => BrowserKey::Up,
        "down" => BrowserKey::Down,
        "home" => BrowserKey::Home,
        "end" => BrowserKey::End,
        "pageup" => BrowserKey::PageUp,
        "pagedown" => BrowserKey::PageDown,
        _ => {
            let text = if key == "space" {
                " "
            } else {
                key_char.filter(|text| !text.is_empty() && !text.chars().any(char::is_control))?
            };
            return Some(BrowserInput::Text { text: text.into() });
        }
    };
    Some(BrowserInput::Key { key: named, shift })
}

/// The URL for what was typed: a missing scheme is `http` for this computer and `https`
/// for every other one. The daemon decides whether the page may be opened.
#[must_use]
pub fn complete_url(typed: &str) -> String {
    let typed = typed.trim();
    if typed.is_empty() || typed.contains("://") || typed.starts_with("about:") {
        return typed.to_string();
    }
    let authority = typed.split(['/', '?', '#']).next().unwrap_or_default();
    let host = match authority.strip_prefix('[') {
        Some(rest) => rest.split(']').next().unwrap_or_default(),
        None => authority.split(':').next().unwrap_or_default(),
    }
    .trim_end_matches('.')
    .to_ascii_lowercase();
    let local = host == "localhost"
        || host.ends_with(".localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|address| address.is_loopback());
    let scheme = if local { "http" } else { "https" };
    format!("{scheme}://{typed}")
}
