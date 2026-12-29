//! Secret redaction shared across protocol-speaking crates.

/// Redacts common secret formats (API keys, bearer/basic/header tokens, URL userinfo
/// passwords, private key blocks, and 64-character hex tokens) with `[REDACTED]`.
#[must_use]
pub fn redact_secrets(input: &str) -> String {
    let mut out = redact_private_key_blocks(input);
    out = redact_bearer_tokens(&out);
    out = redact_auth_headers(&out);
    out = redact_url_userinfo(&out);
    for prefix in [
        "sk-ant-",
        "sk-",
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "ghr_",
        "github_pat_",
        "glpat-",
        "xoxb-",
        "xoxp-",
        "xoxa-",
        "xoxs-",
        "npm_",
        "pypi-",
        "AIza",
    ] {
        out = redact_prefixed_tokens(&out, prefix, 12);
    }
    out = redact_aws_access_keys(&out);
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
            // No private key follows, so no later marker needs a look either.
            result.push_str(after_begin);
            rest = "";
        }
    }

    result.push_str(rest);
    result
}

fn redact_bearer_tokens(input: &str) -> String {
    redact_keyword_token(input, "bearer ", 8)
}

fn redact_auth_headers(input: &str) -> String {
    let mut out = redact_keyword_token(input, "basic ", 8);
    out = redact_keyword_token(&out, "x-api-key:", 8);
    out = redact_keyword_token(&out, "x-goog-api-key:", 8);
    out
}

