//! Streaming-safe incremental Markdown block and inline parser for `zeal-gui`.

/// Styled inline run inside a Markdown heading, paragraph, blockquote, or list item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InlineSpan {
    Text(String),
    Bold(String),
    Italic(String),
    Code(String),
    /// A web link that may be opened, with the exact destination it opens.
    Link {
        label: String,
        url: String,
    },
}

/// Where a table column puts its text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CellAlign {
    Left,
    Center,
    Right,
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
    Blockquote(Vec<InlineSpan>),
    HorizontalRule,
    /// A pipe table. Every row has one cell per header cell.
    Table {
        alignments: Vec<CellAlign>,
        header: Vec<Vec<InlineSpan>>,
        rows: Vec<Vec<Vec<InlineSpan>>>,
    },
}

/// An open code fence: its character, length, indent, language and code lines so far.
type OpenFence = (char, usize, usize, Option<String>, Vec<String>);

/// Parses potentially incomplete streaming Markdown into renderable blocks.
///
/// Never panics on unclosed fences, unclosed inline markers, or arbitrary
/// multi-byte UTF-8 prefixes.
#[must_use]
pub fn parse_streaming_markdown(input: &str) -> Vec<MarkdownBlock> {
    parse_document(input, None)
}

/// Parse a local reference without interpreting a URL or filesystem escape.
pub(crate) fn file_reference(raw: &str) -> Option<(&str, Option<usize>)> {
    let (mut path, mut line) = (raw, None);
    if let Some((p, n)) = raw.rsplit_once("#L") {
        path = p;
        line = Some(n.parse().ok()?);
    } else {
        for _ in 0..2 {
            let Some((p, n)) = path.rsplit_once(':') else {
                break;
            };
            if !n.bytes().all(|b| b.is_ascii_digit()) {
                break;
            }
            line = Some(n.parse().ok()?);
            path = p;
        }
    }
    let tail = if path.as_bytes().get(1) == Some(&b':')
        && matches!(path.as_bytes().get(2), Some(b'/' | b'\\'))
    {
        &path[2..]
    } else {
        path
    };
    if line.is_some_and(|n| n == 0 || n > u32::MAX as usize)
        || tail.starts_with("//")
        || tail.starts_with("\\\\")
        || tail.contains([':', '?', '#', '<', '>', '|', '"', '*', '(', ')', '[', ']'])
        || tail.chars().any(char::is_control)
        || tail.split(['/', '\\']).any(|p| p == "..")
    {
        return None;
    }
    let name = tail.rsplit(['/', '\\']).next()?;
    if matches!(name, "Dockerfile" | "Makefile" | "LICENSE" | "README") {
        return Some((path, line));
    }
    let (_, ext) = name.rsplit_once('.')?;
    if ext.is_empty() || ext.len() > 16 || !ext.bytes().all(|c| c.is_ascii_alphanumeric()) {
        return None;
    }
    if !tail.contains(['/', '\\'])
        && !matches!(
            ext,
            "rs" | "toml"
                | "md"
                | "js"
                | "ts"
                | "tsx"
                | "jsx"
                | "json"
                | "py"
                | "css"
                | "html"
                | "yaml"
                | "yml"
                | "go"
                | "txt"
                | "lock"
                | "sh"
                | "ps1"
                | "c"
                | "cpp"
                | "h"
        )
    {
        return None;
    }
    Some((path, line))
}

#[derive(Clone, Copy)]
struct References<'a> {
    origin: Option<&'a (String, String)>,
    local: bool,
}
impl References<'_> {
    fn link(self, word: &str, prefix: &str) -> Option<String> {
        use zeal_protocol::PullKey;
        if word.starts_with("https://github.com/") {
            return zeal_core::web_link(word);
        }
        if self.local && file_reference(word).is_some() {
            return Some(word.into());
        }
        if let Some((slug, num)) = word.split_once('#') {
            let number: u64 = num.parse().ok()?;
            if number == 0 {
                return None;
            }
            let (owner, repo) = if slug.is_empty() {
                let (o, r) = self.origin?;
                (o.as_str(), r.as_str())
            } else {
                slug.split_once('/')?
            };
            if !PullKey::is_valid_segment(owner) || !PullKey::is_valid_segment(repo) {
                return None;
            }
            let route = match prefix.to_ascii_lowercase().as_str() {
                "pr" | "pull" => "pull",
                "issue" => "issues",
                _ if !slug.is_empty() || !self.local => "issues",
                _ => return None,
            };
            return Some(format!(
                "https://github.com/{owner}/{repo}/{route}/{number}"
            ));
        }
        if (7..=40).contains(&word.len())
            && word.bytes().all(|c| c.is_ascii_hexdigit())
            && (word.len() == 40 || prefix.eq_ignore_ascii_case("commit"))
        {
            let (o, r) = self.origin?;
            return Some(format!("https://github.com/{o}/{r}/commit/{word}"));
        }
        None
    }
}

