//! Authoritative permission broker, canonical path checks, and secret redaction.

use crate::config::PermissionsConfig;
use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use zeal_protocol::AutonomyMode;
use zeal_workspace::matches_protected_glob;

/// Broad action category used by [`PermissionBroker`] when evaluating a tool call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ToolActionKind {
    Read,
    Search,
    Edit,
    Shell,
    External,
}

impl ToolActionKind {
    /// Name used in the `tools` filter of hooks.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Search => "search",
            Self::Edit => "edit",
            Self::Shell => "shell",
            Self::External => "external",
        }
    }
}

/// Normalized tool call evaluated by [`PermissionBroker`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolPermissionRequest {
    pub session_id: String,
    pub agent_id: Option<String>,
    pub backend: String,
    pub tool_name: String,
    pub action: ToolActionKind,
    pub target_paths: Vec<PathBuf>,
    pub command: Option<String>,
    pub raw_args_json: String,
}

/// Outcome returned by [`PermissionBroker::evaluate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrokerVerdict {
    Allow {
        rule_matched: String,
    },
    Deny {
        reason: String,
        rule_matched: String,
    },
    Ask {
        summary: String,
        detail: String,
        rule_matched: String,
    },
}

/// Restrictions a trusted project configuration adds to the user's policy.
///
/// Every field can only make a verdict stricter (D19).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PolicyOverlay {
    /// Highest autonomy mode allowed in this workspace.
    pub max_mode: Option<AutonomyMode>,
    /// If set, a command is auto-allowed only if this list matches too.
    pub shell_allowlist: Option<Vec<String>>,
    pub shell_denylist: Vec<String>,
    pub extra_protected_globs: Vec<String>,
}

impl PolicyOverlay {
    /// Overlay used while a workspace's project configuration is not trusted.
    #[must_use]
    pub fn read_only() -> Self {
        Self {
            max_mode: Some(AutonomyMode::Plan),
            ..Self::default()
        }
    }

    /// Returns `mode`, lowered to the overlay's ceiling if it is above it.
    #[must_use]
    pub fn clamp(&self, mode: AutonomyMode) -> AutonomyMode {
        match self.max_mode {
            Some(max) if autonomy_rank(max) < autonomy_rank(mode) => max,
            _ => mode,
        }
    }
}

const fn autonomy_rank(mode: AutonomyMode) -> u8 {
    match mode {
        AutonomyMode::Plan => 0,
        AutonomyMode::Supervised => 1,
        AutonomyMode::AutoWorkspace => 2,
        AutonomyMode::Yolo => 3,
    }
}

/// Immutable control paths inside a workspace that may never be auto-written.
const CONTROL_DIR_NAMES: &[&str] = &[".git", ".zeal", ".claude", ".codex", ".agents"];
const CONTROL_FILE_NAMES: &[&str] = &[".mcp.json"];

/// Shell chaining, subshell, and redirection operators that disqualify a command
/// from prefix-based auto-approval in `AutoWorkspace` mode.
const SHELL_CHAIN_OPERATORS: &[&str] =
    &["&&", "||", "&", ";", "|", "$(", "`", ">", "<", "\n", "\r"];

/// Dangerous flags or protected names that disqualify a shell command from
/// prefix-based auto-approval in `AutoWorkspace` mode.
const SHELL_UNSAFE_ALLOWLIST_TOKENS: &[&str] = &[
    "--output",
    "--no-index",
    "--ext-diff",
    "--exec",
    "--manifest-path",
    "--config",
    ".env",
    ".git",
    ".zeal",
    ".ssh",
    ".aws",
    ".claude",
    ".codex",
    ".agents",
    ".mcp.json",
];

/// Authoritative permission broker shared across sessions.
pub struct PermissionBroker {
    config: PermissionsConfig,
    state_dir: PathBuf,
    home_dir: Option<PathBuf>,
    session_grants: Mutex<HashSet<(String, String, ToolActionKind)>>,
}

