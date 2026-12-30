//! Pure `vt100`-backed embedded terminal screen model and key/paste encoder.

use std::collections::VecDeque;
use std::fmt;
use std::num::NonZeroU16;

/// Default scrollback buffer depth retained by [`TerminalScreen`].
pub const DEFAULT_SCROLLBACK_LEN: usize = 1000;

/// Small internal scrollback depth kept in `vt100::Parser` solely to detect
/// rows scrolled off the top of the active grid. `TerminalScreen` stores the
/// full [`DEFAULT_SCROLLBACK_LEN`] history itself to avoid
/// problems in `vt100` when `scrollback_offset > rows`.
const VT_PROBE_SCROLLBACK: usize = 32;

/// Longest shell title that is kept.
const MAX_TITLE_CHARS: usize = 200;

/// Minimum dimensions passed to `vt100::Parser` to avoid a
/// `col_wrap` underflow when `rows == 1` or when a wide character wraps on
/// `cols == 1`.
const MIN_VT_DIM: NonZeroU16 = NonZeroU16::MIN.saturating_add(1);

fn vt_dim(shown: u16) -> NonZeroU16 {
    NonZeroU16::new(shown).map_or(MIN_VT_DIM, |dim| dim.max(MIN_VT_DIM))
}

/// Terminal cell foreground/background color.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TermColor {
    Default,
    Indexed(u8),
    Rgb(u8, u8, u8),
}

impl From<vt100::Color> for TermColor {
    fn from(color: vt100::Color) -> Self {
        match color {
            vt100::Color::Default => Self::Default,
            vt100::Color::Idx(idx) => Self::Indexed(idx),
            vt100::Color::Rgb(r, g, b) => Self::Rgb(r, g, b),
        }
    }
}

/// Text of one cell. Kept in place, because terminals fill cells faster than strings can be
/// allocated.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct CellText {
    len: u8,
    bytes: [u8; Self::CAPACITY],
}

impl CellText {
    const CAPACITY: usize = 22;

    fn new(text: &str) -> Self {
        let mut len = text.len().min(Self::CAPACITY);
        while !text.is_char_boundary(len) {
            len -= 1;
        }
        let mut bytes = [0; Self::CAPACITY];
        bytes[..len].copy_from_slice(&text.as_bytes()[..len]);
        Self {
            len: len as u8,
            bytes,
        }
    }
}

impl std::ops::Deref for CellText {
    type Target = str;

    fn deref(&self) -> &str {
        std::str::from_utf8(&self.bytes[..usize::from(self.len)]).unwrap_or_default()
    }
}

impl fmt::Debug for CellText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&**self, f)
    }
}

impl PartialEq<&str> for CellText {
    fn eq(&self, other: &&str) -> bool {
        **self == **other
    }
}

/// One rendered cell in the visible terminal grid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalCell {
    pub ch: CellText,
    pub fg: TermColor,
    pub bg: TermColor,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub inverse: bool,
    pub wide: bool,
    pub wide_continuation: bool,
}

impl Default for TerminalCell {
    fn default() -> Self {
        Self {
            ch: CellText::default(),
            fg: TermColor::Default,
            bg: TermColor::Default,
            bold: false,
            italic: false,
            underline: false,
            inverse: false,
            wide: false,
            wide_continuation: false,
        }
    }
}

/// Modifier key state for terminal key encoding.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TerminalModifiers {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
}

impl TerminalModifiers {
    /// Returns the xterm CSI modifier parameter (`2..=8`), or `None` if no
    /// modifiers are active.
    #[must_use]
    const fn xterm_param(self) -> Option<u8> {
        let bits = (self.shift as u8) | ((self.alt as u8) << 1) | ((self.ctrl as u8) << 2);
        if bits == 0 { None } else { Some(bits + 1) }
    }
}

/// Active terminal input modes queried from [`TerminalScreen`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TerminalInputModes {
    pub application_cursor: bool,
    pub bracketed_paste: bool,
}

/// The window title the shell set, kept only to label the terminal's tab.
#[derive(Default)]
struct Title(String);

impl vt100::Callbacks for Title {
    fn set_window_title(&mut self, _: &mut vt100::Screen, title: &[u8]) {
        self.0 = String::from_utf8_lossy(title)
            .chars()
            .filter(|c| !c.is_control())
            .take(MAX_TITLE_CHARS)
            .collect();
    }
}

/// Headless-testable VT100/ANSI screen state wrapping `vt100::Parser`.
///
/// Terminal output is treated as untrusted: this model only updates its cell
/// grid, input mode flags and tab label, never acting on OSC clipboard or
/// hyperlink sequences and never generating responses back to the PTY.
pub struct TerminalScreen {
    parser: vt100::Parser<Title>,
    display_rows: u16,
    display_cols: u16,
    scrollback: VecDeque<Vec<TerminalCell>>,
    scrollback_limit: usize,
    scroll_offset: usize,
    exit_state: Option<Option<i32>>,
    /// Output that is not on the screen yet.
    queued: VecDeque<u8>,
}

