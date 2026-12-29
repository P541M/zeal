//! Reads and replaces `config.toml` while the engine runs.

use crate::CoreError;
use crate::acl::replace_owner_only_file;
use crate::config::ZealConfig;
use crate::trust::is_link;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use zeal_protocol::redact_secrets;
use zeal_tools::sha256_hex;

/// Largest accepted size of `config.toml` when it is changed through the engine.
const MAX_SETTINGS_BYTES: usize = 256 * 1024;

/// The text of the file at `path`, empty if there is none, and its hash.
pub(crate) fn read(path: &Path) -> Result<(String, String), CoreError> {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == ErrorKind::NotFound => String::new(),
        Err(source) => {
            return Err(CoreError::Io {
                path: Some(path.to_path_buf()),
                source,
            });
        }
    };
    let hash = sha256_hex(raw.as_bytes());
    Ok((raw, hash))
}

/// Replaces the file at `path` with `raw` if that is a valid configuration without
/// secrets, and if the file is still the one with the hash `expected`.
///
/// On an error, whose text never repeats a value of `raw`, the file is unchanged.
pub(crate) fn save(path: &Path, raw: &str, expected: Option<&str>) -> Result<ZealConfig, String> {
    if raw.len() > MAX_SETTINGS_BYTES {
        return Err(format!(
            "the settings are larger than {} KiB",
            MAX_SETTINGS_BYTES / 1024
        ));
    }
    let redacted = redact_secrets(raw);
    if redacted != raw {
        let line = raw
            .lines()
            .zip(redacted.lines())
            .position(|(raw, redacted)| raw != redacted)
            .map_or(String::new(), |index| format!(" in line {}", index + 1));
        return Err(format!(
            "the settings seem to contain a secret{line}; keep API keys in the keychain or in \
             environment variables"
        ));
    }
    let config = ZealConfig::parse(path, raw).map_err(|err| err.to_string())?;

    if fs::symlink_metadata(path).is_ok_and(|meta| is_link(&meta) || !meta.is_file()) {
        return Err(format!(
            "'{}' is not a regular file; edit the file it stands for",
            path.display()
        ));
    }
    if let Some(expected) = expected {
        let (_, current) = read(path).map_err(|err| err.to_string())?;
        if !current.eq_ignore_ascii_case(expected.trim()) {
            return Err(
                "the settings file has changed in the meantime; reload it and try again"
                    .to_string(),
            );
        }
    }
    replace_owner_only_file(path, raw.as_bytes()).map_err(|err| err.to_string())?;
    Ok(config)
}

/// Settings that are read only when Zeal starts, and that differ between `started` and
/// `now`.
pub(crate) fn restart_required(started: &ZealConfig, now: &ZealConfig) -> Vec<String> {
    let mut names = Vec::new();
    if started.logging.level != now.logging.level {
        names.push("logging.level".to_string());
    }
    if started.daemon.idle_shutdown_secs != now.daemon.idle_shutdown_secs {
        names.push("daemon.idle_shutdown_secs".to_string());
    }
    names
}