pub(crate) fn parse_chat(input: &str, origin: Option<&(String, String)>) -> Vec<MarkdownBlock> {
    parse_document(
        input,
        Some(References {
            origin,
            local: true,
        }),
    )
}

pub(crate) fn parse_pull_description(input: &str, origin: &(String, String)) -> Vec<MarkdownBlock> {
    parse_document(
        input,
        Some(References {
            origin: Some(origin),
            local: false,
        }),
    )
}

fn parse_document(input: &str, refs: Option<References<'_>>) -> Vec<MarkdownBlock> {
    let mut blocks = Vec::new();
    let mut paragraph_lines: Vec<&str> = Vec::new();
    let mut fence: Option<OpenFence> = None;
    // Whether the last block is a table that the next line may extend.
    let mut in_table = false;

    for raw_line in input.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);

        if let Some((fence_char, fence_len, indent, lang, mut code_lines)) = fence.take() {
            if is_closing_fence(line, fence_char, fence_len) {
                blocks.push(MarkdownBlock::CodeBlock {
                    lang,
                    code: code_lines.join("\n"),
                    closed: true,
                });
            } else {
                // The fence's own indentation is not part of the code.
                code_lines.push(line[leading_spaces(line).min(indent)..].to_string());
                fence = Some((fence_char, fence_len, indent, lang, code_lines));
            }
            continue;
        }

        if let Some((fence_char, fence_len, lang)) = parse_opening_fence(line) {
            flush_paragraph(&mut paragraph_lines, &mut blocks, refs);
            fence = Some((
                fence_char,
                fence_len,
                leading_spaces(line),
                lang,
                Vec::new(),
            ));
            continue;
        }

        let trimmed = line.trim();
        if std::mem::take(&mut in_table)
            && let Some(MarkdownBlock::Table { header, rows, .. }) = blocks.last_mut()
            && let Some(mut cells) = split_table_row(line)
            && cells.len() <= header.len()
        {
            cells.resize(header.len(), String::new());
            rows.push(
                cells
                    .iter()
                    .map(|cell| parse_inline_spans(cell, refs))
                    .collect(),
            );
            in_table = true;
            continue;
        }

        if trimmed.is_empty() {
            flush_paragraph(&mut paragraph_lines, &mut blocks, refs);
            continue;
        }

        // A delimiter row turns the line above it into a table header.
        if let Some(alignments) = parse_table_delimiter(line)
            && let Some(header) = paragraph_lines.last().and_then(|l| split_table_row(l))
            && header.len() == alignments.len()
        {
            paragraph_lines.pop();
            flush_paragraph(&mut paragraph_lines, &mut blocks, refs);
            blocks.push(MarkdownBlock::Table {
                alignments,
                header: header
                    .iter()
                    .map(|cell| parse_inline_spans(cell, refs))
                    .collect(),
                rows: Vec::new(),
            });
            in_table = true;
            continue;
        }

        if is_horizontal_rule(line) {
            flush_paragraph(&mut paragraph_lines, &mut blocks, refs);
            blocks.push(MarkdownBlock::HorizontalRule);
            continue;
        }

        if let Some((level, text)) = parse_heading(line) {
            flush_paragraph(&mut paragraph_lines, &mut blocks, refs);
            blocks.push(MarkdownBlock::Heading {
                level,
                spans: parse_inline_spans(text, refs),
            });
            continue;
        }

        if let Some(quote_text) = parse_blockquote(line) {
            flush_paragraph(&mut paragraph_lines, &mut blocks, refs);
            blocks.push(MarkdownBlock::Blockquote(parse_inline_spans(
                quote_text, refs,
            )));
            continue;
        }

        if let Some((indent_level, item_text)) = parse_bullet(line) {
            flush_paragraph(&mut paragraph_lines, &mut blocks, refs);
            let mut spans = parse_inline_spans(item_text, refs);
            if indent_level > 0 {
                let prefix = "\u{00a0}\u{00a0}".repeat(indent_level);
                match spans.first_mut() {
                    Some(InlineSpan::Text(t)) => t.insert_str(0, &prefix),
                    _ => spans.insert(0, InlineSpan::Text(prefix)),
                }
            }
            blocks.push(MarkdownBlock::BulletItem(spans));
            continue;
        }

        if let Some((number, item_text)) = parse_numbered_item(line) {
            flush_paragraph(&mut paragraph_lines, &mut blocks, refs);
            blocks.push(MarkdownBlock::NumberedItem {
                number,
                spans: parse_inline_spans(item_text, refs),
            });
            continue;
        }

        paragraph_lines.push(line);
    }

    if let Some((fence_char, fence_len, _, lang, mut code_lines)) = fence {
        // A last line that may still become the closing fence is not code yet, so
        // the block does not shrink when the fence completes.
        if code_lines.last().is_some_and(|last| {
            let last = last.trim();
            last.len() < fence_len && last.chars().all(|ch| ch == fence_char)
        }) {
            code_lines.pop();
        }
        blocks.push(MarkdownBlock::CodeBlock {
            lang,
            code: code_lines.join("\n"),
            closed: false,
        });
    } else {
        flush_paragraph(&mut paragraph_lines, &mut blocks, refs);
    }

    blocks
}

