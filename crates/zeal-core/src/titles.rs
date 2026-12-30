//! Local, zero-network session title derivation from the first user prompt.

use crate::permissions::redact_secrets;
use std::path::Path;

/// Fallback title assigned to newly created sessions when the user did not supply one.
pub const DEFAULT_SESSION_TITLE: &str = "Untitled session";

/// Maximum Unicode character length of an automatically derived session title.
pub const MAX_AUTO_TITLE_CHARS: usize = 56;

/// Derives a short, single-line, secret-redacted title from a user's first prompt.
///
/// Returns `None` when the prompt has no meaningful non-secret content (for example,
/// whitespace, punctuation, or only a redacted credential) or would reproduce
/// [`DEFAULT_SESSION_TITLE`].
#[must_use]
pub fn derive_session_title(prompt: &str) -> Option<String> {
    let redacted = redact_secrets(prompt);
    let normalized = redacted.replace("\r\n", "\n").replace('\r', "\n");

    let mut prose_candidate: Option<String> = None;
    let mut code_candidate: Option<String> = None;
    let mut attachment_candidate: Option<String> = None;
    let mut fence_lang: Option<String> = None;
    let mut in_fence = false;
    let mut fence_delim = "";

    for raw_line in normalized.lines() {
        let trimmed = raw_line.trim();
        if let Some((delim, lang)) = parse_fence_line(trimmed) {
            if !in_fence {
                in_fence = true;
                fence_delim = delim;
                if fence_lang.is_none() && !lang.is_empty() {
                    fence_lang = Some(lang.to_string());
                }
            } else if delim == fence_delim && lang.is_empty() {
                in_fence = false;
                fence_delim = "";
            }
            continue;
        }

        if trimmed.is_empty() {
            continue;
        }

        if in_fence {
            if code_candidate.is_none() {
                code_candidate = clean_code_line(trimmed);
            }
            continue;
        }

        if let Some(att) = extract_attachment_label(trimmed) {
            if attachment_candidate.is_none() {
                attachment_candidate = Some(att);
            }
            continue;
        }

        if let Some(cleaned) = clean_prose_line(trimmed) {
            prose_candidate = Some(cleaned);
            break;
        }
    }

    let raw_title = prose_candidate
        .or(code_candidate)
        .or(attachment_candidate)
        .or_else(|| {
            if in_fence || fence_lang.is_some() {
                Some(fallback_snippet_title(fence_lang.as_deref()))
            } else {
                None
            }
        })?;

    let truncated = truncate_title(&raw_title, MAX_AUTO_TITLE_CHARS);
    if truncated.is_empty()
        || truncated.eq_ignore_ascii_case(DEFAULT_SESSION_TITLE)
        || !has_meaningful_non_redacted_text(&truncated)
    {
        return None;
    }
    Some(truncated)
}

fn parse_fence_line(trimmed: &str) -> Option<(&'static str, &str)> {
    for (delim, ch) in [("```", '`'), ("~~~", '~')] {
        if let Some(rest) = trimmed.strip_prefix(delim) {
            let after = rest.trim_start_matches(ch).trim();
            // Treat an inline ```code``` on one line as prose, not a block fence.
            if !after.contains(delim) {
                let lang = after.split_whitespace().next().unwrap_or("");
                return Some((delim, lang));
            }
        }
    }
    None
}

fn extract_attachment_label(trimmed: &str) -> Option<String> {
    if let Some(inner) = trimmed
        .strip_prefix("[Attached file:")
        .and_then(|s| s.strip_suffix(']'))
    {
        let path = inner.trim();
        let name = Path::new(path)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())?;
        return Some(collapse_single_line(&name));
    }
    if let Some(rest) = trimmed.strip_prefix('@')
        && !rest.is_empty()
        && !rest.contains(char::is_whitespace)
        && (rest.contains('/') || rest.contains('\\') || rest.contains('.'))
    {
        let name = Path::new(rest)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| rest.to_string());
        return Some(collapse_single_line(&name));
    }
    None
}

