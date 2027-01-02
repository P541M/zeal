//! External CLI sign-in, sign-out, and status probes for Codex and Claude Code.

use crate::ChildPidCallback;
use crate::MAX_MODEL_LIST_MODELS;
use crate::claude::{claude_child_env, parse_claude_models};
use crate::codex::{codex_child_env, parse_model_list_page};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader,
};
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};
use zeal_process::{ManagedChild, resolve_outside_workspaces, set_windows_batch_cwd_guard};
use zeal_protocol::{
    AdvertisedModel, BackendKind, CliAuthMethod, CliSignIn, ProviderAccountInfo,
    ProviderLoginFailure, ProviderLoginMethod, ProviderQuotaStatus, ProviderQuotaWindow,
    SecretText,
};

/// Whether Zeal starts `claude auth login` directly rather than showing only the
/// terminal fallback command.
pub const CLAUDE_GUIDED_LOGIN: bool = true;

/// Timeout for status probes (`account/read` and `claude auth status --json`).
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(15);
/// Timeout for the initial Codex `initialize` + `account/login/start` handshake.
pub const START_REPLY_TIMEOUT: Duration = Duration::from_secs(30);
/// Overall timeout for browser-based sign-in (sits just above Codex's 10 min limit).
pub const BROWSER_LOGIN_TIMEOUT: Duration = Duration::from_secs(11 * 60);
/// Overall timeout for device-code sign-in (sits just above Codex's 15 min limit).
pub const DEVICE_LOGIN_TIMEOUT: Duration = Duration::from_secs(16 * 60);
/// Timeout for sign-out operations.
pub const SIGN_OUT_TIMEOUT: Duration = Duration::from_secs(15);
/// Grace period to wait for `account/login/cancel` before terminating the Codex tree.
const CANCEL_GRACE: Duration = Duration::from_secs(2);
/// How long to drain output after the CLI ends. A program it opened, such as a
/// browser, can keep the pipes open.
const DRAIN_GRACE: Duration = Duration::from_millis(500);
/// Maximum length of a single output line read from a CLI subprocess.
const MAX_OUTPUT_LINE_BYTES: usize = 64 * 1024;
/// Maximum length of a single `model/list` JSON-RPC response line (1 MiB).
const MAX_MODEL_LIST_LINE_BYTES: usize = 1024 * 1024;
/// Maximum number of `model/list` pages fetched during a single probe.
const MAX_MODEL_LIST_PAGES: usize = 20;
/// Maximum byte length of stderr read when classifying a failed Claude model probe.
const MAX_PROBE_STDERR_BYTES: usize = 4 * 1024;
/// Request ID used for the Claude Code `initialize` model-discovery handshake.
const CLAUDE_MODELS_REQUEST_ID: &str = "zeal-models";
/// Maximum length of a CLI version string.
const MAX_VERSION_BYTES: usize = 32;
/// Maximum byte length of a sign-in URL accepted from a CLI.
const MAX_URL_BYTES: usize = 8 * 1024;
/// Maximum byte length of a device code accepted from a CLI.
const MAX_USER_CODE_BYTES: usize = 128;
/// Image names considered part of the Claude CLI process chain on Windows.
const CLAUDE_CLI_IMAGE_NAMES: &[&str] = &["cmd.exe", "claude.exe", "node.exe"];

/// Failure mode when listing models from a provider CLI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelListError {
    Unsupported,
    Failed,
}

/// Result of one status probe of a provider CLI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliProbe {
    pub sign_in: CliSignIn,
    /// Identifies the account within this process only. Never sent, stored or logged.
    pub account: Option<u64>,
    /// Masked, non-sensitive account summaries reported by the CLI.
    pub accounts: Vec<ProviderAccountInfo>,
    /// Version the CLI reported. `None` if it gave no usable one.
    pub version: Option<String>,
    /// The CLI reports a version but rejects an interface Zeal needs.
    pub incompatible: bool,
    /// `None` if models were not asked for (e.g. signed out or unsupported backend).
    pub models: Option<Result<Vec<AdvertisedModel>, ModelListError>>,
}

/// Executable and optional arguments used to invoke a provider CLI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliProgram {
    pub binary: PathBuf,
    pub extra_args: Vec<String>,
}

/// Private sign-in URL and optional device code returned by a CLI login start.
#[derive(Clone, PartialEq, Eq)]
pub struct LoginPrompt {
    pub url: SecretText,
    pub user_code: Option<SecretText>,
}

impl std::fmt::Debug for LoginPrompt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoginPrompt")
            .field("url", &self.url)
            .field("user_code", &self.user_code)
            .finish()
    }
}

/// Intermediate progress emitted while a provider sign-in is running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginProgress {
    Waiting(Option<LoginPrompt>),
    Checking,
}

/// Final outcome of a provider sign-in or sign-out operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginOutcome {
    Succeeded(CliSignIn),
    Unconfirmed,
    Cancelled,
    Failed(ProviderLoginFailure),
}

/// Environment and lifecycle hooks for running a provider CLI login or probe.
#[derive(Clone)]
pub struct LoginContext {
    /// Workspaces whose files must never be run as the provider CLI.
    pub excluded_roots: Vec<PathBuf>,
    pub working_dir: PathBuf,
    /// Named account directory (`CLAUDE_CONFIG_DIR` or `CODEX_HOME`), or `None` for default.
    pub config_dir: Option<PathBuf>,
    pub on_spawn: Option<ChildPidCallback>,
    pub on_exit: Option<ChildPidCallback>,
}

impl std::fmt::Debug for LoginContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoginContext")
            .field("excluded_roots", &self.excluded_roots)
            .field("working_dir", &self.working_dir)
            .field("config_dir", &self.config_dir)
            .finish()
    }
}

/// Formats the exact manual terminal fallback command for `backend` and `method`.
#[must_use]
pub fn terminal_command(
    backend: BackendKind,
    method: ProviderLoginMethod,
    custom_binary: Option<&str>,
    config_dir: Option<&Path>,
) -> String {
    let base = match backend {
        BackendKind::Claude => {
            let custom = custom_binary
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("claude"));
            match custom {
                Some(bin) => format!("{} auth login", quote_program_for_shell(bin)),
                None => "claude auth login".to_string(),
            }
        }
        BackendKind::Codex => {
            let sub = match method {
                ProviderLoginMethod::Browser => "login",
                ProviderLoginMethod::DeviceCode => "login --device-auth",
            };
            let custom = custom_binary
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("codex"));
            match custom {
                Some(bin) => format!("{} {sub}", quote_program_for_shell(bin)),
                None => format!("codex {sub}"),
            }
        }
        _ => return String::new(),
    };
    with_account_env_prefix(backend, config_dir, &base)
}

fn with_account_env_prefix(
    backend: BackendKind,
    config_dir: Option<&Path>,
    command: &str,
) -> String {
    let Some(dir) = config_dir else {
        return command.to_string();
    };
    let var = match backend {
        BackendKind::Claude => "CLAUDE_CONFIG_DIR",
        BackendKind::Codex => "CODEX_HOME",
        _ => return command.to_string(),
    };
    let quoted = quote_argument(&dir.to_string_lossy());
    if cfg!(windows) {
        // `$env:` outlives the command, so a later sign-out of the default account in the
        // same terminal would hit this one.
        format!(
            "$old = $env:{var}; try {{ $env:{var} = {quoted}; {command} }} finally {{ $env:{var} = $old }}"
        )
    } else {
        format!("{var}={quoted} {command}")
    }
}

fn quote_program_for_shell(program: &str) -> String {
    let quoted = quote_argument(program);
    if cfg!(windows) {
        format!("& {quoted}")
    } else {
        quoted
    }
}

/// Quotes one argument so that it can be pasted into a terminal.
pub(crate) fn quote_argument(argument: &str) -> String {
    let escaped = if cfg!(windows) {
        // Single quotes stop PowerShell from expanding `$` in the path.
        argument.replace('\'', "''")
    } else {
        argument.replace('\'', "'\\''")
    };
    format!("'{escaped}'")
}

/// Formats the manual terminal fallback command for signing out.
#[must_use]
pub fn logout_terminal_command(
    backend: BackendKind,
    custom_binary: Option<&str>,
    config_dir: Option<&Path>,
) -> String {
    let base = match backend {
        BackendKind::Claude => {
            let custom = custom_binary
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("claude"));
            match custom {
                Some(bin) => format!("{} auth logout", quote_program_for_shell(bin)),
                None => "claude auth logout".to_string(),
            }
        }
        BackendKind::Codex => {
            let custom = custom_binary
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("codex"));
            match custom {
                Some(bin) => format!("{} logout", quote_program_for_shell(bin)),
                None => "codex logout".to_string(),
            }
        }
        _ => return String::new(),
    };
    with_account_env_prefix(backend, config_dir, &base)
}