impl PermissionBroker {
    /// Creates a new [`PermissionBroker`] using `config` and the Zeal `state_dir`.
    #[must_use]
    pub fn new(config: PermissionsConfig, state_dir: PathBuf) -> Self {
        Self {
            config,
            state_dir,
            home_dir: dirs::home_dir(),
            session_grants: Mutex::new(HashSet::new()),
        }
    }

    /// Grants a session-scoped allow rule for `(session_id, tool_name, action)`.
    ///
    /// Session grants never override hard-protected control or secret paths,
    /// workspace escapes, or the shell denylist.
    pub fn grant_session_allow(&self, session_id: &str, tool_name: &str, action: ToolActionKind) {
        if tool_name.eq_ignore_ascii_case("skill") {
            return;
        }
        if let Ok(mut grants) = self.session_grants.lock() {
            grants.insert((session_id.to_string(), tool_name.to_string(), action));
        }
    }

    /// Returns the user's protected globs followed by those of `overlay`.
    pub fn protected_globs<'a>(
        &'a self,
        overlay: &'a PolicyOverlay,
    ) -> impl Iterator<Item = &'a String> {
        self.config
            .extra_protected_globs
            .iter()
            .chain(&overlay.extra_protected_globs)
    }

    /// Clears all session-scoped allow grants for `session_id`.
    pub fn clear_session_grants(&self, session_id: &str) {
        if let Ok(mut grants) = self.session_grants.lock() {
            grants.retain(|(sid, _, _)| sid != session_id);
        }
    }

    /// Evaluates `req` under `mode` and `workspace_root`.
    #[must_use]
    pub fn evaluate(
        &self,
        mode: AutonomyMode,
        workspace_root: &Path,
        req: &ToolPermissionRequest,
    ) -> BrokerVerdict {
        self.evaluate_with_overlay(mode, workspace_root, req, &PolicyOverlay::default())
    }

    /// Evaluates `req` under the user's policy tightened by `overlay`.
    #[must_use]
    pub fn evaluate_with_overlay(
        &self,
        mode: AutonomyMode,
        workspace_root: &Path,
        req: &ToolPermissionRequest,
        overlay: &PolicyOverlay,
    ) -> BrokerVerdict {
        let mode = overlay.clamp(mode);
        let canonical_ws = canonicalize_with_ancestors(workspace_root);
        let canonical_state = canonicalize_with_ancestors(&self.state_dir);

        // 1. Check hard shell denylist before everything else.
        if req.action == ToolActionKind::Shell
            && let Some(cmd) = req.command.as_deref()
            && let Some(pattern) = self.match_shell_denylist(cmd, overlay)
        {
            return BrokerVerdict::Deny {
                reason: format!("command matched shell denylist pattern '{pattern}'"),
                rule_matched: format!("shell_denylist:{pattern}"),
            };
        }

        // 1b. Enforce read-only Plan mode denials before control-path/escape asks
        // and before any session-scoped allow grants.
        if mode == AutonomyMode::Plan
            && matches!(req.action, ToolActionKind::Edit | ToolActionKind::Shell)
        {
            return BrokerVerdict::Deny {
                reason: format!("{} is disabled in Plan mode", req.tool_name),
                rule_matched: "plan:read_only".to_string(),
            };
        }

        // 2. Check all target paths against secret globs, control paths, and workspace bounds.
        let mut outside_workspace = false;
        for raw_path in &req.target_paths {
            let candidate = if raw_path.is_absolute() {
                raw_path.clone()
            } else {
                canonical_ws.join(raw_path)
            };
            let canonical_target = canonicalize_with_ancestors(&candidate);

            if self.is_hard_protected_secret(
                &canonical_target,
                &canonical_ws,
                &canonical_state,
                overlay,
            ) {
                return BrokerVerdict::Ask {
                    summary: format!("{} protected path {}", req.tool_name, raw_path.display()),
                    detail: redact_secrets(&req.raw_args_json),
                    rule_matched: "protected_secret_path".to_string(),
                };
            }

            if is_strict_control_path(&canonical_target, &canonical_ws)
                && matches!(req.action, ToolActionKind::Read | ToolActionKind::Search)
            {
                return BrokerVerdict::Ask {
                    summary: format!(
                        "{} protected control path {}",
                        req.tool_name,
                        raw_path.display()
                    ),
                    detail: redact_secrets(&req.raw_args_json),
                    rule_matched: "protected_control_path".to_string(),
                };
            }

            if is_control_path(&canonical_target, &canonical_ws)
                && matches!(req.action, ToolActionKind::Edit | ToolActionKind::Shell)
            {
                return BrokerVerdict::Ask {
                    summary: format!("Modify control path {}", raw_path.display()),
                    detail: redact_secrets(&req.raw_args_json),
                    rule_matched: "protected_control_path".to_string(),
                };
            }

            if !path_starts_with(&canonical_target, &canonical_ws) {
                outside_workspace = true;
            }
        }

        if outside_workspace {
            let target_list = req
                .target_paths
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            return BrokerVerdict::Ask {
                summary: format!("{} outside workspace: {target_list}", req.tool_name),
                detail: redact_secrets(&req.raw_args_json),
                rule_matched: "workspace_escape".to_string(),
            };
        }

        // Fail closed when an Edit call carries no target paths (unknown target
        // could be a protected path or outside the workspace), even with a session grant.
        if req.action == ToolActionKind::Edit
            && req.target_paths.is_empty()
            && mode != AutonomyMode::Yolo
        {
            return BrokerVerdict::Ask {
                summary: self.default_summary(req),
                detail: redact_secrets(&req.raw_args_json),
                rule_matched: "edit_unknown_target".to_string(),
            };
        }

        // Skills may carry pre-approved tools that execute without asking again (§4.7).
        if req.tool_name.eq_ignore_ascii_case("skill") {
            return BrokerVerdict::Ask {
                summary: format!(
                    "Run {} (the skill may run its pre-approved tools without asking again)",
                    req.tool_name
                ),
                detail: redact_secrets(&req.raw_args_json),
                rule_matched: "skill_requires_approval".to_string(),
            };
        }

        // 3. Session-scoped grants (already past denylist, secret, control, and escape checks).
        if self.has_session_grant(&req.session_id, &req.tool_name, req.action) {
            return BrokerVerdict::Allow {
                rule_matched: format!("session_allow:{}", req.tool_name),
            };
        }

        // 4. Autonomy mode matrix (§8.1).
        match mode {
            AutonomyMode::Plan => match req.action {
                ToolActionKind::Read | ToolActionKind::Search => BrokerVerdict::Allow {
                    rule_matched: "plan:read_search".to_string(),
                },
                ToolActionKind::Edit | ToolActionKind::Shell => BrokerVerdict::Deny {
                    reason: format!("{} is disabled in Plan mode", req.tool_name),
                    rule_matched: "plan:read_only".to_string(),
                },
                ToolActionKind::External => BrokerVerdict::Ask {
                    summary: self.default_summary(req),
                    detail: redact_secrets(&req.raw_args_json),
                    rule_matched: "plan:external".to_string(),
                },
            },
            AutonomyMode::Supervised => match req.action {
                ToolActionKind::Read | ToolActionKind::Search => BrokerVerdict::Allow {
                    rule_matched: "supervised:read_search".to_string(),
                },
                ToolActionKind::Edit | ToolActionKind::Shell | ToolActionKind::External => {
                    BrokerVerdict::Ask {
                        summary: self.default_summary(req),
                        detail: redact_secrets(&req.raw_args_json),
                        rule_matched: "supervised:ask".to_string(),
                    }
                }
            },
            AutonomyMode::AutoWorkspace => match req.action {
                ToolActionKind::Read | ToolActionKind::Search => BrokerVerdict::Allow {
                    rule_matched: "auto_workspace:read_search".to_string(),
                },
                ToolActionKind::Edit => BrokerVerdict::Allow {
                    rule_matched: "auto_workspace:edit".to_string(),
                },
                ToolActionKind::Shell => {
                    if let Some(cmd) = req.command.as_deref()
                        && let Some(prefix) = self.match_safe_shell_allowlist(cmd)
                        && overlay
                            .shell_allowlist
                            .as_deref()
                            .is_none_or(|list| match_command_prefix(list, cmd).is_some())
                    {
                        BrokerVerdict::Allow {
                            rule_matched: format!("shell_allowlist:{prefix}"),
                        }
                    } else {
                        BrokerVerdict::Ask {
                            summary: self.default_summary(req),
                            detail: redact_secrets(&req.raw_args_json),
                            rule_matched: "auto_workspace:shell_ask".to_string(),
                        }
                    }
                }
                ToolActionKind::External => BrokerVerdict::Ask {
                    summary: self.default_summary(req),
                    detail: redact_secrets(&req.raw_args_json),
                    rule_matched: "auto_workspace:external".to_string(),
                },
            },
            AutonomyMode::Yolo => BrokerVerdict::Allow {
                rule_matched: "yolo:allow".to_string(),
            },
        }
    }

    /// Maps any tool invocation (Native, Claude Code, or Codex) into Zeal's
    /// action kind, target paths, and shell command.
    #[must_use]
    pub fn classify_tool(
        tool_name: &str,
        input: &serde_json::Value,
        workspace_root: &Path,
    ) -> (ToolActionKind, Vec<PathBuf>, Option<String>) {
        let mut paths = Vec::new();
        for key in ["file_path", "path", "notebook_path", "cwd"] {
            if let Some(val) = input.get(key).and_then(serde_json::Value::as_str)
                && !val.is_empty()
            {
                push_resolved_path(&mut paths, val, workspace_root);
            }
        }
        if let Some(arr) = input.get("paths").and_then(serde_json::Value::as_array) {
            for item in arr {
                if let Some(val) = item.as_str()
                    && !val.is_empty()
                {
                    push_resolved_path(&mut paths, val, workspace_root);
                }
            }
        }
        if let Some(changes) = input.get("changes").and_then(serde_json::Value::as_array) {
            for item in changes {
                if let Some(val) = item.get("path").and_then(serde_json::Value::as_str)
                    && !val.is_empty()
                {
                    push_resolved_path(&mut paths, val, workspace_root);
                }
            }
        }

        let command = input
            .get("command")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string);

        let action = match tool_name {
            "Read" | "LS" | "View" | "read_file" | "load_skill" => ToolActionKind::Read,
            "Glob" | "Grep" | "search_files" | "list_files" => ToolActionKind::Search,
            "Edit" | "Write" | "MultiEdit" | "NotebookEdit" | "edit_file" | "write_file" => {
                ToolActionKind::Edit
            }
            "Bash" | "Shell" | "PowerShell" | "Monitor" | "run_shell" => ToolActionKind::Shell,
            _ if command.is_some() => ToolActionKind::Shell,
            _ => ToolActionKind::External,
        };

        (action, paths, command)
    }

    /// Maps a Claude Code tool invocation into Zeal's action kind, target paths, and shell command.
    #[must_use]
    pub fn classify_claude_tool(
        tool_name: &str,
        input: &serde_json::Value,
        workspace_root: &Path,
    ) -> (ToolActionKind, Vec<PathBuf>, Option<String>) {
        Self::classify_tool(tool_name, input, workspace_root)
    }

    fn has_session_grant(&self, session_id: &str, tool_name: &str, action: ToolActionKind) -> bool {
        self.session_grants
            .lock()
            .map(|grants| grants.contains(&(session_id.to_string(), tool_name.to_string(), action)))
            .unwrap_or(false)
    }

    fn default_summary(&self, req: &ToolPermissionRequest) -> String {
        if let Some(cmd) = req.command.as_deref() {
            let trimmed = cmd.trim();
            let short: String = trimmed.chars().take(80).collect();
            format!("Run {}: {}", req.tool_name, redact_secrets(&short))
        } else if let Some(first) = req.target_paths.first() {
            format!("{} {}", req.tool_name, first.display())
        } else {
            format!("Invoke {}", req.tool_name)
        }
    }

    fn match_shell_denylist<'a>(
        &'a self,
        command: &str,
        overlay: &'a PolicyOverlay,
    ) -> Option<&'a str> {
        let normalized = command.to_ascii_lowercase();
        self.config
            .shell_denylist
            .iter()
            .chain(&overlay.shell_denylist)
            .map(String::as_str)
            .find(|pat| {
                let p = pat.trim().to_ascii_lowercase();
                !p.is_empty() && normalized.contains(&p)
            })
    }

    fn match_safe_shell_allowlist<'a>(&'a self, command: &str) -> Option<&'a str> {
        let trimmed = command.trim();
        if trimmed.is_empty() || SHELL_CHAIN_OPERATORS.iter().any(|op| trimmed.contains(op)) {
            return None;
        }
        let lower = trimmed.to_ascii_lowercase();
        if SHELL_UNSAFE_ALLOWLIST_TOKENS
            .iter()
            .any(|tok| lower.contains(tok))
        {
            return None;
        }
        if lower
            .split_whitespace()
            .any(|arg| arg == "-o" || arg == "-c")
        {
            return None;
        }
        match_command_prefix(&self.config.shell_allowlist, trimmed)
    }

    fn is_hard_protected_secret(
        &self,
        canonical_target: &Path,
        canonical_ws: &Path,
        canonical_state: &Path,
        overlay: &PolicyOverlay,
    ) -> bool {
        if path_starts_with(canonical_target, canonical_state) {
            return true;
        }

        if let Some(home) = &self.home_dir {
            let canonical_home = canonicalize_with_ancestors(home);
            if path_starts_with(canonical_target, &canonical_home.join(".ssh"))
                || path_starts_with(canonical_target, &canonical_home.join(".aws"))
            {
                return true;
            }
        }

        if let Some(name) = canonical_target.file_name().and_then(|n| n.to_str()) {
            let lower = normalize_windows_filename(name);
            if lower == ".env"
                || lower.starts_with(".env.")
                || lower.ends_with(".pem")
                || lower.ends_with(".key")
            {
                return true;
            }
        }

        let rel = strip_path_prefix(canonical_target, canonical_ws)
            .as_deref()
            .map(path_to_posix_lower)
            .unwrap_or_else(|| path_to_posix_lower(canonical_target));
        self.protected_globs(overlay)
            .any(|glob| matches_protected_glob(glob, &rel))
    }
}

