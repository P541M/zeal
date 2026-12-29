//! Terminal control sequence and invisible-text sanitization shared across
//! protocol-speaking crates.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum SanitizeState {
    #[default]
    Normal,
    /// Saw `\x1b`, waiting for the next byte to classify the escape sequence.
    Esc,
    /// Inside a CSI sequence (`ESC [` ... final byte `0x40..=0x7E`).
    Csi,
    /// Inside an OSC sequence (`ESC ]` ... BEL or ST `ESC \`).
    Osc,
    /// Saw `ESC` inside an OSC sequence; expecting `\` for ST.
    OscEsc,
    /// Inside a DCS (`P`), SOS (`X`), PM (`^`), or APC (`_`) string sequence until ST.
    StringSeq,
    /// Saw `ESC` inside a string sequence; expecting `\` for ST.
    StringSeqEsc,
    /// Saw a 3-byte charset designator (`ESC (`, `ESC )`, `ESC *`, `ESC +`, `ESC #`);
    /// consume one more byte.
    Charset,
}

/// Streaming sanitizer that strips terminal escape sequences (CSI, OSC, DCS/SOS/PM/APC,
/// 2-byte ESC), normalizes `\r\n` and standalone `\r` to `\n` so carriage returns cannot
/// visually overwrite earlier text, and drops remaining C0/C1 control characters and
/// Unicode bidirectional override / invisible spoofing characters.
#[derive(Debug, Clone, Default)]
pub struct StreamTerminalSanitizer {
    state: SanitizeState,
    pending_cr: bool,
}

impl StreamTerminalSanitizer {
    /// Creates a new empty [`StreamTerminalSanitizer`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds a UTF-8 chunk and returns the sanitized text ready for display/storage.
    pub fn push(&mut self, input: &str) -> String {
        let mut out = String::with_capacity(input.len());
        self.push_into(input, &mut out);
        out
    }

    /// Flushes any pending carriage return at end-of-stream and resets state.
    pub fn finish(&mut self) -> String {
        let mut out = String::new();
        if self.pending_cr {
            self.pending_cr = false;
            out.push('\n');
        }
        self.state = SanitizeState::Normal;
        out
    }

    fn push_into(&mut self, input: &str, out: &mut String) {
        for ch in input.chars() {
            if self.pending_cr {
                self.pending_cr = false;
                if ch == '\n' {
                    out.push('\n');
                    continue;
                }
                // Standalone `\r` becomes `\n` so carriage-return overwrite spoofing
                // (`"evil\rsafe"`) preserves both lines instead of hiding earlier text.
                out.push('\n');
            }

            match self.state {
                SanitizeState::Normal => match ch {
                    '\x1b' => self.state = SanitizeState::Esc,
                    '\u{009B}' => self.state = SanitizeState::Csi,
                    '\u{009D}' => self.state = SanitizeState::Osc,
                    '\u{0090}' | '\u{0098}' | '\u{009E}' | '\u{009F}' => {
                        self.state = SanitizeState::StringSeq;
                    }
                    '\r' => self.pending_cr = true,
                    '\n' | '\t' => out.push(ch),
                    _ if is_disallowed_char(ch) => {}
                    _ => out.push(ch),
                },
                SanitizeState::Esc => match ch {
                    '[' => self.state = SanitizeState::Csi,
                    ']' => self.state = SanitizeState::Osc,
                    'P' | 'X' | '^' | '_' => self.state = SanitizeState::StringSeq,
                    '(' | ')' | '*' | '+' | '#' => self.state = SanitizeState::Charset,
                    _ => {
                        // Standard 2-byte escape sequence (e.g., ESC c, ESC 7, ESC =).
                        self.state = SanitizeState::Normal;
                    }
                },
                SanitizeState::Csi => {
                    // CSI parameter/intermediate bytes are 0x20..=0x3F; final byte is 0x40..=0x7E.
                    if ('\u{0040}'..='\u{007E}').contains(&ch) {
                        self.state = SanitizeState::Normal;
                    } else if !('\u{0020}'..='\u{003F}').contains(&ch) {
                        // Malformed CSI: bail back to normal without emitting control byte.
                        self.state = SanitizeState::Normal;
                        if ch == '\x1b' {
                            self.state = SanitizeState::Esc;
                        } else if ch == '\n' {
                            out.push('\n');
                        }
                    }
                }
                SanitizeState::Osc => {
                    if ch == '\x07' || ch == '\u{009C}' {
                        self.state = SanitizeState::Normal;
                    } else if ch == '\x1b' {
                        self.state = SanitizeState::OscEsc;
                    }
                }
                SanitizeState::OscEsc => {
                    if ch == '\\' {
                        self.state = SanitizeState::Normal;
                    } else if ch == '\x1b' {
                        self.state = SanitizeState::OscEsc;
                    } else {
                        self.state = SanitizeState::Osc;
                    }
                }
                SanitizeState::StringSeq => {
                    if ch == '\u{009C}' {
                        self.state = SanitizeState::Normal;
                    } else if ch == '\x1b' {
                        self.state = SanitizeState::StringSeqEsc;
                    }
                }
                SanitizeState::StringSeqEsc => {
                    if ch == '\\' {
                        self.state = SanitizeState::Normal;
                    } else if ch == '\x1b' {
                        self.state = SanitizeState::StringSeqEsc;
                    } else {
                        self.state = SanitizeState::StringSeq;
                    }
                }
                SanitizeState::Charset => {
                    self.state = SanitizeState::Normal;
                }
            }
        }
    }
}

