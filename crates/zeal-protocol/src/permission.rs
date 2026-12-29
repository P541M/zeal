//! Shared permission-request metadata, sanitization, and lossless display formatting.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;

fn default_true() -> bool {
    true
}

/// Structured metadata attached to [`crate::ServerEvent::PermissionRequested`] so clients
/// can present the full command, target paths, and approval scope without guessing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionRequestDetails {
    /// Full shell command being executed, if applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// All resolved or named target paths touched by the request (never truncated).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    /// Whether `PermissionScope::Session` is permitted for this request.
    #[serde(default = "default_true")]
    pub allow_session: bool,
    /// Human-readable description of what approving for the session will cover.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_scope: Option<String>,
    /// Policy rule identifier that triggered this prompt (e.g. `workspace_escape`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
}

/// Lossless, sanitized representation of a permission request ready for TUI and GUI rendering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionView {
    /// Server badge for MCP tools, rendered before the tool name so it is never pushed off screen.
    pub mcp_badge: Option<String>,
    /// Escaped tool name.
    pub tool_label: String,
    /// Escaped summary lines.
    pub summary_lines: Vec<String>,
    /// Explicit descriptions of one-time and session approval scopes.
    pub scope_lines: Vec<String>,
    /// Elevated-risk warning derived from the triggering policy rule, if any.
    pub warning: Option<String>,
    /// All target paths, escaped and never truncated.
    pub paths: Vec<String>,
    /// Full command split into escaped lines (preserving real line breaks).
    pub command_lines: Vec<String>,
    /// All remaining arguments or plain detail text, split into escaped lines.
    pub argument_lines: Vec<String>,
    /// Whether session-wide approval is allowed for this request.
    pub allows_session: bool,
}

/// Makes every character of untrusted text visible: tabs become four spaces, while control,
/// invisible, and text-direction override characters appear as `\u{…}` so a payload cannot
/// spoof terminal or desktop output.
#[must_use]
pub fn escape_untrusted(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        let hidden = matches!(
            c,
            '\u{ad}'
                | '\u{61c}'
                | '\u{180e}'
                | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}'
                | '\u{fe00}'..='\u{fe0f}'
                | '\u{feff}'
                | '\u{e0000}'..='\u{e0fff}'
        );
        if c == '\t' {
            out.push_str("    ");
        } else if hidden || c.is_control() {
            out.extend(c.escape_unicode());
        } else {
            out.push(c);
        }
    }
    out
}

/// Splits text on `\n`, strips a single trailing `\r` (CRLF) per line, and escapes each line
/// with [`escape_untrusted`]. Interior or bare `\r` characters remain and are escaped as `\u{d}`.
#[must_use]
pub fn split_and_escape_lines(text: &str) -> Vec<String> {
    text.split('\n')
        .map(|line| {
            let line = line.strip_suffix('\r').unwrap_or(line);
            escape_untrusted(line)
        })
        .collect()
}

/// Extracts `(server_name, is_project_server)` from an MCP tool name (`mcp__<server>__<tool>`).
#[must_use]
pub fn mcp_server_info(tool_name: &str) -> Option<(&str, bool)> {
    let rest = tool_name.strip_prefix("mcp__")?;
    let (server, _tool) = rest.split_once("__")?;
    if server.is_empty() {
        return None;
    }
    let is_project = server.to_ascii_lowercase().starts_with("project-");
    Some((server, is_project))
}

/// Returns whether a permission request may be approved with [`crate::PermissionScope::Session`].
#[must_use]
pub fn allows_session_approval(
    tool_name: &str,
    details: Option<&PermissionRequestDetails>,
) -> bool {
    if tool_name == "save_memory" || tool_name.eq_ignore_ascii_case("skill") {
        return false;
    }
    details.is_none_or(|d| d.allow_session)
}