/// Patches only `[plugins.<plugin_id>].enabled` using literal TOML keys, preserving
/// comments, line endings, and unrelated settings. Rejects inline-table and dotted-key
/// ambiguity and verifies the parsed `toml::Table` differs only at that single field.
pub(crate) fn patch_plugin_enabled(
    raw: &str,
    plugin_id: &str,
    enabled: bool,
) -> Result<String, String> {
    if plugin_id.is_empty() {
        return Err("plugin id must not be empty".to_string());
    }
    let before: toml::Table = toml::from_str(raw)
        .map_err(|_| "config.toml has syntax errors; edit it in Settings -> Config".to_string())?;
    if let Some(plugins_val) = before.get("plugins") {
        let Some(plugins_tbl) = plugins_val.as_table() else {
            return Err("[plugins] is not a table; edit config.toml directly".to_string());
        };
        if let Some(plugin_val) = plugins_tbl.get(plugin_id)
            && !plugin_val.is_table()
        {
            return Err(format!(
                "[plugins.{}] is not a table; edit config.toml directly",
                format_toml_key(plugin_id)
            ));
        }
    }

    let target_table = ["plugins".to_string(), plugin_id.to_string()];
    let value_literal = if enabled { "true" } else { "false" };
    let nl = if raw.contains("\r\n") { "\r\n" } else { "\n" };

    let mut lines = split_toml_lines(raw);
    let mut current_table: Vec<String> = Vec::new();
    let mut table_header_count = 0usize;
    let mut in_target_table = false;
    let mut table_insert_idx: Option<usize> = None;
    let mut key_line_idx: Option<usize> = None;
    let mut multiline_delim: Option<&'static str> = None;
    let mut bracket_depth: i32 = 0;
    let mut brace_depth: i32 = 0;

    for (idx, (line, _)) in lines.iter().enumerate() {
        if let Some(delim) = multiline_delim {
            if line.contains(delim) {
                multiline_delim = None;
            }
            if in_target_table
                && multiline_delim.is_none()
                && bracket_depth == 0
                && brace_depth == 0
            {
                table_insert_idx = Some(idx + 1);
            }
            continue;
        }
        if bracket_depth > 0 || brace_depth > 0 {
            let (bd, cd, md) = scan_toml_nesting(line, bracket_depth, brace_depth);
            bracket_depth = bd;
            brace_depth = cd;
            multiline_delim = md;
            if in_target_table
                && multiline_delim.is_none()
                && bracket_depth == 0
                && brace_depth == 0
            {
                table_insert_idx = Some(idx + 1);
            }
            continue;
        }

        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') {
            let header = strip_toml_comment(trimmed);
            let is_array = header.starts_with("[[");
            let inner = if is_array {
                header.strip_prefix("[[").and_then(|s| s.strip_suffix("]]"))
            } else {
                header.strip_prefix('[').and_then(|s| s.strip_suffix(']'))
            }
            .ok_or_else(|| {
                "complex TOML header near [plugins]; edit config.toml directly".to_string()
            })?;
            let path = parse_toml_key_path(inner).ok_or_else(|| {
                "complex TOML header near [plugins]; edit config.toml directly".to_string()
            })?;
            if is_array
                && (path.as_slice() == ["plugins"]
                    || (path.len() >= 2 && path[0] == "plugins" && path[1] == plugin_id))
            {
                return Err(format!(
                    "[plugins.{}] is an array of tables; edit config.toml directly",
                    format_toml_key(plugin_id)
                ));
            }
            current_table = path;
            if current_table == target_table {
                table_header_count += 1;
                if table_header_count > 1 {
                    return Err(format!(
                        "duplicate [plugins.{}] header; edit config.toml directly",
                        format_toml_key(plugin_id)
                    ));
                }
                in_target_table = true;
                table_insert_idx = Some(idx + 1);
            } else {
                in_target_table = false;
            }
            continue;
        }

        let Some((lhs, rhs)) = line.split_once('=') else {
            return Err("unrecognized line in config.toml; edit it directly".to_string());
        };
        let lhs_path = parse_toml_key_path(lhs)
            .ok_or_else(|| "unrecognized key in config.toml; edit it directly".to_string())?;
        let mut full_path = current_table.clone();
        full_path.extend(lhs_path.iter().cloned());

        if full_path.as_slice() == ["plugins"] || full_path == target_table {
            return Err(format!(
                "[plugins.{}] uses inline or dotted keys; edit config.toml directly",
                format_toml_key(plugin_id)
            ));
        }

        let (bd, cd, md) = scan_toml_nesting(rhs, 0, 0);
        if full_path.len() == 3
            && full_path[0] == "plugins"
            && full_path[1] == plugin_id
            && full_path[2] == "enabled"
        {
            if !in_target_table || lhs_path.as_slice() != ["enabled"] {
                return Err(format!(
                    "[plugins.{}].enabled uses dotted keys; edit config.toml directly",
                    format_toml_key(plugin_id)
                ));
            }
            if bd > 0 || cd > 0 || md.is_some() {
                return Err("'enabled' spans multiple lines; edit config.toml directly".to_string());
            }
            if key_line_idx.is_some() {
                return Err("duplicate key 'enabled'; edit config.toml directly".to_string());
            }
            key_line_idx = Some(idx);
        }

        if in_target_table && bd == 0 && cd == 0 && md.is_none() {
            table_insert_idx = Some(idx + 1);
        }
        bracket_depth = bd;
        brace_depth = cd;
        multiline_delim = md;
    }

    if let Some(idx) = key_line_idx {
        let (content, ending) = &lines[idx];
        let (lhs, rhs) = content
            .split_once('=')
            .ok_or_else(|| "could not update 'enabled'; edit config.toml directly".to_string())?;
        let comment = trailing_toml_comment(rhs)?;
        let eq_space = if lhs.ends_with(' ') || lhs.ends_with('\t') {
            ""
        } else {
            " "
        };
        let ending_owned = ending.clone();
        lines[idx] = (
            format!("{lhs}{eq_space}= {value_literal}{comment}"),
            ending_owned,
        );
    } else if let Some(insert_idx) = table_insert_idx {
        if insert_idx > 0 && lines[insert_idx - 1].1.is_empty() {
            lines[insert_idx - 1].1 = nl.to_string();
        }
        lines.insert(
            insert_idx,
            (format!("enabled = {value_literal}"), nl.to_string()),
        );
    } else {
        if !lines.is_empty() {
            if let Some(last) = lines.last_mut()
                && last.1.is_empty()
            {
                last.1 = nl.to_string();
            }
            if lines.last().is_some_and(|(txt, _)| !txt.trim().is_empty()) {
                lines.push((String::new(), nl.to_string()));
            }
        }
        let header = format!("[plugins.{}]", format_toml_key(plugin_id));
        lines.push((header, nl.to_string()));
        lines.push((format!("enabled = {value_literal}"), nl.to_string()));
    }

    let mut output = String::new();
    for (content, ending) in lines {
        output.push_str(&content);
        output.push_str(&ending);
    }

    let after: toml::Table = toml::from_str(&output)
        .map_err(|_| "generated config.toml failed validation; edit it directly".to_string())?;
    let mut expected = before;
    let plugins_val = expected
        .entry("plugins".to_string())
        .or_insert_with(|| toml::Value::Table(toml::Table::new()));
    let toml::Value::Table(plugins_tbl) = plugins_val else {
        return Err("[plugins] is not a table; edit config.toml directly".to_string());
    };
    let plugin_val = plugins_tbl
        .entry(plugin_id.to_string())
        .or_insert_with(|| toml::Value::Table(toml::Table::new()));
    let toml::Value::Table(plugin_tbl) = plugin_val else {
        return Err(format!(
            "[plugins.{}] is not a table; edit config.toml directly",
            format_toml_key(plugin_id)
        ));
    };
    plugin_tbl.insert("enabled".to_string(), toml::Value::Boolean(enabled));
    if after != expected {
        return Err(format!(
            "refused to apply ambiguous edit to [plugins.{}].enabled",
            format_toml_key(plugin_id)
        ));
    }
    ZealConfig::parse(Path::new("config.toml"), &output).map_err(|err| err.to_string())?;
    Ok(output)
}

