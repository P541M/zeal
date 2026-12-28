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
const MAX_LINE_RANGE_SCAN_BYTES: usize = 4 * 1024 * 1024;

/// Result of a bounded, redacted workspace file read.
pub(crate) struct BoundedRead {
    pub rel: String,
    pub body: String,
    pub bytes: usize,
    pub truncated: bool,
}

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

/// Returns `true` on Windows if `raw` contains an Alternate Data Stream (`:`)
/// after any optional extended/drive prefix.
pub(crate) fn has_windows_ads(raw: &str) -> bool {
    #[cfg(windows)]
    {
        let rest = raw
            .strip_prefix(r"\\?\")
            .or_else(|| raw.strip_prefix(r"\\.\"))
            .unwrap_or(raw);
        let after_drive = if rest.len() >= 2
            && rest.as_bytes()[0].is_ascii_alphabetic()
            && rest.as_bytes()[1] == b':'
        {
            &rest[2..]
        } else {
            rest
        };
        after_drive.contains(':')
    }
    #[cfg(not(windows))]
    {
        let _ = raw;
        false
    }
}

/// Whether `raw` names a network share or device other than that of `root`.
///
/// Must be checked before any file system call: Windows signs in to a server with the
/// user's account as soon as a path on it is looked up.
fn is_foreign_device(root: &Path, raw: &str) -> bool {
    use std::path::{Component, Prefix};
    let prefix = |path: &Path| match path.components().next() {
        Some(Component::Prefix(found)) => match found.kind() {
            Prefix::Disk(_) | Prefix::VerbatimDisk(_) => None,
            Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
                let share = Path::new(server).join(share);
                Some(share.to_string_lossy().to_lowercase())
            }
            _ => Some(String::new()),
        },
        _ => None,
    };
    let found = prefix(Path::new(raw));
    found.is_some() && (found.as_deref() == Some("") || found != prefix(root))
}

/// Returns `true` if any path segment names a Windows reserved device
/// (`CON`, `PRN`, `AUX`, `NUL`, `COM1`–`COM9`, `LPT1`–`LPT9`), with or without
/// an extension or trailing dots/spaces.
pub(crate) fn is_windows_reserved_device_name(raw: &str) -> bool {
    for segment in raw.split(['/', '\\']) {
        let trimmed = segment.trim_end_matches(['.', ' ']);
        if trimmed.is_empty() {
            continue;
        }
        let stem = trimmed.split('.').next().unwrap_or(trimmed);
        let upper = stem.to_ascii_uppercase();
        if matches!(
            upper.as_str(),
            "CON"
                | "PRN"
                | "AUX"
                | "NUL"
                | "COM1"
                | "COM2"
                | "COM3"
                | "COM4"
                | "COM5"
                | "COM6"
                | "COM7"
                | "COM8"
                | "COM9"
                | "LPT1"
                | "LPT2"
                | "LPT3"
                | "LPT4"
                | "LPT5"
                | "LPT6"
                | "LPT7"
                | "LPT8"
                | "LPT9"
        ) {
            return true;
        }
    }
    false
}

/// Validates that `raw_path` resolves inside `root` and is not a protected path.
/// Returns `(posix_relative_path, canonical_path)`.
pub(crate) fn resolve_and_validate_path(
    root: &Path,
    raw_path: &str,
    globs: &[String],
) -> Result<(String, PathBuf), String> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return Err("path must not be empty".to_string());
    }
    if has_windows_ads(trimmed)
        || is_foreign_device(root, trimmed)
        || is_windows_reserved_device_name(trimmed)
    {
        return Err(format!("'{trimmed}' is not a valid workspace path"));
    }

    let given_posix = trimmed.replace('\\', "/");
    if is_excluded(&given_posix, globs) {
        return Err(format!("'{trimmed}' is protected"));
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
    if !rel_posix.is_empty() && is_excluded(&rel_posix, globs) {
        return Err(format!("'{trimmed}' resolves to a protected path"));
    }

    Ok((rel_posix, canonical_target))
}

pub(crate) fn resolve_and_validate_file(
    root: &Path,
    raw_path: &str,
    globs: &[String],
) -> Result<(String, PathBuf), String> {
    let (rel_posix, canonical_target) = resolve_and_validate_path(root, raw_path, globs)?;
    if rel_posix.is_empty() {
        return Err(format!("'{}' is not a regular file", raw_path.trim()));
    }
    Ok((rel_posix, canonical_target))
}

/// Whether `file` is the one at the canonical path `expected`. A path that is checked before
/// and after opening can still have led elsewhere in between.
pub(crate) fn is_opened_from(file: &File, expected: &Path) -> bool {
    path_of_open_file(file).is_ok_and(|path| canonicalize_with_ancestors(&path) == expected)
}

#[cfg(windows)]
fn path_of_open_file(file: &File) -> std::io::Result<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::GetFinalPathNameByHandleW;

    let mut buf = vec![0u16; 1024];
    loop {
        let capacity = u32::try_from(buf.len()).map_err(std::io::Error::other)?;
        // SAFETY: the handle is open while `file` is borrowed, and `buf` has `capacity`
        // elements.
        let len = unsafe {
            GetFinalPathNameByHandleW(file.as_raw_handle(), buf.as_mut_ptr(), capacity, 0)
        } as usize;
        if len == 0 {
            return Err(std::io::Error::last_os_error());
        }
        if len < buf.len() {
            return Ok(std::ffi::OsString::from_wide(&buf[..len]).into());
        }
        // The path did not fit; `len` is the size it needs.
        buf.resize(len + 1, 0);
    }
}

