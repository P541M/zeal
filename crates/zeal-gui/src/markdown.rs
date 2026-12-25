//! Streaming-safe incremental Markdown block and inline parser for `zeal-gui`.

/// Styled inline run inside a Markdown heading, paragraph, or list item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InlineSpan {
    Text(String),
    Bold(String),
    Italic(String),
    Code(String),
}

/// Top-level block produced by [`parse_streaming_markdown`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarkdownBlock {
    Heading {
        level: u8,
        spans: Vec<InlineSpan>,
    },
    Paragraph(Vec<InlineSpan>),
    CodeBlock {
        lang: Option<String>,
        code: String,
        closed: bool,
    },
    BulletItem(Vec<InlineSpan>),
    NumberedItem {
        number: u32,
        spans: Vec<InlineSpan>,
    },
}

/// Parses potentially incomplete streaming Markdown into renderable blocks.
///
/// Never panics on unclosed fences, unclosed inline markers, or arbitrary
/// multi-byte UTF-8 prefixes.
#[must_use]
pub fn parse_streaming_markdown(input: &str) -> Vec<MarkdownBlock> {
    let mut blocks = Vec::new();
    let mut paragraph_lines: Vec<&str> = Vec::new();
    let mut fence: Option<(char, usize, Option<String>, Vec<String>)> = None;

    for raw_line in input.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);

        if let Some((fence_char, fence_len, lang, mut code_lines)) = fence.take() {
            if is_closing_fence(line, fence_char, fence_len) {
                blocks.push(MarkdownBlock::CodeBlock {
                    lang,
                    code: code_lines.join("\n"),
                    closed: true,
                });
            } else {
                code_lines.push(line.to_string());
                fence = Some((fence_char, fence_len, lang, code_lines));
            }
            continue;
        }

        if let Some((fence_char, fence_len, lang)) = parse_opening_fence(line) {
            flush_paragraph(&mut paragraph_lines, &mut blocks);
            fence = Some((fence_char, fence_len, lang, Vec::new()));
            continue;
        }

        let trimmed = line.trim();
        if trimmed.is_empty() {
            flush_paragraph(&mut paragraph_lines, &mut blocks);
            continue;
        }

        if let Some((level, text)) = parse_heading(line) {
            flush_paragraph(&mut paragraph_lines, &mut blocks);
            blocks.push(MarkdownBlock::Heading {
                level,
                spans: parse_inline_spans(text),
            });
            continue;
        }

        if let Some(item_text) = parse_bullet(line) {
            flush_paragraph(&mut paragraph_lines, &mut blocks);
            blocks.push(MarkdownBlock::BulletItem(parse_inline_spans(item_text)));
            continue;
        }

        if let Some((number, item_text)) = parse_numbered_item(line) {
            flush_paragraph(&mut paragraph_lines, &mut blocks);
            blocks.push(MarkdownBlock::NumberedItem {
                number,
                spans: parse_inline_spans(item_text),
            });
            continue;
        }

        paragraph_lines.push(line);
    }

    if let Some((_, _, lang, code_lines)) = fence {
        blocks.push(MarkdownBlock::CodeBlock {
            lang,
            code: code_lines.join("\n"),
            closed: false,
        });
    } else {
        flush_paragraph(&mut paragraph_lines, &mut blocks);
    }

    blocks
}

fn flush_paragraph(lines: &mut Vec<&str>, blocks: &mut Vec<MarkdownBlock>) {
    if lines.is_empty() {
        return;
    }
    let joined = lines.join(" ");
    lines.clear();
    let trimmed = joined.trim();
    if !trimmed.is_empty() {
        blocks.push(MarkdownBlock::Paragraph(parse_inline_spans(trimmed)));
    }
}

fn parse_opening_fence(line: &str) -> Option<(char, usize, Option<String>)> {
    let trimmed = line.trim_start();
    let mut chars = trimmed.chars();
    let fence_char = chars.next()?;
    if fence_char != '`' && fence_char != '~' {
        return None;
    }
    let mut len = 1usize;
    for ch in chars {
        if ch == fence_char {
            len += 1;
        } else {
            break;
        }
    }
    if len < 3 {
        return None;
    }
    let rest = trimmed[len..].trim();
    let lang = rest
        .split_whitespace()
        .next()
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    Some((fence_char, len, lang))
}

fn is_closing_fence(line: &str, fence_char: char, min_len: usize) -> bool {
    let trimmed = line.trim();
    if trimmed.len() < min_len {
        return false;
    }
    trimmed.chars().all(|ch| ch == fence_char)
}

fn parse_heading(line: &str) -> Option<(u8, &str)> {
    let trimmed = line.trim_start();
    let mut level = 0usize;
    for (idx, ch) in trimmed.char_indices() {
        if ch == '#' && level < 6 {
            level += 1;
        } else if ch == ' ' && level > 0 {
            let text = trimmed[idx + 1..].trim();
            return Some((level as u8, text));
        } else {
            return None;
        }
    }
    None
}

fn parse_bullet(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    let rest = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
        .or_else(|| trimmed.strip_prefix("+ "))?;
    Some(rest.trim())
}

fn parse_numbered_item(line: &str) -> Option<(u32, &str)> {
    let trimmed = line.trim_start();
    let mut digit_end = 0usize;
    for (idx, ch) in trimmed.char_indices() {
        if ch.is_ascii_digit() {
            digit_end = idx + ch.len_utf8();
        } else {
            break;
        }
    }
    if digit_end == 0 {
        return None;
    }
    let number: u32 = trimmed[..digit_end].parse().ok()?;
    let after = trimmed[digit_end..].strip_prefix(". ")?;
    Some((number, after.trim()))
}

