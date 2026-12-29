//! Authoritative permission broker, canonical path checks, and secret redaction.

use crate::config::{LiveConfig, PermissionsConfig, ZealConfig};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::collections::HashSet;
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::Mutex;
use zeal_browser::url_policy::display_url;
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

/// The browser tools of the native agent. External agents call them with `zeal_` in front.
pub(crate) const BROWSER_TOOLS: [&str; 9] = [
    "browser_open",
    "browser_click",
    "browser_type",
    "browser_scroll",
    "browser_screenshot",
    "browser_dom_snapshot",
    "browser_eval_js",
    "browser_console_logs",
    "browser_network_requests",
];

/// The browser tool that an agent of an external program names, if it is one of the bridge:
/// `zeal_browser_…`, also as the MCP tool `mcp__zeal__zeal_browser_…`. Zeal registers its
/// bridge as the server `zeal`; a tool of another server with such a name is not one.
#[must_use]
pub(crate) fn bridge_browser_tool(tool_name: &str) -> Option<&'static str> {
    let name = match tool_name.strip_prefix("mcp__") {
        Some(rest) => rest.strip_prefix("zeal__")?,
        None => tool_name,
    };
    let name = name.strip_prefix("zeal_")?;
    BROWSER_TOOLS.into_iter().find(|tool| *tool == name)
}

/// Whether `args` has the form of the arguments of a browser tool that carries private text.
/// An agent over ACP names a tool only by its kind, so the form is all there is to see.
fn looks_like_browser_args(args: &Map<String, Value>) -> bool {
    let only = |keys: &[&str]| args.keys().all(|key| keys.contains(&key.as_str()));
    (args.contains_key("ref") && args.contains_key("text") && only(&["ref", "text", "submit"]))
        || (args.contains_key("expression") && only(&["expression"]))
        || (args.contains_key("url") && only(&["url"]))
}

/// Whether the call is known to be one of Zeal's own browser tools.
#[must_use]
pub(crate) fn is_browser_call(backend: &str, tool_name: &str) -> bool {
    if backend == "native" {
        BROWSER_TOOLS.contains(&tool_name)
    } else {
        bridge_browser_tool(tool_name).is_some()
    }
}

/// The arguments of a tool call as they may be asked about, audited and stored. For browser
/// tools, typed text and expressions become their length, and an address loses its query and
/// fragment. Those of other tools stay as they are.
#[must_use]
pub(crate) fn storable_args<'a>(backend: &str, tool_name: &str, raw: &'a str) -> Cow<'a, str> {
    let is_browser = is_browser_call(backend, tool_name);
    let parsed = serde_json::from_str::<Value>(raw).ok();
    let args = parsed.as_ref().and_then(Value::as_object);
    if !is_browser && !(backend == "acp" && args.is_some_and(looks_like_browser_args)) {
        return Cow::Borrowed(raw);
    }
    let mut kept = Map::new();
    for (key, value) in args.into_iter().flatten() {
        let (key, value) = match (key.as_str(), value) {
            ("text" | "expression", Value::String(text)) => (
                format!("{key}_characters"),
                Value::from(text.chars().count()),
            ),
            ("url", Value::String(url)) => (key.clone(), Value::from(display_url(url))),
            ("ref" | "dy" | "text_characters" | "expression_characters", Value::Number(_))
            | ("submit", Value::Bool(_)) => (key.clone(), value.clone()),
            // Named, so that nothing is hidden from whoever approves the call.
            (_, other) => (
                format!("{key}_characters"),
                Value::from(other.to_string().chars().count()),
            ),
        };
        kept.insert(key, value);
    }
    Cow::Owned(Value::Object(kept).to_string())
}

/// What the user must see of a call before it runs, if [`storable_args`] leaves it out.
#[must_use]
pub(crate) fn live_detail(backend: &str, tool_name: &str, input: &Value) -> Option<String> {
    let raw = input.to_string();
    if matches!(storable_args(backend, tool_name, &raw), Cow::Borrowed(_)) {
        return None;
    }
    // Over ACP the call may be of any tool, so all of it is shown.
    if !is_browser_call(backend, tool_name) {
        return Some(raw);
    }
    input
        .get("expression")
        .and_then(Value::as_str)
        .map(|expression| format!("Run in the page:\n{expression}"))
}

/// What a browser call does, as one group of "Allow for session".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BrowserActionKind {
    /// Snapshot, screenshot, scroll and the logs.
    Read,
    Open,
    /// Click and type.
    Act,
    Eval,
}

impl BrowserActionKind {
    const fn group(self) -> &'static str {
        match self {
            Self::Read => "browser_read",
            Self::Open => "browser_open",
            Self::Act => "browser_act",
            Self::Eval => "browser_eval",
        }
    }

    /// The name under which "Allow for session" is kept for `origin`.
    #[must_use]
    pub fn grant_name(self, origin: &str) -> String {
        format!("{}@{origin}", self.group())
    }
}

