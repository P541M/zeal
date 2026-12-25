//! Unified MCP client over stdio or Streamable HTTP transport.

use crate::clean::Cleaner;
use crate::http::HttpClient;
use crate::stdio::StdioClient;
use crate::{Limits, ManagerHooks, McpError, Resolver, ServerSpec, ToolInfo, ToolResult};
use serde_json::Value;
use std::collections::BTreeMap;
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use url::Url;

const SENSITIVE_KEY_SUBSTRINGS: &[&str] = &["token", "key", "secret", "password", "auth", "cookie"];

fn is_sensitive_key(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    SENSITIVE_KEY_SUBSTRINGS
        .iter()
        .any(|needle| lower.contains(needle))
}

/// Whether a value written openly in the configuration is hidden in everything the server
/// says. `AUTH_PROVIDER = "github"` is no secret, and hiding it would hide ordinary words.
fn is_plain_secret(name: &str, value: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let certain = ["token", "secret", "password", "cookie"]
        .iter()
        .any(|needle| lower.contains(needle));
    let word = value
        .chars()
        .all(|c| c.is_ascii_alphabetic() || matches!(c, '-' | '_'));
    is_sensitive_key(name) && (certain || !word)
}

/// Values of query parameters with a sensitive name, as written in the URL and decoded.
fn sensitive_query_values(raw_url: &str) -> Vec<String> {
    let Ok(url) = Url::parse(raw_url) else {
        return Vec::new();
    };
    let mut values = Vec::new();
    for pair in url.query().unwrap_or("").split('&') {
        for (name, value) in url::form_urlencoded::parse(pair.as_bytes()) {
            if is_sensitive_key(&name) && !value.is_empty() {
                values.push(value.into_owned());
                values.extend(pair.split_once('=').map(|(_, written)| written.to_string()));
            }
        }
    }
    values
}

/// Active MCP server connection (either stdio child process or Streamable HTTP endpoint).
pub enum McpClient {
    Stdio(StdioClient),
    Http(HttpClient),
}

impl McpClient {
    /// Resolves configured references, connects to the server, completes protocol detection
    /// and handshake, and returns the connected client alongside its initial tool list.
    pub async fn connect(
        spec: &ServerSpec,
        resolver: &Resolver,
        hooks: &ManagerHooks,
        limits: &Limits,
    ) -> Result<(Self, Vec<ToolInfo>), McpError> {
        let mut resolved_secrets: Vec<String> = Vec::new();
        let mut resolved_env = BTreeMap::new();
        let mut resolved_headers = BTreeMap::new();
        let mut resolved_bearer: Option<String> = None;

        // Also treat plain env and headers values with sensitive key names as secrets.
        for (k, v) in &spec.config.env {
            if is_plain_secret(k, v) {
                resolved_secrets.push(v.clone());
            }
        }
        for (k, v) in &spec.config.headers {
            if is_plain_secret(k, v) {
                resolved_secrets.push(v.clone());
            }
        }

        if let Some(url) = &spec.config.url {
            resolved_secrets.extend(sensitive_query_values(url));
        }

        for (k, vref) in &spec.config.env_from {
            let val = resolver(vref)
                .map_err(|msg| McpError::Start(Cleaner::default().clean_detail(&msg)))?;
            resolved_secrets.push(val.clone());
            resolved_env.insert(k.clone(), val);
        }

        for (k, vref) in &spec.config.headers_from {
            let val = resolver(vref)
                .map_err(|msg| McpError::Start(Cleaner::default().clean_detail(&msg)))?;
            resolved_secrets.push(val.clone());
            resolved_headers.insert(k.clone(), val);
        }

        if let Some(ref vref) = spec.config.bearer_from {
            let val = resolver(vref)
                .map_err(|msg| McpError::Start(Cleaner::default().clean_detail(&msg)))?;
            resolved_secrets.push(val.clone());
            resolved_bearer = Some(val);
        }

        let cleaner = Cleaner::new(resolved_secrets);

        if !spec.config.command.is_empty() {
            let (stdio, tools) =
                StdioClient::start(spec, &resolved_env, cleaner, hooks, limits).await?;
            Ok((Self::Stdio(stdio), tools))
        } else if spec.config.url.is_some() {
            let (http, tools) = HttpClient::start(
                spec,
                &resolved_headers,
                resolved_bearer.as_deref(),
                cleaner,
                limits,
            )
            .await?;
            Ok((Self::Http(http), tools))
        } else {
            Err(McpError::Start(
                "MCP server has neither 'command' nor 'url'".to_string(),
            ))
        }
    }

    /// Invokes a tool on the connected server.
    pub async fn call_tool(
        &self,
        tool: &str,
        args: Value,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<ToolResult, McpError> {
        match self {
            Self::Stdio(s) => s.call_tool(tool, args, timeout, cancel).await,
            Self::Http(h) => h.call_tool(tool, args, timeout, cancel).await,
        }
    }

    /// Returns true if this client uses the stdio child-process transport.
    #[must_use]
    pub fn is_stdio(&self) -> bool {
        matches!(self, Self::Stdio(_))
    }

    /// Number of listed tools that can't be offered, because their name is unusable or an
    /// annotation is invalid.
    #[must_use]
    pub fn left_out(&self) -> usize {
        match self {
            Self::Stdio(s) => s.left_out(),
            Self::Http(h) => h.left_out(),
        }
    }

    /// Returns true if the underlying transport has closed.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        match self {
            Self::Stdio(s) => s.is_closed(),
            Self::Http(_) => false,
        }
    }

    /// Stops the server (terminates stdio process tree; no-op for stateless/HTTP).
    pub async fn stop(&self) {
        if let Self::Stdio(s) = self {
            s.stop().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_configuration_values_are_not_secrets() {
        assert!(!is_plain_secret("AUTH_PROVIDER", "github"));
        assert!(!is_plain_secret("KEYBOARD_LAYOUT", "us-international"));
        assert!(!is_plain_secret("LANG", "a1b2c3d4"));
        assert!(is_plain_secret("API_KEY", "a1b2c3d4"));
        assert!(is_plain_secret("Authorization", "Basic abc123"));
        // These names leave no doubt, whatever the value looks like.
        assert!(is_plain_secret("DB_PASSWORD", "correcthorse"));
        assert!(is_plain_secret("API_TOKEN", "abcdefgh"));
    }
}
