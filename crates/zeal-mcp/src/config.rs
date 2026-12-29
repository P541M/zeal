//! MCP server configuration and static validation.

use reqwest::header::{HeaderName, HeaderValue};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fmt;
use std::ops::Range;
use url::{Host, Url};
use zeal_process::is_provider_credential_env_name;
use zeal_protocol::redact_secrets;

/// Maximum per-call timeout accepted in global MCP server configuration.
pub const MAX_TIMEOUT_SECS: u64 = 600;

/// Reference to a runtime environment variable (`"env:NAME"`) or OS keychain secret
/// (`"secret:NAME"`). Holds only the name, never a resolved value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValueRef {
    Env(String),
    Secret(String),
}

impl fmt::Display for ValueRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Env(name) => write!(f, "env:{name}"),
            Self::Secret(name) => write!(f, "secret:{name}"),
        }
    }
}

impl Serialize for ValueRef {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for ValueRef {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        if let Some(name) = raw.strip_prefix("env:") {
            if name.is_empty() {
                return Err(serde::de::Error::custom(
                    "expected \"env:<NAME>\" with a non-empty variable name",
                ));
            }
            return Ok(Self::Env(name.to_string()));
        }
        if let Some(name) = raw.strip_prefix("secret:") {
            if name.is_empty() {
                return Err(serde::de::Error::custom(
                    "expected \"secret:<NAME>\" with a non-empty secret name",
                ));
            }
            return Ok(Self::Secret(name.to_string()));
        }
        Err(serde::de::Error::custom(
            "expected \"env:<NAME>\" or \"secret:<NAME>\"",
        ))
    }
}

/// Trust origin of an MCP server configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    Global,
    Plugin,
    Project,
}

/// Configuration for one MCP server under `[mcp.servers.<name>]` or plugin `[server]`.
///
/// Implements [`fmt::Debug`] manually so plain `env`/`headers` values and URL details
/// are never printed when `ZealConfig` is logged or formatted.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct McpServerConfig {
    pub command: Vec<String>,
    pub url: Option<String>,
    pub timeout_secs: Option<u64>,
    pub env: BTreeMap<String, String>,
    pub env_from: BTreeMap<String, ValueRef>,
    pub headers: BTreeMap<String, String>,
    pub headers_from: BTreeMap<String, ValueRef>,
    pub bearer_from: Option<ValueRef>,
}

impl fmt::Debug for McpServerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let program = self.command.first().map(String::as_str);
        let url_host = self.url.as_deref().map(url_host);
        let env_keys: Vec<&str> = self.env.keys().map(String::as_str).collect();
        let header_keys: Vec<&str> = self.headers.keys().map(String::as_str).collect();

        f.debug_struct("McpServerConfig")
            .field("program", &program)
            .field("args_len", &self.command.len().saturating_sub(1))
            .field("url_host", &url_host)
            .field("timeout_secs", &self.timeout_secs)
            .field("env_keys", &env_keys)
            .field("env_from", &self.env_from)
            .field("header_keys", &header_keys)
            .field("headers_from", &self.headers_from)
            .field("bearer_from", &self.bearer_from)
            .finish()
    }
}

/// The host that a request to `raw` really goes to, by the same rules as the HTTP client.
#[must_use]
pub fn url_host(raw: &str) -> String {
    Url::parse(raw)
        .ok()
        .and_then(|url| url.host_str().map(str::to_string))
        .unwrap_or_else(|| "<invalid-url>".to_string())
}

/// Describes a TOML error by line and reason. The error's own text quotes the
/// failing line, which can hold a token.
#[must_use]
pub fn describe_toml_error(text: &str, message: &str, span: Option<Range<usize>>) -> String {
    // The value can span lines, so it goes first.
    let mut reason = message.to_string();
    // `invalid type: string "<value>", expected ...` or `unknown variant `<value>`, expected ...`
    if let Some(expected) = reason.rfind(", expected ")
        && let Some(value) = reason[..expected].find(['"', '`'])
    {
        reason.replace_range(value..expected, "");
        reason = reason.replace(" , expected", ", expected");
    }
    let reason = redact_secrets(reason.lines().next().unwrap_or("invalid TOML"));
    match span.and_then(|span| text.get(..span.start)) {
        Some(before) => format!("line {}: {reason}", before.matches('\n').count() + 1),
        None => reason,
    }
}