/// One browser call evaluated by [`PermissionBroker::evaluate_browser`].
#[derive(Debug, Clone, Copy)]
pub struct BrowserAccess<'a> {
    pub session_id: &'a str,
    pub action: BrowserActionKind,
    /// The origin that is opened, or the one of the current page.
    pub origin: &'a str,
    pub local: bool,
    /// In `allowed_origins`, and not in `blocked_origins`.
    pub listed: bool,
    /// Approved for this session, for example because the agent opened it.
    pub opened: bool,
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
    pub mcp_denylist: Vec<String>,
}

/// Returns `true` when `name` refers to an MCP tool (`mcp__<server>__<tool>`).
#[must_use]
pub fn is_mcp_tool(name: &str) -> bool {
    name.starts_with("mcp__")
}

/// Whether an external agent names a tool that Zeal's bridge always offers. Compared by its
/// full name, because the name of another server can also start with `zeal__`.
fn is_builtin_bridge_tool(tool_name: &str) -> bool {
    bridge_browser_tool(tool_name).is_some()
        || tool_name.strip_prefix("mcp__zeal__").is_some_and(|name| {
            crate::bridge::builtin_bridge_tools()
                .iter()
                .any(|tool| tool["name"].as_str() == Some(name))
        })
}

fn is_project_mcp_tool(tool_name: &str) -> bool {
    tool_name.to_ascii_lowercase().starts_with("mcp__project-")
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

pub(crate) fn cap_autonomy_for_caller(mode: AutonomyMode, allow_privileged: bool) -> AutonomyMode {
    if !allow_privileged && autonomy_rank(mode) > autonomy_rank(AutonomyMode::Supervised) {
        AutonomyMode::Supervised
    } else {
        mode
    }
}

/// Immutable control paths inside a workspace that may never be auto-written.
const CONTROL_DIR_NAMES: &[&str] = &[
    ".git",
    ".zeal",
    ".claude",
    ".codex",
    ".agent",
    ".agents",
    ".gemini",
    ".opencode",
];
const CONTROL_FILE_NAMES: &[&str] = &[
    ".mcp.json",
    "opencode.json",
    "opencode.jsonc",
    "bunfig.toml",
];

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
    ".agent",
    ".agents",
    ".gemini",
    ".opencode",
    ".mcp.json",
    "opencode.json",
    "bunfig.toml",
];

/// Authoritative permission broker shared across sessions.
pub struct PermissionBroker {
    config: LiveConfig,
    state_dir: PathBuf,
    home_dir: Option<PathBuf>,
    pub(crate) hooks_dir: std::sync::RwLock<Option<PathBuf>>,
    session_grants: Mutex<HashSet<(String, String, ToolActionKind)>>,
}

impl PermissionBroker {
    /// Creates a new [`PermissionBroker`] using `config` and the Zeal `state_dir`.
    #[must_use]
    pub fn new(config: PermissionsConfig, state_dir: PathBuf) -> Self {
        let config = ZealConfig {
            permissions: config,
            ..ZealConfig::default()
        };
        Self::with_live_config(config.into(), state_dir)
    }

    /// Creates a broker that applies changes of `config` to the next decision.
    #[must_use]
    pub fn with_live_config(config: LiveConfig, state_dir: PathBuf) -> Self {
        Self {
            config,
            state_dir,
            home_dir: dirs::home_dir(),
            hooks_dir: Default::default(),
            session_grants: Mutex::new(HashSet::new()),
        }
    }

    /// Grants a session-scoped allow rule for `(session_id, tool_name, action)`.
    ///
    /// Session grants never override hard-protected control or secret paths,
    /// workspace escapes, or the shell denylist.
    pub fn grant_session_allow(&self, session_id: &str, tool_name: &str, action: ToolActionKind) {
        if tool_name.eq_ignore_ascii_case("skill") || tool_name == "save_memory" {
            return;
        }
        if let Ok(mut grants) = self.session_grants.lock() {
            grants.insert((session_id.to_string(), tool_name.to_string(), action));
        }
    }

    /// Returns the user's protected globs followed by those of `overlay`.
    #[must_use]
    pub fn protected_globs(&self, overlay: &PolicyOverlay) -> Vec<String> {
        let mut globs = self
            .config
            .current()
            .permissions
            .extra_protected_globs
            .clone();
        globs.extend_from_slice(&overlay.extra_protected_globs);
        globs
    }

    /// Clears all session-scoped allow grants for `session_id`.
    pub fn clear_session_grants(&self, session_id: &str) {
        if let Ok(mut grants) = self.session_grants.lock() {
            grants.retain(|(sid, _, _)| sid != session_id);
        }
    }

    /// Ends "Allow session" for every tool whose name starts with `prefix`.
    pub fn revoke_tool_grants(&self, prefix: &str) {
        let lower_prefix = prefix.to_ascii_lowercase();
        if let Ok(mut grants) = self.session_grants.lock() {
            grants.retain(|(_, tool_name, _)| {
                !tool_name.to_ascii_lowercase().starts_with(&lower_prefix)
            });
        }
    }

