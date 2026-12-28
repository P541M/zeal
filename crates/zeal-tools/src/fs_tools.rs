//! Surgical file reading, editing (search/replace and unified diff), and writing.

use crate::ToolError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use similar::TextDiff;
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

/// Maximum bytes returned by a single [`read_file`] call.
pub const MAX_READ_BYTES: usize = 64 * 1024;

/// Maximum lines returned by a single [`read_file`] call.
pub const MAX_READ_LINES: usize = 800;

/// Arguments for [`read_file`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadFileArgs {
    pub path: String,
    pub start_line: Option<usize>,
    pub end_line: Option<usize>,
}

/// Output returned by [`read_file`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadFileOutput {
    pub path: PathBuf,
    pub sha256: String,
    pub start_line: usize,
    pub end_line: usize,
    pub total_lines: usize,
    pub truncated: bool,
    pub content: String,
}

/// Arguments for [`edit_file`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EditFileArgs {
    pub path: String,
    pub old_text: Option<String>,
    pub new_text: Option<String>,
    pub patch: Option<String>,
    #[serde(default)]
    pub replace_all: bool,
    pub expected_sha256: Option<String>,
}

/// Output returned by [`edit_file`] and [`write_file`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EditFileOutput {
    pub path: PathBuf,
    pub sha256: String,
    pub replacements: usize,
    pub unified_diff: String,
}

/// Arguments for [`write_file`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WriteFileArgs {
    pub path: String,
    pub content: String,
    pub expected_sha256: Option<String>,
}

/// Resolves a user/agent-supplied path relative to `workspace_root`.
pub(crate) fn resolve_path(workspace_root: &Path, raw: &str) -> PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        workspace_root.join(p)
    }
}