#[cfg(target_os = "macos")]
fn path_of_open_file(file: &File) -> std::io::Result<PathBuf> {
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStringExt;

    let mut buf = vec![0u8; libc::PATH_MAX as usize];
    // SAFETY: the descriptor is open while `file` is borrowed, and `F_GETPATH` writes at most
    // `PATH_MAX` bytes.
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETPATH, buf.as_mut_ptr()) } == -1 {
        return Err(std::io::Error::last_os_error());
    }
    buf.truncate(buf.iter().position(|&b| b == 0).unwrap_or(buf.len()));
    Ok(std::ffi::OsString::from_vec(buf).into())
}

#[cfg(not(any(windows, target_os = "macos")))]
fn path_of_open_file(file: &File) -> std::io::Result<PathBuf> {
    use std::os::fd::AsRawFd;
    std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

/// Re-validates `raw_path` inside `root`, reads it (or an optional 1-based
/// inclusive line range), redacts secrets before cutting, and bounds to
/// `max_file_bytes.min(remaining_bytes)`.
pub(crate) fn read_bounded_file(
    root: &Path,
    raw_path: &str,
    globs: &[String],
    lines: Option<(u32, u32)>,
    max_file_bytes: usize,
    remaining_bytes: usize,
    limit_name: &str,
) -> Result<BoundedRead, String> {
    if let Some((start, end)) = lines {
        if start == 0 || end == 0 {
            return Err("line numbers must be 1 or greater".to_string());
        }
        if end < start {
            return Err(format!(
                "invalid line range {start}-{end}: start is after end"
            ));
        }
    }

    let (rel, canonical_path) = resolve_and_validate_file(root, raw_path, globs)?;
    let meta =
        std::fs::metadata(&canonical_path).map_err(|e| format!("cannot access '{rel}': {e}"))?;
    if !meta.is_file() {
        return Err(format!("'{rel}' is not a regular file"));
    }

    let file = File::open(&canonical_path).map_err(|e| format!("cannot open '{rel}': {e}"))?;
    let opened_meta = file
        .metadata()
        .map_err(|e| format!("cannot inspect '{rel}': {e}"))?;
    if !opened_meta.is_file() {
        return Err(format!("'{rel}' is not a regular file"));
    }
    // Re-check canonical path after opening to guard against symlink/junction swaps.
    let (_, rechecked) = resolve_and_validate_file(root, raw_path, globs)?;
    if !is_opened_from(&file, &rechecked) {
        return Err(format!("'{rel}' changed while it was opened"));
    }

    let cap = max_file_bytes.min(remaining_bytes);

    if let Some((start, end)) = lines {
        let mut bytes = Vec::new();
        file.take((MAX_LINE_RANGE_SCAN_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|e| format!("cannot read '{rel}': {e}"))?;
        let read_all = bytes.len() <= MAX_LINE_RANGE_SCAN_BYTES;
        if !read_all {
            bytes.truncate(MAX_LINE_RANGE_SCAN_BYTES);
        }

        let text = match std::str::from_utf8(&bytes) {
            Ok(text) => text,
            Err(err) if !read_all && err.error_len().is_none() => {
                std::str::from_utf8(&bytes[..err.valid_up_to()]).unwrap_or_default()
            }
            Err(_) => return Err(format!("'{rel}' is not a valid UTF-8 text file")),
        };
        if text.contains('\0') {
            return Err(format!("'{rel}' is not a valid UTF-8 text file"));
        }

        let all_lines: Vec<&str> = text.lines().collect();
        let total_lines = all_lines.len();
        let start_idx = (start as usize).saturating_sub(1);
        if start_idx >= total_lines {
            return Err(format!(
                "line {start} is past the end of '{rel}' ({total_lines} lines)"
            ));
        }
        let end_idx = (end as usize).min(total_lines);
        let mut selected = all_lines[start_idx..end_idx].join("\n");
        // Lines from inside a private key are only recognised together with its first line.
        if let Some(begin) = open_private_key(&all_lines[..start_idx]) {
            selected = format!("{begin}\n{selected}");
        }
        let redacted = redact_secrets(&selected);
        let was_cut = redacted.len() > cap;
        let (body, used) = fit_bytes(&redacted, cap, limit_name);
        return Ok(BoundedRead {
            rel,
            body,
            bytes: used,
            truncated: was_cut,
        });
    }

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

    let redacted = redact_secrets(text);
    let mut truncated = redacted.len() > cap || bytes.len() > cap;
    let (mut body, used) = fit_bytes(&redacted, cap, limit_name);
    // Redaction can make the text shorter than the limit although the file is longer.
    if bytes.len() > cap && redacted.len() <= cap {
        body.push_str(&format!("\n[truncated: exceeded {limit_name}]"));
        truncated = true;
    }

    Ok(BoundedRead {
        rel,
        body,
        bytes: used,
        truncated,
    })
}

/// The first line of a private key that starts in `lines` and does not end there.
fn open_private_key<'a>(lines: &[&'a str]) -> Option<&'a str> {
    let line = lines.iter().rev().find(|line| {
        line.contains("-----END ")
            || (line.contains("-----BEGIN ") && line.contains("PRIVATE KEY-----"))
    })?;
    (!line.contains("-----END ")).then_some(*line)
}

fn read_pinned_file(
    root: &Path,
    raw_path: &str,
    globs: &[String],
    remaining_bytes: usize,
) -> Result<(String, String, usize), String> {
    let limit_name = if remaining_bytes < MAX_PIN_FILE_BYTES {
        "total pin limit"
    } else {
        "file limit"
    };
    let read = read_bounded_file(
        root,
        raw_path,
        globs,
        None,
        MAX_PIN_FILE_BYTES,
        remaining_bytes,
        limit_name,
    )?;
    Ok((read.rel, read.body, read.bytes))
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
                    "SELECT pinned_context_json FROM sessions
                     WHERE id = ?1 AND deleted_at IS NULL",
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
                    "SELECT pinned_context_json FROM sessions
                     WHERE id = ?1 AND deleted_at IS NULL",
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
                    "SELECT pinned_context_json FROM sessions
                     WHERE id = ?1 AND deleted_at IS NULL",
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