    /// Decision for the one call behind a plugin mention. Never returns [`BrokerVerdict::Ask`].
    #[must_use]
    pub fn evaluate_mention(
        &self,
        tool_name: &str,
        declared_write: bool,
        overlay: &PolicyOverlay,
    ) -> BrokerVerdict {
        if declared_write {
            return BrokerVerdict::Deny {
                reason: format!(
                    "MCP tool '{tool_name}' is declared as writing or destructive and cannot be invoked by a mention"
                ),
                rule_matched: "mention:declared_write".to_string(),
            };
        }
        if let Some(pattern) = match_mcp_denylist(&self.config.current(), tool_name, overlay) {
            return BrokerVerdict::Deny {
                reason: format!("MCP tool '{tool_name}' matched mcp_denylist pattern '{pattern}'"),
                rule_matched: format!("mcp_denylist:{pattern}"),
            };
        }
        BrokerVerdict::Allow {
            rule_matched: "mention:user_request".to_string(),
        }
    }

    /// Decides about a browser call by its action and origin (Phase 5A §3.3). Addresses that
    /// are refused to everyone never get here.
    #[must_use]
    pub fn evaluate_browser(
        &self,
        mode: AutonomyMode,
        access: &BrowserAccess<'_>,
        overlay: &PolicyOverlay,
    ) -> BrokerVerdict {
        use BrowserActionKind::{Act, Eval, Open, Read};
        let mode = overlay.clamp(mode);
        let approved = access.opened || access.local || access.listed;
        let grant = access.action.grant_name(access.origin);
        let rule = |name: &str| format!("browser:{name}");
        // Plan mode reads local pages, and no grant changes that.
        if mode == AutonomyMode::Plan {
            return if access.action == Read && access.local {
                BrokerVerdict::Allow {
                    rule_matched: rule("plan_local_read"),
                }
            } else {
                BrokerVerdict::Deny {
                    reason: "this browser action is disabled in Plan mode".to_string(),
                    rule_matched: rule("plan"),
                }
            };
        }
        if self.has_session_grant(access.session_id, &grant, ToolActionKind::External) {
            return BrokerVerdict::Allow {
                rule_matched: format!("session_allow:{grant}"),
            };
        }
        let allowed = match (access.action, mode) {
            (Read, _) => approved,
            (_, AutonomyMode::Supervised | AutonomyMode::Plan) => false,
            (Open, _) => approved,
            (Act, AutonomyMode::AutoWorkspace) => access.local || access.listed,
            // A script can send data to any host that the network rules let the page reach.
            (Eval, AutonomyMode::AutoWorkspace) => false,
            (Act | Eval, AutonomyMode::Yolo) => approved,
        };
        if allowed {
            return BrokerVerdict::Allow {
                rule_matched: rule("origin"),
            };
        }
        let what = match access.action {
            Read => "read",
            Open => "open",
            Act => "click or type on",
            Eval => "run JavaScript on",
        };
        BrokerVerdict::Ask {
            summary: format!("Browser: {what} {}", access.origin),
            detail: String::new(),
            rule_matched: rule("ask"),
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
        // One decision follows one version of the settings.
        let config = self.config.current();
        // The prompt that an external program raises for a browser tool shows no more than
        // the audit does.
        let storable = storable_args(&req.backend, &req.tool_name, &req.raw_args_json);
        let redacted;
        let req = match storable {
            Cow::Borrowed(_) => req,
            Cow::Owned(raw_args_json) => {
                redacted = ToolPermissionRequest {
                    raw_args_json,
                    ..req.clone()
                };
                &redacted
            }
        };

        // 0. Native `save_memory` rule (spec §4): global or unreadable scope always asks
        // in every mode (including YOLO and after "Allow session"); Plan mode denies all.
        if req.backend == "native" && req.tool_name == "save_memory" {
            if mode == AutonomyMode::Plan {
                return BrokerVerdict::Deny {
                    reason: "save_memory is disabled in Plan mode".to_string(),
                    rule_matched: "memory:plan".to_string(),
                };
            }
            let parsed = serde_json::from_str::<serde_json::Value>(&req.raw_args_json).ok();
            let is_workspace = parsed
                .as_ref()
                .and_then(|v| v.get("scope"))
                .and_then(serde_json::Value::as_str)
                == Some("workspace");
            if is_workspace {
                return BrokerVerdict::Allow {
                    rule_matched: "memory:workspace".to_string(),
                };
            }
            let raw_content = parsed
                .as_ref()
                .and_then(|v| v.get("content"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            let normalized = match crate::memory::normalize_memory(raw_content) {
                Ok(text) => text,
                Err(err) => {
                    return BrokerVerdict::Deny {
                        reason: err.to_string(),
                        rule_matched: "memory:global_requires_approval".to_string(),
                    };
                }
            };
            return BrokerVerdict::Ask {
                summary: "Save global memory".to_string(),
                detail: normalized,
                rule_matched: "memory:global_requires_approval".to_string(),
            };
        }

        let canonical_ws = canonicalize_with_ancestors(workspace_root);
        let canonical_state = canonicalize_with_ancestors(&self.state_dir);

        // 0b. Native MCP tool rules (spec §3.2): always treated as External regardless
        // of argument names; Plan/untrusted denies; denylist denies; protected/outside
        // paths always ask; session grant counts; AutoWorkspace/YOLO check mcp_allowlist
        // (never for `project-` servers).
        if req.backend == "native" && is_mcp_tool(&req.tool_name) {
            return self.evaluate_native_mcp(
                &config,
                mode,
                &canonical_ws,
                &canonical_state,
                req,
                overlay,
            );
        }

        // Apply the MCP denylist before session grants and Yolo allowlisting.
        if is_mcp_tool(&req.tool_name)
            && let Some(pattern) = match_mcp_denylist(&config, &req.tool_name, overlay)
        {
            return BrokerVerdict::Deny {
                reason: format!(
                    "MCP tool '{}' matched mcp_denylist pattern '{pattern}'",
                    req.tool_name
                ),
                rule_matched: format!("mcp_denylist:{pattern}"),
            };
        }

        // 1. Check hard shell denylist before everything else.
        if req.action == ToolActionKind::Shell
            && let Some(cmd) = req.command.as_deref()
            && let Some(pattern) = match_shell_denylist(&config, cmd, overlay)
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
                        && let Some(prefix) = match_safe_shell_allowlist(&config, cmd)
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
            // MCP tools of external agents, whatever their arguments look like. Zeal's own
            // bridge checks its tools itself.
            AutonomyMode::Yolo
                if is_mcp_tool(&req.tool_name) && !is_builtin_bridge_tool(&req.tool_name) =>
            {
                match match_mcp_allowlist(&config, &req.tool_name) {
                    Some(pattern) => BrokerVerdict::Allow {
                        rule_matched: format!("mcp_allowlist:{pattern}"),
                    },
                    None => BrokerVerdict::Ask {
                        summary: self.default_summary(req),
                        detail: redact_secrets(&req.raw_args_json),
                        rule_matched: "yolo:mcp".to_string(),
                    },
                }
            }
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
            "Read" | "LS" | "View" | "read_file" | "load_skill" | "ast_outline" | "update_plan"
            | "TodoWrite" => ToolActionKind::Read,
            "Glob" | "Grep" | "search_files" | "list_files" | "symbol_search" | "search_memory" => {
                ToolActionKind::Search
            }
            "Edit" | "Write" | "MultiEdit" | "NotebookEdit" | "edit_file" | "write_file" => {
                ToolActionKind::Edit
            }
            "Bash" | "Shell" | "PowerShell" | "Monitor" | "run_shell" => ToolActionKind::Shell,
            _ if command.is_some() => ToolActionKind::Shell,
            _ => ToolActionKind::External,
        };

        (action, paths, command)
    }

    /// Like [`Self::classify_tool`], but an MCP tool is always [`ToolActionKind::External`],
    /// without a shell command.
    #[must_use]
    pub fn classify_native_tool(
        tool_name: &str,
        input: &serde_json::Value,
        workspace_root: &Path,
    ) -> (ToolActionKind, Vec<PathBuf>, Option<String>) {
        let (action, paths, command) = Self::classify_tool(tool_name, input, workspace_root);
        if is_mcp_tool(tool_name) {
            (ToolActionKind::External, paths, None)
        } else {
            (action, paths, command)
        }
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

    fn evaluate_native_mcp(
        &self,
        config: &ZealConfig,
        mode: AutonomyMode,
        canonical_ws: &Path,
        canonical_state: &Path,
        req: &ToolPermissionRequest,
        overlay: &PolicyOverlay,
    ) -> BrokerVerdict {
        if mode == AutonomyMode::Plan {
            return BrokerVerdict::Deny {
                reason: format!("{} is disabled in Plan mode", req.tool_name),
                rule_matched: "mcp:plan".to_string(),
            };
        }

        if let Some(pattern) = match_mcp_denylist(config, &req.tool_name, overlay) {
            return BrokerVerdict::Deny {
                reason: format!(
                    "MCP tool '{}' matched mcp_denylist pattern '{pattern}'",
                    req.tool_name
                ),
                rule_matched: format!("mcp_denylist:{pattern}"),
            };
        }

        // Only the server knows which arguments are paths, so every text is checked as one.
        let Some(named) = named_paths(&req.raw_args_json, canonical_ws) else {
            return BrokerVerdict::Ask {
                summary: format!("{} with an argument that can't be checked", req.tool_name),
                detail: redact_secrets(&req.raw_args_json),
                rule_matched: "mcp:unchecked_arguments".to_string(),
            };
        };
        let mut outside = Vec::new();
        // The same file can be named twice, also in different spellings.
        let mut seen = Vec::new();
        for raw_path in req.target_paths.iter().chain(&named) {
            let candidate = if raw_path.is_absolute() {
                raw_path.clone()
            } else {
                canonical_ws.join(raw_path)
            };
            // Looking up a network path would already contact that host.
            if is_network_path(&candidate) && !path_starts_with(&candidate, canonical_ws) {
                if !outside.contains(&raw_path) {
                    outside.push(raw_path);
                }
                continue;
            }
            let canonical_target = canonicalize_with_ancestors(&candidate);
            if seen.contains(&canonical_target) {
                continue;
            }

            if self.is_hard_protected_secret(
                &canonical_target,
                canonical_ws,
                canonical_state,
                overlay,
            ) {
                return BrokerVerdict::Ask {
                    summary: redact_secrets(&format!(
                        "{} protected path {}",
                        req.tool_name,
                        raw_path.display()
                    )),
                    detail: redact_secrets(&req.raw_args_json),
                    rule_matched: "protected_secret_path".to_string(),
                };
            }

            if is_control_path(&canonical_target, canonical_ws) {
                return BrokerVerdict::Ask {
                    summary: redact_secrets(&format!(
                        "{} protected control path {}",
                        req.tool_name,
                        raw_path.display()
                    )),
                    detail: redact_secrets(&req.raw_args_json),
                    rule_matched: "protected_control_path".to_string(),
                };
            }

            if !path_starts_with(&canonical_target, canonical_ws) {
                outside.push(raw_path);
            }
            seen.push(canonical_target);
        }

        if !outside.is_empty() {
            let mut target_list = outside
                .iter()
                .take(5)
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            if outside.len() > 5 {
                target_list.push_str(", …");
            }
            return BrokerVerdict::Ask {
                summary: redact_secrets(&format!(
                    "{} outside workspace: {target_list}",
                    req.tool_name
                )),
                detail: redact_secrets(&req.raw_args_json),
                rule_matched: "workspace_escape".to_string(),
            };
        }

        if self.has_session_grant(&req.session_id, &req.tool_name, ToolActionKind::External) {
            return BrokerVerdict::Allow {
                rule_matched: format!("session_allow:{}", req.tool_name),
            };
        }

        let summary = if let Some(first) = req.target_paths.first() {
            format!("{} {}", req.tool_name, first.display())
        } else {
            format!("Invoke {}", req.tool_name)
        };

        match mode {
            AutonomyMode::Plan => BrokerVerdict::Deny {
                reason: format!("{} is disabled in Plan mode", req.tool_name),
                rule_matched: "mcp:plan".to_string(),
            },
            AutonomyMode::Supervised => BrokerVerdict::Ask {
                summary,
                detail: redact_secrets(&req.raw_args_json),
                rule_matched: "supervised:mcp".to_string(),
            },
            AutonomyMode::AutoWorkspace | AutonomyMode::Yolo => {
                if let Some(pattern) = match_mcp_allowlist(config, &req.tool_name) {
                    BrokerVerdict::Allow {
                        rule_matched: format!("mcp_allowlist:{pattern}"),
                    }
                } else {
                    BrokerVerdict::Ask {
                        summary,
                        detail: redact_secrets(&req.raw_args_json),
                        rule_matched: match mode {
                            AutonomyMode::AutoWorkspace => "auto_workspace:mcp",
                            _ => "yolo:mcp",
                        }
                        .to_string(),
                    }
                }
            }
        }
    }

    fn has_session_grant(&self, session_id: &str, tool_name: &str, action: ToolActionKind) -> bool {
        self.session_grants
            .lock()
            .map(|grants| grants.contains(&(session_id.to_string(), tool_name.to_string(), action)))
            .unwrap_or(false)
    }

    fn default_summary(&self, req: &ToolPermissionRequest) -> String {
        if let Some(cmd) = req.command.as_deref() {
            let redacted = redact_secrets(cmd.trim());
            let short: String = redacted.chars().take(80).collect();
            format!("Run {}: {short}", req.tool_name)
        } else if let Some(first) = req.target_paths.first() {
            format!("{} {}", req.tool_name, first.display())
        } else {
            format!("Invoke {}", req.tool_name)
        }
    }

    /// Returns `true` if `canonical_target` is a hard-protected secret path or
    /// strict control path (`.git` / `.zeal`) that must never be silently read.
    #[must_use]
    pub(crate) fn is_protected_read_path(
        &self,
        canonical_target: &Path,
        canonical_ws: &Path,
        overlay: &PolicyOverlay,
    ) -> bool {
        let canonical_state = canonicalize_with_ancestors(&self.state_dir);
        self.is_hard_protected_secret(canonical_target, canonical_ws, &canonical_state, overlay)
            || is_strict_control_path(canonical_target, canonical_ws)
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
            if lower.starts_with(".env") || lower.ends_with(".pem") || lower.ends_with(".key") {
                return true;
            }
        }

        let rel = strip_path_prefix(canonical_target, canonical_ws)
            .as_deref()
            .map(path_to_posix_lower)
            .unwrap_or_else(|| path_to_posix_lower(canonical_target));
        self.protected_globs(overlay)
            .iter()
            .any(|glob| matches_protected_glob(glob, &rel))
    }
}

/// Most texts checked in the arguments of one MCP call.
const MAX_NAMED_PATHS: usize = 500;
/// Most parts of all these paths together. Each part costs a look at the disk.
const MAX_NAMED_PATH_PARTS: usize = 2_000;
/// Longest text checked as a path.
const MAX_NAMED_PATH_LEN: usize = 4_096;

/// Collects all target paths (including relevant MCP-named argument paths) for client
/// reviewability, redacted and deduplicated without truncation.
///
/// Unlike `named_paths` (which checks every JSON key and string for security evaluation),
/// this filters MCP candidates to entries that actually represent relevant paths—outside
/// the workspace, protected/control, network, `file:///` URLs, strings containing path
/// separators, or paths existing on disk—so arbitrary JSON keys and prose strings do not
/// pollute the displayed `Paths:` list.
#[must_use]
pub(crate) fn collect_request_paths(
    req: &ToolPermissionRequest,
    workspace_root: Option<&Path>,
) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut push = |p: &Path| {
        let s = redact_secrets(&p.display().to_string());
        if !s.is_empty() && seen.insert(s.clone()) {
            out.push(s);
        }
    };
    for p in &req.target_paths {
        push(p);
    }
    if is_mcp_tool(&req.tool_name)
        && let Some(root) = workspace_root
    {
        let canonical_ws = canonicalize_with_ancestors(root);
        let mut raw_texts = Vec::new();
        if let Ok(args) = serde_json::from_str::<serde_json::Value>(&req.raw_args_json) {
            collect_mcp_relevant_paths(&args, &canonical_ws, &mut raw_texts);
        }
        for p in raw_texts {
            push(&p);
        }
    }
    out
}

fn collect_mcp_relevant_paths(
    value: &serde_json::Value,
    canonical_ws: &Path,
    out: &mut Vec<PathBuf>,
) {
    match value {
        serde_json::Value::String(text) => consider_mcp_path_text(text, canonical_ws, out),
        serde_json::Value::Array(items) => {
            for item in items {
                collect_mcp_relevant_paths(item, canonical_ws, out);
            }
        }
        serde_json::Value::Object(map) => {
            for (key, item) in map {
                // Only inspect a key if it itself looks like a path/escape (not ordinary JSON keys).
                if looks_like_explicit_path_text(key) {
                    consider_mcp_path_text(key, canonical_ws, out);
                }
                collect_mcp_relevant_paths(item, canonical_ws, out);
            }
        }
        _ => {}
    }
}

fn looks_like_explicit_path_text(text: &str) -> bool {
    let trimmed = text.trim_matches(|c: char| c.is_whitespace() || c.is_control());
    let compact = trimmed.replace(['\n', '\r', '\t'], "");
    compact
        .get(..5)
        .is_some_and(|s| s.eq_ignore_ascii_case("file:"))
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.starts_with('~')
        || trimmed.starts_with('.')
}

fn consider_mcp_path_text(text: &str, canonical_ws: &Path, out: &mut Vec<PathBuf>) {
    let mut resolved = Vec::new();
    if !push_named_path(text, canonical_ws, &mut resolved) {
        return;
    }
    let explicit = looks_like_explicit_path_text(text);
    for raw_path in resolved {
        let candidate = if raw_path.is_absolute() {
            raw_path.clone()
        } else {
            canonical_ws.join(&raw_path)
        };
        if is_network_path(&candidate) && !path_starts_with(&candidate, canonical_ws) {
            out.push(raw_path);
            continue;
        }
        let canonical_target = canonicalize_with_ancestors(&candidate);
        let outside = !path_starts_with(&canonical_target, canonical_ws);
        let control = is_control_path(&canonical_target, canonical_ws);
        let env_secret = canonical_target
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.to_ascii_lowercase().starts_with(".env"));
        if outside || control || env_secret || explicit || canonical_target.exists() {
            out.push(raw_path);
        }
    }
}