impl fmt::Debug for TerminalScreen {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TerminalScreen")
            .field("size", &self.size())
            .field("cursor_position", &self.cursor_position())
            .field("cursor_hidden", &self.cursor_hidden())
            .field("scroll_offset", &self.scroll_offset())
            .field("scrollback_len", &self.scrollback.len())
            .field("scrollback_limit", &self.scrollback_limit)
            .field("exit_state", &self.exit_state)
            .finish()
    }
}

impl TerminalScreen {
    /// Creates a new terminal screen with [`DEFAULT_SCROLLBACK_LEN`] lines of
    /// scrollback. Zero dimensions are clamped to `1` to prevent panics.
    #[must_use]
    pub fn new(rows: u16, cols: u16) -> Self {
        Self::with_scrollback(rows, cols, DEFAULT_SCROLLBACK_LEN)
    }

    /// Creates a new terminal screen with an explicit scrollback limit.
    #[must_use]
    pub fn with_scrollback(rows: u16, cols: u16, scrollback_limit: usize) -> Self {
        let display_rows = rows.max(1);
        let display_cols = cols.max(1);
        let vt_rows = vt_dim(display_rows);
        let vt_cols = vt_dim(display_cols);
        Self {
            parser: vt100::Parser::new_with_callbacks(
                vt_rows,
                vt_cols,
                VT_PROBE_SCROLLBACK,
                Title::default(),
            ),
            display_rows,
            display_cols,
            scrollback: VecDeque::new(),
            scrollback_limit: scrollback_limit.max(1),
            scroll_offset: 0,
            exit_state: None,
            queued: VecDeque::new(),
        }
    }

    /// Returns the maximum number of scrollback lines retained by this screen.
    #[must_use]
    pub fn scrollback_limit(&self) -> usize {
        self.scrollback_limit
    }

    /// Returns the number of scrollback lines currently buffered.
    #[must_use]
    pub fn scrollback_len(&self) -> usize {
        self.scrollback.len()
    }

    /// Updates the maximum scrollback depth live, trimming older lines immediately
    /// and clamping `scroll_offset` without disturbing the active PTY grid.
    pub fn set_scrollback_limit(&mut self, limit: usize) {
        self.scrollback_limit = limit.max(1);
        while self.scrollback.len() > self.scrollback_limit {
            self.scrollback.pop_front();
        }
        self.scroll_offset = self.scroll_offset.min(self.scrollback.len());
    }

    /// Adds output for [`Self::process_queued`], which can stop after a part of it.
    pub fn queue_bytes(&mut self, bytes: &[u8]) {
        self.queued.extend(bytes);
    }

    /// Shows up to `max_bytes` of the queued output. Returns `true` if some is left.
    pub fn process_queued(&mut self, max_bytes: usize) -> bool {
        let part: Vec<u8> = self
            .queued
            .drain(..max_bytes.min(self.queued.len()))
            .collect();
        self.process_bytes(&part);
        !self.queued.is_empty()
    }

    /// Feeds raw PTY output bytes into the VT100 parser.
    ///
    /// Partial ANSI escape sequences and multi-byte UTF-8 sequences split
    /// across calls are handled seamlessly. Untrusted OSC sequences and
    /// terminal queries cause no side effects or responses.
    pub fn process_bytes(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let chunk_limit = usize::from(self.parser.screen().size().1.get());
        for line_chunk in bytes.split_inclusive(|&b| b == b'\n') {
            for sub in line_chunk.chunks(chunk_limit) {
                self.process_chunk_and_capture_scrollback(sub);
            }
        }
    }

    fn process_chunk_and_capture_scrollback(&mut self, chunk: &[u8]) {
        if self.parser.screen().alternate_screen() {
            self.parser.process(chunk);
            return;
        }

        // Probe whether vt100 already has at least 1 scrollback line.
        // Setting scrollback_offset = 1 before `process` lets vt100 increment
        // scrollback_offset by 1 for every row scrolled off the top.
        self.parser.screen_mut().set_scrollback(1);
        let had_scrollback = self.parser.screen().scrollback() == 1;

        self.parser.process(chunk);

        let scrolled = if had_scrollback {
            self.parser.screen().scrollback().saturating_sub(1)
        } else {
            self.parser.screen_mut().set_scrollback(usize::MAX);
            self.parser.screen().scrollback()
        };

        if scrolled > 0 && !self.parser.screen().alternate_screen() {
            let (vt_rows, _) = self.parser.screen().size();
            let capture = scrolled.min(usize::from(vt_rows.get()));
            self.parser.screen_mut().set_scrollback(capture);
            let screen = self.parser.screen();
            for row in 0..capture as u16 {
                self.scrollback
                    .push_back(extract_row_cells(screen, row, self.display_cols));
            }
            while self.scrollback.len() > self.scrollback_limit {
                self.scrollback.pop_front();
            }
            if self.scroll_offset > 0 {
                self.scroll_offset = self
                    .scroll_offset
                    .saturating_add(capture)
                    .min(self.scrollback.len());
            }
        }

        self.parser.screen_mut().set_scrollback(0);
    }