/// Checks every static rule of spec §3.1 that needs no file access.
///
/// Error messages name the server and key only, and never quote plain values or URLs.
pub fn validate(name: &str, cfg: &McpServerConfig, origin: Origin) -> Result<(), String> {
    validate_name(name)?;

    let has_command = !cfg.command.is_empty();
    let has_url = cfg.url.is_some();
    match (has_command, has_url) {
        (true, true) => {
            return Err(format!(
                "MCP server '{name}': specify either 'command' or 'url', not both"
            ));
        }
        (false, false) => {
            return Err(format!(
                "MCP server '{name}': specify either 'command' or 'url'"
            ));
        }
        (true, false) => {
            if cfg.command[0].trim().is_empty() {
                return Err(format!(
                    "MCP server '{name}': 'command' program must not be empty"
                ));
            }
            if origin == Origin::Project {
                for (idx, arg) in cfg.command.iter().enumerate() {
                    if redact_secrets(arg) != *arg {
                        return Err(format!(
                            "MCP server '{name}': 'command' argument {idx} looks like a secret; use 'env_from' instead"
                        ));
                    }
                }
            }
        }
        (false, true) => {
            if let Some(raw_url) = cfg.url.as_deref() {
                validate_url(name, raw_url, origin)?;
            }
        }
    }

    if let Some(timeout) = cfg.timeout_secs {
        if origin == Origin::Project {
            return Err(format!(
                "MCP server '{name}': 'timeout_secs' is not allowed in project config"
            ));
        }
        if timeout == 0 || timeout > MAX_TIMEOUT_SECS {
            return Err(format!(
                "MCP server '{name}': 'timeout_secs' must be between 1 and {MAX_TIMEOUT_SECS}"
            ));
        }
    }

    for (key, val) in &cfg.env {
        validate_env_name(name, key)?;
        if origin == Origin::Project && redact_secrets(val) != *val {
            return Err(format!(
                "MCP server '{name}': env '{key}' looks like a secret; use 'env_from' instead"
            ));
        }
    }

    for (key, vref) in &cfg.env_from {
        validate_env_name(name, key)?;
        validate_value_ref(name, "env_from", key, vref, origin)?;
    }

    for (key, val) in &cfg.headers {
        validate_header_name(name, key)?;
        if key.eq_ignore_ascii_case("authorization") {
            return Err(format!(
                "MCP server '{name}': header 'Authorization' must use 'bearer_from' or 'headers_from'"
            ));
        }
        if HeaderValue::from_str(val).is_err() {
            return Err(format!(
                "MCP server '{name}': header '{key}' has an invalid value"
            ));
        }
        if origin == Origin::Project && redact_secrets(val) != *val {
            return Err(format!(
                "MCP server '{name}': header '{key}' looks like a secret; use 'headers_from' instead"
            ));
        }
    }

    for (key, vref) in &cfg.headers_from {
        validate_header_name(name, key)?;
        validate_value_ref(name, "headers_from", key, vref, origin)?;
    }

    if let Some(ref vref) = cfg.bearer_from {
        validate_value_ref(name, "bearer_from", "bearer_from", vref, origin)?;
    }

    Ok(())
}

fn validate_name(name: &str) -> Result<(), String> {
    if name.starts_with("project-") {
        return Err(format!(
            "MCP server '{name}': the 'project-' prefix is reserved"
        ));
    }
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > 20 {
        return Err(format!(
            "MCP server '{name}': name must be 1 to 20 characters matching [a-z0-9][a-z0-9-]*"
        ));
    }
    let first = bytes[0];
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return Err(format!(
            "MCP server '{name}': name must start with a lowercase letter or digit"
        ));
    }
    if !bytes[1..]
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
    {
        return Err(format!(
            "MCP server '{name}': name may contain only lowercase letters, digits, and '-'"
        ));
    }
    Ok(())
}

fn validate_url(name: &str, raw_url: &str, origin: Origin) -> Result<(), String> {
    let parsed = Url::parse(raw_url)
        .map_err(|_| format!("MCP server '{name}': 'url' is not a valid URL"))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(format!(
            "MCP server '{name}': 'url' must not contain user info"
        ));
    }
    match parsed.scheme() {
        "https" => {
            if parsed.host().is_none() {
                return Err(format!("MCP server '{name}': 'url' must include a host"));
            }
        }
        "http" => {
            let is_loopback = match parsed.host() {
                Some(Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
                Some(Host::Ipv4(ip)) => ip.is_loopback(),
                Some(Host::Ipv6(ip)) => ip.is_loopback(),
                None => false,
            };
            if !is_loopback {
                return Err(format!(
                    "MCP server '{name}': plain 'http' is allowed for loopback hosts only"
                ));
            }
        }
        _ => {
            return Err(format!(
                "MCP server '{name}': 'url' must use 'https' (or 'http' for loopback)"
            ));
        }
    }
    if origin == Origin::Project && redact_secrets(raw_url) != raw_url {
        return Err(format!(
            "MCP server '{name}': 'url' looks like it contains a secret"
        ));
    }
    Ok(())
}