fn named_paths(args_json: &str, workspace_root: &Path) -> Option<Vec<PathBuf>> {
    fn collect(value: &serde_json::Value, root: &Path, paths: &mut Vec<PathBuf>) -> bool {
        match value {
            serde_json::Value::String(text) => push_named_path(text, root, paths),
            serde_json::Value::Array(items) => items.iter().all(|item| collect(item, root, paths)),
            serde_json::Value::Object(map) => map
                .iter()
                .all(|(key, item)| push_named_path(key, root, paths) && collect(item, root, paths)),
            _ => true,
        }
    }
    let args = serde_json::from_str(args_json).ok()?;
    let mut paths = Vec::new();
    if !collect(&args, workspace_root, &mut paths) {
        return None;
    }
    let root_parts = workspace_root.components().count();
    let parts: usize = paths
        .iter()
        .map(|path| path.components().count().saturating_sub(root_parts))
        .sum();
    (parts <= MAX_NAMED_PATH_PARTS).then_some(paths)
}

/// Returns whether `text` could be checked.
fn push_named_path(text: &str, workspace_root: &Path, paths: &mut Vec<PathBuf>) -> bool {
    let text = text.trim_matches(|c: char| c.is_whitespace() || c.is_control());
    // URL parsers drop these characters everywhere, also in the scheme.
    let url = text.replace(['\n', '\r', '\t'], "");
    let is_file_url = url
        .get(..5)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("file:"));
    if is_file_url {
        let Some(path) = plain_file_url_path(text) else {
            return false;
        };
        push_resolved_path(paths, &path, workspace_root);
        return paths.len() <= MAX_NAMED_PATHS;
    }
    // Text of several lines is content, not a path. It is a path after all if `..` removes
    // the line break, as in `x\n/../.env`.
    let is_content =
        text.contains('\n') && !text.split(['/', '\\']).any(|part| part.trim() == "..");
    if text.is_empty() || is_content {
        return true;
    }
    if text.len() > MAX_NAMED_PATH_LEN {
        return false;
    }
    push_resolved_path(paths, text, workspace_root);
    paths.len() <= MAX_NAMED_PATHS
}