fn clean_prose_line(trimmed: &str) -> Option<String> {
    if is_horizontal_rule(trimmed) {
        return None;
    }
    let mut s = trimmed;
    loop {
        let prev = s;
        s = s.trim_start();
        if let Some(rest) = s.strip_prefix('>') {
            s = rest.trim_start();
        }
        let hashes = s.trim_start_matches('#');
        if hashes.len() < s.len() && hashes.starts_with(char::is_whitespace) {
            s = hashes.trim_start();
        }
        if let Some(rest) = strip_list_prefix(s) {
            s = rest.trim_start();
        }
        if let Some(rest) = strip_checkbox_prefix(s) {
            s = rest.trim_start();
        }
        if s == prev {
            break;
        }
    }

    let unlinked = strip_markdown_links(s);
    let cleaned = unlinked.replace('`', "");
    let single = collapse_single_line(&cleaned);
    let stripped_code_tail = trim_code_line_tail(&single);
    if has_meaningful_non_redacted_text(stripped_code_tail) {
        Some(stripped_code_tail.to_string())
    } else {
        None
    }
}

fn clean_code_line(trimmed: &str) -> Option<String> {
    if is_horizontal_rule(trimmed) {
        return None;
    }
    let mut s = trimmed;
    for prefix in ["///", "//!", "//", "/*", "*/", "--", "#"] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim();
            break;
        }
    }
    if let Some(rest) = s.strip_prefix('*')
        && (rest.is_empty() || rest.starts_with(char::is_whitespace))
    {
        s = rest.trim();
    }
    s = s.trim_end_matches("*/").trim();
    let single = collapse_single_line(s);
    let clean = trim_code_line_tail(&single);
    if has_meaningful_non_redacted_text(clean) {
        Some(clean.to_string())
    } else {
        None
    }
}

fn trim_code_line_tail(s: &str) -> &str {
    s.trim_end_matches(['{', ';', ',']).trim()
}

fn fallback_snippet_title(lang: Option<&str>) -> String {
    let Some(raw) = lang.map(str::trim).filter(|s| !s.is_empty()) else {
        return "Code snippet".to_string();
    };
    let clean: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '#' | '-'))
        .take(16)
        .collect();
    if clean.is_empty() {
        return "Code snippet".to_string();
    }
    let mut chars = clean.chars();
    let pretty = match chars.next() {
        Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
        None => return "Code snippet".to_string(),
    };
    format!("{pretty} snippet")
}

fn is_horizontal_rule(trimmed: &str) -> bool {
    let compact: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    compact.len() >= 3
        && (compact.chars().all(|c| c == '-')
            || compact.chars().all(|c| c == '*')
            || compact.chars().all(|c| c == '_'))
}

fn strip_list_prefix(s: &str) -> Option<&str> {
    for bullet in ["- ", "* ", "+ "] {
        if let Some(rest) = s.strip_prefix(bullet) {
            return Some(rest);
        }
    }
    let digits_end = s.bytes().take_while(u8::is_ascii_digit).count();
    if digits_end > 0
        && digits_end <= 4
        && let Some(after_digits) = s.get(digits_end..)
    {
        for sep in [". ", ") "] {
            if let Some(rest) = after_digits.strip_prefix(sep) {
                return Some(rest);
            }
        }
    }
    None
}

fn strip_checkbox_prefix(s: &str) -> Option<&str> {
    for box_prefix in ["[ ] ", "[x] ", "[X] "] {
        if let Some(rest) = s.strip_prefix(box_prefix) {
            return Some(rest);
        }
    }
    None
}

fn strip_markdown_links(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(open) = rest.find('[') {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + 1..];
        if let Some(close) = after_open.find("](") {
            let label = &after_open[..close];
            let after_mid = &after_open[close + 2..];
            if let Some(end_paren) = after_mid.find(')')
                && !label.is_empty()
                && !label.contains('[')
            {
                out.push_str(label);
                rest = &after_mid[end_paren + 1..];
                continue;
            }
        }
        out.push('[');
        rest = after_open;
    }
    out.push_str(rest);
    out
}