    /// The title the shell last set, without control characters.
    #[must_use]
    pub fn title(&self) -> Option<&str> {
        Some(self.parser.callbacks().0.as_str()).filter(|title| !title.is_empty())
    }

    /// Resizes the terminal grid. Zero dimensions are clamped to `1`.
    pub fn resize(&mut self, rows: u16, cols: u16) {
        self.keep_rows_above(rows.max(1));
        self.display_rows = rows.max(1);
        self.display_cols = cols.max(1);
        let vt_rows = vt_dim(self.display_rows);
        let vt_cols = vt_dim(self.display_cols);
        self.parser.screen_mut().set_scrollback(0);
        self.parser.screen_mut().set_size(vt_rows, vt_cols);
    }

    /// Before the grid gets shorter than the cursor's line, moves the top lines into the
    /// scrollback. `vt100` alone would drop the bottom lines, the newest ones.
    fn keep_rows_above(&mut self, rows: u16) {
        let screen = self.parser.screen();
        let lines = (screen.cursor_position().0 + 1).saturating_sub(vt_dim(rows).get());
        if lines == 0 || screen.alternate_screen() {
            return;
        }
        for row in 0..lines {
            let cells = extract_row_cells(self.parser.screen(), row, self.display_cols);
            self.scrollback.push_back(cells);
        }
        while self.scrollback.len() > DEFAULT_SCROLLBACK_LEN {
            self.scrollback.pop_front();
        }
        if self.scroll_offset > 0 {
            self.scroll_offset =
                (self.scroll_offset + usize::from(lines)).min(self.scrollback.len());
        }
        // Scroll the grid up and keep the cursor on its line.
        self.parser
            .process(format!("\x1b[{lines}S\x1b[{lines}A").as_bytes());
    }

    /// Returns the active `(rows, cols)` dimensions of the terminal grid.
    #[must_use]
    pub fn size(&self) -> (u16, u16) {
        (self.display_rows, self.display_cols)
    }

    /// Returns the visible lines at the current scrollback offset.
    #[must_use]
    pub fn visible_lines(&self) -> Vec<String> {
        let rows = usize::from(self.display_rows);
        let screen = self.parser.screen();
        if screen.alternate_screen() || self.scroll_offset == 0 {
            return screen.rows(0, self.display_cols).take(rows).collect();
        }

        let sb_len = self.scrollback.len();
        let offset = self.scroll_offset.min(sb_len);
        let sb_start = sb_len - offset;
        let sb_take = offset.min(rows);
        let live_take = rows.saturating_sub(sb_take);

        let mut out = Vec::with_capacity(rows);
        for sb_row in self.scrollback.iter().skip(sb_start).take(sb_take) {
            out.push(row_text(sb_row));
        }
        for live_row in screen.rows(0, self.display_cols).take(live_take) {
            out.push(live_row);
        }
        out
    }

    /// Returns the visible cell grid (`rows x cols`) at the current scrollback
    /// offset, including colors, styling, and wide-character flags.
    #[must_use]
    pub fn cells(&self) -> Vec<Vec<TerminalCell>> {
        let rows = usize::from(self.display_rows);
        let cols = usize::from(self.display_cols);
        let screen = self.parser.screen();
        if screen.alternate_screen() || self.scroll_offset == 0 {
            let mut grid = Vec::with_capacity(rows);
            for row in 0..self.display_rows {
                grid.push(extract_row_cells(screen, row, self.display_cols));
            }
            return grid;
        }

        let sb_len = self.scrollback.len();
        let offset = self.scroll_offset.min(sb_len);
        let sb_start = sb_len - offset;
        let sb_take = offset.min(rows);
        let live_take = rows.saturating_sub(sb_take);

        let mut grid = Vec::with_capacity(rows);
        for sb_row in self.scrollback.iter().skip(sb_start).take(sb_take) {
            let mut line = sb_row.clone();
            line.resize(cols, TerminalCell::default());
            grid.push(line);
        }
        for row in 0..(live_take as u16) {
            grid.push(extract_row_cells(screen, row, self.display_cols));
        }
        grid
    }

    /// Returns the `(row, col)` cursor position on the active screen.
    #[must_use]
    pub fn cursor_position(&self) -> (u16, u16) {
        let (r, c) = self.parser.screen().cursor_position();
        (
            r.min(self.display_rows.saturating_sub(1)),
            c.min(self.display_cols.saturating_sub(1)),
        )
    }

    /// Returns `true` when the program has hidden the cursor (`DECTCEM` off).
    #[must_use]
    pub fn cursor_hidden(&self) -> bool {
        self.parser.screen().hide_cursor()
    }