/// Validates a sign-in URL returned by a CLI: `https` scheme, non-empty host,
/// no userinfo (`@`), no control characters, and at most 8 KiB.
#[must_use]
pub fn validate_login_url(raw: &str) -> Option<SecretText> {
    if raw.is_empty() || raw.len() > MAX_URL_BYTES {
        return None;
    }
    if raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    let rest = strip_https_prefix(raw)?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let host = extract_host_from_authority(authority)?;
    if host.is_empty() {
        return None;
    }
    Some(SecretText::from(raw))
}

/// Extracts the display host from an `https://` URL without exposing path or query.
#[must_use]
pub fn url_host(raw: &str) -> Option<String> {
    let rest = strip_https_prefix(raw)?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    extract_host_from_authority(authority).map(str::to_string)
}

fn strip_https_prefix(raw: &str) -> Option<&str> {
    // `get` rejects an index inside a character instead of panicking.
    let (prefix, rest) = (raw.get(..8)?, raw.get(8..)?);
    prefix.eq_ignore_ascii_case("https://").then_some(rest)
}

fn extract_host_from_authority(authority: &str) -> Option<&str> {
    if let Some(bracketed) = authority.strip_prefix('[') {
        let end = bracketed.find(']')?;
        let host = &bracketed[..end];
        let after = &bracketed[end + 1..];
        if !after.is_empty() && !after.starts_with(':') {
            return None;
        }
        if let Some(port) = after.strip_prefix(':')
            && (port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()))
        {
            return None;
        }
        (!host.is_empty()).then_some(host)
    } else {
        let (host, port) = match authority.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (authority, None),
        };
        if let Some(port) = port
            && (port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()))
        {
            return None;
        }
        if host.is_empty()
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        {
            return None;
        }
        Some(host)
    }
}

fn validate_user_code(raw: &str) -> Option<SecretText> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_USER_CODE_BYTES
        || trimmed.chars().any(char::is_control)
    {
        return None;
    }
    Some(SecretText::from(trimmed))
}

fn parse_claude_auth_status_json(output: &str) -> Option<Value> {
    let (start, end) = (output.find('{')?, output.rfind('}')?);
    if start > end {
        return None;
    }
    serde_json::from_str::<Value>(&output[start..=end]).ok()
}

fn parse_claude_auth_status_value(val: &Value) -> CliSignIn {
    let Some(logged_in) = val.get("loggedIn").and_then(Value::as_bool) else {
        return CliSignIn::Unknown;
    };
    if !logged_in {
        return CliSignIn::SignedOut;
    }
    let method = match val.get("authMethod").and_then(Value::as_str) {
        Some("claude.ai" | "oauth_token") => CliAuthMethod::Subscription,
        Some("api_key" | "api_key_helper") => CliAuthMethod::ApiKey,
        _ => CliAuthMethod::Other,
    };
    CliSignIn::SignedIn { method }
}

fn hash_claude_account(status: &Value) -> Option<u64> {
    let obj = status.as_object()?;
    // shortcut: API-key accounts and older CLIs may report no identity beyond
    // `authMethod`, so swapping one key for another can look like the same
    // account. A successful refresh still replaces the list; only a failed one
    // could show the old key's list, marked stale.
    // Never hash the whole object because `loginExpiresAt` changes between probes.
    let fields = [
        obj.get("authMethod").and_then(Value::as_str),
        obj.get("apiProvider").and_then(Value::as_str),
        obj.get("email").and_then(Value::as_str),
        obj.get("orgId").and_then(Value::as_str),
        obj.get("subscriptionType").and_then(Value::as_str),
    ];
    if fields.iter().all(Option::is_none) {
        return None;
    }
    let mut hasher = DefaultHasher::new();
    fields.hash(&mut hasher);
    Some(hasher.finish())
}

/// Masks an account email or identifier before it leaves `zeal-agents`.
///
/// Raw email addresses must never be broadcast or stored.
#[must_use]
pub fn mask_account_identity(raw: &str) -> Option<String> {
    let clean: String = raw.trim().chars().filter(|c| !c.is_control()).collect();
    if clean.is_empty() {
        return None;
    }
    if let Some((local, domain)) = clean.split_once('@')
        && !local.is_empty()
        && !domain.is_empty()
    {
        let mut chars = local.chars();
        let masked_local = match (chars.next(), chars.next()) {
            (Some(first), Some(_)) => format!("{first}\u{2022}\u{2022}\u{2022}"),
            _ => "\u{2022}".to_string(),
        };
        return Some(format!("{masked_local}@{domain}"));
    }
    let truncated: String = clean.chars().take(48).collect();
    Some(truncated)
}

