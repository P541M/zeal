//! Bounded ring buffer of redacted browser console, exception, and network log entries.

use crate::url_policy::display_url;
use serde_json::Value;
use std::collections::VecDeque;
use zeal_protocol::{BrowserLogEntry, BrowserLogKind, redact_secrets};

const MAX_LOG_ENTRIES: usize = 200;
const MAX_ENTRY_TEXT_CHARS: usize = 500;
/// How much of a message is searched for addresses; far more than an entry keeps.
const MAX_SCANNED_CHARS: usize = 16 * MAX_ENTRY_TEXT_CHARS;

/// Bounded per-page log ring buffer (capacity 200).
#[derive(Debug, Default)]
pub struct PageLog {
    entries: VecDeque<BrowserLogEntry>,
    next_seq: u64,
    last_attached_seq: u64,
}

impl PageLog {
    /// Creates an empty [`PageLog`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends a sanitized and redacted log entry, evicting the oldest if at capacity.
    pub fn push(
        &mut self,
        kind: BrowserLogKind,
        level: &str,
        text: &str,
        url: &str,
        status: Option<u16>,
    ) -> BrowserLogEntry {
        self.next_seq = self.next_seq.saturating_add(1);
        let redacted = redact_secrets(text);
        let bounded_text = truncate_chars(&clean_urls(&redacted), MAX_ENTRY_TEXT_CHARS);
        let clean_url = if url.trim().is_empty() {
            String::new()
        } else {
            display_url(url)
        };
        let entry = BrowserLogEntry {
            seq: self.next_seq,
            kind,
            level: level.to_string(),
            text: bounded_text,
            url: clean_url,
            status,
        };
        if self.entries.len() >= MAX_LOG_ENTRIES {
            self.entries.pop_front();
        }
        self.entries.push_back(entry.clone());
        entry
    }

    /// Forgets the entries of the documents before the one at `url`, except the answers to
    /// the request for that one, which come before it is shown.
    pub fn start_origin(&mut self, url: &str) {
        let url = display_url(url);
        self.entries
            .retain(|entry| entry.kind == BrowserLogKind::Request && entry.url == url);
    }

    /// Returns buffered console and exception entries in chronological order.
    #[must_use]
    pub fn console(&self) -> Vec<BrowserLogEntry> {
        self.entries
            .iter()
            .filter(|e| matches!(e.kind, BrowserLogKind::Console | BrowserLogKind::Exception))
            .cloned()
            .collect()
    }

    /// Returns buffered network request entries in chronological order.
    #[must_use]
    pub fn requests(&self) -> Vec<BrowserLogEntry> {
        self.entries
            .iter()
            .filter(|e| e.kind == BrowserLogKind::Request)
            .cloned()
            .collect()
    }

    /// Returns up to `max` new error entries since the last call, marking them seen.
    pub fn take_new_errors(&mut self, max: usize) -> Vec<BrowserLogEntry> {
        let mut errors: Vec<BrowserLogEntry> = self
            .entries
            .iter()
            .filter(|e| e.seq > self.last_attached_seq && is_error_entry(e))
            .cloned()
            .collect();
        self.last_attached_seq = self.next_seq;
        if errors.len() > max {
            let drain = errors.len() - max;
            errors.drain(0..drain);
        }
        errors
    }
}

fn is_error_entry(entry: &BrowserLogEntry) -> bool {
    match entry.kind {
        BrowserLogKind::Exception => true,
        BrowserLogKind::Console => entry.level.eq_ignore_ascii_case("error"),
        BrowserLogKind::Request => {
            entry.status.is_none_or(|s| s >= 400) || entry.level.eq_ignore_ascii_case("error")
        }
    }
}