/// Removes only `[mcp.servers.<server_name>]` and its subtables using literal TOML keys,
/// preserving comments, line endings, and unrelated tables/servers. Rejects inline-table
/// and dotted-key ambiguity and verifies the parsed `toml::Table` differs only by that
/// server's removal.
pub(crate) fn remove_global_mcp_server(raw: &str, server_name: &str) -> Result<String, String> {
    if server_name.is_empty() {
        return Err("MCP server name must not be empty".to_string());
    }
    let before: toml::Table = toml::from_str(raw)
        .map_err(|_| "config.toml has syntax errors; edit it in Settings -> Config".to_string())?;
    let has_server = before
        .get("mcp")
        .and_then(toml::Value::as_table)
        .and_then(|mcp| mcp.get("servers"))
        .and_then(toml::Value::as_table)
        .is_some_and(|servers| servers.contains_key(server_name));
    if !has_server {
        return Err(format!("global MCP server '{server_name}' does not exist"));
    }

    let nl = if raw.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines = split_toml_lines(raw);
    let mut current_table: Vec<String> = Vec::new();
    let mut saw_mcp_header = false;
    let mut saw_mcp_servers_header = false;
    let mut active_removed_start: Option<usize> = None;
    let mut removed_ranges: Vec<(usize, usize)> = Vec::new();
    let mut multiline_delim: Option<&'static str> = None;
    let mut bracket_depth: i32 = 0;
    let mut brace_depth: i32 = 0;

    for (idx, (line, _)) in lines.iter().enumerate() {
        if let Some(delim) = multiline_delim {
            if line.contains(delim) {
                multiline_delim = None;
            }
            continue;
        }
        if bracket_depth > 0 || brace_depth > 0 {
            let (bd, cd, md) = scan_toml_nesting(line, bracket_depth, brace_depth);
            bracket_depth = bd;
            brace_depth = cd;
            multiline_delim = md;
            continue;
        }

        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') {
            if let Some(start) = active_removed_start.take() {
                removed_ranges.push((start, idx));
            }
            let header = strip_toml_comment(trimmed);
            let is_array = header.starts_with("[[");
            let inner = if is_array {
                header.strip_prefix("[[").and_then(|s| s.strip_suffix("]]"))
            } else {
                header.strip_prefix('[').and_then(|s| s.strip_suffix(']'))
            }
            .ok_or_else(|| {
                "complex TOML header near [mcp.servers]; edit config.toml directly".to_string()
            })?;
            let path = parse_toml_key_path(inner).ok_or_else(|| {
                "complex TOML header near [mcp.servers]; edit config.toml directly".to_string()
            })?;
            let is_target_or_sub = path.len() >= 3
                && path[0] == "mcp"
                && path[1] == "servers"
                && path[2] == server_name;
            if is_array
                && (path.as_slice() == ["mcp"]
                    || path.as_slice() == ["mcp", "servers"]
                    || is_target_or_sub)
            {
                return Err(format!(
                    "[mcp.servers.{}] uses an array of tables; edit config.toml directly",
                    format_toml_key(server_name)
                ));
            }
            if path.as_slice() == ["mcp"] {
                saw_mcp_header = true;
            } else if path.as_slice() == ["mcp", "servers"] {
                saw_mcp_servers_header = true;
            } else if is_target_or_sub {
                active_removed_start = Some(idx);
            }
            current_table = path;
            continue;
        }

        let Some((lhs, rhs)) = line.split_once('=') else {
            return Err("unrecognized line in config.toml; edit it directly".to_string());
        };
        let lhs_path = parse_toml_key_path(lhs)
            .ok_or_else(|| "unrecognized key in config.toml; edit it directly".to_string())?;
        if active_removed_start.is_none() {
            let mut full_path = current_table.clone();
            full_path.extend(lhs_path.iter().cloned());
            let overlaps_target = full_path.as_slice() == ["mcp"]
                || full_path.as_slice() == ["mcp", "servers"]
                || (full_path.len() >= 3
                    && full_path[0] == "mcp"
                    && full_path[1] == "servers"
                    && full_path[2] == server_name);
            if overlaps_target {
                return Err(format!(
                    "[mcp.servers.{}] uses inline or dotted keys; edit config.toml directly",
                    format_toml_key(server_name)
                ));
            }
        }

        let (bd, cd, md) = scan_toml_nesting(rhs, 0, 0);
        bracket_depth = bd;
        brace_depth = cd;
        multiline_delim = md;
    }

    if let Some(start) = active_removed_start.take() {
        removed_ranges.push((start, lines.len()));
    }
    if removed_ranges.is_empty() {
        return Err(format!(
            "[mcp.servers.{}] uses inline or dotted keys; edit config.toml directly",
            format_toml_key(server_name)
        ));
    }

    for (mut start, mut end) in removed_ranges.into_iter().rev() {
        if end == lines.len() {
            while start > 0 && lines[start - 1].0.trim().is_empty() {
                start -= 1;
            }
            lines.drain(start..end);
        } else {
            while end > start + 1 && lines[end - 1].0.trim().is_empty() {
                end -= 1;
            }
            lines.drain(start..end);
            if start > 0
                && start < lines.len()
                && !lines[start - 1].0.trim().is_empty()
                && !lines[start].0.trim().is_empty()
            {
                lines.insert(start, (String::new(), nl.to_string()));
            }
        }
    }

    let mut output = String::new();
    for (content, ending) in lines {
        output.push_str(&content);
        output.push_str(&ending);
    }

    let after: toml::Table = toml::from_str(&output)
        .map_err(|_| "generated config.toml failed validation; edit it directly".to_string())?;
    let mut expected = before;
    if let Some(toml::Value::Table(mcp)) = expected.get_mut("mcp") {
        let drop_servers = if let Some(toml::Value::Table(servers)) = mcp.get_mut("servers") {
            servers.remove(server_name);
            servers.is_empty() && !saw_mcp_servers_header
        } else {
            false
        };
        if drop_servers {
            mcp.remove("servers");
        }
        if mcp.is_empty() && !saw_mcp_header {
            expected.remove("mcp");
        }
    }
    if after != expected {
        return Err(format!(
            "refused to apply ambiguous removal of [mcp.servers.{}]",
            format_toml_key(server_name)
        ));
    }
    ZealConfig::parse(Path::new("config.toml"), &output).map_err(|err| err.to_string())?;
    Ok(output)
}