fn avatar_initial_for(raw: Option<&str>, fallback: &str) -> Option<char> {
    raw.into_iter()
        .chain(std::iter::once(fallback))
        .flat_map(str::chars)
        .find(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
}

fn avatar_tone_for(seed: Option<u64>, fallback: &str) -> u8 {
    let hash = seed.unwrap_or_else(|| {
        let mut hasher = DefaultHasher::new();
        fallback.hash(&mut hasher);
        hasher.finish()
    });
    (hash % 8) as u8
}

fn normalize_plan_label(backend: BackendKind, raw: &str) -> Option<String> {
    let clean: String = raw.trim().chars().filter(|c| !c.is_control()).collect();
    if clean.is_empty() {
        return None;
    }
    let lower = clean.to_ascii_lowercase();
    let mapped = match backend {
        BackendKind::Codex => match lower.as_str() {
            "plus" => Some("ChatGPT Plus"),
            "pro" => Some("ChatGPT Pro"),
            "team" => Some("ChatGPT Team"),
            "enterprise" => Some("ChatGPT Enterprise"),
            "free" => Some("Free"),
            _ => None,
        },
        BackendKind::Claude => match lower.as_str() {
            "pro" => Some("Claude Pro"),
            "max" => Some("Claude Max"),
            "team" => Some("Claude Team"),
            "enterprise" => Some("Claude Enterprise"),
            _ => None,
        },
        _ => None,
    };
    Some(mapped.map_or_else(|| clean.chars().take(48).collect(), str::to_string))
}

fn parse_claude_account_info(
    status: &Value,
    sign_in: CliSignIn,
    account_hash: Option<u64>,
) -> Option<ProviderAccountInfo> {
    let CliSignIn::SignedIn { method } = sign_in else {
        return None;
    };
    let obj = status.as_object()?;
    let raw_email = obj.get("email").and_then(Value::as_str);
    let raw_org = obj
        .get("orgName")
        .or_else(|| obj.get("organization"))
        .and_then(Value::as_str);
    let raw_plan = obj.get("subscriptionType").and_then(Value::as_str);
    let masked_identity = raw_email
        .and_then(mask_account_identity)
        .or_else(|| raw_org.and_then(mask_account_identity))
        .unwrap_or_else(|| match method {
            CliAuthMethod::ApiKey => "API key".to_string(),
            CliAuthMethod::Subscription | CliAuthMethod::Other => "Claude Code account".to_string(),
        });
    let plan = raw_plan.and_then(|p| normalize_plan_label(BackendKind::Claude, p));
    Some(ProviderAccountInfo {
        avatar_initial: avatar_initial_for(raw_email.or(raw_org), &masked_identity),
        avatar_tone: avatar_tone_for(account_hash, &masked_identity),
        masked_identity,
        auth_method: method,
        plan,
        in_use: true,
        quota_status: ProviderQuotaStatus::Unavailable,
        quota_windows: Vec::new(),
        quota_updated_at_unix: None,
    })
}

fn merge_claude_initialize_account(
    target: &mut Option<ProviderAccountInfo>,
    init_account: &Value,
    sign_in: CliSignIn,
    account_hash: Option<u64>,
) {
    let Some(parsed) = parse_claude_account_info(init_account, sign_in, account_hash) else {
        return;
    };
    match target {
        Some(existing) => {
            if existing.plan.is_none() {
                existing.plan = parsed.plan;
            }
            if existing.masked_identity == "Claude Code account"
                && parsed.masked_identity != "Claude Code account"
            {
                existing.masked_identity = parsed.masked_identity;
                existing.avatar_initial = parsed.avatar_initial;
            }
        }
        None => *target = Some(parsed),
    }
}

fn parse_codex_account_info(
    result: &Value,
    sign_in: CliSignIn,
    account_hash: Option<u64>,
) -> Option<ProviderAccountInfo> {
    let CliSignIn::SignedIn { method } = sign_in else {
        return None;
    };
    let obj = result.get("account")?.as_object()?;
    let raw_email = obj.get("email").and_then(Value::as_str);
    let raw_plan = obj.get("planType").and_then(Value::as_str);
    let masked_identity =
        raw_email
            .and_then(mask_account_identity)
            .unwrap_or_else(|| match method {
                CliAuthMethod::ApiKey => "API key".to_string(),
                CliAuthMethod::Subscription | CliAuthMethod::Other => "Codex account".to_string(),
            });
    let plan = raw_plan.and_then(|p| normalize_plan_label(BackendKind::Codex, p));
    Some(ProviderAccountInfo {
        avatar_initial: avatar_initial_for(raw_email, &masked_identity),
        avatar_tone: avatar_tone_for(account_hash, &masked_identity),
        masked_identity,
        auth_method: method,
        plan,
        in_use: true,
        quota_status: ProviderQuotaStatus::Unavailable,
        quota_windows: Vec::new(),
        quota_updated_at_unix: None,
    })
}

fn parse_quota_window(slot: &Value) -> Option<ProviderQuotaWindow> {
    let obj = slot.as_object()?;
    let raw_pct = obj.get("usedPercent").and_then(Value::as_f64)?;
    if !raw_pct.is_finite() {
        return None;
    }
    let used_percent = raw_pct.round().clamp(0.0, 100.0) as u8;
    let window_minutes = obj
        .get("windowDurationMins")
        .or_else(|| obj.get("windowMinutes"))
        .and_then(Value::as_u64)
        .and_then(|m| u32::try_from(m).ok())
        .filter(|&m| m > 0);
    let resets_at_unix = obj.get("resetsAt").and_then(Value::as_i64);
    Some(ProviderQuotaWindow {
        label: match window_minutes? {
            300 => "Session".into(),
            1_440 => "Day".into(),
            10_080 => "Week".into(),
            mins if mins % 60 == 0 => format!("{}h", mins / 60),
            mins => format!("{mins}m"),
        },
        used_percent,
        window_minutes,
        resets_at_unix,
    })
}

/// Parses Codex `account/rateLimits/read` results or `account/rateLimits/updated` params.
///
/// Returns reported quota windows and an optional fallback plan name.
#[must_use]
pub fn parse_codex_rate_limits(value: &Value) -> (Vec<ProviderQuotaWindow>, Option<String>) {
    let limits = value
        .get("rateLimits")
        .filter(|v| v.is_object())
        .or_else(|| {
            value
                .get("rateLimitsByLimitId")
                .and_then(Value::as_object)
                .and_then(|map| map.get("codex").or_else(|| map.values().next()))
                .filter(|v| v.is_object())
        })
        .unwrap_or(value);
    let mut windows = Vec::new();
    if let Some(primary) = limits.get("primary").and_then(parse_quota_window) {
        windows.push(primary);
    }
    if let Some(secondary) = limits.get("secondary").and_then(parse_quota_window) {
        windows.push(secondary);
    }
    let plan = limits
        .get("planType")
        .and_then(Value::as_str)
        .and_then(|p| normalize_plan_label(BackendKind::Codex, p));
    (windows, plan)
}

fn current_unix_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// Parses `claude auth status --json` output into a [`CliSignIn`] value.
///
/// Extracts the JSON object between the first `{` and last `}`, reading only
/// `loggedIn` and `authMethod`. `loggedIn: false` returns [`CliSignIn::SignedOut`]
/// regardless of process exit code.
#[must_use]
pub fn parse_claude_auth_status(output: &str) -> CliSignIn {
    parse_claude_auth_status_json(output)
        .as_ref()
        .map_or(CliSignIn::Unknown, parse_claude_auth_status_value)
}

/// Parses the `result` object of a Codex `account/read` JSON-RPC response.
#[must_use]
pub fn parse_codex_account_read_result(result: &Value) -> CliSignIn {
    match result.get("account") {
        Some(Value::Object(account)) => {
            let method = match account.get("type").and_then(Value::as_str) {
                Some("chatgpt") => CliAuthMethod::Subscription,
                Some("apiKey") => CliAuthMethod::ApiKey,
                _ => CliAuthMethod::Other,
            };
            CliSignIn::SignedIn { method }
        }
        Some(Value::Null) | None => {
            if result.get("requiresOpenaiAuth").and_then(Value::as_bool) == Some(true) {
                CliSignIn::SignedOut
            } else {
                CliSignIn::Unknown
            }
        }
        _ => CliSignIn::Unknown,
    }
}

/// Accepts a version a CLI reported: up to 32 characters of letters, digits,
/// `.`, `-` and `+`, starting with a digit. Anything else is dropped.
#[must_use]
pub fn parse_cli_version(raw: &str) -> Option<String> {
    let valid = raw.len() <= MAX_VERSION_BYTES
        && raw.starts_with(|c: char| c.is_ascii_digit())
        && raw
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'));
    valid.then(|| raw.to_string())
}

/// Probes the current CLI sign-in state and model catalog for `backend`.
///
/// `on_sign_in` gets the sign-in state and CLI version before the model list is
/// requested.
pub async fn probe_cli(
    backend: BackendKind,
    program: &CliProgram,
    ctx: &LoginContext,
    on_sign_in: impl FnOnce(CliSignIn, Option<&str>),
) -> CliProbe {
    let started = Instant::now();
    let result = match backend {
        BackendKind::Codex => probe_codex_cli(program, ctx, on_sign_in).await,
        BackendKind::Claude => probe_claude_cli(program, ctx, on_sign_in).await,
        BackendKind::Acp => {
            let models_args = ["models".into()];
            let usage_args = ["usage".into(), "--json".into()];
            let (catalog, usage) = tokio::join!(
                read_cli_output(backend, program, &models_args, ctx, Stdio::null()),
                read_cli_output(backend, program, &usage_args, ctx, Stdio::null())
            );
            let models = catalog
                .filter(|o| o.success)
                .map(|o| agy_models(&o.stdout))
                .filter(|m| !m.is_empty());
            let windows = usage
                .filter(|o| o.success)
                .and_then(|o| serde_json::from_str::<Value>(&o.stdout).ok())
                .and_then(|v| v["response"].as_str().map(agy_windows))
                .unwrap_or_default();
            let mut accounts = Vec::new();
            let sign_in = if windows.is_empty() {
                CliSignIn::Unknown
            } else {
                accounts.push(ProviderAccountInfo {
                    masked_identity: "Antigravity".into(),
                    avatar_initial: Some('A'),
                    avatar_tone: 0,
                    auth_method: CliAuthMethod::Other,
                    plan: None,
                    in_use: true,
                    quota_status: ProviderQuotaStatus::Reported,
                    quota_windows: windows,
                    quota_updated_at_unix: Some(current_unix_secs()),
                });
                CliSignIn::SignedIn {
                    method: CliAuthMethod::Other,
                }
            };
            on_sign_in(sign_in, None);
            CliProbe {
                sign_in,
                account: None,
                accounts,
                version: None,
                incompatible: false,
                models: Some(models.ok_or(ModelListError::Failed)),
            }
        }
        _ => CliProbe {
            sign_in: CliSignIn::Unknown,
            account: None,
            accounts: Vec::new(),
            version: None,
            incompatible: false,
            models: None,
        },
    };
    debug!(
        backend = backend.as_str(),
        elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        "completed provider CLI probe"
    );
    result
}

/// Runs an interactive sign-in flow for `backend` (`Claude` or `Codex`).
pub async fn sign_in(
    backend: BackendKind,
    method: ProviderLoginMethod,
    program: &CliProgram,
    ctx: &LoginContext,
    progress: mpsc::Sender<LoginProgress>,
    cancel: CancellationToken,
) -> LoginOutcome {
    let started = Instant::now();
    let outcome = match backend {
        BackendKind::Codex => sign_in_codex(method, program, ctx, progress, cancel).await,
        BackendKind::Claude => sign_in_claude(method, program, ctx, progress, cancel).await,
        _ => LoginOutcome::Failed(ProviderLoginFailure::Unsupported),
    };
    info!(
        backend = backend.as_str(),
        elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        "provider sign-in flow finished"
    );
    outcome
}

/// Runs a sign-out operation for `backend` (`Claude` or `Codex`).
pub async fn sign_out(
    backend: BackendKind,
    program: &CliProgram,
    ctx: &LoginContext,
) -> LoginOutcome {
    let started = Instant::now();
    let outcome = match backend {
        BackendKind::Codex => sign_out_codex(program, ctx).await,
        BackendKind::Claude => sign_out_claude(program, ctx).await,
        _ => LoginOutcome::Failed(ProviderLoginFailure::Unsupported),
    };
    info!(
        backend = backend.as_str(),
        elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        "provider sign-out flow finished"
    );
    outcome
}

pub(crate) struct PidExitGuard {
    pid: Option<u32>,
    on_exit: Option<ChildPidCallback>,
}

impl PidExitGuard {
    pub(crate) fn new(pid: Option<u32>, on_exit: Option<ChildPidCallback>) -> Self {
        Self { pid, on_exit }
    }
}

impl Drop for PidExitGuard {
    fn drop(&mut self) {
        if let (Some(cb), Some(pid)) = (&self.on_exit, self.pid) {
            cb(pid);
        }
    }
}

fn resolve_trusted_program(
    program: &CliProgram,
    ctx: &LoginContext,
) -> Result<PathBuf, ProviderLoginFailure> {
    resolve_outside_workspaces(&program.binary, &ctx.excluded_roots).map_err(|err| {
        match err.kind() {
            io::ErrorKind::NotFound => ProviderLoginFailure::NotInstalled,
            _ => ProviderLoginFailure::CliFailed,
        }
    })
}

pub(crate) fn build_cli_command(
    backend: BackendKind,
    resolved: &Path,
    args: &[String],
    ctx: &LoginContext,
    stdin: Stdio,
    stdout: Stdio,
    stderr: Stdio,
) -> Command {
    let mut cmd = Command::new(resolved);
    cmd.args(args)
        .current_dir(&ctx.working_dir)
        .stdin(stdin)
        .stdout(stdout)
        .stderr(stderr);
    let vars: Vec<_> = std::env::vars_os().collect();
    let env = match backend {
        BackendKind::Codex => codex_child_env(vars, ctx.config_dir.as_deref()),
        BackendKind::Claude => claude_child_env(vars, ctx.config_dir.as_deref()),
        BackendKind::Acp => crate::acp::acp_child_env("agy", vars, Vec::new()),
        _ => vars,
    };
    cmd.env_clear();
    cmd.envs(env);
    set_windows_batch_cwd_guard(&mut cmd);
    cmd
}

fn spawn_login_child(
    backend: BackendKind,
    program: &CliProgram,
    args: &[String],
    ctx: &LoginContext,
    stdin: Stdio,
    stdout: Stdio,
    stderr: Stdio,
) -> Result<(ManagedChild, PidExitGuard), ProviderLoginFailure> {
    let resolved = resolve_trusted_program(program, ctx)?;
    let mut cmd = build_cli_command(backend, &resolved, args, ctx, stdin, stdout, stderr);
    let child = ManagedChild::spawn(&mut cmd).map_err(|err| match err.kind() {
        io::ErrorKind::NotFound => ProviderLoginFailure::NotInstalled,
        _ => ProviderLoginFailure::CliFailed,
    })?;
    let pid = child.id();
    if let (Some(cb), Some(pid)) = (&ctx.on_spawn, pid) {
        cb(pid);
    }
    Ok((
        child,
        PidExitGuard {
            pid,
            on_exit: ctx.on_exit.clone(),
        },
    ))
}

fn codex_args(program: &CliProgram) -> Vec<String> {
    let mut args = vec!["app-server".to_string()];
    args.extend(program.extra_args.iter().cloned());
    args
}

fn claude_args(program: &CliProgram, subcommand: &[&str]) -> Vec<String> {
    let mut args = program.extra_args.clone();
    args.extend(subcommand.iter().map(|s| (*s).to_string()));
    args
}

async fn probe_codex_cli(
    program: &CliProgram,
    ctx: &LoginContext,
    on_sign_in: impl FnOnce(CliSignIn, Option<&str>),
) -> CliProbe {
    let failed = CliProbe {
        sign_in: CliSignIn::Unknown,
        account: None,
        accounts: Vec::new(),
        version: None,
        incompatible: false,
        models: Some(Err(ModelListError::Failed)),
    };
    let args = codex_args(program);
    let Ok((mut child, _guard)) = spawn_login_child(
        BackendKind::Codex,
        program,
        &args,
        ctx,
        Stdio::piped(),
        Stdio::piped(),
        Stdio::null(),
    ) else {
        return failed;
    };
    let Some(stdin) = child.child_mut().stdin.take() else {
        child.kill_tree();
        return failed;
    };
    let Some(stdout) = child.child_mut().stdout.take() else {
        child.kill_tree();
        return failed;
    };
    let mut probe =
        run_codex_probe_protocol(BufReader::new(stdout), stdin, PROBE_TIMEOUT, on_sign_in).await;
    // Only a CLI that answered `initialize` reports a version.
    let answered = probe.version.is_some();
    child.kill_tree();
    let _ = child.wait().await;
    probe.incompatible = false;
    // Old releases fail, exit or wait for input, so ask what they know.
    if !answered && let Some(version) = read_codex_version(program, ctx).await {
        // A broken config ends the CLI too, but then it still knows the command.
        probe.incompatible = !knows_codex_app_server(program, ctx).await;
        probe.version = Some(version);
    }
    probe
}

/// A Codex without `app-server` takes the word as a prompt and shows its general help.
async fn knows_codex_app_server(program: &CliProgram, ctx: &LoginContext) -> bool {
    let args = claude_args(program, &["app-server", "--help"]);
    read_cli_output(BackendKind::Codex, program, &args, ctx, Stdio::null())
        .await
        .is_some_and(|output| {
            output
                .stdout
                .lines()
                .any(|line| line.starts_with("Usage:") && line.contains("app-server"))
        })
}

/// `codex --version` prints `codex-cli 0.125.0`.
async fn read_codex_version(program: &CliProgram, ctx: &LoginContext) -> Option<String> {
    let args = claude_args(program, &["--version"]);
    let output = read_cli_output(BackendKind::Codex, program, &args, ctx, Stdio::null()).await?;
    let line = output
        .stdout
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())?;
    line.split_whitespace()
        .find_map(parse_cli_version)
        .filter(|_| output.success)
}