/// Builds a lossless, sanitized [`PermissionView`] from a `PermissionRequested` payload.
#[must_use]
pub fn build_permission_view(
    tool_name: &str,
    summary: &str,
    detail: &str,
    details: Option<&PermissionRequestDetails>,
) -> PermissionView {
    let mcp_badge = mcp_server_info(tool_name).map(|(server, is_project)| {
        let escaped = escape_untrusted(server);
        if is_project {
            format!("[server: {escaped}, project server]")
        } else {
            format!("[server: {escaped}]")
        }
    });
    let tool_label = escape_untrusted(tool_name);
    let summary_lines = split_and_escape_lines(summary);
    let allows_session = allows_session_approval(tool_name, details);

    let mut scope_lines = vec!["Once: Allow this single request only.".to_string()];
    if allows_session {
        if let Some(scope) = details
            .and_then(|d| d.session_scope.as_deref())
            .filter(|s| !s.trim().is_empty())
        {
            let mut lines = split_and_escape_lines(scope);
            if let Some(first) = lines.first_mut() {
                *first = format!("Session: {first}");
            }
            for line in lines.iter_mut().skip(1) {
                *line = format!("  {line}");
            }
            scope_lines.extend(lines);
        } else {
            scope_lines.push(format!(
                "Session: All non-protected {tool_label} calls in this session."
            ));
        }
    } else {
        scope_lines.push("Session: Not available (one-time approval only).".to_string());
    }

    let warning = details
        .and_then(|d| d.rule.as_deref())
        .and_then(rule_warning);

    let parsed_json: Option<Value> = serde_json::from_str(detail).ok();

    let mut paths = Vec::new();
    let mut seen_paths = HashSet::new();
    if let Some(d) = details {
        for p in &d.paths {
            let escaped = escape_untrusted(p);
            if !escaped.is_empty() && seen_paths.insert(escaped.clone()) {
                paths.push(escaped);
            }
        }
    }
    if paths.is_empty()
        && let Some(Value::Object(map)) = &parsed_json
    {
        extract_fallback_paths(map, &mut paths, &mut seen_paths);
    }

    let raw_command: Option<&str> = details
        .and_then(|d| d.command.as_deref())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            parsed_json
                .as_ref()
                .and_then(Value::as_object)
                .and_then(|map| map.get("command"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        });

    let command_lines = raw_command.map(split_and_escape_lines).unwrap_or_default();

    let mut argument_lines = Vec::new();
    if !detail.is_empty() {
        match &parsed_json {
            Some(Value::Object(map)) => {
                for (key, value) in map {
                    if key == "command"
                        && value.as_str().is_some_and(|cmd| raw_command == Some(cmd))
                    {
                        continue;
                    }
                    let escaped_key = escape_untrusted(key);
                    match value {
                        Value::String(s) => {
                            let lines = split_and_escape_lines(s);
                            if lines.len() <= 1 {
                                argument_lines.push(format!(
                                    "{escaped_key}: {}",
                                    lines.first().map(String::as_str).unwrap_or("")
                                ));
                            } else {
                                argument_lines.push(format!("{escaped_key}:"));
                                for line in lines {
                                    argument_lines.push(format!("  {line}"));
                                }
                            }
                        }
                        other => {
                            let pretty = serde_json::to_string_pretty(other)
                                .unwrap_or_else(|_| other.to_string());
                            let lines = split_and_escape_lines(&pretty);
                            if lines.len() <= 1 {
                                argument_lines.push(format!(
                                    "{escaped_key}: {}",
                                    lines.first().map(String::as_str).unwrap_or("")
                                ));
                            } else {
                                argument_lines.push(format!("{escaped_key}:"));
                                for line in lines {
                                    argument_lines.push(format!("  {line}"));
                                }
                            }
                        }
                    }
                }
            }
            _ => {
                if raw_command != Some(detail) {
                    argument_lines = split_and_escape_lines(detail);
                }
            }
        }
    }

    PermissionView {
        mcp_badge,
        tool_label,
        summary_lines,
        scope_lines,
        warning,
        paths,
        command_lines,
        argument_lines,
        allows_session,
    }
}

fn rule_warning(rule: &str) -> Option<String> {
    match rule {
        "protected_secret_path" => Some("Warning: Targets a protected secret path.".to_string()),
        "protected_control_path" => Some("Warning: Targets a protected control path.".to_string()),
        "workspace_escape" => Some("Warning: Targets path(s) outside the workspace.".to_string()),
        "edit_unknown_target" => Some("Warning: Target path could not be verified.".to_string()),
        "mcp:unchecked_arguments" => {
            Some("Warning: MCP arguments could not be statically checked for paths.".to_string())
        }
        "skill_requires_approval" => {
            Some("Warning: Running a skill always requires one-time approval.".to_string())
        }
        r if r.starts_with("checkpoint_failed:") => Some(
            "Warning: Pre-command checkpoint failed; changes cannot be automatically undone."
                .to_string(),
        ),
        _ => None,
    }
}