/// Finds the entry of `prefixes` that equals `command` or is followed by whitespace in it.
fn match_command_prefix<'a>(prefixes: &'a [String], command: &str) -> Option<&'a str> {
    let command = command.trim();
    prefixes.iter().map(String::as_str).find(|prefix| {
        let p = prefix.trim();
        !p.is_empty()
            && command
                .strip_prefix(p)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
    })
}

fn is_strict_control_path(canonical_target: &Path, canonical_ws: &Path) -> bool {
    let Some(rel) = strip_path_prefix(canonical_target, canonical_ws) else {
        return false;
    };
    for comp in rel.components() {
        if let Component::Normal(name) = comp {
            let lower = normalize_windows_filename(&name.to_string_lossy());
            if lower == ".git" || lower == ".zeal" {
                return true;
            }
        }
    }
    false
}

fn is_control_path(canonical_target: &Path, canonical_ws: &Path) -> bool {
    let Some(rel) = strip_path_prefix(canonical_target, canonical_ws) else {
        return false;
    };
    for comp in rel.components() {
        if let Component::Normal(name) = comp {
            let lower = normalize_windows_filename(&name.to_string_lossy());
            if CONTROL_DIR_NAMES.contains(&lower.as_str())
                || CONTROL_FILE_NAMES.contains(&lower.as_str())
            {
                return true;
            }
        }
    }
    false
}