async fn sign_in_codex(
    method: ProviderLoginMethod,
    program: &CliProgram,
    ctx: &LoginContext,
    progress: mpsc::Sender<LoginProgress>,
    cancel: CancellationToken,
) -> LoginOutcome {
    let args = codex_args(program);
    let (mut child, _guard) = match spawn_login_child(
        BackendKind::Codex,
        program,
        &args,
        ctx,
        Stdio::piped(),
        Stdio::piped(),
        Stdio::null(),
    ) {
        Ok(spawned) => spawned,
        Err(reason) => return LoginOutcome::Failed(reason),
    };
    let Some(stdin) = child.child_mut().stdin.take() else {
        child.kill_tree();
        return LoginOutcome::Failed(ProviderLoginFailure::CliFailed);
    };
    let Some(stdout) = child.child_mut().stdout.take() else {
        child.kill_tree();
        return LoginOutcome::Failed(ProviderLoginFailure::CliFailed);
    };
    let wait_timeout = match method {
        ProviderLoginMethod::Browser => BROWSER_LOGIN_TIMEOUT,
        ProviderLoginMethod::DeviceCode => DEVICE_LOGIN_TIMEOUT,
    };
    let outcome = run_codex_login_protocol(
        BufReader::new(stdout),
        stdin,
        method,
        progress,
        cancel,
        START_REPLY_TIMEOUT,
        wait_timeout,
    )
    .await;
    child.kill_tree();
    let _ = child.wait().await;
    outcome
}

async fn sign_out_codex(program: &CliProgram, ctx: &LoginContext) -> LoginOutcome {
    let args = codex_args(program);
    let (mut child, _guard) = match spawn_login_child(
        BackendKind::Codex,
        program,
        &args,
        ctx,
        Stdio::piped(),
        Stdio::piped(),
        Stdio::null(),
    ) {
        Ok(spawned) => spawned,
        Err(reason) => return LoginOutcome::Failed(reason),
    };
    let Some(stdin) = child.child_mut().stdin.take() else {
        child.kill_tree();
        return LoginOutcome::Failed(ProviderLoginFailure::CliFailed);
    };
    let Some(stdout) = child.child_mut().stdout.take() else {
        child.kill_tree();
        return LoginOutcome::Failed(ProviderLoginFailure::CliFailed);
    };
    let outcome = run_codex_logout_protocol(BufReader::new(stdout), stdin, SIGN_OUT_TIMEOUT).await;
    child.kill_tree();
    let _ = child.wait().await;
    outcome
}

struct CliOutput {
    stdout: String,
    success: bool,
    /// The CLI did not know an option or command.
    rejected: bool,
}