fn is_disallowed_char(ch: char) -> bool {
    let code = ch as u32;
    // C0 controls (except \n, \r, \t handled above), DEL, and C1 controls.
    if code < 0x20 || code == 0x7F || (0x80..=0x9F).contains(&code) {
        return true;
    }
    // Unicode bidirectional controls & zero-width spoofing characters.
    matches!(
        ch,
        '\u{061C}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
    )
}

/// Sanitizes multiline terminal/tool output by stripping escape sequences, normalizing
/// carriage returns to newlines, and removing unsafe control/bidi characters.
#[must_use]
pub fn sanitize_terminal_text(input: &str) -> String {
    let mut sanitizer = StreamTerminalSanitizer::new();
    let mut out = sanitizer.push(input);
    out.push_str(&sanitizer.finish());
    out
}

/// Sanitizes text for single-line UI labels/summaries, collapsing whitespace runs
/// (`\n`, `\t`, multiple spaces) into single spaces and trimming outer whitespace.
#[must_use]
pub fn sanitize_single_line_text(input: &str) -> String {
    let cleaned = sanitize_terminal_text(input);
    let mut out = String::with_capacity(cleaned.len());
    let mut last_was_space = false;
    for ch in cleaned.chars() {
        if ch.is_whitespace() {
            if !out.is_empty() && !last_was_space {
                out.push(' ');
                last_was_space = true;
            }
        } else {
            out.push(ch);
            last_was_space = false;
        }
    }
    while out.ends_with(' ') {
        out.pop();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_csi_color_and_cursor_sequences() {
        let raw = "\x1b[32mrunning 4 tests\x1b[0m\n\x1b[1;31mFAILED\x1b[m\x1b[2J";
        assert_eq!(sanitize_terminal_text(raw), "running 4 tests\nFAILED");
    }

    #[test]
    fn strips_osc_hyperlinks_and_window_titles() {
        let raw =
            "\x1b]0;malicious title\x07ok \x1b]8;;https://evil.example\x1b\\click\x1b]8;;\x1b\\";
        assert_eq!(sanitize_terminal_text(raw), "ok click");
    }

    #[test]
    fn strips_dcs_and_apc_string_sequences() {
        let raw = "before\x1bP1$r0m\x1b\\mid\x1b_Gi=1;AAAA\x1b\\after";
        assert_eq!(sanitize_terminal_text(raw), "beforemidafter");
    }

    #[test]
    fn preserves_both_lines_on_carriage_return_spoofing() {
        let raw = "evil payload\rsafe line\r\nnext";
        assert_eq!(sanitize_terminal_text(raw), "evil payload\nsafe line\nnext");
    }

    #[test]
    fn strips_c0_c1_and_bidi_override_characters() {
        let raw = "hello\x00\x07\x08\u{202E}txt.exe\u{202C}\u{2066}world\u{2069}\u{200B}";
        assert_eq!(sanitize_terminal_text(raw), "hellotxt.exeworld");
    }

    #[test]
    fn streaming_handles_split_escape_and_crlf_across_chunks() {
        let mut s = StreamTerminalSanitizer::new();
        let mut out = String::new();
        for chunk in [
            "ok \x1b",
            "[31mred\x1b",
            "[0m\r",
            "\nline2\x1b]",
            "8;;http://x\x1b",
            "\\link",
        ] {
            out.push_str(&s.push(chunk));
        }
        out.push_str(&s.finish());
        assert_eq!(out, "ok red\nline2link");
    }

    #[test]
    fn single_line_collapses_newlines_and_tabs() {
        let raw = "  \x1b[33mfoo\x1b[0m\n\tbar   baz\r\n";
        assert_eq!(sanitize_single_line_text(raw), "foo bar baz");
    }
}
