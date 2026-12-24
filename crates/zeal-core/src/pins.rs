//! Session-pinned files and text validation, persistence, and rendering.

use crate::CoreError;
use crate::code_intel::is_excluded;
use crate::context::{Trust, frame, strip_workspace_prefix};
use crate::permissions::{canonicalize_with_ancestors, redact_secrets};
use crate::store::EventStore;
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use uuid::Uuid;
use zeal_protocol::{PinSource, PinnedItem};

const MAX_PINS: usize = 20;
const MAX_PIN_TEXT_CHARS: usize = 4_000;
const MAX_PIN_FILE_BYTES: usize = 24_000;
const MAX_TOTAL_PIN_BYTES: usize = 64_000;
const REDACTION_MARGIN_BYTES: usize = 64 * 1024;

/// Validates, normalizes, and redacts a [`PinSource`] before it is persisted.
pub fn check_pin(root: &Path, source: PinSource, globs: &[String]) -> Result<PinSource, String> {
    match source {
        PinSource::Text { content } => {
            let trimmed = content.trim();
            if trimmed.is_empty() {
                return Err("pinned text must not be empty".to_string());
            }
            if trimmed.chars().count() > MAX_PIN_TEXT_CHARS {
                return Err(format!(
                    "pinned text exceeds the {MAX_PIN_TEXT_CHARS}-character limit"
                ));
            }
            let redacted = redact_secrets(trimmed);
            if redacted.chars().count() > MAX_PIN_TEXT_CHARS {
                return Err(format!(
                    "pinned text exceeds the {MAX_PIN_TEXT_CHARS}-character limit"
                ));
            }
            Ok(PinSource::Text { content: redacted })
        }
        PinSource::File { path } => {
            let (rel, canonical_path) = resolve_and_validate_file(root, &path, globs)?;
            let meta = std::fs::metadata(&canonical_path)
                .map_err(|e| format!("cannot access '{rel}': {e}"))?;
            if !meta.is_file() {
                return Err(format!("'{rel}' is not a regular file"));
            }
            if meta.len() > MAX_PIN_FILE_BYTES as u64 {
                return Err(format!(
                    "'{rel}' exceeds the {MAX_PIN_FILE_BYTES}-byte pin limit"
                ));
            }
            let bytes =
                std::fs::read(&canonical_path).map_err(|e| format!("cannot read '{rel}': {e}"))?;
            if bytes.len() > MAX_PIN_FILE_BYTES {
                return Err(format!(
                    "'{rel}' exceeds the {MAX_PIN_FILE_BYTES}-byte pin limit"
                ));
            }
            if bytes.contains(&0) || std::str::from_utf8(&bytes).is_err() {
                return Err(format!("'{rel}' is not a valid UTF-8 text file"));
            }
            Ok(PinSource::File { path: rel })
        }
    }
}

/// Renders all pinned items into framed `<zeal-context>` blocks, re-checking
/// every pinned file before reading it. Returns `None` when `pins` is empty.
#[must_use]
pub fn render_pins(root: &Path, pins: &[PinnedItem], globs: &[String]) -> Option<String> {
    if pins.is_empty() {
        return None;
    }

    let mut remaining_bytes = MAX_TOTAL_PIN_BYTES;
    let mut blocks: Vec<String> = Vec::with_capacity(pins.len());

    for item in pins {
        match &item.source {
            PinSource::Text { content } => {
                let redacted = redact_secrets(content);
                let (body, used) = fit_bytes(&redacted, remaining_bytes, "total pin limit");
                remaining_bytes = remaining_bytes.saturating_sub(used);
                blocks.push(frame("pinned-text", Trust::User, &body));
            }
            PinSource::File { path } => {
                match read_pinned_file(root, path, globs, remaining_bytes) {
                    Ok((rel, body, used)) => {
                        remaining_bytes = remaining_bytes.saturating_sub(used);
                        let content = format!("Path: {rel}\n\n{body}");
                        blocks.push(frame("pinned-file", Trust::Data, &content));
                    }
                    Err(reason) => {
                        let safe_reason = redact_secrets(&reason);
                        let line = format!("[pinned file '{path}' unavailable: {safe_reason}]");
                        blocks.push(frame("pinned-file", Trust::Data, &line));
                    }
                }
            }
        }
    }

    Some(blocks.join("\n\n"))
}