fn parse_inline_spans(input: &str) -> Vec<InlineSpan> {
    let mut spans = Vec::new();
    let mut buf = String::new();
    let mut iter = input.char_indices().peekable();

    while let Some((idx, ch)) = iter.next() {
        if ch == '`' {
            let start = idx + ch.len_utf8();
            if let Some(close_rel) = input[start..].find('`') {
                flush_text(&mut buf, &mut spans);
                let inner = &input[start..start + close_rel];
                spans.push(InlineSpan::Code(inner.to_string()));
                let target = start + close_rel + '`'.len_utf8();
                while let Some(&(next_idx, _)) = iter.peek() {
                    if next_idx < target {
                        let _ = iter.next();
                    } else {
                        break;
                    }
                }
                continue;
            }
        } else if ch == '*' {
            if let Some(&(_, '*')) = iter.peek() {
                let start = idx + 2;
                if let Some(close_rel) = input[start..].find("**")
                    && close_rel > 0
                {
                    flush_text(&mut buf, &mut spans);
                    let inner = &input[start..start + close_rel];
                    spans.push(InlineSpan::Bold(inner.to_string()));
                    let target = start + close_rel + 2;
                    while let Some(&(next_idx, _)) = iter.peek() {
                        if next_idx < target {
                            let _ = iter.next();
                        } else {
                            break;
                        }
                    }
                    continue;
                }
                // Unclosed `**`: emit literally and consume the second `*`.
                buf.push_str("**");
                let _ = iter.next();
                continue;
            }

            let start = idx + ch.len_utf8();
            if let Some(close_rel) = input[start..].find('*')
                && close_rel > 0
            {
                flush_text(&mut buf, &mut spans);
                let inner = &input[start..start + close_rel];
                spans.push(InlineSpan::Italic(inner.to_string()));
                let target = start + close_rel + '*'.len_utf8();
                while let Some(&(next_idx, _)) = iter.peek() {
                    if next_idx < target {
                        let _ = iter.next();
                    } else {
                        break;
                    }
                }
                continue;
            }
        }

        buf.push(ch);
    }

    flush_text(&mut buf, &mut spans);
    spans
}

fn flush_text(buf: &mut String, spans: &mut Vec<InlineSpan>) {
    if !buf.is_empty() {
        spans.push(InlineSpan::Text(std::mem::take(buf)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_headings_lists_bold_code_and_fenced_blocks() {
        let doc = "\
# Heading One
## Subheading

A **bold** word, *italic*, and `inline_code`.

- First bullet
* Second bullet

1. Step one
2. Step two

```rust
fn main() {
    println!(\"hi\");
}
```
";
        let blocks = parse_streaming_markdown(doc);
        assert_eq!(
            blocks,
            vec![
                MarkdownBlock::Heading {
                    level: 1,
                    spans: vec![InlineSpan::Text("Heading One".to_string())],
                },
                MarkdownBlock::Heading {
                    level: 2,
                    spans: vec![InlineSpan::Text("Subheading".to_string())],
                },
                MarkdownBlock::Paragraph(vec![
                    InlineSpan::Text("A ".to_string()),
                    InlineSpan::Bold("bold".to_string()),
                    InlineSpan::Text(" word, ".to_string()),
                    InlineSpan::Italic("italic".to_string()),
                    InlineSpan::Text(", and ".to_string()),
                    InlineSpan::Code("inline_code".to_string()),
                    InlineSpan::Text(".".to_string()),
                ]),
                MarkdownBlock::BulletItem(vec![InlineSpan::Text("First bullet".to_string())]),
                MarkdownBlock::BulletItem(vec![InlineSpan::Text("Second bullet".to_string())]),
                MarkdownBlock::NumberedItem {
                    number: 1,
                    spans: vec![InlineSpan::Text("Step one".to_string())],
                },
                MarkdownBlock::NumberedItem {
                    number: 2,
                    spans: vec![InlineSpan::Text("Step two".to_string())],
                },
                MarkdownBlock::CodeBlock {
                    lang: Some("rust".to_string()),
                    code: "fn main() {\n    println!(\"hi\");\n}".to_string(),
                    closed: true,
                },
            ]
        );
    }

    #[test]
    fn handles_unclosed_code_fence_bold_and_multibyte_utf8_streaming() {
        let doc = "# 🦀 日本語テスト\nHere is **bold 🦀** and `code_日本語`\n\n```rust\nlet x = \"🚀\";\n```";
        let mut saw_unclosed = false;
        let mut saw_closed = false;

        for (end, _) in doc.char_indices() {
            let prefix = &doc[..end];
            let blocks = parse_streaming_markdown(prefix);
            if let Some(MarkdownBlock::CodeBlock { closed, .. }) = blocks.last() {
                if *closed {
                    saw_closed = true;
                } else {
                    saw_unclosed = true;
                }
            }
        }
        let final_blocks = parse_streaming_markdown(doc);
        if let Some(MarkdownBlock::CodeBlock { closed, lang, code }) = final_blocks.last() {
            assert!(*closed);
            assert_eq!(lang.as_deref(), Some("rust"));
            assert_eq!(code, "let x = \"🚀\";");
            saw_closed = true;
        }
        assert!(saw_unclosed, "expected unclosed CodeBlock while streaming");
        assert!(saw_closed, "expected closed CodeBlock at end of stream");

        // Unclosed inline syntax must render gracefully without panic.
        let unclosed_inline = parse_streaming_markdown("streaming **half and `open");
        assert!(!unclosed_inline.is_empty());
    }
}
