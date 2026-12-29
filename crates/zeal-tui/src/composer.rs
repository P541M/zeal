//! Grapheme-aware layout, scrolling, and editing helpers for the TUI prompt composer.

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Visual rows and cursor position produced by wrapping the composer input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ComposerLayout {
    pub rows: Vec<String>,
    pub cursor_row: usize,
    pub cursor_col: usize,
}

/// Clamps a byte offset to a valid grapheme cluster boundary within `text`.
pub(crate) fn clamp_to_grapheme_boundary(text: &str, offset: usize) -> usize {
    let target = offset.min(text.len());
    if target == text.len() {
        return text.len();
    }
    let mut best = 0;
    for (idx, _) in text.grapheme_indices(true) {
        if idx <= target {
            best = idx;
        } else {
            break;
        }
    }
    best
}

/// Returns the start byte offset of the previous grapheme cluster before `offset`.
pub(crate) fn prev_grapheme_boundary(text: &str, offset: usize) -> usize {
    let target = clamp_to_grapheme_boundary(text, offset);
    if target == 0 {
        return 0;
    }
    text[..target]
        .grapheme_indices(true)
        .next_back()
        .map_or(0, |(idx, _)| idx)
}

/// Returns the byte offset immediately after the grapheme cluster starting at `offset`.
pub(crate) fn next_grapheme_boundary(text: &str, offset: usize) -> usize {
    let target = clamp_to_grapheme_boundary(text, offset);
    if target >= text.len() {
        return text.len();
    }
    text[target..]
        .grapheme_indices(true)
        .nth(1)
        .map_or(text.len(), |(rel, _)| target + rel)
}

/// Returns the start byte offset of the logical line containing `offset`.
pub(crate) fn line_start(text: &str, offset: usize) -> usize {
    let target = clamp_to_grapheme_boundary(text, offset);
    text[..target].rfind('\n').map_or(0, |idx| idx + 1)
}

/// Returns the end byte offset (before `\n` or EOF) of the logical line containing `offset`.
pub(crate) fn line_end(text: &str, offset: usize) -> usize {
    let target = clamp_to_grapheme_boundary(text, offset);
    text[target..]
        .find('\n')
        .map_or(text.len(), |rel| target + rel)
}

/// Normalizes pasted text for the editable composer buffer.
///
/// Converts `\r\n` and `\r` to `\n`, replaces `\t` with two spaces, and drops
/// control characters other than `\n` while preserving combining marks, CJK, and emoji.
pub(crate) fn sanitize_paste(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push('\n');
            }
            '\n' => out.push('\n'),
            '\t' => out.push_str("  "),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// Wraps `input` by grapheme cluster to `inner_width` terminal columns and computes
/// the visual `(cursor_row, cursor_col)` for byte offset `cursor`.
pub(crate) fn layout_composer(input: &str, cursor: usize, inner_width: usize) -> ComposerLayout {
    if inner_width == 0 {
        return ComposerLayout {
            rows: vec![String::new()],
            cursor_row: 0,
            cursor_col: 0,
        };
    }

    let cursor = clamp_to_grapheme_boundary(input, cursor);
    let (first_prefix, cont_prefix, prefix_width): (&str, &str, usize) = if inner_width >= 4 {
        ("> ", "  ", 2)
    } else {
        ("", "", 0)
    };

    let mut rows = Vec::new();
    let mut cursor_row = 0;
    let mut cursor_col = 0;
    let mut line_start_byte = 0;

    for (line_idx, line) in input.split('\n').enumerate() {
        let line_end_byte = line_start_byte + line.len();
        let cursor_on_line = cursor >= line_start_byte && cursor <= line_end_byte;
        let mut cursor_placed = false;

        let mut row_text = String::from(if line_idx == 0 {
            first_prefix
        } else {
            cont_prefix
        });
        let mut row_col = prefix_width;

        for (rel_offset, grapheme) in line.grapheme_indices(true) {
            let abs_offset = line_start_byte + rel_offset;
            let width = UnicodeWidthStr::width(grapheme);

            if width > 0 && row_col.saturating_add(width) > inner_width && row_col > prefix_width {
                rows.push(row_text);
                row_text = String::from(cont_prefix);
                row_col = prefix_width;
            }

            if cursor_on_line && !cursor_placed && abs_offset == cursor {
                cursor_row = rows.len();
                cursor_col = row_col.min(inner_width.saturating_sub(1));
                cursor_placed = true;
            }

            row_text.push_str(grapheme);
            row_col = row_col.saturating_add(width);
        }

        if cursor_on_line && !cursor_placed {
            if row_col >= inner_width && row_col > prefix_width {
                rows.push(row_text);
                row_text = String::from(cont_prefix);
                row_col = prefix_width;
            }
            cursor_row = rows.len();
            cursor_col = row_col.min(inner_width.saturating_sub(1));
        }

        rows.push(row_text);
        line_start_byte = line_end_byte.saturating_add(1);
    }

    ComposerLayout {
        rows,
        cursor_row,
        cursor_col,
    }
}

/// Keeps `cursor_row` inside `[scroll_top, scroll_top + viewport_rows)` while clamping
/// against `total_rows`.
pub(crate) fn compute_scroll_top(
    prev_scroll: usize,
    cursor_row: usize,
    total_rows: usize,
    viewport_rows: usize,
) -> usize {
    if viewport_rows == 0 {
        return 0;
    }
    let max_scroll = total_rows.saturating_sub(viewport_rows);
    let mut scroll = prev_scroll.min(max_scroll);
    if cursor_row < scroll {
        scroll = cursor_row;
    } else if cursor_row >= scroll.saturating_add(viewport_rows) {
        scroll = cursor_row.saturating_add(1).saturating_sub(viewport_rows);
    }
    scroll.min(max_scroll)
}

/// Formats the composer border title concisely for the available `inner_width`.
/// Shortcut hints live in the bottom controls bar, so the title stays minimal.
/// `queues` says that a message sent now waits for the current turn.
pub(crate) fn format_title(
    inner_width: usize,
    queues: bool,
    cursor_row: usize,
    total_rows: usize,
    viewport_rows: usize,
) -> String {
    let title = match queues {
        true if inner_width >= 48 => "Prompt (queued after the current turn)",
        true => "Prompt (queued)",
        false => "Prompt",
    };
    if total_rows > viewport_rows {
        format!("{title} [{}/{}]", cursor_row.saturating_add(1), total_rows)
    } else {
        title.to_string()
    }
}