fn resolve_and_validate_file(
    root: &Path,
    raw_path: &str,
    globs: &[String],
) -> Result<(String, PathBuf), String> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return Err("pin file path must not be empty".to_string());
    }

    let given_posix = trimmed.replace('\\', "/");
    if is_excluded(&given_posix, globs) {
        return Err(format!("'{trimmed}' is protected and cannot be pinned"));
    }

    let raw = Path::new(trimmed);
    let joined = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        root.join(raw)
    };

    let canonical_root = canonicalize_with_ancestors(root);
    let canonical_target = canonicalize_with_ancestors(&joined);

    let Some(rel_path) = strip_workspace_prefix(&canonical_target, &canonical_root) else {
        return Err(format!("'{trimmed}' is outside the workspace"));
    };

    let rel_posix = rel_path.to_string_lossy().replace('\\', "/");
    if rel_posix.is_empty() {
        return Err(format!("'{trimmed}' is not a regular file"));
    }

    if is_excluded(&rel_posix, globs) {
        return Err(format!(
            "'{trimmed}' resolves to a protected path and cannot be pinned"
        ));
    }

    Ok((rel_posix, canonical_target))
}

fn read_pinned_file(
    root: &Path,
    raw_path: &str,
    globs: &[String],
    remaining_bytes: usize,
) -> Result<(String, String, usize), String> {
    let (rel, canonical_path) = resolve_and_validate_file(root, raw_path, globs)?;
    let meta =
        std::fs::metadata(&canonical_path).map_err(|e| format!("cannot access '{rel}': {e}"))?;
    if !meta.is_file() {
        return Err(format!("'{rel}' is not a regular file"));
    }

    let cap = MAX_PIN_FILE_BYTES.min(remaining_bytes);
    let file = File::open(&canonical_path).map_err(|e| format!("cannot open '{rel}': {e}"))?;
    // Read past the limit, so that a secret across the cut is still recognised.
    let mut bytes = Vec::new();
    file.take((cap + REDACTION_MARGIN_BYTES) as u64)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("cannot read '{rel}': {e}"))?;
    let read_all = bytes.len() < cap + REDACTION_MARGIN_BYTES;

    let text = match std::str::from_utf8(&bytes) {
        Ok(text) => text,
        // Reading stopped inside a character.
        Err(err) if !read_all && err.error_len().is_none() => {
            std::str::from_utf8(&bytes[..err.valid_up_to()]).unwrap_or_default()
        }
        Err(_) => return Err(format!("'{rel}' is not a valid UTF-8 text file")),
    };
    if text.contains('\0') {
        return Err(format!("'{rel}' is not a valid UTF-8 text file"));
    }

    let limit_name = if cap < MAX_PIN_FILE_BYTES {
        "total pin limit"
    } else {
        "file limit"
    };
    let redacted = redact_secrets(text);
    let (mut body, used) = fit_bytes(&redacted, cap, limit_name);
    // Redaction can make the text shorter than the limit although the file is longer.
    if bytes.len() > cap && redacted.len() <= cap {
        body.push_str(&format!("\n[truncated: exceeded {limit_name}]"));
    }

    Ok((rel, body, used))
}

