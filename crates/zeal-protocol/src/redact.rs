//! Secret redaction shared across protocol-speaking crates.

/// Redacts common secret formats (API keys, bearer tokens, private key blocks,
/// and 64-character hex tokens) with `[REDACTED]`.
#[must_use]
pub fn redact_secrets(input: &str) -> String {
    let mut out = redact_private_key_blocks(input);
    out = redact_bearer_tokens(&out);
    for prefix in ["sk-ant-", "sk-", "ghp_", "AIza"] {
        out = redact_prefixed_tokens(&out, prefix, 12);
    }
    out = redact_hex64_tokens(&out);
    out
}

fn redact_private_key_blocks(input: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut rest = input;

    while let Some(start) = rest.find("-----BEGIN ") {
        result.push_str(&rest[..start]);
        let after_begin = &rest[start..];
        if let Some(end_marker) = after_begin.find("PRIVATE KEY-----") {
            let search_from = end_marker + "PRIVATE KEY-----".len();
            if let Some(close_idx) = after_begin[search_from..].find("-----END ") {
                let tail = &after_begin[search_from + close_idx..];
                if let Some(close_end) = tail.find("-----") {
                    let after_end_label = &tail[close_end + 5..];
                    if let Some(final_dashes) = after_end_label.find("-----") {
                        result.push_str("[REDACTED]");
                        rest = &after_end_label[final_dashes + 5..];
                        continue;
                    }
                }
            }
            result.push_str("[REDACTED]");
            rest = "";
        } else {
            result.push_str("-----BEGIN ");
            rest = &rest[start + "-----BEGIN ".len()..];
        }
    }

    result.push_str(rest);
    result
}

fn redact_bearer_tokens(input: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let needle = "bearer ";
    let mut out = String::with_capacity(input.len());
    let mut idx = 0;

    while idx < input.len() {
        if let Some(rel) = lower[idx..].find(needle) {
            let pos = idx + rel;
            out.push_str(&input[idx..pos + needle.len()]);
            let mut token_start = pos + needle.len();
            while let Some(ch) = input[token_start..].chars().next() {
                if ch == ' ' || ch == '\t' {
                    out.push(ch);
                    token_start += ch.len_utf8();
                } else {
                    break;
                }
            }
            let mut token_end = token_start;
            for (off, ch) in input[token_start..].char_indices() {
                if is_token_char(ch) {
                    token_end = token_start + off + ch.len_utf8();
                } else {
                    break;
                }
            }
            if token_end.saturating_sub(token_start) >= 8 {
                out.push_str("[REDACTED]");
            } else {
                out.push_str(&input[token_start..token_end]);
            }
            idx = token_end;
        } else {
            out.push_str(&input[idx..]);
            break;
        }
    }

    out
}

fn redact_prefixed_tokens(input: &str, prefix: &str, min_total_len: usize) -> String {
    let mut out = String::with_capacity(input.len());
    let mut idx = 0;

    while idx < input.len() {
        if let Some(rel) = input[idx..].find(prefix) {
            let pos = idx + rel;
            let prev_is_token = input[..pos]
                .chars()
                .next_back()
                .is_some_and(|ch| ch.is_ascii_alphanumeric());
            if prev_is_token {
                out.push_str(&input[idx..pos + prefix.len()]);
                idx = pos + prefix.len();
                continue;
            }
            out.push_str(&input[idx..pos]);
            let mut end = pos + prefix.len();
            for (off, ch) in input[end..].char_indices() {
                if is_token_char(ch) {
                    end = pos + prefix.len() + off + ch.len_utf8();
                } else {
                    break;
                }
            }
            if end.saturating_sub(pos) >= min_total_len {
                out.push_str("[REDACTED]");
            } else {
                out.push_str(&input[pos..end]);
            }
            idx = end;
        } else {
            out.push_str(&input[idx..]);
            break;
        }
    }

    out
}

fn redact_hex64_tokens(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.char_indices().peekable();
    let mut run_start: Option<usize> = None;
    let mut last_end = 0;

    while let Some((idx, ch)) = chars.next() {
        if ch.is_ascii_hexdigit() {
            if run_start.is_none() {
                run_start = Some(idx);
            }
            let next_is_hex = chars.peek().is_some_and(|(_, nc)| nc.is_ascii_hexdigit());
            if !next_is_hex && let Some(start) = run_start.take() {
                let end = idx + ch.len_utf8();
                out.push_str(&input[last_end..start]);
                if end - start >= 64 {
                    out.push_str("[REDACTED]");
                } else {
                    out.push_str(&input[start..end]);
                }
                last_end = end;
            }
        }
    }

    if last_end < input.len() {
        out.push_str(&input[last_end..]);
    }
    out
}

fn is_token_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | '+' | '/' | '=')
}