/// Runs a short command. Keeps a bounded part of its output.
async fn read_cli_output(
    backend: BackendKind,
    program: &CliProgram,
    args: &[String],
    ctx: &LoginContext,
    stderr: Stdio,
) -> Option<CliOutput> {
    let Ok((mut child, _guard)) = spawn_login_child(
        backend,
        program,
        args,
        ctx,
        Stdio::null(),
        Stdio::piped(),
        stderr,
    ) else {
        return None;
    };
    let Some(mut stdout) = child.child_mut().stdout.take() else {
        child.kill_tree();
        return None;
    };
    let mut stderr = child.child_mut().stderr.take();
    let read_fut = async {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let read_out = async {
            let mut limited = (&mut stdout).take(MAX_OUTPUT_LINE_BYTES as u64);
            let _ = limited.read_to_end(&mut out).await;
        };
        // Drained together, so that neither pipe can block the other.
        let read_err = async {
            if let Some(stderr) = stderr.as_mut() {
                let mut limited = stderr.take(MAX_PROBE_STDERR_BYTES as u64);
                let _ = limited.read_to_end(&mut err).await;
            }
        };
        tokio::join!(read_out, read_err);
        let success = child.wait().await.is_ok_and(|status| status.success());
        (out, err, success)
    };
    match tokio::time::timeout(PROBE_TIMEOUT, read_fut).await {
        Ok((out, err, success)) => {
            // Never logged; only matched.
            let err = String::from_utf8_lossy(&err).to_ascii_lowercase();
            Some(CliOutput {
                stdout: String::from_utf8_lossy(&out).into_owned(),
                success,
                rejected: !success
                    && (err.contains("unknown option") || err.contains("unknown command")),
            })
        }
        Err(_) => {
            child.kill_tree();
            let _ = child.wait().await;
            None
        }
    }
}

/// `claude auth status` exits with a failure when signed out, so the exit
/// status does not decide the sign-in state.
async fn read_claude_auth_status(program: &CliProgram, ctx: &LoginContext) -> Option<CliOutput> {
    let args = claude_args(program, &["auth", "status", "--json"]);
    read_cli_output(BackendKind::Claude, program, &args, ctx, Stdio::piped()).await
}

async fn read_claude_version(program: &CliProgram, ctx: &LoginContext) -> Option<String> {
    let args = claude_args(program, &["--version"]);
    let output = read_cli_output(BackendKind::Claude, program, &args, ctx, Stdio::null()).await?;
    // The last line, so that a warning a shim prints first does not hide it.
    let line = output
        .stdout
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())?;
    parse_cli_version(line.split_whitespace().next().filter(|_| output.success)?)
}

async fn probe_claude_sign_in(program: &CliProgram, ctx: &LoginContext) -> CliSignIn {
    read_claude_auth_status(program, ctx)
        .await
        .map_or(CliSignIn::Unknown, |output| {
            parse_claude_auth_status(&output.stdout)
        })
}

async fn probe_claude_cli(
    program: &CliProgram,
    ctx: &LoginContext,
    on_sign_in: impl FnOnce(CliSignIn, Option<&str>),
) -> CliProbe {
    let (status, version) = tokio::join!(
        read_claude_auth_status(program, ctx),
        read_claude_version(program, ctx)
    );
    let incompatible = version.is_some() && status.as_ref().is_some_and(|out| out.rejected);
    let status = status.map(|out| out.stdout);
    let on_sign_in = |sign_in| on_sign_in(sign_in, version.as_deref());
    let mut probe = probe_claude_models(program, ctx, status, on_sign_in).await;
    probe.version = version;
    probe.incompatible = incompatible;
    probe
}

async fn probe_claude_models(
    program: &CliProgram,
    ctx: &LoginContext,
    status: Option<String>,
    on_sign_in: impl FnOnce(CliSignIn),
) -> CliProbe {
    let status_json = status.and_then(|text| parse_claude_auth_status_json(&text));
    let sign_in = status_json
        .as_ref()
        .map_or(CliSignIn::Unknown, parse_claude_auth_status_value);
    let account = status_json.as_ref().and_then(hash_claude_account);
    let mut account_info = status_json
        .as_ref()
        .and_then(|val| parse_claude_account_info(val, sign_in, account));

    match sign_in {
        CliSignIn::SignedOut => {
            return CliProbe {
                sign_in,
                account: None,
                accounts: Vec::new(),
                version: None,
                incompatible: false,
                models: None,
            };
        }
        CliSignIn::Unknown | CliSignIn::Expired => {
            return CliProbe {
                sign_in,
                account: None,
                accounts: Vec::new(),
                version: None,
                incompatible: false,
                models: Some(Err(ModelListError::Failed)),
            };
        }
        CliSignIn::SignedIn { .. } => {}
    }

    on_sign_in(sign_in);

    let args = claude_args(
        program,
        &[
            "-p",
            "--verbose",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--safe-mode",
        ],
    );
    let Ok((mut child, _guard)) = spawn_login_child(
        BackendKind::Claude,
        program,
        &args,
        ctx,
        Stdio::piped(),
        Stdio::piped(),
        Stdio::piped(),
    ) else {
        return CliProbe {
            sign_in,
            account,
            accounts: account_info.into_iter().collect(),
            version: None,
            incompatible: false,
            models: Some(Err(ModelListError::Failed)),
        };
    };
    let Some(stdin) = child.child_mut().stdin.take() else {
        child.kill_tree();
        return CliProbe {
            sign_in,
            account,
            accounts: account_info.into_iter().collect(),
            version: None,
            incompatible: false,
            models: Some(Err(ModelListError::Failed)),
        };
    };
    let Some(stdout) = child.child_mut().stdout.take() else {
        child.kill_tree();
        return CliProbe {
            sign_in,
            account,
            accounts: account_info.into_iter().collect(),
            version: None,
            incompatible: false,
            models: Some(Err(ModelListError::Failed)),
        };
    };
    let stderr = child.child_mut().stderr.take();

    let (mut models, init_account) =
        run_claude_models_protocol_with_account(BufReader::new(stdout), stdin, PROBE_TIMEOUT).await;
    child.kill_tree();
    let _ = child.wait().await;
    if let Some(init_acc) = init_account.as_ref() {
        merge_claude_initialize_account(&mut account_info, init_acc, sign_in, account);
    }

    if matches!(models, Err(ModelListError::Failed))
        && let Some(mut stderr) = stderr
    {
        let mut buf = Vec::new();
        let read_err = async {
            let mut limited = (&mut stderr).take(MAX_PROBE_STDERR_BYTES as u64);
            let _ = limited.read_to_end(&mut buf).await;
        };
        let _ = tokio::time::timeout(DRAIN_GRACE, read_err).await;
        // Never log stderr; only check for an unrecognized flag such as `--safe-mode`.
        if String::from_utf8_lossy(&buf)
            .to_ascii_lowercase()
            .contains("unknown option")
        {
            models = Err(ModelListError::Unsupported);
        }
    }

    CliProbe {
        sign_in,
        account,
        accounts: account_info.into_iter().collect(),
        version: None,
        incompatible: false,
        models: Some(models),
    }
}

/// Asks Claude Code for its models. Sends no prompt, so no turn starts.
pub async fn run_claude_models_protocol<R, W>(
    reader: R,
    writer: W,
    timeout: Duration,
) -> Result<Vec<AdvertisedModel>, ModelListError>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    run_claude_models_protocol_with_account(reader, writer, timeout)
        .await
        .0
}

async fn run_claude_models_protocol_with_account<R, W>(
    mut reader: R,
    mut writer: W,
    timeout: Duration,
) -> (Result<Vec<AdvertisedModel>, ModelListError>, Option<Value>)
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let work = async {
        let req = json!({
            "type": "control_request",
            "request_id": CLAUDE_MODELS_REQUEST_ID,
            "request": {
                "subtype": "initialize",
            }
        });
        if write_jsonrpc(&mut writer, &req).await.is_err() {
            return (Err(ModelListError::Failed), None);
        }
        // Keep `writer` alive until the reply arrives so stdin stays open.
        while let Ok(Some(msg)) = read_next_json(&mut reader, MAX_MODEL_LIST_LINE_BYTES).await {
            if msg.get("type").and_then(Value::as_str) != Some("control_response") {
                continue;
            }
            let Some(resp) = msg.get("response") else {
                continue;
            };
            if resp.get("request_id").and_then(Value::as_str) != Some(CLAUDE_MODELS_REQUEST_ID) {
                continue;
            }
            return match resp.get("subtype").and_then(Value::as_str) {
                Some("success") => {
                    let payload = resp.get("response");
                    let init_account = payload.and_then(|p| p.get("account")).cloned();
                    let models = payload
                        .and_then(parse_claude_models)
                        .ok_or(ModelListError::Unsupported);
                    (models, init_account)
                }
                Some("error") => {
                    let is_unsupported = resp.get("error_code").and_then(Value::as_str)
                        == Some("unsupported_request")
                        || resp
                            .get("error")
                            .and_then(Value::as_str)
                            .is_some_and(|m| m.starts_with("Unsupported control request"));
                    if is_unsupported {
                        (Err(ModelListError::Unsupported), None)
                    } else {
                        (Err(ModelListError::Failed), None)
                    }
                }
                _ => (Err(ModelListError::Failed), None),
            };
        }
        (Err(ModelListError::Failed), None)
    };
    let result = tokio::time::timeout(timeout, work)
        .await
        .unwrap_or((Err(ModelListError::Failed), None));
    drop(writer);
    result
}