/// Converts a CDP diagnostic event into `(kind, level, text, url, status)` if relevant.
#[must_use]
pub fn from_cdp(
    event: &str,
    params: &Value,
) -> Option<(BrowserLogKind, String, String, String, Option<u16>)> {
    match event {
        "Runtime.consoleAPICalled" => {
            let level = params
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("log")
                .to_string();
            let text = params
                .get("args")
                .and_then(Value::as_array)
                .map(|args| {
                    args.iter()
                        .filter_map(|arg| {
                            if let Some(s) = arg.get("value").and_then(Value::as_str) {
                                Some(s.to_string())
                            } else if let Some(v) = arg.get("value") {
                                Some(v.to_string())
                            } else {
                                arg.get("description")
                                    .and_then(Value::as_str)
                                    .map(String::from)
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .unwrap_or_default();
            let url = params
                .pointer("/stackTrace/callFrames/0/url")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            Some((BrowserLogKind::Console, level, text, url, None))
        }
        "Runtime.exceptionThrown" => {
            let details = params.get("exceptionDetails")?;
            let text = details
                .pointer("/exception/description")
                .and_then(Value::as_str)
                .or_else(|| details.get("text").and_then(Value::as_str))
                .unwrap_or("uncaught exception")
                .to_string();
            let url = details
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            Some((
                BrowserLogKind::Exception,
                "error".to_string(),
                text,
                url,
                None,
            ))
        }
        "Log.entryAdded" => {
            let entry = params.get("entry")?;
            let level = entry
                .get("level")
                .and_then(Value::as_str)
                .unwrap_or("info")
                .to_string();
            let text = entry
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let url = entry
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            Some((BrowserLogKind::Console, level, text, url, None))
        }
        "Network.responseReceived" => {
            let resp = params.get("response")?;
            let status = resp
                .get("status")
                .and_then(Value::as_u64)
                .and_then(|n| u16::try_from(n).ok());
            let level = if status.is_some_and(|s| s >= 400) {
                "error"
            } else {
                "info"
            };
            let text = resp
                .get("statusText")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let url = resp
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            Some((
                BrowserLogKind::Request,
                level.to_string(),
                text,
                url,
                status,
            ))
        }
        "Network.loadingFailed" => {
            let text = params
                .get("errorText")
                .and_then(Value::as_str)
                .unwrap_or("loading failed")
                .to_string();
            Some((
                BrowserLogKind::Request,
                "error".to_string(),
                text,
                String::new(),
                None,
            ))
        }
        _ => None,
    }
}

/// Cleans every address with a scheme in `text` as [`display_url`] does: its query,
/// fragment, user name and password are left out. The rest of the text stays as it is.
fn clean_urls(text: &str) -> String {
    let mut cut = text
        .char_indices()
        .nth(MAX_SCANNED_CHARS)
        .map_or(text.len(), |(at, _)| at);
    if cut < text.len() {
        // Half of an address may be only its user name and password.
        let last = text[..cut].rfind(char::is_whitespace).unwrap_or(0);
        if text[last..cut].contains("://") {
            cut = last;
        }
    }
    let mut rest = &text[..cut];
    let mut clean = String::with_capacity(rest.len());
    while let Some(colon) = rest.find("://") {
        let start = rest[..colon]
            .rfind(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.' | ':')))
            .map_or(0, |at| {
                at + rest[at..].chars().next().map_or(1, char::len_utf8)
            });
        // A single quote ends an address only if one started it.
        let quoted = rest[..start].ends_with('\'');
        let end = rest[colon..]
            .find(|c: char| {
                c.is_whitespace() || matches!(c, '"' | '<' | '>' | '`') || (quoted && c == '\'')
            })
            .map_or(rest.len(), |at| colon + at);
        let url = &rest[start..end];
        clean.push_str(&rest[..start]);
        if url.contains(['?', '#', '@']) {
            // `blob:` and the like come before the address that is cleaned.
            let inner = url[..colon - start].rfind(':').map_or(0, |at| at + 1);
            clean.push_str(&url[..inner]);
            clean.push_str(&display_url(&url[inner..]));
        } else {
            clean.push_str(url);
        }
        rest = &rest[end..];
    }
    clean.push_str(rest);
    if cut < text.len() {
        clean.push('…');
    }
    clean
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}