fn format_toml_key(key: &str) -> String {
    if !key.is_empty()
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        key.to_string()
    } else {
        toml::Value::String(key.to_string()).to_string()
    }
}

fn parse_toml_key_path(key: &str) -> Option<Vec<String>> {
    let key = key.trim();
    if key.is_empty() {
        return None;
    }
    let wrapped = format!("[{key}]\n");
    let mut table: toml::Table = toml::from_str(&wrapped).ok()?;
    let mut path = Vec::new();
    loop {
        if table.len() != 1 {
            return None;
        }
        let (k, v) = table.into_iter().next()?;
        path.push(k);
        match v {
            toml::Value::Table(next) if !next.is_empty() => table = next,
            toml::Value::Table(_) => return Some(path),
            _ => return None,
        }
    }
}

fn split_toml_lines(raw: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let bytes = raw.as_bytes();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            if i > start && bytes[i - 1] == b'\r' {
                out.push((raw[start..i - 1].to_string(), "\r\n".to_string()));
            } else {
                out.push((raw[start..i].to_string(), "\n".to_string()));
            }
            start = i + 1;
        }
        i += 1;
    }
    if start < raw.len() {
        out.push((raw[start..].to_string(), String::new()));
    }
    out
}

fn strip_toml_comment(trimmed: &str) -> &str {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for (idx, ch) in trimmed.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_double => escaped = true,
            '"' if !in_single => in_double = !in_double,
            '\'' if !in_double => in_single = !in_single,
            '#' if !in_double && !in_single => return trimmed[..idx].trim_end(),
            _ => {}
        }
    }
    trimmed
}