fn extract_fallback_paths(
    map: &serde_json::Map<String, Value>,
    out: &mut Vec<String>,
    seen: &mut HashSet<String>,
) {
    let mut push = |raw: &str| {
        let escaped = escape_untrusted(raw);
        if !escaped.is_empty() && seen.insert(escaped.clone()) {
            out.push(escaped);
        }
    };
    for key in ["file_path", "path", "notebook_path", "cwd"] {
        if let Some(s) = map.get(key).and_then(Value::as_str) {
            push(s);
        }
    }
    if let Some(arr) = map.get("paths").and_then(Value::as_array) {
        for item in arr {
            if let Some(s) = item.as_str() {
                push(s);
            }
        }
    }
    if let Some(arr) = map.get("changes").and_then(Value::as_array) {
        for item in arr {
            if let Some(s) = item.get("path").and_then(Value::as_str) {
                push(s);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_view_long_shell_command_with_cwd_preserves_all_fields() {
        let cmd = format!("cargo test --workspace && echo {}", "x".repeat(320));
        let detail = serde_json::json!({
            "command": cmd,
            "cwd": "C:\\repo\\sub",
            "timeout_ms": 30000
        })
        .to_string();
        let details = PermissionRequestDetails {
            command: Some(cmd.clone()),
            paths: vec!["C:\\repo\\sub".to_string()],
            allow_session: true,
            session_scope: Some(
                "All non-protected run_command (shell) calls in this session".into(),
            ),
            rule: Some("checkpoint_failed:shell_allowlist".into()),
        };

        let view =
            build_permission_view("run_command", "Run shell command", &detail, Some(&details));
        assert!(view.mcp_badge.is_none());
        assert!(view.allows_session);
        assert_eq!(view.command_lines, vec![cmd]);
        assert_eq!(view.paths, vec!["C:\\repo\\sub"]);
        assert!(
            view.argument_lines
                .iter()
                .any(|l| l.contains("cwd: C:\\repo\\sub"))
        );
        assert!(
            view.argument_lines
                .iter()
                .any(|l| l.contains("timeout_ms: 30000"))
        );
        assert!(
            view.warning
                .as_deref()
                .unwrap_or("")
                .contains("checkpoint failed")
        );
        assert!(
            view.scope_lines
                .iter()
                .any(|l| l.contains("run_command (shell)"))
        );
    }

    #[test]
    fn build_view_multiline_edit_preserves_line_breaks_and_escapes_spoofing() {
        let detail = serde_json::json!({
            "file_path": "src/lib.rs",
            "old_str": "fn a() {\n    let x = 1;\n}",
            "new_str": "fn a() {\r\n    let x = \"\x1b[2J\u{202e}evil\rspoof\";\n}"
        })
        .to_string();

        let view = build_permission_view("edit_file", "Edit src/lib.rs", &detail, None);
        assert_eq!(view.paths, vec!["src/lib.rs"]);
        assert!(view.argument_lines.iter().any(|l| l == "new_str:"));
        assert!(
            view.argument_lines
                .iter()
                .any(|l| l.contains("\\u{1b}[2J\\u{202e}evil\\u{d}spoof"))
        );
        // Real newlines split into separate lines rather than collapsing or escaping \n
        assert!(view.argument_lines.len() >= 8);
    }

    #[test]
    fn build_view_mcp_project_server_and_many_paths_are_unclipped() {
        let paths: Vec<String> = (0..8).map(|i| format!("/outside/file_{i}.txt")).collect();
        let details = PermissionRequestDetails {
            command: None,
            paths: paths.clone(),
            allow_session: true,
            session_scope: Some(
                "All non-protected mcp__project-docs__write calls in this session".into(),
            ),
            rule: Some("workspace_escape".into()),
        };
        let detail = serde_json::json!({
            "targets": paths,
            "nested": { "mode": "overwrite", "force": true }
        })
        .to_string();

        let view = build_permission_view(
            "mcp__project-docs__write",
            "mcp__project-docs__write outside workspace",
            &detail,
            Some(&details),
        );
        assert_eq!(
            view.mcp_badge.as_deref(),
            Some("[server: project-docs, project server]")
        );
        assert_eq!(view.paths.len(), 8);
        assert_eq!(view.paths[7], "/outside/file_7.txt");
        assert!(
            view.warning
                .as_deref()
                .unwrap_or("")
                .contains("outside the workspace")
        );
        assert!(
            view.argument_lines
                .iter()
                .any(|l| l.contains("\"mode\": \"overwrite\""))
        );
    }

    #[test]
    fn allows_session_is_false_for_save_memory_and_skill() {
        assert!(!allows_session_approval("save_memory", None));
        assert!(!allows_session_approval("skill", None));
        assert!(!allows_session_approval("Skill", None));
        let details = PermissionRequestDetails {
            command: None,
            paths: vec![],
            allow_session: false,
            session_scope: None,
            rule: None,
        };
        assert!(!allows_session_approval("run_command", Some(&details)));
        assert!(allows_session_approval("run_command", None));
    }
}