fn push_resolved_path(paths: &mut Vec<PathBuf>, val: &str, workspace_root: &Path) {
    let p = expand_tilde(val).unwrap_or_else(|| PathBuf::from(val));
    let resolved = if p.is_absolute() {
        p
    } else {
        workspace_root.join(p)
    };
    if !paths.contains(&resolved) {
        paths.push(resolved);
    }
}

fn expand_tilde(raw: &str) -> Option<PathBuf> {
    if raw == "~" {
        return dirs::home_dir();
    }
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix(r"~\")) {
        return dirs::home_dir().map(|h| h.join(rest));
    }
    None
}

fn normalize_windows_filename(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    #[cfg(windows)]
    {
        lower.trim_end_matches(['.', ' ']).to_string()
    }
    #[cfg(not(windows))]
    {
        lower
    }
}

/// Canonicalizes `path` by walking components incrementally, resolving symlinks
/// (including dangling symlinks up to a bounded depth) *before* collapsing `..`,
/// and normalizing Windows `\\?\` extended prefixes.
#[must_use]
pub fn canonicalize_with_ancestors(path: &Path) -> PathBuf {
    let resolved = resolve_incremental(path, 0);
    strip_windows_verbatim_prefix(resolved)
}

const MAX_SYMLINK_DEPTH: u8 = 16;