fn fit_bytes(text: &str, max_bytes: usize, limit_name: &str) -> (String, usize) {
    if text.len() <= max_bytes {
        return (text.to_string(), text.len());
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let slice = &text[..end];
    (
        format!("{slice}\n[truncated: exceeded {limit_name}]"),
        slice.len(),
    )
}

fn parse_pins_json(session_id: &str, raw: Option<String>) -> Result<Vec<PinnedItem>, CoreError> {
    match raw {
        None => Ok(Vec::new()),
        Some(json) => serde_json::from_str(&json).map_err(|err| {
            CoreError::InvalidData(format!(
                "invalid pinned_context_json for session '{session_id}': {err}"
            ))
        }),
    }
}

impl EventStore {
    /// Returns the persisted pinned context items for `session_id`.
    pub fn pins(&self, session_id: &str) -> Result<Vec<PinnedItem>, CoreError> {
        self.with_conn(|conn| {
            let raw: Option<Option<String>> = conn
                .query_row(
                    "SELECT pinned_context_json FROM sessions WHERE id = ?1",
                    params![session_id],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(maybe_json) = raw else {
                return Err(CoreError::SessionNotFound(session_id.to_string()));
            };
            parse_pins_json(session_id, maybe_json)
        })
    }

    /// Appends `source` to `session_id`'s pinned context items in one transaction.
    pub fn add_pin(
        &self,
        session_id: &str,
        source: PinSource,
    ) -> Result<Vec<PinnedItem>, CoreError> {
        self.with_conn(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let raw: Option<Option<String>> = tx
                .query_row(
                    "SELECT pinned_context_json FROM sessions WHERE id = ?1",
                    params![session_id],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(maybe_json) = raw else {
                return Err(CoreError::SessionNotFound(session_id.to_string()));
            };

            let mut pins = parse_pins_json(session_id, maybe_json)?;
            if pins.len() >= MAX_PINS {
                return Err(CoreError::InvalidData(format!(
                    "cannot add pin: maximum of {MAX_PINS} pins reached"
                )));
            }

            if let PinSource::Text { ref content } = source {
                if content.chars().count() > MAX_PIN_TEXT_CHARS {
                    return Err(CoreError::InvalidData(format!(
                        "pinned text exceeds the {MAX_PIN_TEXT_CHARS}-character limit"
                    )));
                }
                let existing_text_bytes: usize = pins
                    .iter()
                    .map(|p| match &p.source {
                        PinSource::Text { content } => content.len(),
                        PinSource::File { .. } => 0,
                    })
                    .sum();
                if existing_text_bytes.saturating_add(content.len()) > MAX_TOTAL_PIN_BYTES {
                    return Err(CoreError::InvalidData(format!(
                        "pinned context exceeds the {MAX_TOTAL_PIN_BYTES}-byte total limit"
                    )));
                }
            }

            pins.push(PinnedItem {
                id: Uuid::new_v4().to_string(),
                source,
            });
            let json = serde_json::to_string(&pins)?;
            tx.execute(
                "UPDATE sessions SET pinned_context_json = ?1 WHERE id = ?2",
                params![json, session_id],
            )?;
            tx.commit()?;
            Ok(pins)
        })
    }

    /// Removes the pin matching `id_prefix` from `session_id` in one transaction.
    pub fn remove_pin(
        &self,
        session_id: &str,
        id_prefix: &str,
    ) -> Result<Vec<PinnedItem>, CoreError> {
        let prefix = id_prefix.trim();
        if prefix.is_empty() {
            return Err(CoreError::InvalidData(
                "pin ID prefix must not be empty".to_string(),
            ));
        }

        self.with_conn(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let raw: Option<Option<String>> = tx
                .query_row(
                    "SELECT pinned_context_json FROM sessions WHERE id = ?1",
                    params![session_id],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(maybe_json) = raw else {
                return Err(CoreError::SessionNotFound(session_id.to_string()));
            };

            let mut pins = parse_pins_json(session_id, maybe_json)?;
            let matches: Vec<usize> = pins
                .iter()
                .enumerate()
                .filter_map(|(idx, item)| {
                    if item.id == prefix || (prefix.len() >= 4 && item.id.starts_with(prefix)) {
                        Some(idx)
                    } else {
                        None
                    }
                })
                .collect();

            match matches.as_slice() {
                [] => {
                    return Err(CoreError::InvalidData(format!("no pin matches '{prefix}'")));
                }
                [idx] => {
                    pins.remove(*idx);
                }
                _ => {
                    return Err(CoreError::InvalidData(format!(
                        "pin prefix '{prefix}' is ambiguous; provide more characters"
                    )));
                }
            }

            let json = serde_json::to_string(&pins)?;
            tx.execute(
                "UPDATE sessions SET pinned_context_json = ?1 WHERE id = ?2",
                params![json, session_id],
            )?;
            tx.commit()?;
            Ok(pins)
        })
    }
}