fn redact_keyword_token(input: &str, needle_lower: &str, min_token_len: usize) -> String {
    let lower = input.to_ascii_lowercase();
    let mut out = String::with_capacity(input.len());
    let mut idx = 0;

    while idx < input.len() {
        if let Some(rel) = lower[idx..].find(needle_lower) {
            let pos = idx + rel;
            let prev_is_ident = input[..pos]
                .chars()
                .next_back()
                .is_some_and(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-');
            if prev_is_ident {
                out.push_str(&input[idx..pos + needle_lower.len()]);
                idx = pos + needle_lower.len();
                continue;
            }
            out.push_str(&input[idx..pos + needle_lower.len()]);
            let mut token_start = pos + needle_lower.len();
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
            if token_end.saturating_sub(token_start) >= min_token_len {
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

fn redact_url_userinfo(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut idx = 0;

    while idx < input.len() {
        let Some(rel) = input[idx..].find("://") else {
            out.push_str(&input[idx..]);
            break;
        };
        let scheme_end = idx + rel;
        let auth_start = scheme_end + 3;
        // Scan authority up to the first whitespace, path delimiter, or quote.
        let auth_end = input[auth_start..]
            .find(|ch: char| {
                ch.is_whitespace() || matches!(ch, '/' | '?' | '#' | '"' | '\'' | '<' | '>' | ')')
            })
            .map_or(input.len(), |off| auth_start + off);
        let authority = &input[auth_start..auth_end];
        if let Some(at_rel) = authority.rfind('@') {
            let userinfo = &authority[..at_rel];
            if let Some(colon_rel) = userinfo.find(':') {
                let pass = &userinfo[colon_rel + 1..];
                if !pass.is_empty() {
                    out.push_str(&input[idx..auth_start + colon_rel + 1]);
                    out.push_str("[REDACTED]");
                    out.push_str(&input[auth_start + at_rel..auth_end]);
                    idx = auth_end;
                    continue;
                }
            }
        }
        out.push_str(&input[idx..auth_end]);
        idx = auth_end;
    }

    out
}

fn redact_aws_access_keys(input: &str) -> String {
    let mut out = input.to_string();
    for prefix in ["AKIA", "ASIA"] {
        let mut next = String::with_capacity(out.len());
        let mut idx = 0;
        while idx < out.len() {
            let Some(rel) = out[idx..].find(prefix) else {
                next.push_str(&out[idx..]);
                break;
            };
            let pos = idx + rel;
            let prev_is_token = out[..pos]
                .chars()
                .next_back()
                .is_some_and(|ch| ch.is_ascii_alphanumeric() || ch == '_');
            let candidate_end = pos + 20;
            if !prev_is_token
                && candidate_end <= out.len()
                && out.is_char_boundary(candidate_end)
                && out[pos + 4..candidate_end]
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
                && !out[candidate_end..]
                    .chars()
                    .next()
                    .is_some_and(|ch| ch.is_ascii_alphanumeric() || ch == '_')
            {
                next.push_str(&out[idx..pos]);
                next.push_str("[REDACTED]");
                idx = candidate_end;
            } else {
                next.push_str(&out[idx..pos + prefix.len()]);
                idx = pos + prefix.len();
            }
        }
        out = next;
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

/// Maximum number of trailing token bytes held back before treating the run as a
/// runaway secret and redacting until the next delimiter.
const MAX_HELD_TOKEN_BYTES: usize = 1024;

/// Maximum length of a PEM `-----BEGIN ...-----` or `-----END ...-----` marker line.
const MAX_PEM_MARKER_BYTES: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum StreamState {
    #[default]
    Normal,
    InPem,
    DroppingToken,
}

/// Streaming byte-to-UTF-8 secret redactor with bounded memory.
///
/// Carries incomplete trailing UTF-8 sequences across chunks, holds back trailing
/// token runs (including preceding `Bearer ` and incomplete PEM headers) until a
/// delimiter or [`finish`](Self::finish) arrives, and tracks PEM private key blocks
/// across arbitrary read boundaries.
#[derive(Debug, Clone)]
pub struct StreamRedactor {
    utf8_carry: Vec<u8>,
    pending: String,
    state: StreamState,
    max_held: usize,
}

impl Default for StreamRedactor {
    fn default() -> Self {
        Self::with_max_held(MAX_HELD_TOKEN_BYTES)
    }
}

impl StreamRedactor {
    /// Creates a new empty [`StreamRedactor`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Like [`new`](Self::new), but a word is redacted for its length only above `max_held` bytes.
    #[must_use]
    pub fn with_max_held(max_held: usize) -> Self {
        Self {
            utf8_carry: Vec::new(),
            pending: String::new(),
            state: StreamState::default(),
            max_held,
        }
    }

    /// Feeds raw bytes from the stream and returns any safely redacted UTF-8 text
    /// ready to be emitted.
    pub fn push(&mut self, chunk: &[u8]) -> String {
        let mut out = String::new();
        if chunk.is_empty() {
            return out;
        }
        let mut combined = Vec::new();
        let data: &[u8] = if self.utf8_carry.is_empty() {
            chunk
        } else {
            combined.reserve(self.utf8_carry.len() + chunk.len());
            combined.extend_from_slice(&self.utf8_carry);
            combined.extend_from_slice(chunk);
            self.utf8_carry.clear();
            &combined
        };

        let mut rest = data;
        while !rest.is_empty() {
            match std::str::from_utf8(rest) {
                Ok(valid) => {
                    self.push_str(valid, &mut out);
                    break;
                }
                Err(err) => {
                    let valid_up_to = err.valid_up_to();
                    if valid_up_to > 0
                        && let Ok(valid) = std::str::from_utf8(&rest[..valid_up_to])
                    {
                        self.push_str(valid, &mut out);
                    }
                    if let Some(error_len) = err.error_len() {
                        self.push_str("\u{FFFD}", &mut out);
                        rest = &rest[valid_up_to + error_len..];
                    } else {
                        self.utf8_carry.extend_from_slice(&rest[valid_up_to..]);
                        break;
                    }
                }
            }
        }
        out
    }

    /// Flushes any buffered bytes/text at end-of-stream and returns the final
    /// redacted tail.
    pub fn finish(&mut self) -> String {
        let mut out = String::new();
        if !self.utf8_carry.is_empty() {
            self.utf8_carry.clear();
            self.push_str("\u{FFFD}", &mut out);
        }
        match self.state {
            StreamState::Normal => {
                if !self.pending.is_empty() {
                    out.push_str(&redact_secrets(&self.pending));
                    self.pending.clear();
                }
            }
            StreamState::InPem | StreamState::DroppingToken => {
                self.pending.clear();
            }
        }
        out
    }

    fn push_str(&mut self, mut text: &str, out: &mut String) {
        while !text.is_empty() {
            match self.state {
                StreamState::DroppingToken => {
                    if let Some((pos, _)) = text.char_indices().find(|&(_, ch)| !is_token_char(ch))
                    {
                        self.state = StreamState::Normal;
                        text = &text[pos..];
                    } else {
                        return;
                    }
                }
                StreamState::InPem => {
                    self.pending.push_str(text);
                    text = "";
                    if let Some(end_idx) = find_pem_end(&self.pending) {
                        let remainder = self.pending.split_off(end_idx);
                        self.pending.clear();
                        self.state = StreamState::Normal;
                        self.push_str(&remainder, out);
                        return;
                    }
                    trim_in_pem_pending(&mut self.pending);
                }
                StreamState::Normal => {
                    self.pending.push_str(text);
                    text = "";
                    if let Some((start, after_header)) = find_pem_begin(&self.pending) {
                        if start > 0 {
                            out.push_str(&redact_secrets(&self.pending[..start]));
                        }
                        out.push_str("[REDACTED]");
                        let remainder = self.pending.split_off(after_header);
                        self.pending.clear();
                        self.state = StreamState::InPem;
                        self.push_str(&remainder, out);
                        return;
                    }
                    let hold_start =
                        pem_hold_start(&self.pending).min(token_hold_start(&self.pending));
                    if hold_start > 0 {
                        out.push_str(&redact_secrets(&self.pending[..hold_start]));
                        self.pending.drain(..hold_start);
                    }
                    if self.pending.len() > self.max_held {
                        out.push_str("[REDACTED]");
                        self.pending.clear();
                        self.state = StreamState::DroppingToken;
                    }
                }
            }
        }
    }
}

fn find_pem_begin(s: &str) -> Option<(usize, usize)> {
    let start = s.find("-----BEGIN ")?;
    let marker = s[start..].find("PRIVATE KEY-----")?;
    Some((start, start + marker + "PRIVATE KEY-----".len()))
}

fn find_pem_end(s: &str) -> Option<usize> {
    let close = s.find("-----END ")?;
    let after_end = &s[close + 5..];
    let final_dashes = after_end.find("-----")?;
    Some(close + 5 + final_dashes + 5)
}

fn trim_in_pem_pending(pending: &mut String) {
    if let Some(end_pos) = pending.rfind("-----END ")
        && pending.len() - end_pos <= MAX_PEM_MARKER_BYTES
        && !pending[end_pos..].contains('\n')
    {
        pending.drain(..end_pos);
        return;
    }
    const END_PREFIX: &str = "-----END ";
    let mut keep = 0;
    for len in (1..END_PREFIX.len()).rev() {
        if pending.ends_with(&END_PREFIX[..len]) {
            keep = len;
            break;
        }
    }
    let drain_to = pending.len() - keep;
    pending.drain(..drain_to);
}

fn pem_hold_start(s: &str) -> usize {
    if let Some(pos) = s.rfind("-----BEGIN ")
        && s.len() - pos <= MAX_PEM_MARKER_BYTES
        && !s[pos..].contains('\n')
    {
        return pos;
    }
    const BEGIN_PREFIX: &str = "-----BEGIN ";
    for len in (1..BEGIN_PREFIX.len()).rev() {
        if s.ends_with(&BEGIN_PREFIX[..len]) {
            return s.len() - len;
        }
    }
    s.len()
}

fn token_hold_start(s: &str) -> usize {
    let mut tok_start = s.len();
    for (idx, ch) in s.char_indices().rev() {
        if is_token_char(ch) {
            tok_start = idx;
        } else {
            break;
        }
    }
    let mut ws_start = tok_start;
    for (idx, ch) in s[..tok_start].char_indices().rev() {
        if ch == ' ' || ch == '\t' {
            ws_start = idx;
        } else {
            break;
        }
    }
    let mut hold = tok_start;
    // Hold back auth header keywords ("bearer", "basic", "x-api-key:", "x-goog-api-key:")
    // when followed by whitespace or directly by a token.
    for kw in ["bearer", "basic", "x-api-key:", "x-goog-api-key:"] {
        let len = kw.len();
        let needs_ws = !kw.ends_with(':');
        if (!needs_ws || ws_start < tok_start)
            && ws_start >= len
            && s.is_char_boundary(ws_start - len)
            && s[ws_start - len..ws_start].eq_ignore_ascii_case(kw)
        {
            hold = hold.min(ws_start - len);
            break;
        }
    }
    // Hold back an in-progress URL authority (after `://` with no terminating whitespace or `/`)
    // so `https://user:pass@host` split across chunks is redacted cleanly.
    if let Some(scheme_pos) = s.rfind("://") {
        let after_scheme = &s[scheme_pos + 3..];
        let terminated = after_scheme.contains(|ch: char| {
            ch.is_whitespace() || matches!(ch, '/' | '?' | '#' | '"' | '\'' | '<' | '>' | ')')
        });
        if !terminated && s.len() - scheme_pos <= MAX_HELD_TOKEN_BYTES {
            hold = hold.min(scheme_pos);
        }
    }
    hold
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_extended_token_prefixes_and_aws_keys() {
        let sample = "gho_1234567890abcdef github_pat_11ABCDEF1234567890 glpat-abcdefghijkl \
                      xoxb-1234567890-abcdef npm_1234567890abcdef pypi-AgEIcHlwaS5vcmc12345 \
                      AKIAIOSFODNN7EXAMPLE";
        let redacted = redact_secrets(sample);
        assert!(!redacted.contains("gho_"));
        assert!(!redacted.contains("github_pat_"));
        assert!(!redacted.contains("glpat-"));
        assert!(!redacted.contains("xoxb-"));
        assert!(!redacted.contains("npm_"));
        assert!(!redacted.contains("pypi-"));
        assert!(!redacted.contains("AKIAIOSFODNN7EXAMPLE"));
        assert_eq!(redacted.matches("[REDACTED]").count(), 7);
    }

    #[test]
    fn redacts_url_userinfo_and_auth_headers_without_false_positives() {
        let sample = "curl -H 'Authorization: Basic dXNlcjpwYXNzMTIzNA==' \
                      -H 'x-api-key: secret-key-987654' \
                      -H 'x-goog-api-key: goog-secret-123456' \
                      https://alice:s3cr3tPass@example.com/repo.git";
        let redacted = redact_secrets(sample);
        assert!(!redacted.contains("dXNlcjpwYXNzMTIzNA=="));
        assert!(!redacted.contains("secret-key-987654"));
        assert!(!redacted.contains("goog-secret-123456"));
        assert!(!redacted.contains("s3cr3tPass"));
        assert!(redacted.contains("https://alice:[REDACTED]@example.com/repo.git"));

        // Normal Rust code must not be mangled.
        let rust_code = "fn basic_auth(x: &str) -> Result<(), Error> { Ok(()) }";
        assert_eq!(redact_secrets(rust_code), rust_code);
    }

    #[test]
    fn stream_redactor_catches_split_tokens_headers_and_urls() {
        let mut r = StreamRedactor::new();
        let mut out = String::new();
        for chunk in [
            b"Authorization: Basic dXNl".as_slice(),
            b"cjpwYXNzMTIzNA==\n".as_slice(),
            b"https://bob:top".as_slice(),
            b"secret@git.example.com/a\n".as_slice(),
            b"token=github_pat_".as_slice(),
            b"11ABCDEF1234567890 done".as_slice(),
        ] {
            out.push_str(&r.push(chunk));
        }
        out.push_str(&r.finish());
        assert!(!out.contains("dXNlcjpwYXNzMTIzNA=="));
        assert!(!out.contains("topsecret"));
        assert!(!out.contains("github_pat_"));
        assert!(out.contains("https://bob:[REDACTED]@git.example.com/a"));
        assert!(out.contains("done"));
    }
}