fn flush_paragraph(
    lines: &mut Vec<&str>,
    blocks: &mut Vec<MarkdownBlock>,
    refs: Option<References<'_>>,
) {
    if lines.is_empty() {
        return;
    }
    let joined = lines.join(" ");
    lines.clear();
    let trimmed = joined.trim();
    if !trimmed.is_empty() {
        blocks.push(MarkdownBlock::Paragraph(parse_inline_spans(trimmed, refs)));
    }
}

/// The cells of a line holding at least one unescaped pipe. `\|` is a literal
/// pipe, and a pipe inside inline code does not split its cell.
fn split_table_row(line: &str) -> Option<Vec<String>> {
    let line = line.trim();
    let mut cells = Vec::new();
    let mut cell = String::new();
    let mut ends_with_pipe = false;
    let mut i = 0;
    while let Some(ch) = line[i..].chars().next() {
        let mut next = i + ch.len_utf8();
        ends_with_pipe = ch == '|';
        match ch {
            '|' => cells.push(std::mem::take(&mut cell)),
            '\\' => {
                let escaped = line[next..].chars().next();
                if escaped != Some('|') {
                    cell.push('\\');
                }
                if let Some(escaped) = escaped {
                    cell.push(escaped);
                    next += escaped.len_utf8();
                }
            }
            '`' => {
                let ticks = line[i..].len() - line[i..].trim_start_matches('`').len();
                next = i + ticks;
                if let Some(close) = find_closing_ticks(line, next, ticks) {
                    next = close + ticks;
                }
                cell.push_str(&line[i..next].replace("\\|", "|"));
            }
            _ => cell.push(ch),
        }
        i = next;
    }
    if cells.is_empty() {
        return None;
    }
    if !ends_with_pipe {
        cells.push(cell);
    }
    if line.starts_with('|') {
        cells.remove(0);
    }
    Some(cells.iter().map(|cell| cell.trim().to_string()).collect())
}

fn parse_table_delimiter(line: &str) -> Option<Vec<CellAlign>> {
    split_table_row(line)?
        .iter()
        .map(|cell| {
            let left = cell.starts_with(':');
            let right = cell.ends_with(':');
            let dashes = cell.strip_prefix(':').unwrap_or(cell);
            let dashes = dashes.strip_suffix(':').unwrap_or(dashes);
            (!dashes.is_empty() && dashes.bytes().all(|b| b == b'-')).then_some(
                match (left, right) {
                    (true, true) => CellAlign::Center,
                    (false, true) => CellAlign::Right,
                    _ => CellAlign::Left,
                },
            )
        })
        .collect()
}

fn leading_spaces(line: &str) -> usize {
    line.bytes().take_while(|&b| b == b' ').count()
}

fn parse_opening_fence(line: &str) -> Option<(char, usize, Option<String>)> {
    let spaces = leading_spaces(line);
    if spaces > 3 {
        return None;
    }
    let trimmed = &line[spaces..];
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
    let spaces = leading_spaces(line);
    if spaces > 3 {
        return false;
    }
    let trimmed = line[spaces..].trim_end();
    if trimmed.len() < min_len {
        return false;
    }
    trimmed.chars().all(|ch| ch == fence_char)
}

