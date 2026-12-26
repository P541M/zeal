//! Text cursor of the multi-line editors in Settings.

/// One step of a [`TextCursor`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorStep {
    Left,
    Right,
    Up,
    Down,
    LineStart,
    LineEnd,
}

/// Position in a text. Every use corrects a position that the text no longer has, so the
/// text may be replaced at any time.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TextCursor(usize);

impl TextCursor {
    /// Cursor at the end of line `line` of `text`, or of the last line.
    #[must_use]
    pub fn at_line_end(text: &str, line: usize) -> Self {
        let mut start = 0;
        for (index, content) in text.split('\n').enumerate() {
            let end = start + content.strip_suffix('\r').unwrap_or(content).len();
            if index == line {
                return Self(end);
            }
            start += content.len() + 1;
        }
        Self(text.len())
    }

    /// Byte position in `text`, never inside of a character or a line break.
    fn position(self, text: &str) -> usize {
        let mut at = self.0.min(text.len());
        while !text.is_char_boundary(at) {
            at -= 1;
        }
        if text[at..].starts_with('\n') && text[..at].ends_with('\r') {
            at -= 1;
        }
        at
    }

    /// Line and byte position in that line.
    #[must_use]
    pub fn line_and_offset(self, text: &str) -> (usize, usize) {
        let before = &text[..self.position(text)];
        let start = before.rfind('\n').map_or(0, |at| at + 1);
        (before.matches('\n').count(), before.len() - start)
    }

    pub fn step(&mut self, text: &str, step: CursorStep) {
        let at = self.position(text);
        let (line, offset) = self.line_and_offset(text);
        let start = at - offset;
        self.0 = match step {
            CursorStep::Left => at - previous_len(&text[..at]),
            CursorStep::Right => at + next_len(&text[at..]),
            CursorStep::LineStart => start,
            CursorStep::LineEnd => Self::at_line_end(text, line).0,
            CursorStep::Up if line == 0 => start,
            CursorStep::Up => same_column(text, line - 1, &text[start..at]),
            CursorStep::Down => same_column(text, line + 1, &text[start..at]),
        };
    }

    /// Inserts `inserted` with the line breaks that `text` uses.
    pub fn insert(&mut self, text: &mut String, inserted: &str) {
        let mut inserted = inserted.replace("\r\n", "\n");
        if text.contains("\r\n") {
            inserted = inserted.replace('\n', "\r\n");
        }
        let at = self.position(text);
        text.insert_str(at, &inserted);
        self.0 = at + inserted.len();
    }

    pub fn backspace(&mut self, text: &mut String) {
        let at = self.position(text);
        self.0 = at - previous_len(&text[..at]);
        text.replace_range(self.0..at, "");
    }

    pub fn delete(&mut self, text: &mut String) {
        self.0 = self.position(text);
        let end = self.0 + next_len(&text[self.0..]);
        text.replace_range(self.0..end, "");
    }
}

fn previous_len(before: &str) -> usize {
    if before.ends_with("\r\n") {
        return 2;
    }
    before.chars().next_back().map_or(0, char::len_utf8)
}

fn next_len(after: &str) -> usize {
    if after.starts_with("\r\n") {
        return 2;
    }
    after.chars().next().map_or(0, char::len_utf8)
}

/// Position in line `line` below as many characters as `before` has, or the end of the line.
fn same_column(text: &str, line: usize, before: &str) -> usize {
    let end = TextCursor::at_line_end(text, line).0;
    let start = text[..end].rfind('\n').map_or(0, |at| at + 1);
    if text.split('\n').count() <= line {
        return end;
    }
    text[start..end]
        .char_indices()
        .nth(before.chars().count())
        .map_or(end, |(at, _)| start + at)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_in_the_middle_of_a_text() {
        let mut text = "[a]\nlevel = \"é\"\nx = 1".to_string();
        let mut cursor = TextCursor::at_line_end(&text, 1);
        cursor.step(&text, CursorStep::Left);
        cursor.backspace(&mut text);
        cursor.insert(&mut text, "info");
        assert_eq!(text, "[a]\nlevel = \"info\"\nx = 1");
        assert_eq!(cursor.line_and_offset(&text), (1, 13));

        cursor.step(&text, CursorStep::Up);
        assert_eq!(cursor.line_and_offset(&text), (0, 3));
        cursor.delete(&mut text);
        assert_eq!(text, "[a]level = \"info\"\nx = 1");
        cursor.step(&text, CursorStep::LineStart);
        cursor.step(&text, CursorStep::Down);
        assert_eq!(cursor.line_and_offset(&text), (1, 0));
        cursor.step(&text, CursorStep::LineEnd);
        cursor.step(&text, CursorStep::Right);
        cursor.step(&text, CursorStep::Down);
        assert_eq!(cursor.line_and_offset(&text), (1, 5));
    }

    #[test]
    fn keeps_windows_line_breaks_whole() {
        let mut text = "a\r\nb\r\n".to_string();
        let mut cursor = TextCursor::at_line_end(&text, 0);
        cursor.insert(&mut text, "\nc");
        assert_eq!(text, "a\r\nc\r\nb\r\n");
        cursor.step(&text, CursorStep::Right);
        assert_eq!(cursor.line_and_offset(&text), (2, 0));
        cursor.backspace(&mut text);
        assert_eq!(text, "a\r\ncb\r\n");
        cursor.step(&text, CursorStep::LineEnd);
        cursor.delete(&mut text);
        assert_eq!(text, "a\r\ncb");
    }

    #[test]
    fn a_shorter_text_moves_the_cursor_back() {
        let cursor = TextCursor::at_line_end("0123456789", 5);
        assert_eq!(cursor.line_and_offset("aé"), (0, 3));
        assert_eq!(TextCursor(2).line_and_offset("aé"), (0, 1));
        let mut text = String::new();
        let mut cursor = cursor;
        cursor.backspace(&mut text);
        cursor.delete(&mut text);
        cursor.step(&text, CursorStep::Up);
        cursor.insert(&mut text, "x");
        assert_eq!(text, "x");
    }
}
