//! Lightweight streaming-safe Markdown renderer for ratatui.

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

/// Renders Markdown text into owned ratatui [`Line`]s without panicking on
/// partial streaming input (such as unclosed code fences or unmatched markers).
#[must_use]
pub fn render_markdown_lines(input: &str) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let mut in_code_block = false;
    let mut code_lang = String::new();

    for raw_line in input.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let trimmed = line.trim_start();

        if let Some(after_fence) = trimmed.strip_prefix("```") {
            if in_code_block {
                in_code_block = false;
                code_lang.clear();
                lines.push(Line::from(Span::styled(
                    "└─".to_string(),
                    Style::default().fg(Color::DarkGray),
                )));
            } else {
                in_code_block = true;
                code_lang = after_fence.trim().to_string();
                let header = if code_lang.is_empty() {
                    "┌─ code".to_string()
                } else {
                    format!("┌─ {code_lang}")
                };
                lines.push(Line::from(Span::styled(
                    header,
                    Style::default().fg(Color::DarkGray),
                )));
            }
            continue;
        }

        if in_code_block {
            lines.push(Line::from(Span::styled(
                format!("│ {line}"),
                Style::default().fg(Color::Gray),
            )));
            continue;
        }

        if let Some((level, heading_text)) = parse_heading(trimmed) {
            let color = match level {
                1 => Color::Cyan,
                2 => Color::LightCyan,
                _ => Color::Blue,
            };
            lines.push(Line::from(Span::styled(
                heading_text.to_string(),
                Style::default().fg(color).add_modifier(Modifier::BOLD),
            )));
            continue;
        }

        if let Some(rest) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            let mut spans = vec![Span::styled(
                "• ".to_string(),
                Style::default().fg(Color::Cyan),
            )];
            spans.extend(parse_inline_spans(rest));
            lines.push(Line::from(spans));
            continue;
        }

        if let Some((prefix, rest)) = parse_numbered_list(trimmed) {
            let mut spans = vec![Span::styled(
                format!("{prefix} "),
                Style::default().fg(Color::Cyan),
            )];
            spans.extend(parse_inline_spans(rest));
            lines.push(Line::from(spans));
            continue;
        }

        if line.is_empty() {
            lines.push(Line::from(""));
        } else {
            lines.push(Line::from(parse_inline_spans(line)));
        }
    }

    if lines.is_empty() {
        lines.push(Line::from(""));
    }

    lines
}

fn parse_heading(trimmed: &str) -> Option<(usize, &str)> {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if (1..=6).contains(&hashes) {
        let rest = &trimmed[hashes..];
        if let Some(text) = rest.strip_prefix(' ') {
            return Some((hashes, text.trim()));
        }
    }
    None
}

fn parse_numbered_list(trimmed: &str) -> Option<(&str, &str)> {
    let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0 {
        let after_digits = &trimmed[digits..];
        if let Some(rest) = after_digits.strip_prefix(". ") {
            return Some((&trimmed[..=digits], rest));
        }
    }
    None
}

fn parse_inline_spans(text: &str) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let mut buf = String::new();
    let mut chars = text.char_indices().peekable();
    let mut bold = false;
    let mut code = false;

    while let Some((idx, ch)) = chars.next() {
        if ch == '`' {
            flush_span(&mut spans, &mut buf, bold, code);
            code = !code;
            continue;
        }
        if !code
            && ch == '*'
            && chars
                .peek()
                .is_some_and(|&(next_idx, next_ch)| next_ch == '*' && next_idx == idx + 1)
        {
            chars.next();
            flush_span(&mut spans, &mut buf, bold, code);
            bold = !bold;
            continue;
        }
        buf.push(ch);
    }

    flush_span(&mut spans, &mut buf, bold, code);
    if spans.is_empty() {
        spans.push(Span::raw(String::new()));
    }
    spans
}

fn flush_span(spans: &mut Vec<Span<'static>>, buf: &mut String, bold: bool, code: bool) {
    if buf.is_empty() {
        return;
    }
    let text = std::mem::take(buf);
    let style = if code {
        Style::default().fg(Color::Yellow)
    } else if bold {
        Style::default().add_modifier(Modifier::BOLD)
    } else {
        Style::default()
    };
    spans.push(Span::styled(text, style));
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::Modifier;

    #[test]
    fn markdown_renders_headings_code_blocks_bold_and_unclosed_fence() {
        let input = "\
# Title
Some **bold** and `code` text.
- item one
```rust
fn hello() {}
```
```python
def partial():";

        let lines = render_markdown_lines(input);
        let plain: Vec<String> = lines
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect();

        assert!(plain.iter().any(|l| l.contains("Title")), "{plain:?}");
        assert!(
            lines[0]
                .spans
                .iter()
                .any(|s| s.style.add_modifier.contains(Modifier::BOLD))
        );
        assert!(
            plain
                .iter()
                .any(|l| l.contains("bold") && l.contains("code")),
            "{plain:?}"
        );
        assert!(plain.iter().any(|l| l.contains("item one")), "{plain:?}");
        assert!(
            plain.iter().any(|l| l.contains("fn hello() {}")),
            "{plain:?}"
        );
        assert!(
            plain.iter().any(|l| l.contains("def partial():")),
            "unclosed fence must render cleanly: {plain:?}"
        );
    }
}