async fn sign_in_claude(
    method: ProviderLoginMethod,
    program: &CliProgram,
    ctx: &LoginContext,
    progress: mpsc::Sender<LoginProgress>,
    cancel: CancellationToken,
) -> LoginOutcome {
    if !CLAUDE_GUIDED_LOGIN || method != ProviderLoginMethod::Browser {
        return LoginOutcome::Failed(ProviderLoginFailure::Unsupported);
    }
    let args = claude_args(program, &["auth", "login", "--claudeai"]);
    let (mut child, _guard) = match spawn_login_child(
        BackendKind::Claude,
        program,
        &args,
        ctx,
        Stdio::piped(),
        Stdio::piped(),
        Stdio::piped(),
    ) {
        Ok(spawned) => spawned,
        Err(reason) => return LoginOutcome::Failed(reason),
    };

    // Keep stdin open; drain stdout and stderr into nothing so pipes never block
    // and private URLs in output are never captured or logged.
    let _stdin = child.child_mut().stdin.take();
    let stdout_drain = child.child_mut().stdout.take().map(|out| {
        tokio::spawn(async move {
            let _ =
                tokio::io::copy(&mut tokio::io::BufReader::new(out), &mut tokio::io::sink()).await;
        })
    });
    let stderr_drain = child.child_mut().stderr.take().map(|err| {
        tokio::spawn(async move {
            let _ =
                tokio::io::copy(&mut tokio::io::BufReader::new(err), &mut tokio::io::sink()).await;
        })
    });

    let _ = progress.send(LoginProgress::Waiting(None)).await;

    enum WaitResult {
        Exited(io::Result<std::process::ExitStatus>),
        Cancelled,
        TimedOut,
    }

    let wait_res = tokio::select! {
        () = cancel.cancelled() => WaitResult::Cancelled,
        res = tokio::time::timeout(BROWSER_LOGIN_TIMEOUT, child.wait()) => match res {
            Ok(status) => WaitResult::Exited(status),
            Err(_) => WaitResult::TimedOut,
        },
    };

    // Always use `stop_cli_only` so any browser opened by Claude stays alive.
    child.stop_cli_only(CLAUDE_CLI_IMAGE_NAMES);
    for mut drain in [stdout_drain, stderr_drain].into_iter().flatten() {
        if tokio::time::timeout(DRAIN_GRACE, &mut drain).await.is_err() {
            drain.abort();
        }
    }

    match wait_res {
        WaitResult::Cancelled => LoginOutcome::Cancelled,
        WaitResult::TimedOut => LoginOutcome::Failed(ProviderLoginFailure::TimedOut),
        WaitResult::Exited(Ok(status)) if status.success() => {
            let _ = progress.send(LoginProgress::Checking).await;
            match probe_claude_sign_in(program, ctx).await {
                CliSignIn::SignedIn { method } => {
                    LoginOutcome::Succeeded(CliSignIn::SignedIn { method })
                }
                CliSignIn::Unknown => LoginOutcome::Unconfirmed,
                CliSignIn::SignedOut | CliSignIn::Expired => {
                    LoginOutcome::Failed(ProviderLoginFailure::CliFailed)
                }
            }
        }
        WaitResult::Exited(Ok(status)) => {
            warn!(
                backend = "claude",
                exit_code = status.code(),
                "claude auth login exited unsuccessfully"
            );
            LoginOutcome::Failed(ProviderLoginFailure::CliFailed)
        }
        WaitResult::Exited(Err(_)) => LoginOutcome::Failed(ProviderLoginFailure::CliFailed),
    }
}

async fn sign_out_claude(program: &CliProgram, ctx: &LoginContext) -> LoginOutcome {
    let args = claude_args(program, &["auth", "logout"]);
    let (mut child, _guard) = match spawn_login_child(
        BackendKind::Claude,
        program,
        &args,
        ctx,
        Stdio::null(),
        Stdio::null(),
        Stdio::null(),
    ) {
        Ok(spawned) => spawned,
        Err(reason) => return LoginOutcome::Failed(reason),
    };
    let status = match tokio::time::timeout(SIGN_OUT_TIMEOUT, child.wait()).await {
        Ok(Ok(status)) => status,
        Ok(Err(_)) => {
            child.kill_tree();
            return LoginOutcome::Failed(ProviderLoginFailure::CliFailed);
        }
        Err(_) => {
            child.kill_tree();
            let _ = child.wait().await;
            return LoginOutcome::Failed(ProviderLoginFailure::TimedOut);
        }
    };
    if !status.success() {
        return LoginOutcome::Failed(ProviderLoginFailure::CliFailed);
    }
    match probe_claude_sign_in(program, ctx).await {
        CliSignIn::SignedOut => LoginOutcome::Succeeded(CliSignIn::SignedOut),
        CliSignIn::Unknown => LoginOutcome::Unconfirmed,
        CliSignIn::SignedIn { .. } | CliSignIn::Expired => {
            LoginOutcome::Failed(ProviderLoginFailure::CliFailed)
        }
    }
}

async fn write_jsonrpc<W: AsyncWrite + Unpin>(writer: &mut W, msg: &Value) -> io::Result<()> {
    let mut bytes = serde_json::to_vec(msg).map_err(io::Error::other)?;
    bytes.push(b'\n');
    writer.write_all(&bytes).await?;
    writer.flush().await
}

async fn read_bounded_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> io::Result<Option<String>> {
    let mut buf = Vec::new();
    let mut oversized = false;
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            if buf.is_empty() && !oversized {
                return Ok(None);
            }
            break;
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            if !oversized && buf.len() + pos <= max_bytes {
                buf.extend_from_slice(&available[..pos]);
            } else {
                oversized = true;
            }
            reader.consume(pos + 1);
            break;
        }
        let len = available.len();
        if !oversized && buf.len() + len <= max_bytes {
            buf.extend_from_slice(available);
        } else {
            oversized = true;
        }
        reader.consume(len);
    }
    if oversized {
        return Ok(Some(String::new()));
    }
    Ok(Some(String::from_utf8_lossy(&buf).into_owned()))
}

async fn read_next_json<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> io::Result<Option<Value>> {
    while let Some(line) = read_bounded_line(reader, max_bytes).await? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
            return Ok(Some(val));
        }
    }
    Ok(None)
}

async fn send_codex_initialize<R, W>(
    reader: &mut R,
    writer: &mut W,
    timeout: Duration,
) -> Result<Option<String>, ProviderLoginFailure>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let init = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "clientInfo": {
                "name": "zeal",
                "version": env!("CARGO_PKG_VERSION"),
            }
        }
    });
    write_jsonrpc(writer, &init)
        .await
        .map_err(|_| ProviderLoginFailure::CliFailed)?;

    let wait_init = async {
        while let Some(msg) = read_next_json(reader, MAX_OUTPUT_LINE_BYTES)
            .await
            .map_err(|_| ProviderLoginFailure::CliFailed)?
        {
            if msg.get("id").and_then(Value::as_i64) == Some(1) {
                if msg.get("error").is_some() {
                    return Err(ProviderLoginFailure::CliFailed);
                }
                // `userAgent` is `{originator}/{version} ...`. Only the version is kept.
                return Ok(msg
                    .pointer("/result/userAgent")
                    .and_then(Value::as_str)
                    .and_then(|agent| agent.split_once('/'))
                    .and_then(|(_, rest)| rest.split_whitespace().next())
                    .and_then(parse_cli_version));
            }
        }
        Err(ProviderLoginFailure::CliFailed)
    };
    let version = tokio::time::timeout(timeout, wait_init)
        .await
        .map_err(|_| ProviderLoginFailure::TimedOut)??;

    let initialized = json!({
        "jsonrpc": "2.0",
        "method": "initialized",
    });
    write_jsonrpc(writer, &initialized)
        .await
        .map_err(|_| ProviderLoginFailure::CliFailed)?;
    Ok(version)
}