/// Computes lowercase hex SHA-256 of raw bytes.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Reads a UTF-8 file with line-range slicing, byte/line caps, and raw SHA-256.
pub fn read_file(workspace_root: &Path, args: &ReadFileArgs) -> Result<ReadFileOutput, ToolError> {
    if args.path.trim().is_empty() {
        return Err(ToolError::InvalidArgs("path must not be empty".to_string()));
    }
    let path = resolve_path(workspace_root, &args.path);
    const MAX_INPUT: u64 = 16 * 1024 * 1024;
    let file = std::fs::File::open(&path)?;
    let too_large = || {
        ToolError::InvalidArgs(format!(
            "file '{}' exceeds the 16 MiB read limit",
            path.display()
        ))
    };
    if file.metadata()?.len() > MAX_INPUT {
        return Err(too_large());
    }
    // Bound the read even if the file grows or its reported length is zero.
    let mut bytes = Vec::new();
    file.take(MAX_INPUT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_INPUT {
        return Err(too_large());
    }
    let sha256 = sha256_hex(&bytes);
    let text = String::from_utf8(bytes).map_err(|err| {
        ToolError::InvalidArgs(format!(
            "file '{}' is not valid UTF-8: {err}",
            path.display()
        ))
    })?;

    let total_lines = text.lines().count();
    if total_lines == 0 {
        return Ok(ReadFileOutput {
            path,
            sha256,
            start_line: 0,
            end_line: 0,
            total_lines: 0,
            truncated: false,
            content: String::new(),
        });
    }

    let req_start = args.start_line.unwrap_or(1).max(1);
    if req_start > total_lines {
        return Ok(ReadFileOutput {
            path,
            sha256,
            start_line: req_start,
            end_line: total_lines,
            total_lines,
            truncated: false,
            content: String::new(),
        });
    }

    let req_end = args.end_line.unwrap_or(total_lines).min(total_lines);
    if req_end < req_start {
        return Err(ToolError::InvalidArgs(format!(
            "end_line ({req_end}) must be >= start_line ({req_start})"
        )));
    }

    let mut content = String::new();
    let mut actual_end = req_start;
    let mut truncated = false;

    for (offset, line) in text.lines().take(req_end).skip(req_start - 1).enumerate() {
        if offset >= MAX_READ_LINES {
            truncated = true;
            break;
        }
        let line_no = req_start + offset;
        let formatted = if content.is_empty() {
            line.to_string()
        } else {
            format!("\n{line}")
        };
        if content.len() + formatted.len() > MAX_READ_BYTES && !content.is_empty() {
            truncated = true;
            break;
        }
        content.push_str(&formatted);
        actual_end = line_no;
    }

    if actual_end < total_lines && args.end_line.is_none() {
        truncated = true;
    }

    Ok(ReadFileOutput {
        path,
        sha256,
        start_line: req_start,
        end_line: actual_end,
        total_lines,
        truncated,
        content,
    })
}

/// Applies either exact search/replace (`old_text`/`new_text`) or a unified diff
/// (`patch`), verifying `expected_sha256` if provided and preserving CRLF/LF.
pub fn edit_file(workspace_root: &Path, args: &EditFileArgs) -> Result<EditFileOutput, ToolError> {
    if args.path.trim().is_empty() {
        return Err(ToolError::InvalidArgs("path must not be empty".to_string()));
    }
    let path = resolve_path(workspace_root, &args.path);
    let raw_bytes = std::fs::read(&path)?;
    let actual_sha = sha256_hex(&raw_bytes);

    if let Some(expected) = args.expected_sha256.as_deref()
        && !expected.eq_ignore_ascii_case(&actual_sha)
    {
        return Err(ToolError::StaleFile {
            path,
            expected: expected.to_string(),
            actual: actual_sha,
        });
    }

    let original_raw = String::from_utf8(raw_bytes).map_err(|err| {
        ToolError::InvalidArgs(format!(
            "file '{}' is not valid UTF-8: {err}",
            path.display()
        ))
    })?;
    let mut endings: Vec<bool> = original_raw
        .split_inclusive('\n')
        .map(|line| line.ends_with("\r\n"))
        .collect();
    // An unterminated last line inherits the preceding style if it gains a newline.
    if !original_raw.ends_with('\n') && endings.len() > 1 {
        let last = endings.len() - 1;
        endings[last] = endings[last - 1];
    }
    let original_lf = original_raw.replace("\r\n", "\n");

    let (updated_lf, replacements) = if let Some(patch) = args.patch.as_deref() {
        apply_unified_patch(&original_lf, patch, &mut endings)?
    } else {
        let old_text = args.old_text.as_deref().ok_or_else(|| {
            ToolError::InvalidArgs("edit_file requires either 'patch' or 'old_text'".to_string())
        })?;
        let new_text = args.new_text.as_deref().ok_or_else(|| {
            ToolError::InvalidArgs("edit_file with 'old_text' also requires 'new_text'".to_string())
        })?;
        if old_text.is_empty() {
            return Err(ToolError::InvalidArgs(
                "old_text must not be empty".to_string(),
            ));
        }
        let old_lf = old_text.replace("\r\n", "\n");
        let new_lf = new_text.replace("\r\n", "\n");
        let count = original_lf.matches(&old_lf).count();
        if count == 0 {
            return Err(ToolError::EditMismatch(format!(
                "old_text was not found in '{}'",
                path.display()
            )));
        }
        if count > 1 && !args.replace_all {
            return Err(ToolError::EditMismatch(format!(
                "old_text matched {count} locations in '{}'; pass replace_all=true or include more context",
                path.display()
            )));
        }
        let removed = old_lf.matches('\n').count();
        let added = new_lf.matches('\n').count();
        if removed != added {
            let mut previous = 0;
            let mut line = 0;
            for (pos, _) in original_lf.match_indices(&old_lf) {
                line += original_lf[previous..pos].matches('\n').count();
                resize_endings(&mut endings, line, removed, added);
                line += added;
                previous = pos + old_lf.len();
            }
        }
        (original_lf.replace(&old_lf, &new_lf), count)
    };

    let mut output_raw = String::with_capacity(updated_lf.len());
    for (idx, part) in updated_lf.split_inclusive('\n').enumerate() {
        if let Some(text) = part.strip_suffix('\n') {
            output_raw.push_str(text);
            if endings.get(idx) == Some(&true) {
                output_raw.push('\r');
            }
            output_raw.push('\n');
        } else {
            output_raw.push_str(part);
        }
    }

    let diff = make_unified_diff(&path, &original_lf, &updated_lf);
    write_atomic(&path, output_raw.as_bytes())?;
    let new_sha = sha256_hex(output_raw.as_bytes());

    Ok(EditFileOutput {
        path,
        sha256: new_sha,
        replacements,
        unified_diff: diff,
    })
}

/// Writes full file contents, creating parent directories if needed, checking
/// optional `expected_sha256` against any existing file, and preserving CRLF
/// line endings when overwriting an existing CRLF file.
pub fn write_file(
    workspace_root: &Path,
    args: &WriteFileArgs,
) -> Result<EditFileOutput, ToolError> {
    if args.path.trim().is_empty() {
        return Err(ToolError::InvalidArgs("path must not be empty".to_string()));
    }
    let path = resolve_path(workspace_root, &args.path);

    let (old_lf, uses_crlf) = match std::fs::read(&path) {
        Ok(existing) => {
            let actual_sha = sha256_hex(&existing);
            if let Some(expected) = args.expected_sha256.as_deref()
                && !expected.eq_ignore_ascii_case(&actual_sha)
            {
                return Err(ToolError::StaleFile {
                    path,
                    expected: expected.to_string(),
                    actual: actual_sha,
                });
            }
            let text = String::from_utf8_lossy(&existing).into_owned();
            let crlf =
                text.contains("\r\n") && text.matches('\n').count() == text.matches("\r\n").count();
            (text.replace("\r\n", "\n"), crlf)
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {
            if let Some(expected) = args.expected_sha256.as_deref() {
                return Err(ToolError::StaleFile {
                    path,
                    expected: expected.to_string(),
                    actual: "<missing>".to_string(),
                });
            }
            (String::new(), false)
        }
        Err(err) => return Err(ToolError::Io(err)),
    };

    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }

    let new_lf = args.content.replace("\r\n", "\n");
    let output_raw = if uses_crlf {
        restore_crlf(&new_lf)
    } else {
        args.content.clone()
    };

    let diff = make_unified_diff(&path, &old_lf, &new_lf);
    write_atomic(&path, output_raw.as_bytes())?;
    let sha256 = sha256_hex(output_raw.as_bytes());

    Ok(EditFileOutput {
        path,
        sha256,
        replacements: 1,
        unified_diff: diff,
    })
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let existing = match path.metadata() {
        Ok(meta) => Some(meta),
        Err(err) if err.kind() == ErrorKind::NotFound => None,
        Err(err) => return Err(err),
    };
    let target = if existing.is_some() {
        path.canonicalize()?
    } else {
        path.to_owned()
    };
    let mut temp = tempfile::NamedTempFile::new_in(target.parent().unwrap_or(Path::new(".")))?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    if let Some(meta) = existing {
        if meta.permissions().readonly() {
            return Err(ErrorKind::PermissionDenied.into());
        }
        #[cfg(unix)]
        temp.as_file().set_permissions(meta.permissions())?;
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            use std::ptr::null;
            use windows_sys::Win32::Storage::FileSystem::ReplaceFileW;

            // ReplaceFileW carries the destination ACL over to the replacement.
            let temp = temp.into_temp_path();
            let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
            let dest = wide(&target);
            let src = wide(&temp);
            // SAFETY: both paths are NUL-terminated and live through the call.
            if unsafe { ReplaceFileW(dest.as_ptr(), src.as_ptr(), null(), 0, null(), null()) } == 0
            {
                return Err(std::io::Error::last_os_error());
            }
            return Ok(());
        }
    }
    temp.persist(target).map_err(|e| e.error)?;
    Ok(())
}