fn trailing_toml_comment(rhs: &str) -> Result<&str, String> {
    let trimmed = rhs.trim_start();
    if trimmed.starts_with("\"\"\"") || trimmed.starts_with("'''") {
        return Err("multi-line string value; edit config.toml directly".to_string());
    }
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    let mut brackets = 0i32;
    let mut braces = 0i32;
    for (idx, ch) in rhs.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_double => escaped = true,
            '"' if !in_single => in_double = !in_double,
            '\'' if !in_double => in_single = !in_single,
            '[' if !in_double && !in_single => brackets += 1,
            ']' if !in_double && !in_single => brackets -= 1,
            '{' if !in_double && !in_single => braces += 1,
            '}' if !in_double && !in_single => braces -= 1,
            '#' if !in_double && !in_single => {
                let ws_start = rhs[..idx].trim_end_matches([' ', '\t']).len();
                return Ok(&rhs[ws_start..]);
            }
            _ => {}
        }
    }
    if brackets != 0 || braces != 0 {
        return Err("unclosed bracket or brace; edit config.toml directly".to_string());
    }
    Ok("")
}

fn scan_toml_nesting(
    line: &str,
    mut brackets: i32,
    mut braces: i32,
) -> (i32, i32, Option<&'static str>) {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if !in_double && !in_single {
            if b == b'#' {
                break;
            }
            if bytes[i..].starts_with(b"\"\"\"") {
                if let Some(end) = bytes[i + 3..].windows(3).position(|w| w == b"\"\"\"") {
                    i += 6 + end;
                    continue;
                }
                return (brackets, braces, Some("\"\"\""));
            }
            if bytes[i..].starts_with(b"'''") {
                if let Some(end) = bytes[i + 3..].windows(3).position(|w| w == b"'''") {
                    i += 6 + end;
                    continue;
                }
                return (brackets, braces, Some("'''"));
            }
        }
        match b {
            b'\\' if in_double => escaped = true,
            b'"' if !in_single => in_double = !in_double,
            b'\'' if !in_double => in_single = !in_single,
            b'[' if !in_double && !in_single => brackets += 1,
            b']' if !in_double && !in_single => brackets -= 1,
            b'{' if !in_double && !in_single => braces += 1,
            b'}' if !in_double && !in_single => braces -= 1,
            _ => {}
        }
        i += 1;
    }
    (brackets, braces, None)
}