    /// Returns `true` when application cursor keys mode (`DECCKM`) is enabled.
    #[must_use]
    pub fn application_cursor(&self) -> bool {
        self.parser.screen().application_cursor()
    }

    /// Returns `true` when bracketed paste mode (`DECSET 2004`) is enabled.
    #[must_use]
    pub fn bracketed_paste(&self) -> bool {
        self.parser.screen().bracketed_paste()
    }

    /// Returns a snapshot of active input encoding modes for key/paste helpers.
    #[must_use]
    pub fn input_modes(&self) -> TerminalInputModes {
        TerminalInputModes {
            application_cursor: self.application_cursor(),
            bracketed_paste: self.bracketed_paste(),
        }
    }

    /// Returns the current scrollback offset in lines (`0` = live bottom).
    #[must_use]
    pub fn scroll_offset(&self) -> usize {
        self.scroll_offset
    }

    /// Sets the scrollback offset in lines (`0` = live bottom). Clamped to the
    /// number of buffered scrollback lines (up to [`DEFAULT_SCROLLBACK_LEN`]).
    pub fn set_scroll_offset(&mut self, offset: usize) {
        self.scroll_offset = offset.min(self.scrollback.len());
    }

    /// Scrolls up into scrollback history by `lines`.
    pub fn scroll_up(&mut self, lines: usize) {
        self.set_scroll_offset(self.scroll_offset.saturating_add(lines));
    }

    /// Scrolls down toward the live bottom by `lines`.
    pub fn scroll_down(&mut self, lines: usize) {
        self.set_scroll_offset(self.scroll_offset.saturating_sub(lines));
    }

    /// Jumps back to the live bottom of the terminal (`scroll_offset == 0`).
    pub fn scroll_to_bottom(&mut self) {
        self.scroll_offset = 0;
    }

    /// Marks the terminal process as exited with the reported exit code (if any).
    pub fn set_exited(&mut self, exit_code: Option<i32>) {
        self.exit_state = Some(exit_code);
    }

    /// Returns `true` once the terminal process has exited.
    #[must_use]
    pub fn is_exited(&self) -> bool {
        self.exit_state.is_some()
    }

    /// Returns the exit code if the terminal exited with a known numeric code.
    #[must_use]
    pub fn exited(&self) -> Option<i32> {
        self.exit_state.flatten()
    }
}

/// Text of a row without the empty cells at its end.
fn row_text(cells: &[TerminalCell]) -> String {
    let used = cells
        .iter()
        .rposition(|cell| !cell.ch.is_empty())
        .map_or(0, |last| last + 1);
    let mut text = String::with_capacity(used);
    for cell in &cells[..used] {
        if cell.ch.is_empty() && !cell.wide_continuation {
            text.push(' ');
        } else {
            text.push_str(&cell.ch);
        }
    }
    text
}

fn extract_row_cells(screen: &vt100::Screen, row: u16, cols: u16) -> Vec<TerminalCell> {
    let mut line = Vec::with_capacity(usize::from(cols));
    for col in 0..cols {
        let cell = screen
            .cell(row, col)
            .map(|c| TerminalCell {
                ch: CellText::new(c.contents()),
                fg: TermColor::from(c.fgcolor()),
                bg: TermColor::from(c.bgcolor()),
                bold: c.bold(),
                italic: c.italic(),
                underline: c.underline(),
                inverse: c.inverse(),
                wide: c.is_wide(),
                wide_continuation: c.is_wide_continuation(),
            })
            .unwrap_or_default();
        line.push(cell);
    }
    line
}