fn resize_endings(endings: &mut Vec<bool>, start: usize, old: usize, new: usize) {
    if old == new {
        return;
    }
    let style = endings
        .get(start)
        .or_else(|| endings.last())
        .copied()
        .unwrap_or(false);
    endings.splice(
        start + old.min(new)..start + old,
        std::iter::repeat_n(style, new.saturating_sub(old)),
    );
}

fn restore_crlf(lf: &str) -> String {
    lf.replace('\n', "\r\n")
}

fn make_unified_diff(path: &Path, old_lf: &str, new_lf: &str) -> String {
    let label = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_string());
    TextDiff::from_lines(old_lf, new_lf)
        .unified_diff()
        .header(&format!("a/{label}"), &format!("b/{label}"))
        .to_string()
}

struct Hunk {
    old_start: usize,
    old_lines: Vec<String>,
    new_lines: Vec<String>,
    context: Vec<(usize, usize)>,
}

fn apply_unified_patch(
    original_lf: &str,
    patch: &str,
    endings: &mut Vec<bool>,
) -> Result<(String, usize), ToolError> {
    let patch_lf = patch.replace("\r\n", "\n");
    let hunks = parse_unified_hunks(&patch_lf)?;
    if hunks.is_empty() {
        return Err(ToolError::PatchFailed(
            "patch contained no valid @@ hunks".to_string(),
        ));
    }

    let had_trailing_newline = original_lf.ends_with('\n');
    let mut lines: Vec<String> = original_lf.lines().map(str::to_string).collect();
    let mut applied = 0usize;
    let mut line_delta: isize = 0;

    for hunk in hunks {
        let base = if hunk.old_lines.is_empty() {
            hunk.old_start
        } else {
            hunk.old_start.saturating_sub(1)
        };
        let approx_idx = base.saturating_add_signed(line_delta);
        let match_idx =
            find_hunk_position(&lines, &hunk.old_lines, approx_idx).ok_or_else(|| {
                ToolError::PatchFailed(format!(
                    "could not match hunk starting near line {}",
                    hunk.old_start
                ))
            })?;
        let old_len = hunk.old_lines.len();
        let new_len = hunk.new_lines.len();
        let mut old = 0;
        let mut new = 0;
        for (i, j) in hunk.context.into_iter().chain([(old_len, new_len)]) {
            resize_endings(endings, match_idx + new, i - old, j - new);
            old = i + 1;
            new = j + 1;
        }
        lines.splice(match_idx..(match_idx + old_len), hunk.new_lines);
        line_delta += (new_len as isize) - (old_len as isize);
        applied += 1;
    }

    let mut out = lines.join("\n");
    if had_trailing_newline && !out.is_empty() {
        out.push('\n');
    }
    Ok((out, applied))
}