fn is_horizontal_rule(line: &str) -> bool {
    let spaces = leading_spaces(line);
    if spaces > 3 {
        return false;
    }
    let trimmed = line[spaces..].trim_end();
    let mut marker: Option<char> = None;
    let mut count = 0usize;
    for ch in trimmed.chars() {
        if ch == ' ' || ch == '\t' {
            continue;
        }
        if matches!(ch, '-' | '*' | '_') {
            if let Some(m) = marker {
                if m != ch {
                    return false;
                }
            } else {
                marker = Some(ch);
            }
            count += 1;
        } else {
            return false;
        }
    }
    count >= 3
}

fn parse_blockquote(line: &str) -> Option<&str> {
    let spaces = leading_spaces(line);
    if spaces > 3 {
        return None;
    }
    let rest = line[spaces..].strip_prefix('>')?;
    Some(rest.strip_prefix(' ').unwrap_or(rest).trim_end())
}

fn parse_heading(line: &str) -> Option<(u8, &str)> {
    let spaces = leading_spaces(line);
    if spaces > 3 {
        return None;
    }
    let trimmed = &line[spaces..];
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

fn parse_bullet(line: &str) -> Option<(usize, &str)> {
    let spaces = leading_spaces(line);
    let trimmed = &line[spaces..];
    let rest = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
        .or_else(|| trimmed.strip_prefix("+ "))?;
    Some((spaces / 2, rest.trim()))
}

fn parse_numbered_item(line: &str) -> Option<(u32, &str)> {
    let spaces = leading_spaces(line);
    let trimmed = &line[spaces..];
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

/// Scans forward for an exact closing backtick run of length `tick_len`.
fn find_closing_ticks(input: &str, from: usize, tick_len: usize) -> Option<usize> {
    let bytes = input.as_bytes();
    let mut i = from;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let start = i;
            while i < bytes.len() && bytes[i] == b'`' {
                i += 1;
            }
            if i - start == tick_len {
                return Some(start);
            }
        } else {
            i += 1;
        }
    }
    None
}

/// Scans forward for a closing `delim` (e.g. `***`, `**`, `*`) skipping over
/// inline code spans and rejecting whitespace immediately before the delimiter.
fn find_closing_emphasis(input: &str, from: usize, delim: &str) -> Option<usize> {
    let bytes = input.as_bytes();
    let mut i = from;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let start = i;
            while i < bytes.len() && bytes[i] == b'`' {
                i += 1;
            }
            let tick_len = i - start;
            if let Some(close) = find_closing_ticks(input, i, tick_len) {
                i = close + tick_len;
                continue;
            }
            continue;
        }
        if input.is_char_boundary(i) && input[i..].starts_with(delim) && i > from {
            // Reject whitespace immediately before closing delimiter.
            if let Some(prev) = input[..i].chars().next_back()
                && !prev.is_whitespace()
            {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

/// Returns `true` when `url` uses an allowed scheme (`http://`, `https://`,
/// `mailto:`) or is a relative URL/path with no scheme separator (`:`) before
/// the first `/`, `?`, or `#`.
#[must_use]
pub fn is_safe_markdown_url(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("mailto:")
    {
        return true;
    }
    for ch in trimmed.chars() {
        match ch {
            ':' => return false,
            '/' | '?' | '#' => return true,
            _ => {}
        }
    }
    true
}

/// The destinations of the actionable links in `blocks`, in reading order.
#[must_use]
pub fn markdown_links(blocks: &[MarkdownBlock]) -> Vec<String> {
    blocks
        .iter()
        .flat_map(|block| match block {
            MarkdownBlock::Heading { spans, .. }
            | MarkdownBlock::NumberedItem { spans, .. }
            | MarkdownBlock::Paragraph(spans)
            | MarkdownBlock::BulletItem(spans)
            | MarkdownBlock::Blockquote(spans) => vec![spans],
            MarkdownBlock::Table { header, rows, .. } => {
                header.iter().chain(rows.iter().flatten()).collect()
            }
            MarkdownBlock::CodeBlock { .. } | MarkdownBlock::HorizontalRule => Vec::new(),
        })
        .flatten()
        .filter_map(|span| match span {
            InlineSpan::Link { url, .. } => Some(url.clone()),
            _ => None,
        })
        .collect()
}

/// A link to an absolute `http(s)` page, in the normalized form that opens.
fn actionable_link(label: String, url: &str) -> Option<InlineSpan> {
    if url.contains(char::is_whitespace) || !is_safe_markdown_url(url) {
        return None;
    }
    let url = zeal_core::web_link(url)?;
    Some(InlineSpan::Link { label, url })
}

fn parse_inline_link(input: &str, start: usize) -> Option<(String, String, usize)> {
    let rest = &input[start..];
    let after_open = rest.strip_prefix('[')?;
    let close_bracket = after_open.find(']')?;
    let label = &after_open[..close_bracket];
    let after_bracket = &after_open[close_bracket + 1..];
    let after_paren = after_bracket.strip_prefix('(')?;
    let mut depth = 1usize;
    let mut close_paren = None;
    for (idx, ch) in after_paren.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    close_paren = Some(idx);
                    break;
                }
            }
            _ => {}
        }
    }
    let close_paren = close_paren?;
    let url = after_paren[..close_paren].trim();
    if label.is_empty() || url.is_empty() {
        return None;
    }
    let consumed = 1 + close_bracket + 1 + 1 + close_paren + 1;
    Some((label.to_string(), url.to_string(), start + consumed))
}