fn classify_rpc_error(err: &Value, is_device: bool) -> ProviderLoginFailure {
    let code = err.get("code").and_then(Value::as_i64);
    match code {
        Some(-32601 | -32602) => ProviderLoginFailure::Unsupported,
        Some(-32600) if is_device => ProviderLoginFailure::Unsupported,
        _ => ProviderLoginFailure::CliFailed,
    }
}

fn hash_codex_account(result: &Value) -> Option<u64> {
    let account = result.get("account")?.as_object()?;
    // shortcut: an API-key account reports no identity (only `{"type":"apiKey"}`),
    // so swapping one key for another looks like the same account. A successful
    // refresh still replaces the list; only a failed one could show the old key's
    // list, marked stale.
    let compact = serde_json::to_string(account).ok()?;
    let mut hasher = DefaultHasher::new();
    compact.hash(&mut hasher);
    Some(hasher.finish())
}

fn classify_model_list_rpc_error(err: &Value) -> ModelListError {
    let code = err.get("code").and_then(Value::as_i64);
    match code {
        Some(-32601) => ModelListError::Unsupported,
        Some(-32600)
            if err
                .get("message")
                .and_then(Value::as_str)
                .is_some_and(|m| m.contains("unknown variant")) =>
        {
            ModelListError::Unsupported
        }
        _ => ModelListError::Failed,
    }
}

async fn fetch_codex_model_list<R, W>(
    reader: &mut R,
    writer: &mut W,
    timeout: Duration,
    observed_rate_limits: &mut Option<Value>,
) -> Result<Vec<AdvertisedModel>, ModelListError>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let work = async {
        let mut req_id: i64 = 3;
        let mut cursor: Option<String> = None;
        let mut seen_cursors: HashSet<String> = HashSet::new();
        let mut seen_ids: HashSet<String> = HashSet::new();
        let mut models: Vec<AdvertisedModel> = Vec::new();

        for _ in 0..MAX_MODEL_LIST_PAGES {
            let params = match &cursor {
                Some(c) => json!({ "cursor": c }),
                None => json!({}),
            };
            let req = json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "method": "model/list",
                "params": params,
            });
            if write_jsonrpc(writer, &req).await.is_err() {
                return Err(ModelListError::Failed);
            }

            let mut page_reply = None;
            while let Ok(Some(msg)) = read_next_json(reader, MAX_MODEL_LIST_LINE_BYTES).await {
                if msg.get("method").and_then(Value::as_str) == Some("account/rateLimits/updated")
                    && let Some(params) = msg.get("params")
                {
                    *observed_rate_limits = Some(params.clone());
                }
                if msg.get("id").and_then(Value::as_i64) == Some(req_id) {
                    page_reply = Some(msg);
                    break;
                }
            }
            let Some(msg) = page_reply else {
                return Err(ModelListError::Failed);
            };
            if let Some(err) = msg.get("error") {
                return Err(classify_model_list_rpc_error(err));
            }
            let Some((page_models, next_cursor)) =
                msg.get("result").and_then(parse_model_list_page)
            else {
                return Err(ModelListError::Failed);
            };
            for model in page_models {
                if seen_ids.insert(model.id.clone()) {
                    if models.len() >= MAX_MODEL_LIST_MODELS {
                        return Err(ModelListError::Failed);
                    }
                    models.push(model);
                }
            }
            match next_cursor {
                None => return Ok(models),
                Some(next) => {
                    if !seen_cursors.insert(next.clone()) {
                        return Err(ModelListError::Failed);
                    }
                    cursor = Some(next);
                    req_id += 1;
                }
            }
        }
        Err(ModelListError::Failed)
    };
    tokio::time::timeout(timeout, work)
        .await
        .unwrap_or(Err(ModelListError::Failed))
}

async fn fetch_codex_rate_limits<R, W>(
    reader: &mut R,
    writer: &mut W,
    timeout: Duration,
) -> Option<Value>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    const RATE_LIMITS_REQ_ID: i64 = 100;
    let work = async {
        let req = json!({
            "jsonrpc": "2.0",
            "id": RATE_LIMITS_REQ_ID,
            "method": "account/rateLimits/read",
            "params": {}
        });
        if write_jsonrpc(writer, &req).await.is_err() {
            return None;
        }
        while let Ok(Some(msg)) = read_next_json(reader, MAX_OUTPUT_LINE_BYTES).await {
            if msg.get("id").and_then(Value::as_i64) == Some(RATE_LIMITS_REQ_ID) {
                if msg.get("error").is_some() {
                    return None;
                }
                return msg.get("result").cloned();
            }
        }
        None
    };
    tokio::time::timeout(timeout.min(Duration::from_secs(5)), work)
        .await
        .ok()
        .flatten()
}

/// Runs the Codex `account/read`, `model/list`, and `account/rateLimits/read` JSON-RPC protocol over generic async streams.
///
/// `on_sign_in` gets the sign-in state and CLI version before the model list is
/// requested.
pub async fn run_codex_probe_protocol<R, W>(
    mut reader: R,
    mut writer: W,
    timeout: Duration,
    on_sign_in: impl FnOnce(CliSignIn, Option<&str>),
) -> CliProbe
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut version = None;
    // Set if the CLI ended or refused before it answered `initialize`.
    let mut refused = false;
    let mut observed_rate_limits: Option<Value> = None;
    let account_work = async {
        version = send_codex_initialize(&mut reader, &mut writer, timeout)
            .await
            .inspect_err(|reason| refused = *reason == ProviderLoginFailure::CliFailed)
            .ok()?;
        let req = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "account/read",
            "params": { "refreshToken": false }
        });
        if write_jsonrpc(&mut writer, &req).await.is_err() {
            return None;
        }
        while let Ok(Some(msg)) = read_next_json(&mut reader, MAX_OUTPUT_LINE_BYTES).await {
            if msg.get("method").and_then(Value::as_str) == Some("account/rateLimits/updated")
                && let Some(params) = msg.get("params")
            {
                observed_rate_limits = Some(params.clone());
            }
            if msg.get("id").and_then(Value::as_i64) == Some(2) {
                if msg.get("error").is_some() {
                    return None;
                }
                let result = msg.get("result")?;
                let sign_in = parse_codex_account_read_result(result);
                let hash = hash_codex_account(result);
                let info = parse_codex_account_info(result, sign_in, hash);
                return Some((sign_in, hash, info));
            }
        }
        None
    };

    let Some((sign_in, account, mut account_info)) = tokio::time::timeout(timeout, account_work)
        .await
        .ok()
        .flatten()
    else {
        return CliProbe {
            sign_in: CliSignIn::Unknown,
            account: None,
            accounts: Vec::new(),
            version,
            incompatible: refused,
            models: Some(Err(ModelListError::Failed)),
        };
    };

    if sign_in == CliSignIn::SignedOut {
        return CliProbe {
            sign_in,
            account,
            accounts: Vec::new(),
            version,
            incompatible: false,
            models: None,
        };
    }

    on_sign_in(sign_in, version.as_deref());
    let models =
        fetch_codex_model_list(&mut reader, &mut writer, timeout, &mut observed_rate_limits).await;
    let rate_limits = fetch_codex_rate_limits(&mut reader, &mut writer, timeout)
        .await
        .or(observed_rate_limits);
    if let (Some(info), Some(limits_val)) = (account_info.as_mut(), rate_limits.as_ref()) {
        let (windows, fallback_plan) = parse_codex_rate_limits(limits_val);
        if info.plan.is_none() {
            info.plan = fallback_plan;
        }
        if !windows.is_empty() {
            info.quota_status = ProviderQuotaStatus::Reported;
            info.quota_windows = windows;
            info.quota_updated_at_unix = Some(current_unix_secs());
        }
    }
    CliProbe {
        sign_in,
        account,
        accounts: account_info.into_iter().collect(),
        version,
        incompatible: false,
        models: Some(models),
    }
}

/// Runs the Codex `account/logout` JSON-RPC protocol over generic async streams.
pub async fn run_codex_logout_protocol<R, W>(
    mut reader: R,
    mut writer: W,
    timeout: Duration,
) -> LoginOutcome
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let work = async {
        if let Err(reason) = send_codex_initialize(&mut reader, &mut writer, timeout).await {
            return LoginOutcome::Failed(reason);
        }
        let req = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "account/logout",
            "params": {}
        });
        if write_jsonrpc(&mut writer, &req).await.is_err() {
            return LoginOutcome::Failed(ProviderLoginFailure::CliFailed);
        }
        while let Ok(Some(msg)) = read_next_json(&mut reader, MAX_OUTPUT_LINE_BYTES).await {
            if msg.get("id").and_then(Value::as_i64) == Some(2) {
                if let Some(err) = msg.get("error") {
                    return LoginOutcome::Failed(classify_rpc_error(err, false));
                }
                return LoginOutcome::Succeeded(CliSignIn::SignedOut);
            }
        }
        LoginOutcome::Failed(ProviderLoginFailure::CliFailed)
    };
    tokio::time::timeout(timeout, work)
        .await
        .unwrap_or(LoginOutcome::Failed(ProviderLoginFailure::TimedOut))
}