/// Path of a `file:///` URL that every program reads in the same way. `None` for all others:
/// some servers parse a URL and some only cut the scheme, which can lead to another file.
fn plain_file_url_path(url: &str) -> Option<String> {
    let path = url.get(8..).filter(|_| {
        url.get(..8)
            .is_some_and(|start| start.eq_ignore_ascii_case("file:///"))
    })?;
    let is_plain = path.len() <= MAX_NAMED_PATH_LEN
        && !path.starts_with('/')
        && !path.contains(['?', '#', '%', '\\', '|'])
        && !path.contains(char::is_control)
        && !path.split('/').any(|part| part == "." || part == "..");
    if !is_plain {
        return None;
    }
    let has_drive = cfg!(windows) && path.as_bytes().get(1) == Some(&b':');
    Some(if has_drive {
        path.to_string()
    } else {
        format!("/{path}")
    })
}

/// Whether `path` names a share or device of Windows instead of a local drive.
fn is_network_path(path: &Path) -> bool {
    matches!(
        path.components().next(),
        Some(Component::Prefix(prefix))
            if !matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
    )
}

/// Matches a lowercase MCP tool name against one lowercase allowlist or denylist entry:
/// an exact full name, or a prefix followed by a single `*`.
fn mcp_entry_matches(entry: &str, tool: &str) -> bool {
    match entry.strip_suffix('*') {
        Some(prefix) => {
            prefix.starts_with("mcp__") && !prefix.contains('*') && tool.starts_with(prefix)
        }
        None => tool == entry,
    }
}

