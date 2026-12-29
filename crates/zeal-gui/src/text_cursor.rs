//! Text cursor of the multi-line editors in Settings and the composer caret/selection helpers.

use std::ops::Range;

/// Clamps a byte offset to a valid UTF-8 character boundary `<= text.len()`.
#[must_use]
pub fn clamp_char_boundary(text: &str, index: usize) -> usize {
    let mut at = index.min(text.len());
    while at > 0 && !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// Returns the clamped active caret byte offset in `text` for a composer selection.
/// `None` places the caret at `text.len()`; `Some((_anchor, head))` uses `head`.
#[must_use]
pub fn caret_index(text: &str, selection: Option<(usize, usize)>) -> usize {
    match selection {
        Some((_, head)) => clamp_char_boundary(text, head),
        None => text.len(),
    }
}

/// Returns the normalized non-empty selected byte range in `text`.
#[must_use]
pub fn selected_range(text: &str, selection: Option<(usize, usize)>) -> Option<Range<usize>> {
    let (a, b) = selection?;
    let a = clamp_char_boundary(text, a);
    let b = clamp_char_boundary(text, b);
    let (start, end) = if a <= b { (a, b) } else { (b, a) };
    (start < end).then_some(start..end)
}

/// Replaces any active non-empty selection or inserts at the current caret position,
/// leaving a collapsed caret right after `inserted`.
pub fn insert_at_selection(
    text: &mut String,
    selection: &mut Option<(usize, usize)>,
    inserted: &str,
) {
    let pos = if let Some(range) = selected_range(text, *selection) {
        let start = range.start;
        text.replace_range(range, inserted);
        start + inserted.len()
    } else {
        let at = caret_index(text, *selection);
        text.insert_str(at, inserted);
        at + inserted.len()
    };
    *selection = Some((pos, pos));
}

/// Deletes the active non-empty selection (collapsing to `start`), or the previous
/// UTF-8 scalar before the caret.
pub fn backspace_at_selection(text: &mut String, selection: &mut Option<(usize, usize)>) {
    if let Some(range) = selected_range(text, *selection) {
        let start = range.start;
        text.replace_range(range, "");
        *selection = Some((start, start));
        return;
    }
    let at = caret_index(text, *selection);
    let prev = at - previous_len(&text[..at]);
    text.replace_range(prev..at, "");
    *selection = Some((prev, prev));
}

/// Deletes the active non-empty selection (collapsing to `start`), or the next
/// UTF-8 scalar after the caret.
pub fn delete_at_selection(text: &mut String, selection: &mut Option<(usize, usize)>) {
    if let Some(range) = selected_range(text, *selection) {
        let start = range.start;
        text.replace_range(range, "");
        *selection = Some((start, start));
        return;
    }
    let at = caret_index(text, *selection);
    let end = at + next_len(&text[at..]);
    text.replace_range(at..end, "");
    *selection = Some((at, at));
}

/// Moves the composer caret by `step`.
///
/// Without `extend`, a non-empty selection collapses to its start on `Left` or its end
/// on `Right`; otherwise the caret steps via [`TextCursor::step`].
/// With `extend`, the selection anchor is preserved and the head moves by `step`.
pub fn move_selection(
    text: &str,
    selection: &mut Option<(usize, usize)>,
    step: CursorStep,
    extend: bool,
) {
    if !extend {
        if let Some(range) = selected_range(text, *selection) {
            match step {
                CursorStep::Left => {
                    *selection = Some((range.start, range.start));
                    return;
                }
                CursorStep::Right => {
                    *selection = Some((range.end, range.end));
                    return;
                }
                _ => {}
            }
        }
        let at = caret_index(text, *selection);
        let mut cursor = TextCursor(at);
        cursor.step(text, step);
        let next = cursor.position(text);
        *selection = Some((next, next));
        return;
    }

    let (anchor, head) = match *selection {
        Some((a, b)) => (clamp_char_boundary(text, a), clamp_char_boundary(text, b)),
        None => (text.len(), text.len()),
    };
    let mut cursor = TextCursor(head);
    cursor.step(text, step);
    let next = cursor.position(text);
    *selection = Some((anchor, next));
}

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

    #[test]
    fn inserts_at_clicked_caret_instead_of_appending() {
        let mut text = "Check the blue button in the sidebar".to_string();
        let blue_start = text.find("blue").unwrap();
        let mut sel = Some((blue_start, blue_start));
        insert_at_selection(&mut text, &mut sel, "x");
        assert_eq!(text, "Check the xblue button in the sidebar");
        assert_eq!(sel, Some((blue_start + 1, blue_start + 1)));
        assert_eq!(selected_range(&text, sel), None);
        assert_eq!(caret_index(&text, sel), blue_start + 1);
    }

    #[test]
    fn paste_and_replace_handle_collapsed_and_reversed_selections() {
        let mut text = "hello world".to_string();
        let mut sel = Some((5, 5));
        insert_at_selection(&mut text, &mut sel, " brave");
        assert_eq!(text, "hello brave world");
        assert_eq!(sel, Some((11, 11)));

        // Reversed drag selection covering "brave"
        sel = Some((11, 6));
        assert_eq!(selected_range(&text, sel), Some(6..11));
        insert_at_selection(&mut text, &mut sel, "new");
        assert_eq!(text, "hello new world");
        assert_eq!(sel, Some((9, 9)));
    }

    #[test]
    fn backspace_delete_and_cut_collapse_cleanly() {
        let mut text = "abcdef".to_string();
        let mut sel = Some((3, 3));
        backspace_at_selection(&mut text, &mut sel);
        assert_eq!(text, "abdef");
        assert_eq!(sel, Some((2, 2)));

        delete_at_selection(&mut text, &mut sel);
        assert_eq!(text, "abef");
        assert_eq!(sel, Some((2, 2)));

        // Cut / deleting a reversed non-empty selection collapses to start
        sel = Some((4, 1));
        insert_at_selection(&mut text, &mut sel, "");
        assert_eq!(text, "a");
        assert_eq!(sel, Some((1, 1)));

        // Safe on empty string and edges
        let mut empty = String::new();
        let mut empty_sel = None;
        backspace_at_selection(&mut empty, &mut empty_sel);
        delete_at_selection(&mut empty, &mut empty_sel);
        assert_eq!(empty, "");
        assert_eq!(empty_sel, Some((0, 0)));
    }

    #[test]
    fn arrow_navigation_and_shift_selection_and_replacement() {
        let mut text = "line one\nline two".to_string();
        let mut sel = None;
        assert_eq!(caret_index(&text, sel), text.len());

        // Home moves to start of line two
        move_selection(&text, &mut sel, CursorStep::LineStart, false);
        assert_eq!(sel, Some((9, 9)));

        // Up moves to start of line one
        move_selection(&text, &mut sel, CursorStep::Up, false);
        assert_eq!(sel, Some((0, 0)));

        // Shift+Right selects "line"
        for _ in 0..4 {
            move_selection(&text, &mut sel, CursorStep::Right, true);
        }
        assert_eq!(selected_range(&text, sel), Some(0..4));

        // Left without Shift collapses to start
        move_selection(&text, &mut sel, CursorStep::Left, false);
        assert_eq!(sel, Some((0, 0)));

        // Shift+End selects line one, then Right collapses to end
        move_selection(&text, &mut sel, CursorStep::LineEnd, true);
        assert_eq!(selected_range(&text, sel), Some(0..8));
        move_selection(&text, &mut sel, CursorStep::Right, false);
        assert_eq!(sel, Some((8, 8)));

        // Down moves to line two at same column (end of line two)
        move_selection(&text, &mut sel, CursorStep::Down, false);
        assert_eq!(sel, Some((17, 17)));

        // Shift+Left and replace
        move_selection(&text, &mut sel, CursorStep::Left, true);
        move_selection(&text, &mut sel, CursorStep::Left, true);
        move_selection(&text, &mut sel, CursorStep::Left, true);
        insert_at_selection(&mut text, &mut sel, "2");
        assert_eq!(text, "line one\nline 2");
        assert_eq!(sel, Some((15, 15)));
    }

    #[test]
    fn unicode_boundaries_and_mid_char_offsets_are_safe() {
        let mut text = "café 🔥\nend".to_string();
        // 'é' occupies bytes 3..5, '🔥' occupies bytes 6..10
        assert_eq!(clamp_char_boundary(&text, 4), 3);
        assert_eq!(clamp_char_boundary(&text, 8), 6);
        assert_eq!(caret_index(&text, Some((0, 8))), 6);
        assert_eq!(selected_range(&text, Some((4, 8))), Some(3..6));

        // Insert before emoji from mid-char offset
        let mut sel = Some((8, 8));
        insert_at_selection(&mut text, &mut sel, "!");
        assert_eq!(text, "café !🔥\nend");
        assert_eq!(sel, Some((7, 7)));

        // Delete forward removes the whole 🔥 scalar
        delete_at_selection(&mut text, &mut sel);
        assert_eq!(text, "café !\nend");

        // Backspace removes '!', then space, then whole 'é' scalar
        backspace_at_selection(&mut text, &mut sel);
        backspace_at_selection(&mut text, &mut sel);
        backspace_at_selection(&mut text, &mut sel);
        assert_eq!(text, "caf\nend");
        assert_eq!(sel, Some((3, 3)));

        // Clamping past end of string
        assert_eq!(clamp_char_boundary(&text, 999), text.len());
    }
}