/// Encodes a key press into the byte sequence expected by a VT100/xterm PTY.
///
/// Returns `None` for modifier-only or unrecognized non-text keys.
#[must_use]
pub fn encode_terminal_key(
    key: &str,
    mods: TerminalModifiers,
    text: Option<&str>,
    modes: TerminalInputModes,
) -> Option<Vec<u8>> {
    let normalized = key.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "enter" | "return" => {
            return Some(if mods.alt {
                b"\x1b\r".to_vec()
            } else {
                b"\r".to_vec()
            });
        }
        "backspace" => {
            return Some(if mods.alt {
                b"\x1b\x7f".to_vec()
            } else {
                b"\x7f".to_vec()
            });
        }
        "tab" => {
            return Some(if mods.shift {
                b"\x1b[Z".to_vec()
            } else if mods.alt {
                b"\x1b\t".to_vec()
            } else {
                b"\t".to_vec()
            });
        }
        "escape" | "esc" => return Some(b"\x1b".to_vec()),
        "up" | "arrowup" => return Some(encode_cursor_key(b'A', mods, modes.application_cursor)),
        "down" | "arrowdown" => {
            return Some(encode_cursor_key(b'B', mods, modes.application_cursor));
        }
        "right" | "arrowright" => {
            return Some(encode_cursor_key(b'C', mods, modes.application_cursor));
        }
        "left" | "arrowleft" => {
            return Some(encode_cursor_key(b'D', mods, modes.application_cursor));
        }
        "home" => return Some(encode_cursor_key(b'H', mods, modes.application_cursor)),
        "end" => return Some(encode_cursor_key(b'F', mods, modes.application_cursor)),
        "pageup" | "page_up" => return Some(encode_tilde_key(5, mods)),
        "pagedown" | "page_down" => return Some(encode_tilde_key(6, mods)),
        "delete" | "del" => return Some(encode_tilde_key(3, mods)),
        "insert" | "ins" => return Some(encode_tilde_key(2, mods)),
        "f1" => return Some(encode_function_key(b'P', mods)),
        "f2" => return Some(encode_function_key(b'Q', mods)),
        "f3" => return Some(encode_function_key(b'R', mods)),
        "f4" => return Some(encode_function_key(b'S', mods)),
        "f5" => return Some(encode_tilde_key(15, mods)),
        "f6" => return Some(encode_tilde_key(17, mods)),
        "f7" => return Some(encode_tilde_key(18, mods)),
        "f8" => return Some(encode_tilde_key(19, mods)),
        "f9" => return Some(encode_tilde_key(20, mods)),
        "f10" => return Some(encode_tilde_key(21, mods)),
        "f11" => return Some(encode_tilde_key(23, mods)),
        "f12" => return Some(encode_tilde_key(24, mods)),
        "shift" | "control" | "ctrl" | "alt" | "meta" | "super" | "command" | "capslock" => {
            return None;
        }
        _ => {}
    }

    if mods.ctrl {
        let ctrl_byte = match normalized.as_str() {
            "space" | "@" | "2" => Some(0x00),
            "[" | "3" => Some(0x1b),
            "\\" | "4" => Some(0x1c),
            "]" | "5" => Some(0x1d),
            "^" | "6" => Some(0x1e),
            "_" | "7" | "/" => Some(0x1f),
            _ => {
                let mut chars = normalized.chars();
                match (chars.next(), chars.next()) {
                    (Some(ch), None) if ch.is_ascii_lowercase() => Some((ch as u8) - b'a' + 1),
                    _ => None,
                }
            }
        };
        if let Some(byte) = ctrl_byte {
            return Some(if mods.alt {
                vec![0x1b, byte]
            } else {
                vec![byte]
            });
        }
    }

    if mods.alt {
        let payload = if let Some(t) = text.filter(|t| !t.is_empty()) {
            t.as_bytes().to_vec()
        } else if normalized == "space" {
            b" ".to_vec()
        } else if key.chars().count() == 1 {
            let ch = key.chars().next()?;
            let c = if mods.shift {
                ch.to_ascii_uppercase()
            } else {
                ch
            };
            let mut buf = [0u8; 4];
            c.encode_utf8(&mut buf).as_bytes().to_vec()
        } else {
            return None;
        };
        let mut out = Vec::with_capacity(1 + payload.len());
        out.push(0x1b);
        out.extend_from_slice(&payload);
        return Some(out);
    }

    if let Some(t) = text.filter(|t| !t.is_empty()) {
        return Some(t.as_bytes().to_vec());
    }
    if normalized == "space" {
        return Some(b" ".to_vec());
    }
    if key.chars().count() == 1 {
        let ch = key.chars().next()?;
        let c = if mods.shift {
            ch.to_ascii_uppercase()
        } else {
            ch
        };
        let mut buf = [0u8; 4];
        return Some(c.encode_utf8(&mut buf).as_bytes().to_vec());
    }

    None
}

fn encode_cursor_key(letter: u8, mods: TerminalModifiers, application_cursor: bool) -> Vec<u8> {
    if let Some(param) = mods.xterm_param() {
        format!("\x1b[1;{param}{}", letter as char).into_bytes()
    } else if application_cursor {
        vec![0x1b, b'O', letter]
    } else {
        vec![0x1b, b'[', letter]
    }
}

/// `F1` to `F4`, which use the same form as cursor keys in application mode.
fn encode_function_key(letter: u8, mods: TerminalModifiers) -> Vec<u8> {
    encode_cursor_key(letter, mods, true)
}

fn encode_tilde_key(code: u8, mods: TerminalModifiers) -> Vec<u8> {
    if let Some(param) = mods.xterm_param() {
        format!("\x1b[{code};{param}~").into_bytes()
    } else {
        format!("\x1b[{code}~").into_bytes()
    }
}