fn collapse_single_line(input: &str) -> String {
    let sanitized: String = input
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    sanitized.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn has_meaningful_non_redacted_text(s: &str) -> bool {
    let without_redacted = s.replace("[REDACTED]", " ");
    without_redacted.chars().any(char::is_alphanumeric)
}

fn truncate_title(s: &str, max_chars: usize) -> String {
    let total = s.chars().count();
    if total <= max_chars {
        return s.to_string();
    }
    let budget = max_chars.saturating_sub(1);
    let prefix: String = s.chars().take(budget).collect();
    let min_word_cut = budget / 2;
    let cut = match prefix.rfind(char::is_whitespace) {
        Some(byte_idx) if prefix[..byte_idx].chars().count() >= min_word_cut => {
            prefix[..byte_idx].trim_end()
        }
        _ => prefix.trim_end(),
    };
    let clean = cut
        .trim_end_matches([',', ';', ':', '-', '(', '[', '{', '/', '\\'])
        .trim_end();
    let base = if clean.is_empty() { cut } else { clean };
    format!("{base}…")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derives_short_clean_title_from_prose_and_markdown() {
        assert_eq!(
            derive_session_title("Fix named pipe reconnect race on Windows\nMore details here"),
            Some("Fix named pipe reconnect race on Windows".to_string())
        );
        assert_eq!(
            derive_session_title("## Investigate `EventStore::open` lock timeout"),
            Some("Investigate EventStore::open lock timeout".to_string())
        );
        assert_eq!(
            derive_session_title("- [ ] Update [ARCHITECTURE_SPEC](docs/SPEC.md) for titles"),
            Some("Update ARCHITECTURE_SPEC for titles".to_string())
        );
    }

    #[test]
    fn handles_code_only_prompts_cleanly() {
        let fenced = "```rust\nfn parse_header(bytes: &[u8]) -> Result<Header, Error> {\n    todo!()\n}\n```";
        assert_eq!(
            derive_session_title(fenced),
            Some("fn parse_header(bytes: &[u8]) -> Result<Header, Error>".to_string())
        );

        let commented = "```rust\n// Fix race condition on reconnect\nfn reconnect() {}\n```";
        assert_eq!(
            derive_session_title(commented),
            Some("Fix race condition on reconnect".to_string())
        );

        let empty_fenced = "```rust\n{\n}\n```";
        assert_eq!(
            derive_session_title(empty_fenced),
            Some("Rust snippet".to_string())
        );

        let raw_code = "SELECT id, title FROM sessions WHERE deleted_at IS NULL;";
        assert_eq!(
            derive_session_title(raw_code),
            Some("SELECT id, title FROM sessions WHERE deleted_at IS NULL".to_string())
        );
    }

    #[test]
    fn strips_attachment_headers_when_prose_follows_and_falls_back_when_attachment_only() {
        assert_eq!(
            derive_session_title(
                "@crates/zeal-core/src/store.rs\n\nExplain why FTS misses renamed titles"
            ),
            Some("Explain why FTS misses renamed titles".to_string())
        );
        assert_eq!(
            derive_session_title(
                "[Attached file: C:\\Users\\alice\\secret\\notes.txt]\n\nCheck this"
            ),
            Some("Check this".to_string())
        );
        assert_eq!(
            derive_session_title("[Attached file: C:\\Users\\alice\\secret\\notes.txt]"),
            Some("notes.txt".to_string())
        );
    }

    #[test]
    fn redacts_secrets_and_rejects_secret_only_or_empty_prompts() {
        let secret = "sk-ant-api03-1234567890abcdef1234567890abcdef";
        assert_eq!(derive_session_title(secret), None);

        let with_prose = format!("Rotate key {secret} in config");
        let title = derive_session_title(&with_prose).expect("prose title");
        assert!(!title.contains("sk-ant-"));
        assert!(!title.contains("1234567890abcdef"));
        assert!(title.contains("Rotate key"));

        assert_eq!(derive_session_title("   \n\t  "), None);
        assert_eq!(derive_session_title("---\n???"), None);
        assert_eq!(derive_session_title(DEFAULT_SESSION_TITLE), None);
    }

    #[test]
    fn truncates_very_long_first_lines_and_multibyte_text_safely() {
        let long_prose = "Investigate why repeated clicks on the New chat button in the desktop sidebar create redundant blank sessions across restarts";
        let title = derive_session_title(long_prose).expect("long prose title");
        assert!(title.chars().count() <= MAX_AUTO_TITLE_CHARS);
        assert!(title.ends_with('…'));
        assert!(!title.ends_with(" …"));

        let long_token = "z".repeat(120);
        let token_title = derive_session_title(&long_token).expect("long token title");
        assert_eq!(token_title.chars().count(), MAX_AUTO_TITLE_CHARS);
        assert!(token_title.ends_with('…'));
        assert_eq!(derive_session_title(&"a".repeat(120)), None);

        let cjk = "サイドバーで会話タイトルを自動生成して長い行を安全に切り詰めるテストケースを検証します。さらに長い日本語テキストを追加します。";
        let cjk_title = derive_session_title(cjk).expect("cjk title");
        assert!(cjk_title.chars().count() <= MAX_AUTO_TITLE_CHARS);
        assert!(cjk_title.ends_with('…'));
    }
}