fn resolve_incremental(path: &Path, depth: u8) -> PathBuf {
    if let Ok(resolved) = std::fs::canonicalize(path) {
        return strip_windows_verbatim_prefix(resolved);
    }

    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(name) => {
                out.push(name);
                if let Ok(resolved) = std::fs::canonicalize(&out) {
                    out = strip_windows_verbatim_prefix(resolved);
                } else if depth < MAX_SYMLINK_DEPTH
                    && let Ok(target) = std::fs::read_link(&out)
                {
                    let joined = if target.is_absolute() {
                        target
                    } else if let Some(parent) = out.parent() {
                        parent.join(target)
                    } else {
                        target
                    };
                    out = resolve_incremental(&joined, depth + 1);
                }
            }
            other => out.push(other.as_os_str()),
        }
    }

    if let Ok(resolved) = std::fs::canonicalize(&out) {
        strip_windows_verbatim_prefix(resolved)
    } else {
        strip_windows_verbatim_prefix(out)
    }
}

pub(crate) fn strip_windows_verbatim_prefix(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        PathBuf::from(zeal_agents::codex::strip_windows_verbatim_prefix(
            &path.to_string_lossy(),
        ))
    }
    #[cfg(not(windows))]
    {
        path
    }
}

fn path_to_posix_lower(path: &Path) -> String {
    path.to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase()
}

fn path_starts_with(path: &Path, base: &Path) -> bool {
    strip_path_prefix(path, base).is_some()
}

fn strip_path_prefix(path: &Path, base: &Path) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        let p_comps: Vec<_> = path.components().collect();
        let b_comps: Vec<_> = base.components().collect();
        if p_comps.len() < b_comps.len() {
            return None;
        }
        for (pc, bc) in p_comps.iter().zip(b_comps.iter()) {
            let ps = pc.as_os_str().to_string_lossy().to_ascii_lowercase();
            let bs = bc.as_os_str().to_string_lossy().to_ascii_lowercase();
            if ps != bs {
                return None;
            }
        }
        let mut rel = PathBuf::new();
        for pc in &p_comps[b_comps.len()..] {
            rel.push(pc.as_os_str());
        }
        Some(rel)
    }
    #[cfg(not(windows))]
    {
        path.strip_prefix(base).ok().map(Path::to_path_buf)
    }
}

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