/// Longest tool name that every provider accepts.
pub(crate) const MAX_TOOL_NAME_LEN: usize = 64;
const NAME_HASH_LEN: usize = 8;

/// `name` with everything replaced that some provider refuses in a tool name.
pub(crate) fn provider_safe_name(name: &str) -> String {
    name.chars()
        .map(|c| match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '_' | '-' => c,
            _ => '_',
        })
        .collect()
}

/// Start of the name offered for a tool whose safe name is too long or not unique. An
/// underscore and the first digits of a hash of the original name follow.
pub(crate) fn hashed_name_start(safe_name: &str) -> &str {
    let keep = MAX_TOOL_NAME_LEN - NAME_HASH_LEN - 1;
    safe_name.get(..keep).unwrap_or(safe_name)
}

/// Name offered for the tool `original` whose safe name is too long or not unique.
pub(crate) fn hashed_tool_name(safe_name: &str, original: &str) -> String {
    let hash = zeal_tools::sha256_hex(original.as_bytes());
    let start = hashed_name_start(safe_name);
    format!("{start}_{}", &hash[..NAME_HASH_LEN])
}

/// Whether a lowercase denylist entry, which may use the server's own tool name, covers
/// the name that Zeal offers for that tool. If in doubt it does.
fn denies_offered_name(entry: &str, tool: &str) -> bool {
    let hashed_start = tool
        .len()
        .checked_sub(NAME_HASH_LEN + 1)
        .and_then(|at| Some((tool.get(..at)?, tool.get(at..)?.strip_prefix('_')?)))
        .filter(|(_, hash)| hash.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(|(start, _)| start);
    match entry.strip_suffix('*') {
        Some(prefix) => {
            let prefix = provider_safe_name(prefix);
            mcp_entry_matches(&format!("{prefix}*"), tool)
                || hashed_start.is_some_and(|start| start == hashed_name_start(&prefix))
        }
        None => {
            let name = provider_safe_name(entry);
            name == tool || hashed_start.is_some_and(|start| start == hashed_name_start(&name))
        }
    }
}

/// Rejects `mcp_denylist` entries that can never match a tool, so that a mistyped
/// restriction isn't dropped silently.
pub(crate) fn validate_mcp_denylist(entries: &[String]) -> Result<(), String> {
    for (index, entry) in entries.iter().enumerate() {
        let lower = entry.trim().to_ascii_lowercase();
        let valid = lower
            .strip_prefix("mcp__")
            .is_some_and(|rest| match rest.strip_suffix('*') {
                Some(prefix) => !prefix.contains('*'),
                None => {
                    !rest.contains('*')
                        && rest
                            .split_once("__")
                            .is_some_and(|(server, tool)| !server.is_empty() && !tool.is_empty())
                }
            });
        if !valid {
            return Err(format!(
                "mcp_denylist entry {} must be a full tool name (mcp__<server>__<tool>) or a prefix ending in '*' (mcp__<server>__*)",
                index + 1
            ));
        }
    }
    Ok(())
}

fn match_mcp_allowlist(config: &ZealConfig, tool_name: &str) -> Option<String> {
    if is_project_mcp_tool(tool_name) {
        return None;
    }
    let tool_lower = tool_name.to_ascii_lowercase();
    config
        .permissions
        .mcp_allowlist
        .iter()
        .find(|entry| {
            let entry = entry.trim().to_ascii_lowercase();
            // A wildcard covers whole servers only, never part of a name.
            match entry.strip_suffix('*') {
                Some(prefix) if !prefix.ends_with("__") => false,
                _ => mcp_entry_matches(&entry, &tool_lower),
            }
        })
        .cloned()
}

fn match_mcp_denylist(
    config: &ZealConfig,
    tool_name: &str,
    overlay: &PolicyOverlay,
) -> Option<String> {
    let tool_lower = tool_name.to_ascii_lowercase();
    config
        .permissions
        .mcp_denylist
        .iter()
        .chain(&overlay.mcp_denylist)
        .find(|entry| {
            let entry = entry.trim().to_ascii_lowercase();
            mcp_entry_matches(&entry, &tool_lower) || denies_offered_name(&entry, &tool_lower)
        })
        .cloned()
}

fn match_shell_denylist(
    config: &ZealConfig,
    command: &str,
    overlay: &PolicyOverlay,
) -> Option<String> {
    let normalized = command.to_ascii_lowercase();
    config
        .permissions
        .shell_denylist
        .iter()
        .chain(&overlay.shell_denylist)
        .find(|pat| {
            let p = pat.trim().to_ascii_lowercase();
            !p.is_empty() && normalized.contains(&p)
        })
        .cloned()
}

fn match_safe_shell_allowlist(config: &ZealConfig, command: &str) -> Option<String> {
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
    match_command_prefix(&config.permissions.shell_allowlist, trimmed).map(str::to_string)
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

pub(crate) fn path_starts_with(path: &Path, base: &Path) -> bool {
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

pub use zeal_protocol::redact_secrets;

#[cfg(test)]
mod request_path_tests {
    use super::*;

    #[test]
    fn mcp_collect_request_paths_excludes_ordinary_keys_and_prose_but_keeps_real_paths() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let existing = dir.path().join("README.md");
        std::fs::write(&existing, "hi").expect("write readme");

        let outside: Vec<String> = (0..7)
            .map(|i| format!("/outside/dir/file_{i}.txt"))
            .collect();
        let raw_args = serde_json::json!({
            "query": "just a search string",
            "mode": "fast",
            "doc": "README.md",
            "sub": "src/lib.rs",
            "secret": ".env",
            "targets": outside,
        })
        .to_string();

        let req = ToolPermissionRequest {
            session_id: "s1".to_string(),
            agent_id: None,
            backend: "native".to_string(),
            tool_name: "mcp__project-docs__search".to_string(),
            action: ToolActionKind::External,
            target_paths: Vec::new(),
            command: None,
            raw_args_json: raw_args,
        };

        let paths = collect_request_paths(&req, Some(dir.path()));
        // Ordinary JSON keys and prose values must NOT pollute Paths.
        assert!(!paths.iter().any(|p| p.ends_with("query")), "{paths:?}");
        assert!(
            !paths.iter().any(|p| p.contains("just a search string")),
            "{paths:?}"
        );
        assert!(!paths.iter().any(|p| p.ends_with("fast")), "{paths:?}");
        assert!(!paths.iter().any(|p| p.ends_with("mode")), "{paths:?}");
        // Existing file, explicit relative path, protected .env, and all 7 outside paths must be kept unclipped.
        assert!(paths.iter().any(|p| p.ends_with("README.md")), "{paths:?}");
        assert!(
            paths
                .iter()
                .any(|p| p.contains("src") && p.ends_with("lib.rs")),
            "{paths:?}"
        );
        assert!(paths.iter().any(|p| p.ends_with(".env")), "{paths:?}");
        for i in 0..7 {
            assert!(
                paths.iter().any(|p| p.contains(&format!("file_{i}.txt"))),
                "missing file_{i}.txt in {paths:?}"
            );
        }
    }
}