fn parse_unified_hunks(patch_lf: &str) -> Result<Vec<Hunk>, ToolError> {
    let mut hunks = Vec::new();
    let mut current: Option<Hunk> = None;

    for line in patch_lf.lines() {
        if line.starts_with("@@ ") {
            if let Some(h) = current.take() {
                hunks.push(h);
            }
            let old_start = parse_hunk_old_start(line)
                .ok_or_else(|| ToolError::PatchFailed(format!("invalid hunk header: '{line}'")))?;
            current = Some(Hunk {
                old_start,
                old_lines: Vec::new(),
                new_lines: Vec::new(),
                context: Vec::new(),
            });
        } else if let Some(ref mut h) = current {
            if let Some(rest) = line.strip_prefix(' ') {
                h.context.push((h.old_lines.len(), h.new_lines.len()));
                h.old_lines.push(rest.to_string());
                h.new_lines.push(rest.to_string());
            } else if let Some(rest) = line.strip_prefix('-') {
                h.old_lines.push(rest.to_string());
            } else if let Some(rest) = line.strip_prefix('+') {
                h.new_lines.push(rest.to_string());
            } else if line.starts_with("\\ No newline") {
                continue;
            }
        }
    }

    if let Some(h) = current.take() {
        hunks.push(h);
    }

    Ok(hunks)
}

fn parse_hunk_old_start(header: &str) -> Option<usize> {
    let after = header.strip_prefix("@@ -")?;
    let range = after.split_whitespace().next()?;
    let start_str = range.split(',').next()?;
    start_str.parse::<usize>().ok()
}

fn find_hunk_position(lines: &[String], needle: &[String], approx_idx: usize) -> Option<usize> {
    if needle.is_empty() {
        return Some(approx_idx.min(lines.len()));
    }
    if lines.len() < needle.len() {
        return None;
    }
    // Check exact expected location first.
    if approx_idx <= lines.len() - needle.len() && slices_match(&lines[approx_idx..], needle) {
        return Some(approx_idx);
    }
    // Fuzzy offset search nearest to approx_idx.
    let max_start = lines.len() - needle.len();
    let mut best: Option<(usize, usize)> = None;
    for idx in 0..=max_start {
        if slices_match(&lines[idx..], needle) {
            let dist = idx.abs_diff(approx_idx);
            if best.is_none_or(|(best_dist, _)| dist < best_dist) {
                best = Some((dist, idx));
            }
        }
    }
    best.map(|(_, idx)| idx)
}

fn slices_match(haystack: &[String], needle: &[String]) -> bool {
    haystack
        .iter()
        .take(needle.len())
        .zip(needle.iter())
        .all(|(a, b)| a == b)
}