fn validate_env_name(server: &str, key: &str) -> Result<(), String> {
    if key.is_empty() || key.contains('=') || key.chars().any(char::is_control) {
        return Err(format!(
            "MCP server '{server}': invalid environment variable name"
        ));
    }
    Ok(())
}

fn validate_header_name(server: &str, key: &str) -> Result<(), String> {
    if HeaderName::from_bytes(key.as_bytes()).is_err() {
        return Err(format!("MCP server '{server}': invalid HTTP header name"));
    }
    Ok(())
}

fn validate_value_ref(
    server: &str,
    field: &str,
    key: &str,
    vref: &ValueRef,
    origin: Origin,
) -> Result<(), String> {
    match vref {
        ValueRef::Env(var) => {
            if var.is_empty()
                || var.contains('=')
                || var.chars().any(|c| c.is_whitespace() || c.is_control())
            {
                return Err(format!(
                    "MCP server '{server}': {field} '{key}' has an invalid environment variable name"
                ));
            }
            if origin == Origin::Project {
                let upper = var.to_ascii_uppercase();
                if upper.starts_with("ZEAL_") {
                    return Err(format!(
                        "MCP server '{server}': project servers may not reference '{var}'"
                    ));
                }
                if is_provider_credential_env_name(OsStr::new(var)) {
                    return Err(format!(
                        "MCP server '{server}': project servers may not reference provider key '{var}'"
                    ));
                }
            }
        }
        ValueRef::Secret(sec) => {
            if origin == Origin::Project {
                return Err(format!(
                    "MCP server '{server}': project servers may not reference Zeal secrets"
                ));
            }
            if sec.is_empty() || sec.chars().any(|c| c.is_whitespace() || c.is_control()) {
                return Err(format!(
                    "MCP server '{server}': {field} '{key}' has an invalid secret name"
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn stdio_cfg() -> McpServerConfig {
        McpServerConfig {
            command: vec!["fake-mcp".to_string(), "--stdio".to_string()],
            ..Default::default()
        }
    }

    fn http_cfg(url: &str) -> McpServerConfig {
        McpServerConfig {
            url: Some(url.to_string()),
            ..Default::default()
        }
    }

    #[test]
    fn toml_errors_have_a_line_but_no_value() {
        let text = "command = []\nenv = \"plain \\\"secret\\\" value\"\n";
        let err = toml::from_str::<McpServerConfig>(text).expect_err("wrong type");
        let shown = describe_toml_error(text, err.message(), err.span());
        assert_eq!(shown, "line 2: invalid type: string, expected a map");
        assert_eq!(describe_toml_error("", "odd", None), "odd");
        let shown = describe_toml_error(
            "",
            "invalid type: string \"one\ntwo\", expected a map\nhelp",
            None,
        );
        assert_eq!(shown, "invalid type: string, expected a map");
    }

    #[test]
    fn validate_accepts_and_refuses() {
        let cases: Vec<(&str, &str, McpServerConfig, Origin, bool)> = vec![
            ("global stdio", "docs", stdio_cfg(), Origin::Global, true),
            (
                "global https",
                "docs",
                http_cfg("https://mcp.example.com/v1"),
                Origin::Global,
                true,
            ),
            (
                "global loopback ipv4",
                "local-1",
                http_cfg("http://127.0.0.1:8080/mcp"),
                Origin::Global,
                true,
            ),
            (
                "global loopback localhost",
                "local-2",
                http_cfg("http://localhost:8080/mcp"),
                Origin::Global,
                true,
            ),
            (
                "global loopback ipv6",
                "local-3",
                http_cfg("http://[::1]:8080/mcp"),
                Origin::Global,
                true,
            ),
            ("project stdio", "docs", stdio_cfg(), Origin::Project, true),
            (
                "both command and url",
                "docs",
                McpServerConfig {
                    command: vec!["fake".to_string()],
                    url: Some("https://mcp.example.com".to_string()),
                    ..Default::default()
                },
                Origin::Global,
                false,
            ),
            (
                "neither command nor url",
                "docs",
                McpServerConfig::default(),
                Origin::Global,
                false,
            ),
            (
                "http to remote host",
                "docs",
                http_cfg("http://mcp.example.com/v1"),
                Origin::Global,
                false,
            ),
            (
                "userinfo in url",
                "docs",
                http_cfg("https://user:secretpass@mcp.example.com/v1"),
                Origin::Global,
                false,
            ),
            (
                "reserved project- prefix",
                "project-docs",
                stdio_cfg(),
                Origin::Global,
                false,
            ),
            (
                "name too long",
                "abcdefghijklmnopqrstu",
                stdio_cfg(),
                Origin::Global,
                false,
            ),
            (
                "name with uppercase",
                "Docs",
                stdio_cfg(),
                Origin::Global,
                false,
            ),
            (
                "name starting with dash",
                "-docs",
                stdio_cfg(),
                Origin::Global,
                false,
            ),
            (
                "plain authorization header",
                "docs",
                McpServerConfig {
                    url: Some("https://mcp.example.com".to_string()),
                    headers: BTreeMap::from([(
                        "Authorization".to_string(),
                        "Bearer super-secret-token-value".to_string(),
                    )]),
                    ..Default::default()
                },
                Origin::Global,
                false,
            ),
            (
                "project secret ref in env_from",
                "docs",
                McpServerConfig {
                    command: vec!["fake".to_string()],
                    env_from: BTreeMap::from([(
                        "API_TOKEN".to_string(),
                        ValueRef::Secret("github".to_string()),
                    )]),
                    ..Default::default()
                },
                Origin::Project,
                false,
            ),
            (
                "project secret ref in bearer_from",
                "docs",
                McpServerConfig {
                    url: Some("https://mcp.example.com".to_string()),
                    bearer_from: Some(ValueRef::Secret("github".to_string())),
                    ..Default::default()
                },
                Origin::Project,
                false,
            ),
            (
                "project timeout_secs",
                "docs",
                McpServerConfig {
                    command: vec!["fake".to_string()],
                    timeout_secs: Some(30),
                    ..Default::default()
                },
                Origin::Project,
                false,
            ),
            (
                "project env ZEAL_X",
                "docs",
                McpServerConfig {
                    command: vec!["fake".to_string()],
                    env_from: BTreeMap::from([(
                        "X".to_string(),
                        ValueRef::Env("ZEAL_X".to_string()),
                    )]),
                    ..Default::default()
                },
                Origin::Project,
                false,
            ),
            (
                "project env ANTHROPIC_API_KEY",
                "docs",
                McpServerConfig {
                    command: vec!["fake".to_string()],
                    env_from: BTreeMap::from([(
                        "KEY".to_string(),
                        ValueRef::Env("ANTHROPIC_API_KEY".to_string()),
                    )]),
                    ..Default::default()
                },
                Origin::Project,
                false,
            ),
            (
                "project env ANTHROPIC_AUTH_TOKEN",
                "docs",
                McpServerConfig {
                    command: vec!["fake".to_string()],
                    env_from: BTreeMap::from([(
                        "KEY".to_string(),
                        ValueRef::Env("ANTHROPIC_AUTH_TOKEN".to_string()),
                    )]),
                    ..Default::default()
                },
                Origin::Project,
                false,
            ),
            (
                "project plain api key in env",
                "docs",
                McpServerConfig {
                    command: vec!["fake".to_string()],
                    env: BTreeMap::from([(
                        "TOKEN".to_string(),
                        "sk-ant-1234567890abcdef".to_string(),
                    )]),
                    ..Default::default()
                },
                Origin::Project,
                false,
            ),
            (
                "project allowed env_from",
                "docs",
                McpServerConfig {
                    command: vec!["fake".to_string()],
                    env_from: BTreeMap::from([(
                        "DOCS_TOKEN".to_string(),
                        ValueRef::Env("DOCS_TOKEN".to_string()),
                    )]),
                    ..Default::default()
                },
                Origin::Project,
                true,
            ),
        ];

        for (label, name, cfg, origin, expect_ok) in cases {
            let res = validate(name, &cfg, origin);
            assert_eq!(
                res.is_ok(),
                expect_ok,
                "case '{label}' expected ok={expect_ok}, got {res:?}"
            );
            if let Err(err) = res {
                assert!(
                    !err.contains("secretpass")
                        && !err.contains("super-secret-token-value")
                        && !err.contains("sk-ant-1234567890abcdef"),
                    "error for '{label}' must not quote values: {err}"
                );
            }
        }
    }
}