/// Runs the Codex `account/login/start` + `account/login/completed` JSON-RPC
/// protocol over generic async streams.
pub async fn run_codex_login_protocol<R, W>(
    mut reader: R,
    mut writer: W,
    method: ProviderLoginMethod,
    progress: mpsc::Sender<LoginProgress>,
    cancel: CancellationToken,
    start_timeout: Duration,
    wait_timeout: Duration,
) -> LoginOutcome
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    if cancel.is_cancelled() {
        return LoginOutcome::Cancelled;
    }

    let is_device = method == ProviderLoginMethod::DeviceCode;
    let init_res = tokio::select! {
        () = cancel.cancelled() => return LoginOutcome::Cancelled,
        res = send_codex_initialize(&mut reader, &mut writer, start_timeout) => res,
    };
    if let Err(reason) = init_res {
        return LoginOutcome::Failed(reason);
    }

    let login_type = match method {
        ProviderLoginMethod::Browser => "chatgpt",
        ProviderLoginMethod::DeviceCode => "chatgptDeviceCode",
    };
    let start_req = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "account/login/start",
        "params": { "type": login_type }
    });
    if write_jsonrpc(&mut writer, &start_req).await.is_err() {
        return LoginOutcome::Failed(ProviderLoginFailure::CliFailed);
    }

    let start_reply = tokio::select! {
        () = cancel.cancelled() => return LoginOutcome::Cancelled,
        res = tokio::time::timeout(start_timeout, async {
            while let Some(msg) = read_next_json(&mut reader, MAX_OUTPUT_LINE_BYTES)
                .await
                .map_err(|_| ProviderLoginFailure::CliFailed)?
            {
                if msg.get("id").and_then(Value::as_i64) == Some(2) {
                    return Ok(msg);
                }
            }
            Err(ProviderLoginFailure::CliFailed)
        }) => match res {
            Ok(Ok(msg)) => msg,
            Ok(Err(reason)) => return LoginOutcome::Failed(reason),
            Err(_) => return LoginOutcome::Failed(ProviderLoginFailure::TimedOut),
        }
    };

    if let Some(err) = start_reply.get("error") {
        return LoginOutcome::Failed(classify_rpc_error(err, is_device));
    }

    let Some(result) = start_reply.get("result") else {
        return LoginOutcome::Failed(ProviderLoginFailure::CliFailed);
    };
    let Some(cli_login_id) = result
        .get("loginId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
    else {
        return LoginOutcome::Failed(ProviderLoginFailure::CliFailed);
    };

    let prompt = match method {
        ProviderLoginMethod::Browser => {
            let Some(url) = result
                .get("authUrl")
                .and_then(Value::as_str)
                .and_then(validate_login_url)
            else {
                return LoginOutcome::Failed(ProviderLoginFailure::CliFailed);
            };
            LoginPrompt {
                url,
                user_code: None,
            }
        }
        ProviderLoginMethod::DeviceCode => {
            let Some(url) = result
                .get("verificationUrl")
                .and_then(Value::as_str)
                .and_then(validate_login_url)
            else {
                return LoginOutcome::Failed(ProviderLoginFailure::CliFailed);
            };
            let Some(user_code) = result
                .get("userCode")
                .and_then(Value::as_str)
                .and_then(validate_user_code)
            else {
                return LoginOutcome::Failed(ProviderLoginFailure::CliFailed);
            };
            LoginPrompt {
                url,
                user_code: Some(user_code),
            }
        }
    };

    let _ = progress.send(LoginProgress::Waiting(Some(prompt))).await;

    let deadline = tokio::time::Instant::now() + wait_timeout;
    loop {
        let next = tokio::select! {
            () = cancel.cancelled() => {
                let cancel_req = json!({
                    "jsonrpc": "2.0",
                    "id": 3,
                    "method": "account/login/cancel",
                    "params": { "loginId": cli_login_id }
                });
                let _ = write_jsonrpc(&mut writer, &cancel_req).await;
                // The sign-in can complete before the cancel arrives. That
                // result stands.
                let completed = tokio::time::timeout(CANCEL_GRACE, async {
                    while let Ok(Some(msg)) =
                        read_next_json(&mut reader, MAX_OUTPUT_LINE_BYTES).await
                    {
                        if let Some(success) = login_completed(&msg, &cli_login_id) {
                            return success;
                        }
                        if msg.get("id").and_then(Value::as_i64) == Some(3)
                            && msg.pointer("/result/status").and_then(Value::as_str)
                                != Some("notFound")
                        {
                            break;
                        }
                    }
                    false
                })
                .await
                .unwrap_or(false);
                return if completed {
                    codex_succeeded()
                } else {
                    LoginOutcome::Cancelled
                };
            }
            res = tokio::time::timeout_at(
                deadline,
                read_next_json(&mut reader, MAX_OUTPUT_LINE_BYTES),
            ) => match res {
                Ok(Ok(Some(msg))) => msg,
                Ok(Ok(None)) | Ok(Err(_)) => {
                    return LoginOutcome::Failed(ProviderLoginFailure::CliFailed);
                }
                Err(_) => return LoginOutcome::Failed(ProviderLoginFailure::TimedOut),
            }
        };

        if let Some(success) = login_completed(&next, &cli_login_id) {
            return if success {
                codex_succeeded()
            } else {
                LoginOutcome::Failed(ProviderLoginFailure::CliFailed)
            };
        }
    }
}

/// Reads the success flag of an `account/login/completed` notification for `login_id`.
fn login_completed(msg: &Value, login_id: &str) -> Option<bool> {
    if msg.get("method").and_then(Value::as_str) != Some("account/login/completed") {
        return None;
    }
    let params = msg.get("params")?;
    (params.get("loginId").and_then(Value::as_str) == Some(login_id))
        .then(|| params.get("success").and_then(Value::as_bool) == Some(true))
}

const fn codex_succeeded() -> LoginOutcome {
    LoginOutcome::Succeeded(CliSignIn::SignedIn {
        method: CliAuthMethod::Subscription,
    })
}

fn agy_models(output: &str) -> Vec<AdvertisedModel> {
    output
        .lines()
        .filter_map(|line| {
            let (id, name) = line.split_once('\t')?;
            if id.is_empty()
                || id.len() > 128
                || !id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-._/".contains(&b))
                || name.trim().is_empty()
                || name.len() > 160
                || name.contains(char::is_control)
            {
                return None;
            }
            Some(AdvertisedModel {
                id: id.into(),
                display_name: name.into(),
                description: String::new(),
                is_default: false,
                reasoning_efforts: vec![],
                default_reasoning_effort: None,
                input_modalities: vec![],
                context_window_tokens: None,
            })
        })
        .take(128)
        .collect()
}

fn agy_windows(output: &str) -> Vec<ProviderQuotaWindow> {
    output
        .lines()
        .filter_map(|line| {
            let mut fields = line.split('\t');
            let pool = match fields.next()? {
                "Gemini Models" => "Gemini",
                "Claude and GPT models" => "Claude/GPT",
                _ => return None,
            };
            let (period, minutes) = match fields.next()? {
                "Weekly Limit Remaining" => ("week", 10080),
                "Five Hour Limit Remaining" => ("5h", 300),
                _ => return None,
            };
            let remaining = fields.next()?.strip_suffix('%')?.parse::<u8>().ok()?;
            Some(ProviderQuotaWindow {
                label: format!("{pool} {period}"),
                used_percent: 100u8.checked_sub(remaining)?,
                window_minutes: Some(minutes),
                resets_at_unix: None,
            })
        })
        .take(4)
        .collect()
}

#[test]
fn agy_parses_named_limits_and_rejects_invalid_percentages() {
    assert_eq!(
        agy_models("bad\ngemini-4-neon-high\tGemini Neon (High)")[0].id,
        "gemini-4-neon-high"
    );
    let windows = agy_windows(
        "Gemini Models\tWeekly Limit Remaining\t34%\t\nGemini Models\tFive Hour Limit Remaining\t101%\t",
    );
    assert_eq!(windows.len(), 1);
    assert_eq!(windows[0].used_percent, 66);
}