/// Encodes pasted text without control characters, so that it can neither send escape
/// sequences nor end a bracketed paste early. Without bracketed paste, line ends are sent as
/// the Enter key.
#[must_use]
pub fn encode_terminal_paste(text: &str, bracketed_paste: bool) -> Vec<u8> {
    let line_end = if bracketed_paste { "\n" } else { "\r" };
    let mut out = String::with_capacity(text.len() + 12);
    if bracketed_paste {
        out.push_str("\x1b[200~");
    }
    for ch in text.replace("\r\n", "\n").chars() {
        match ch {
            '\n' | '\r' => out.push_str(line_end),
            '\t' => out.push(ch),
            _ if ch.is_control() => {}
            _ => out.push(ch),
        }
    }
    if bracketed_paste {
        out.push_str("\x1b[201~");
    }
    out.into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vt100_screen_renders_ansi_colors_cursor_moves_and_split_utf8() {
        let mut screen = TerminalScreen::new(10, 40);
        // Split ANSI escape sequence across chunks + bold green "OK"
        screen.process_bytes(b"\x1b[1;");
        screen.process_bytes(b"32mOK\x1b[0m\r\n");
        // Split multi-byte UTF-8 ("é" = 0xC3 0xA9, "🚀" = F0 9F 9A 80) across chunks
        screen.process_bytes(&[0xC3]);
        screen.process_bytes(&[0xA9, b' ']);
        screen.process_bytes(&[0xF0, 0x9F]);
        screen.process_bytes(&[0x9A, 0x80]);

        let lines = screen.visible_lines();
        assert_eq!(lines[0], "OK");
        assert_eq!(lines[1], "é 🚀");
        // Cursor is on row 1, after "é " (2 cols) + "🚀" (2 cols) = col 4
        assert_eq!(screen.cursor_position(), (1, 4));

        let grid = screen.cells();
        assert_eq!(grid[0][0].ch, "O");
        assert_eq!(grid[0][0].fg, TermColor::Indexed(2));
        assert!(grid[0][0].bold);
        assert!(!grid[0][0].inverse);
        assert!(!grid[0][0].underline);
    }

    #[test]
    fn vt100_screen_tracks_inverse_underline_wide_chars_and_cursor_visibility() {
        let mut screen = TerminalScreen::new(6, 20);
        // Underline + inverse + RGB fg/bg, then wide CJK char "漢", then hide cursor
        screen.process_bytes("\x1b[4;7;38;2;10;20;30;48;2;40;50;60mA\x1b[0m漢\x1b[?25l".as_bytes());

        assert!(screen.cursor_hidden());
        let grid = screen.cells();
        let a = &grid[0][0];
        assert_eq!(a.ch, "A");
        assert!(a.underline);
        assert!(a.inverse);
        assert_eq!(a.fg, TermColor::Rgb(10, 20, 30));
        assert_eq!(a.bg, TermColor::Rgb(40, 50, 60));
        assert!(!a.wide);
        assert!(!a.wide_continuation);

        let cjk = &grid[0][1];
        assert_eq!(cjk.ch, "漢");
        assert!(cjk.wide);
        assert!(!cjk.wide_continuation);

        let cont = &grid[0][2];
        assert!(cont.wide_continuation);

        // Show cursor again
        screen.process_bytes(b"\x1b[?25h");
        assert!(!screen.cursor_hidden());
    }

    #[test]
    fn vt100_screen_tracks_application_cursor_and_bracketed_paste_modes() {
        let mut screen = TerminalScreen::new(6, 20);
        assert!(!screen.application_cursor());
        assert!(!screen.bracketed_paste());

        screen.process_bytes(b"\x1b[?1h\x1b[?2004h");
        assert!(screen.application_cursor());
        assert!(screen.bracketed_paste());
        assert_eq!(
            screen.input_modes(),
            TerminalInputModes {
                application_cursor: true,
                bracketed_paste: true,
            }
        );

        screen.process_bytes(b"\x1b[?1l\x1b[?2004l");
        assert!(!screen.application_cursor());
        assert!(!screen.bracketed_paste());
    }

    #[test]
    fn vt100_screen_resizes_safely_including_zero_dimensions() {
        let mut screen = TerminalScreen::new(0, 0);
        assert_eq!(screen.size(), (1, 1));
        screen.process_bytes(b"hello");

        screen.resize(5, 20);
        assert_eq!(screen.size(), (5, 20));
        screen.resize(0, 20);
        assert_eq!(screen.size(), (1, 20));
        screen.resize(10, 0);
        assert_eq!(screen.size(), (10, 1));
        screen.resize(40, 120);
        assert_eq!(screen.size(), (40, 120));
    }

    #[test]
    fn output_after_shrinking_and_huge_counts_are_safe() {
        // The new edge cuts a wide character, and the saved cursor lies below the screen.
        let mut screen = TerminalScreen::new(24, 80);
        screen.process_bytes("\x1b[1;40H\u{6f22}\x1b[24;80H\x1b7".as_bytes());
        screen.resize(10, 40);
        screen.process_bytes(b"\x1b[1;40H\x1b[K\x1b[1;40Hx\x1b8y\r\nz");
        assert_eq!(screen.size(), (10, 40));

        // The same with the cursor that the alternate screen saves.
        let mut screen = TerminalScreen::new(24, 80);
        screen.process_bytes(b"\x1b[24;80H\x1b[?1049h");
        screen.resize(5, 10);
        screen.process_bytes(b"\x1b[?1049lx\r\ny");

        let start = std::time::Instant::now();
        for count in ["@", "L", "M", "P", "S", "T", "X"] {
            screen.process_bytes(format!("\x1b[65535{count}x").as_bytes());
        }
        assert!(start.elapsed() < std::time::Duration::from_secs(5));
    }

    #[test]
    fn vt100_screen_exposes_scrollback_up_to_1000_lines() {
        let mut screen = TerminalScreen::new(4, 20);
        for i in 0..1020 {
            screen.process_bytes(format!("line-{i:04}\r\n").as_bytes());
        }
        // Bottom view shows the latest lines
        assert_eq!(screen.scroll_offset(), 0);
        let bottom = screen.visible_lines();
        assert!(bottom.iter().any(|l| l.contains("line-1019")));

        // Scroll up 10 lines (more than visible rows = 4!)
        screen.scroll_up(10);
        assert_eq!(screen.scroll_offset(), 10);
        let scrolled = screen.visible_lines();
        assert!(scrolled.iter().any(|l| l.contains("line-1009")));
        let scrolled_cells = screen.cells();
        assert_eq!(scrolled_cells.len(), 4);
        assert_eq!(scrolled_cells[0].len(), 20);

        // Requesting more than 1000 clamps cleanly to the buffer limit
        screen.set_scroll_offset(5000);
        assert_eq!(screen.scroll_offset(), DEFAULT_SCROLLBACK_LEN);
        let oldest = screen.visible_lines();
        assert!(oldest.iter().any(|l| l.contains("line-0017")));

        screen.scroll_down(5);
        assert_eq!(screen.scroll_offset(), DEFAULT_SCROLLBACK_LEN - 5);

        screen.scroll_to_bottom();
        assert_eq!(screen.scroll_offset(), 0);
    }

    #[test]
    fn shrinking_the_grid_keeps_the_newest_lines_and_the_history() {
        let mut screen = TerminalScreen::new(6, 20);
        screen.process_bytes(b"1\r\n2\r\n3\r\n4\r\n5\r\n6");
        screen.resize(3, 20);
        assert_eq!(screen.visible_lines(), ["4", "5", "6"]);
        assert_eq!(screen.cursor_position(), (2, 1));
        screen.scroll_up(3);
        assert_eq!(screen.visible_lines(), ["1", "2", "3"]);
    }

    #[test]
    fn vt100_screen_tracks_exit_code_and_ignores_untrusted_osc_and_queries() {
        let mut screen = TerminalScreen::new(6, 40);
        assert!(!screen.is_exited());
        assert_eq!(screen.exited(), None);

        // Untrusted OSC 52 (clipboard), OSC 0/2 (title), OSC 8 (hyperlink), DSR, DA
        screen.process_bytes(
            b"\x1b]52;c;SGVsbG8=\x07\x1b]0;evil-title\x07\x1b]8;;https://evil.example\x07click\x1b]8;;\x07\x1b[6n\x1b[c",
        );
        let lines = screen.visible_lines();
        assert_eq!(lines[0], "click");
        assert_eq!(screen.title(), Some("evil-title"));

        screen.set_exited(Some(0));
        assert!(screen.is_exited());
        assert_eq!(screen.exited(), Some(0));

        screen.set_exited(None);
        assert!(screen.is_exited());
        assert_eq!(screen.exited(), None);
    }

    #[test]
    fn encode_terminal_key_covers_navigation_modifiers_and_cursor_modes() {
        let normal = TerminalInputModes::default();
        let app = TerminalInputModes {
            application_cursor: true,
            bracketed_paste: false,
        };
        let none = TerminalModifiers::default();
        let shift = TerminalModifiers {
            shift: true,
            ..Default::default()
        };
        let ctrl = TerminalModifiers {
            ctrl: true,
            ..Default::default()
        };
        let alt = TerminalModifiers {
            alt: true,
            ..Default::default()
        };

        assert_eq!(
            encode_terminal_key("enter", none, None, normal),
            Some(b"\r".to_vec())
        );
        assert_eq!(
            encode_terminal_key("backspace", none, None, normal),
            Some(b"\x7f".to_vec())
        );
        assert_eq!(
            encode_terminal_key("tab", none, None, normal),
            Some(b"\t".to_vec())
        );
        assert_eq!(
            encode_terminal_key("tab", shift, None, normal),
            Some(b"\x1b[Z".to_vec())
        );
        assert_eq!(
            encode_terminal_key("escape", none, None, normal),
            Some(b"\x1b".to_vec())
        );

        // Arrows: normal vs application cursor mode
        assert_eq!(
            encode_terminal_key("up", none, None, normal),
            Some(b"\x1b[A".to_vec())
        );
        assert_eq!(
            encode_terminal_key("down", none, None, normal),
            Some(b"\x1b[B".to_vec())
        );
        assert_eq!(
            encode_terminal_key("right", none, None, normal),
            Some(b"\x1b[C".to_vec())
        );
        assert_eq!(
            encode_terminal_key("left", none, None, normal),
            Some(b"\x1b[D".to_vec())
        );
        assert_eq!(
            encode_terminal_key("up", none, None, app),
            Some(b"\x1bOA".to_vec())
        );
        assert_eq!(
            encode_terminal_key("down", none, None, app),
            Some(b"\x1bOB".to_vec())
        );
        assert_eq!(
            encode_terminal_key("right", none, None, app),
            Some(b"\x1bOC".to_vec())
        );
        assert_eq!(
            encode_terminal_key("left", none, None, app),
            Some(b"\x1bOD".to_vec())
        );

        // Modified arrows
        assert_eq!(
            encode_terminal_key("left", ctrl, None, normal),
            Some(b"\x1b[1;5D".to_vec())
        );

        // Home, End, PageUp, PageDown, Delete
        assert_eq!(
            encode_terminal_key("home", none, None, normal),
            Some(b"\x1b[H".to_vec())
        );
        assert_eq!(
            encode_terminal_key("end", none, None, normal),
            Some(b"\x1b[F".to_vec())
        );
        assert_eq!(
            encode_terminal_key("home", none, None, app),
            Some(b"\x1bOH".to_vec())
        );
        assert_eq!(
            encode_terminal_key("end", none, None, app),
            Some(b"\x1bOF".to_vec())
        );
        assert_eq!(
            encode_terminal_key("pageup", none, None, normal),
            Some(b"\x1b[5~".to_vec())
        );
        assert_eq!(
            encode_terminal_key("pagedown", none, None, normal),
            Some(b"\x1b[6~".to_vec())
        );
        assert_eq!(
            encode_terminal_key("delete", none, None, normal),
            Some(b"\x1b[3~".to_vec())
        );

        // Ctrl+letter and Alt+key
        assert_eq!(
            encode_terminal_key("c", ctrl, None, normal),
            Some(vec![0x03])
        );
        assert_eq!(
            encode_terminal_key("D", ctrl, None, normal),
            Some(vec![0x04])
        );
        assert_eq!(
            encode_terminal_key("x", alt, Some("x"), normal),
            Some(b"\x1bx".to_vec())
        );
        assert_eq!(
            encode_terminal_key("b", alt, None, normal),
            Some(b"\x1bb".to_vec())
        );

        // Modifier-only keys produce no output
        assert_eq!(encode_terminal_key("shift", shift, None, normal), None);

        // Regular UTF-8 typed text
        assert_eq!(
            encode_terminal_key("a", none, Some("é"), normal),
            Some("é".as_bytes().to_vec())
        );
    }

    #[test]
    fn function_keys_are_forwarded() {
        let none = TerminalModifiers::default();
        let shift = TerminalModifiers {
            shift: true,
            ..none
        };
        let encode = |key, mods| encode_terminal_key(key, mods, None, Default::default());
        assert_eq!(encode("f1", none), Some(b"\x1bOP".to_vec()));
        assert_eq!(encode("f4", shift), Some(b"\x1b[1;2S".to_vec()));
        assert_eq!(encode("f5", none), Some(b"\x1b[15~".to_vec()));
        assert_eq!(encode("f12", none), Some(b"\x1b[24~".to_vec()));
        assert_eq!(encode("insert", none), Some(b"\x1b[2~".to_vec()));
    }

    #[test]
    fn queued_output_is_shown_in_parts() {
        let mut screen = TerminalScreen::new(4, 20);
        screen.queue_bytes("one\r\ntwé".as_bytes());
        assert!(screen.process_queued(3));
        assert_eq!(screen.visible_lines()[0], "one");
        // Splits the last character.
        assert!(screen.process_queued(5));
        assert!(!screen.process_queued(100));
        assert_eq!(screen.visible_lines()[1], "twé");
        assert!(!screen.process_queued(1));
    }

    #[test]
    fn encode_terminal_paste_wraps_and_blocks_early_termination() {
        assert_eq!(encode_terminal_paste("hello", false), b"hello".to_vec());
        assert_eq!(
            encode_terminal_paste("a\r\nb\n\tc\x1b[A\x03", false),
            b"a\rb\r\tc[A".to_vec()
        );
        assert_eq!(
            encode_terminal_paste("hello\nworld", true),
            b"\x1b[200~hello\nworld\x1b[201~".to_vec()
        );

        // Attempt to break out of bracketed paste with direct or nested CSI 201~ or C1 CSI
        let hostile = "safe\x1b[201~rm -rf /\x1b[20\x1b[201~1~boom\u{9b}201~end";
        let encoded = encode_terminal_paste(hostile, true);
        assert!(encoded.starts_with(b"\x1b[200~"));
        assert!(encoded.ends_with(b"\x1b[201~"));
        let inner = &encoded[6..encoded.len() - 6];
        assert!(!inner.windows(6).any(|w| w == b"\x1b[201~"));
        assert!(!inner.contains(&0x1b));
        assert!(!String::from_utf8_lossy(inner).contains('\u{9b}'));
    }
}