fn parse_inline_spans(input: &str, refs: Option<References<'_>>) -> Vec<InlineSpan> {
    parse_inline_spans_inner(input, refs, None)
}

fn parse_inline_spans_inner(
    input: &str,
    refs: Option<References<'_>>,
    emphasis: Option<bool>,
) -> Vec<InlineSpan> {
    let mut spans = Vec::new();
    let mut buf = String::new();
    let mut iter = input.char_indices().peekable();

    let advance_to = |iter: &mut std::iter::Peekable<std::str::CharIndices<'_>>, target: usize| {
        while let Some(&(next_idx, _)) = iter.peek() {
            if next_idx < target {
                let _ = iter.next();
            } else {
                break;
            }
        }
    };

    while let Some((idx, ch)) = iter.next() {
        if ch == '`' {
            let mut tick_len = 1usize;
            while let Some(&(_, '`')) = iter.peek() {
                tick_len += 1;
                let _ = iter.next();
            }
            let content_start = idx + tick_len;
            if let Some(close_idx) = find_closing_ticks(input, content_start, tick_len) {
                flush_text(&mut buf, &mut spans, emphasis);
                let mut inner = &input[content_start..close_idx];
                if tick_len > 1
                    && inner.len() >= 2
                    && inner.starts_with(' ')
                    && inner.ends_with(' ')
                {
                    inner = &inner[1..inner.len() - 1];
                }
                if let Some(url) = refs.filter(|r| r.local).and_then(|r| {
                    r.link(
                        inner,
                        input[..idx].split_whitespace().next_back().unwrap_or(""),
                    )
                }) {
                    spans.push(InlineSpan::Link {
                        label: inner.into(),
                        url,
                    });
                } else {
                    spans.push(InlineSpan::Code(inner.to_string()));
                }
                advance_to(&mut iter, close_idx + tick_len);
                continue;
            }
            for _ in 0..tick_len {
                buf.push('`');
            }
            continue;
        }

        if ch == '['
            && let Some((label, url, next_idx)) = parse_inline_link(input, idx)
        {
            flush_text(&mut buf, &mut spans, emphasis);
            if let Some(link) = actionable_link(label.clone(), &url) {
                spans.push(link);
            } else if refs.is_some_and(|r| r.local) && file_reference(&url).is_some() {
                spans.push(InlineSpan::Link { label, url });
            } else if is_safe_markdown_url(&url) {
                // Relative, mail and credentialed targets stay visible and inert.
                push_emphasized(&mut spans, format!("{label} ({url})"), emphasis);
            } else {
                push_emphasized(&mut spans, label, emphasis);
            }
            advance_to(&mut iter, next_idx);
            continue;
        }

        if emphasis.is_none() && ch == '*' {
            let mut star_len = 1usize;
            while let Some(&(_, '*')) = iter.peek() {
                if star_len < 3 {
                    star_len += 1;
                    let _ = iter.next();
                } else {
                    break;
                }
            }
            let content_start = idx + star_len;
            let starts_with_word = input[content_start..]
                .chars()
                .next()
                .is_some_and(|c| !c.is_whitespace());
            if starts_with_word {
                let delim = &input[idx..content_start];
                if let Some(close_idx) = find_closing_emphasis(input, content_start, delim) {
                    let inner = &input[content_start..close_idx];
                    flush_text(&mut buf, &mut spans, emphasis);
                    spans.extend(parse_inline_spans_inner(inner, refs, Some(star_len >= 2)));
                    advance_to(&mut iter, close_idx + star_len);
                    continue;
                }
            }
            for _ in 0..star_len {
                buf.push('*');
            }
            continue;
        }

        // A streaming Markdown destination is inert until its closing parenthesis arrives.
        if refs.is_some() && ch == '(' && input[..idx].ends_with(']') && !input[idx..].contains(')')
        {
            buf.push_str(&input[idx..]);
            break;
        }
        if let Some(r) = refs
            && !ch.is_whitespace()
            && (idx == 0
                || input[..idx]
                    .ends_with(|c: char| c.is_whitespace() || matches!(c, '(' | '\'' | '"')))
        {
            let word = input[idx..]
                .split_whitespace()
                .next()
                .unwrap_or("")
                .trim_end_matches(['.', ',', ')', ';', ':', '!', '?', '\'', '"']);
            let prefix = input[..idx].split_whitespace().next_back().unwrap_or("");
            if !word.contains(['[', ']', '`'])
                && let Some(url) = r.link(word, prefix)
            {
                flush_text(&mut buf, &mut spans, emphasis);
                spans.push(InlineSpan::Link {
                    label: word.into(),
                    url,
                });
                advance_to(&mut iter, idx + word.len());
                continue;
            }
        }
        buf.push(ch);
    }

    flush_text(&mut buf, &mut spans, emphasis);
    spans
}

fn push_emphasized(spans: &mut Vec<InlineSpan>, text: String, emphasis: Option<bool>) {
    match emphasis {
        None => spans.push(InlineSpan::Text(text)),
        Some(true) => spans.push(InlineSpan::Bold(text)),
        Some(false) => spans.push(InlineSpan::Italic(text)),
    }
}

fn flush_text(buf: &mut String, spans: &mut Vec<InlineSpan>, emphasis: Option<bool>) {
    if !buf.is_empty() {
        push_emphasized(spans, std::mem::take(buf), emphasis);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_after_a_linked_badge_keeps_its_links() {
        let origin = ("owner".into(), "repo".into());
        let doc = "[![CI](https://example.com/b.svg)](https://example.com/ci) Closes #7";
        let links = markdown_links(&parse_pull_description(doc, &origin));
        assert!(links.contains(&"https://github.com/owner/repo/issues/7".to_string()));
    }

    #[test]
    fn chat_references_respect_fences_and_repository_context() {
        let origin = ("owner".into(), "repo".into());
        assert_eq!(
            markdown_links(&parse_pull_description("Closes #355. src/main.rs", &origin)),
            ["https://github.com/owner/repo/issues/355"]
        );
        let doc = "PR #42, issue #9. commit abcdef0 in src/main.rs:42:3 and [notes](docs/my notes.md) or \x60src/lib.rs\x60\n\x60\x60\x60\nsrc/no.rs\n\x60\x60\x60";
        assert_eq!(
            markdown_links(&parse_chat(doc, Some(&origin))),
            [
                "https://github.com/owner/repo/pull/42",
                "https://github.com/owner/repo/issues/9",
                "https://github.com/owner/repo/commit/abcdef0",
                "src/main.rs:42:3",
                "docs/my notes.md",
                "src/lib.rs"
            ]
        );
        assert_eq!(
            file_reference(r"C:\repo\src\main.rs:42:3"),
            Some((r"C:\repo\src\main.rs", Some(42)))
        );
        assert!(
            markdown_links(&parse_chat(
                "PR #42 #1 ../bad.rs file:///bad.rs [x](src/half.rs",
                None
            ))
            .is_empty()
        );
    }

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

    #[test]
    fn handles_spaced_asterisks_double_backticks_bold_italic_and_indented_fence() {
        // Spaced asterisks like multiplication must NOT become italic.
        assert_eq!(
            parse_streaming_markdown("2 * 3 * 4"),
            vec![MarkdownBlock::Paragraph(vec![InlineSpan::Text(
                "2 * 3 * 4".to_string()
            )])]
        );

        // Double backtick inline code must not emit empty Code("") spans.
        assert_eq!(
            parse_streaming_markdown("use ``a `b` c`` here"),
            vec![MarkdownBlock::Paragraph(vec![
                InlineSpan::Text("use ".to_string()),
                InlineSpan::Code("a `b` c".to_string()),
                InlineSpan::Text(" here".to_string()),
            ])]
        );

        // Triple asterisks represent bold+italic text without losing characters.
        let bi = parse_streaming_markdown("***both***");
        assert_eq!(
            bi,
            vec![MarkdownBlock::Paragraph(vec![InlineSpan::Bold(
                "both".to_string()
            )])]
        );

        // Bold containing inline code with `**` must not break early and parses code without backticks.
        let bc = parse_streaming_markdown("**run `a ** b` now**");
        assert_eq!(
            bc,
            vec![MarkdownBlock::Paragraph(vec![
                InlineSpan::Bold("run ".to_string()),
                InlineSpan::Code("a ** b".to_string()),
                InlineSpan::Bold(" now".to_string()),
            ])]
        );

        // Bold and italic inline code in list items render without literal backticks.
        let list_code = parse_streaming_markdown(
            "- **`GET /v1/health`** returns `200 OK` and *`POST /v1/items`* with **``a `b` c``**",
        );
        assert_eq!(
            list_code,
            vec![MarkdownBlock::BulletItem(vec![
                InlineSpan::Code("GET /v1/health".to_string()),
                InlineSpan::Text(" returns ".to_string()),
                InlineSpan::Code("200 OK".to_string()),
                InlineSpan::Text(" and ".to_string()),
                InlineSpan::Code("POST /v1/items".to_string()),
                InlineSpan::Text(" with ".to_string()),
                InlineSpan::Code("a `b` c".to_string()),
            ])]
        );

        // Closing fence indented > 3 spaces must remain inside the code block.
        let fenced = parse_streaming_markdown("```rust\n    ```\n```");
        assert_eq!(
            fenced,
            vec![MarkdownBlock::CodeBlock {
                lang: Some("rust".to_string()),
                code: "    ```".to_string(),
                closed: true,
            }]
        );

        // Blockquotes, horizontal rules, and links.
        let extras =
            parse_streaming_markdown("> quoted note\n\n---\n\nSee [Zeal](https://example.com)");
        assert_eq!(extras.len(), 3);
        assert!(matches!(extras[0], MarkdownBlock::Blockquote(_)));
        assert_eq!(extras[1], MarkdownBlock::HorizontalRule);
    }

    #[test]
    fn allows_safe_links_and_strips_unsafe_schemes() {
        assert!(is_safe_markdown_url("https://example.com/docs"));
        assert!(is_safe_markdown_url("http://example.com"));
        assert!(is_safe_markdown_url("HTTP://EXAMPLE.COM/path"));
        assert!(is_safe_markdown_url("mailto:dev@example.com"));
        assert!(is_safe_markdown_url("docs/UI_STYLE.md"));
        assert!(is_safe_markdown_url("./README.md#section:1"));
        assert!(is_safe_markdown_url("/crates/zeal-gui/src/lib.rs"));

        assert!(!is_safe_markdown_url(""));
        assert!(!is_safe_markdown_url("   "));
        assert!(!is_safe_markdown_url("javascript:alert(1)"));
        assert!(!is_safe_markdown_url("JavaScript:alert(1)"));
        assert!(!is_safe_markdown_url(
            "data:text/html,<script>alert(1)</script>"
        ));
        assert!(!is_safe_markdown_url("vbscript:msgbox(1)"));
        assert!(!is_safe_markdown_url("file:///C:/Windows/System32"));
        assert!(!is_safe_markdown_url("https://example.com/\nfoo"));

        let doc = "Safe: [a](https://example.com), [b](http://example.org), [c](mailto:hi@example.com), [d](docs/guide.md). \
                   Unsafe: [e](javascript:alert(1)), [f](data:text/html,x), [g](vbscript:x), [h](file:///etc/passwd).";
        let blocks = parse_streaming_markdown(doc);
        assert_eq!(blocks.len(), 1);
        let rendered: String = match &blocks[0] {
            MarkdownBlock::Paragraph(spans) => spans
                .iter()
                .map(|s| match s {
                    InlineSpan::Text(t)
                    | InlineSpan::Bold(t)
                    | InlineSpan::Italic(t)
                    | InlineSpan::Code(t) => t.clone(),
                    InlineSpan::Link { label, url } => format!("{label} -> {url}"),
                })
                .collect(),
            other => panic!("expected Paragraph, got {other:?}"),
        };
        assert!(rendered.contains("a -> https://example.com/"));
        assert!(rendered.contains("b -> http://example.org/"));
        assert!(rendered.contains("c (mailto:hi@example.com)"));
        assert!(rendered.contains("d (docs/guide.md)"));
        assert!(!rendered.contains("javascript:"));
        assert!(!rendered.contains("data:text/html"));
        assert!(!rendered.contains("vbscript:"));
        assert!(!rendered.contains("file:///etc/passwd"));
        assert!(rendered.contains("Unsafe: e, f, g, h."));
    }

    #[test]
    fn keeps_link_labels_and_targets_apart_and_partial_links_inert() {
        let doc = "[notes](https://example.com/a_(b)?q=1&r=2) **[notes](https://example.org/x)**";
        let link = |url: &str| InlineSpan::Link {
            label: "notes".to_string(),
            url: url.to_string(),
        };
        assert_eq!(
            parse_streaming_markdown(doc),
            vec![MarkdownBlock::Paragraph(vec![
                link("https://example.com/a_(b)?q=1&r=2"),
                InlineSpan::Text(" ".to_string()),
                link("https://example.org/x"),
            ])]
        );

        let first = "[notes](https://example.com/a_(b)?q=1&r=2)";
        for end in 1..first.len() {
            assert!(markdown_links(&parse_streaming_markdown(&first[..end])).is_empty());
        }
        for inert in [
            "[a](javascript:alert(1))",
            "[a](file:///C:/x)",
            "[a](mailto:a@example.com)",
            "[a](docs/guide.md)",
            "[a](https://user:pw@example.com)",
            "`[a](https://example.com)`",
        ] {
            assert!(
                markdown_links(&parse_streaming_markdown(inert)).is_empty(),
                "{inert}"
            );
        }
    }

    #[test]
    fn code_is_exact_and_keeps_its_height_when_the_fence_closes() {
        let source = "  ```rust\n  fn a() {\n  \tlet s = \"→\";  \n\n  }\n  ```";
        let code_of = |input: &str| match parse_streaming_markdown(input).pop() {
            Some(MarkdownBlock::CodeBlock { code, .. }) => code,
            other => panic!("expected a code block, got {other:?}"),
        };
        let exact = "fn a() {\n\tlet s = \"→\";  \n\n}";
        assert_eq!(code_of(source), exact);
        for partial in ["\n", "\n  ", "\n  `", "\n  ``"] {
            let streaming = format!("{}{partial}", source.strip_suffix("\n  ```").unwrap_or(""));
            assert_eq!(code_of(&streaming), exact);
        }
    }

    #[test]
    fn preserves_long_windows_paths_in_prose_and_code_blocks() {
        let win_path = r"C:\Users\developer\projects\very-long-workspace-name\crates\zeal-gui\src\views\right_pane.rs";
        let doc = format!(
            "Check `{win_path}` and run:\n\n```powershell\nGet-Content \"{win_path}\"\n```"
        );
        let blocks = parse_streaming_markdown(&doc);
        assert_eq!(blocks.len(), 2);
        assert_eq!(
            blocks[0],
            MarkdownBlock::Paragraph(vec![
                InlineSpan::Text("Check ".to_string()),
                InlineSpan::Code(win_path.to_string()),
                InlineSpan::Text(" and run:".to_string()),
            ])
        );
        assert_eq!(
            blocks[1],
            MarkdownBlock::CodeBlock {
                lang: Some("powershell".to_string()),
                code: format!("Get-Content \"{win_path}\""),
                closed: true,
            }
        );
    }

    #[test]
    fn parses_pipe_tables_and_leaves_pipe_prose_alone() {
        let text = |t: &str| vec![InlineSpan::Text(t.to_string())];
        let code = |t: &str| vec![InlineSpan::Code(t.to_string())];
        let doc = "Compare:\n| Name | Value |\n|:-----|------:|\n| `a|b` | x \\| y |\n| `c\\|d` | [z](https://example.com) |\n| part";
        let blocks = parse_streaming_markdown(doc);
        assert_eq!(
            blocks,
            vec![
                MarkdownBlock::Paragraph(text("Compare:")),
                MarkdownBlock::Table {
                    alignments: vec![CellAlign::Left, CellAlign::Right],
                    header: vec![text("Name"), text("Value")],
                    rows: vec![
                        vec![code("a|b"), text("x | y")],
                        vec![
                            code("c|d"),
                            vec![InlineSpan::Link {
                                label: "z".to_string(),
                                url: "https://example.com/".to_string(),
                            }],
                        ],
                        vec![text("part"), Vec::new()],
                    ],
                },
            ]
        );
        assert_eq!(markdown_links(&blocks), ["https://example.com/"]);

        // No matching delimiter row: still prose, including a header mid-stream.
        for prose in [
            "run a | b | c",
            "| Name | Value |",
            "| Name | Value |\n|---",
            "a | b\n---",
        ] {
            assert!(
                !parse_streaming_markdown(prose)
                    .iter()
                    .any(|block| matches!(block, MarkdownBlock::Table { .. })),
                "{prose}"
            );
        }

        // Cells are never dropped: a wider row and later prose end the table.
        let ended = parse_streaming_markdown("a | b\n--|--\n1 | 2 | 3\nafter");
        assert_eq!(
            ended[1..],
            [MarkdownBlock::Paragraph(text("1 | 2 | 3 after"))]
        );
    }
}
