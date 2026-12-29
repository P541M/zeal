//! Narrow, credential-isolated GitHub.com REST client and account manager.
//!
//! Security boundaries:
//! - Fixed `https://api.github.com` base URL; Enterprise hosts and redirects are rejected.
//! - Read and write credentials live in distinct OS keychain entries outside MCP/LLM secrets.
//! - Read paths never consult write credentials, even after 401/403/404 responses.
//! - Write paths require verified, case-insensitively matching read/write GitHub identities,
//!   distinct tokens (checked with constant-time equality), and an explicit per-repository grant.
//! - Non-secret metadata and repo grants live only in global owner-only state; project
//!   `.zeal/config.toml` cannot supply hosts, credentials, or write grants.

use crate::acl::replace_owner_only_file;
use crate::config::GitHubAccountConfig;
use crate::permissions::redact_secrets;
use crate::store::now_unix_secs;
use futures_util::StreamExt;
use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Duration;
use subtle::ConstantTimeEq;
use thiserror::Error;
use tracing::warn;
use url::Url;
use zeal_llm::{SecretStore, SecretString};
use zeal_protocol::{GitHubAccountSummary, GitHubCredentialRole, GitHubTokenInput, PullKey};

/// Fixed GitHub.com REST API base URL (Enterprise hosts are out of scope).
pub const GITHUB_API_BASE: &str = "https://api.github.com";

/// Per-request deadline for GitHub API calls.
pub const GITHUB_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

/// Maximum response body size accepted for GitHub JSON API responses (1 MiB).
pub const GITHUB_MAX_JSON_BYTES: usize = 1024 * 1024;

/// GitHub REST API version header value.
pub const GITHUB_API_VERSION: &str = "2022-11-28";

/// Maximum accepted GitHub personal access token byte length.
const MAX_TOKEN_BYTES: usize = 4096;

/// Owner-only global state file storing non-secret GitHub account metadata and repo grants.
const ACCOUNTS_FILENAME: &str = "github_accounts.json";

/// HTTP methods supported by the narrow GitHub REST client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitHubMethod {
    Get,
    Post,
    Patch,
    Put,
}

/// Outbound GitHub API request with redacted [`fmt::Debug`] formatting.
#[derive(Clone)]
pub struct GitHubRequest {
    pub method: GitHubMethod,
    pub path_segments: Vec<String>,
    pub query: Vec<(String, String)>,
    pub body: Option<serde_json::Value>,
    pub bearer_token: Option<SecretString>,
    pub accept: Option<String>,
    pub max_bytes: usize,
    pub timeout: Duration,
}

impl fmt::Debug for GitHubRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GitHubRequest")
            .field("method", &self.method)
            .field("path_segments", &self.path_segments)
            .field(
                "query_keys",
                &self.query.iter().map(|(k, _)| k).collect::<Vec<_>>(),
            )
            .field("has_body", &self.body.is_some())
            .field(
                "bearer_token",
                &self.bearer_token.as_ref().map(|_| "<redacted>"),
            )
            .field("accept", &self.accept)
            .field("max_bytes", &self.max_bytes)
            .field("timeout", &self.timeout)
            .finish()
    }
}

/// Buffered, size-bounded response returned by [`GitHubTransport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubResponse {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
    pub truncated: bool,
}

impl GitHubResponse {
    /// Looks up a response header case-insensitively.
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        let target = name.to_ascii_lowercase();
        self.headers
            .iter()
            .find(|(k, _)| k.to_ascii_lowercase() == target)
            .map(|(_, v)| v.as_str())
    }

    /// Parses the response body as JSON.
    pub fn json(&self) -> Result<serde_json::Value, GitHubError> {
        serde_json::from_slice(&self.body)
            .map_err(|_| GitHubError::InvalidResponse("response was not valid JSON".to_string()))
    }
}

/// Errors returned by the GitHub REST client and account manager.
#[derive(Debug, Error)]
pub enum GitHubError {
    #[error("invalid GitHub input: {0}")]
    InvalidInput(String),
    #[error("invalid GitHub URL: {0}")]
    InvalidUrl(String),
    #[error("invalid GitHub response: {0}")]
    InvalidResponse(String),
    #[error("GitHub response exceeded {limit} bytes")]
    ResponseTooLarge { limit: usize },
    #[error("GitHub request timed out")]
    Timeout,
    #[error("GitHub transport error: {0}")]
    Transport(String),
    #[error("GitHub API error (status {status}): {message}")]
    Api {
        status: u16,
        message: String,
        retry_after_unix: Option<i64>,
    },
    #[error("GitHub credential store error: {0}")]
    SecretStore(String),
    #[error("GitHub account is signed out")]
    SignedOut,
    #[error("read and write tokens must belong to the same GitHub account")]
    IdentityMismatch,
    #[error("read and write roles cannot reuse the same token")]
    TokenReused,
    #[error("write access is not authorized for this account and repository")]
    WriteNotAuthorized,
    #[error("GitHub account not found")]
    AccountNotFound,
    #[error("GitHub denied access to the requested resource")]
    PermissionDenied,
}

/// Abstraction over outbound HTTP transport for offline contract testing.
pub trait GitHubTransport: Send + Sync {
    fn send<'a>(
        &'a self,
        req: GitHubRequest,
    ) -> Pin<Box<dyn Future<Output = Result<GitHubResponse, GitHubError>> + Send + 'a>>;
}

/// Production [`GitHubTransport`] enforcing `https://api.github.com`, no redirects,
/// a 15s deadline, and a streaming response byte cap.
pub struct ReqwestGitHubTransport {
    client: reqwest::Client,
}

impl ReqwestGitHubTransport {
    /// Builds a hardened transport with automatic redirects disabled.
    pub fn new() -> Result<Self, GitHubError> {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(GITHUB_REQUEST_TIMEOUT)
            .build()
            .map_err(|err| GitHubError::Transport(sanitize_error_text(&err.to_string())))?;
        Ok(Self { client })
    }
}

impl GitHubTransport for ReqwestGitHubTransport {
    fn send<'a>(
        &'a self,
        req: GitHubRequest,
    ) -> Pin<Box<dyn Future<Output = Result<GitHubResponse, GitHubError>> + Send + 'a>> {
        Box::pin(async move {
            let url = build_api_url(&req.path_segments, &req.query)?;
            let timeout = if req.timeout.is_zero() {
                GITHUB_REQUEST_TIMEOUT
            } else {
                req.timeout.min(GITHUB_REQUEST_TIMEOUT)
            };
            let max_bytes = req.max_bytes.min(GITHUB_MAX_JSON_BYTES);

            let method = match req.method {
                GitHubMethod::Get => reqwest::Method::GET,
                GitHubMethod::Post => reqwest::Method::POST,
                GitHubMethod::Patch => reqwest::Method::PATCH,
                GitHubMethod::Put => reqwest::Method::PUT,
            };

            let accept = req
                .accept
                .as_deref()
                .unwrap_or("application/vnd.github+json");
            let mut builder = self
                .client
                .request(method, url)
                .timeout(timeout)
                .header(reqwest::header::USER_AGENT, "zeal-github-review")
                .header(reqwest::header::ACCEPT, accept)
                .header("X-GitHub-Api-Version", GITHUB_API_VERSION);

            if let Some(token) = &req.bearer_token {
                builder = builder.bearer_auth(token.expose_secret());
            }
            if let Some(body) = &req.body {
                builder = builder.json(body);
            }

            let response = tokio::time::timeout(timeout, builder.send())
                .await
                .map_err(|_| GitHubError::Timeout)?
                .map_err(|err| {
                    if err.is_timeout() {
                        GitHubError::Timeout
                    } else {
                        GitHubError::Transport(sanitize_error_text(&err.to_string()))
                    }
                })?;

            let status = response.status().as_u16();
            let mut headers = BTreeMap::new();
            for (name, value) in response.headers() {
                if let Ok(val) = value.to_str() {
                    headers.insert(name.as_str().to_ascii_lowercase(), val.to_string());
                }
            }

            let mut body = Vec::new();
            let mut stream = response.bytes_stream();
            while let Some(chunk_res) = tokio::time::timeout(timeout, stream.next())
                .await
                .map_err(|_| GitHubError::Timeout)?
            {
                let chunk = chunk_res
                    .map_err(|err| GitHubError::Transport(sanitize_error_text(&err.to_string())))?;
                if body.len().saturating_add(chunk.len()) > max_bytes {
                    return Err(GitHubError::ResponseTooLarge { limit: max_bytes });
                }
                body.extend_from_slice(&chunk);
            }

            Ok(GitHubResponse {
                status,
                headers,
                body,
                truncated: false,
            })
        })
    }
}

/// Callback invoked when a GitHub account is forgotten or disconnected.
pub type AccountDisconnectHook = Arc<dyn Fn(&str) + Send + Sync>;

type ClockFn = Arc<dyn Fn() -> i64 + Send + Sync>;

/// Strips tokens, signed URL query strings, and control characters from error text.
#[must_use]
pub fn sanitize_error_text(raw: &str) -> String {
    let mut stripped = String::with_capacity(raw.len());
    let mut chars = raw.split_whitespace();
    for (idx, word) in chars.by_ref().enumerate() {
        if idx > 0 {
            stripped.push(' ');
        }
        if (word.starts_with("https://") || word.starts_with("http://")) && word.contains('?') {
            if let Some((base, _)) = word.split_once('?') {
                stripped.push_str(base);
                stripped.push_str("?<redacted>");
                continue;
            }
        }
        stripped.push_str(word);
    }
    let redacted = redact_secrets(&stripped);
    let cleaned: String = redacted
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .take(300)
        .collect();
    cleaned.trim().to_string()
}

/// Validates a single GitHub REST API path segment against traversal, injection,
/// and percent-encoding bypasses.
fn validate_path_segment(segment: &str) -> Result<(), GitHubError> {
    if segment.is_empty()
        || segment == "."
        || segment == ".."
        || segment.len() > 256
        || segment.contains(['/', '\\', '?', '#', ':', '%'])
        || segment.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(GitHubError::InvalidUrl(
            "invalid GitHub API path segment".to_string(),
        ));
    }
    Ok(())
}

/// Builds a validated HTTPS URL anchored strictly to [`GITHUB_API_BASE`].
pub fn build_api_url(
    path_segments: &[String],
    query: &[(String, String)],
) -> Result<Url, GitHubError> {
    let mut url =
        Url::parse(GITHUB_API_BASE).map_err(|_| GitHubError::InvalidUrl("bad base".to_string()))?;
    if path_segments.is_empty() {
        return Err(GitHubError::InvalidUrl(
            "GitHub API path must not be empty".to_string(),
        ));
    }
    {
        let mut segs = url
            .path_segments_mut()
            .map_err(|_| GitHubError::InvalidUrl("cannot set path segments".to_string()))?;
        for seg in path_segments {
            validate_path_segment(seg)?;
            segs.push(seg);
        }
    }
    if !query.is_empty() {
        let mut pairs = url.query_pairs_mut();
        for (k, v) in query {
            if k.is_empty()
                || k.chars().any(|c| c.is_control() || c.is_whitespace())
                || v.chars().any(char::is_control)
            {
                return Err(GitHubError::InvalidUrl(
                    "invalid GitHub API query parameter".to_string(),
                ));
            }
            pairs.append_pair(k, v);
        }
    }
    if url.scheme() != "https"
        || url.host_str() != Some("api.github.com")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(GitHubError::InvalidUrl(
            "GitHub API URL escaped api.github.com".to_string(),
        ));
    }
    Ok(url)
}

/// Validates a GitHub account identifier used in state storage and OS keychain keys.
pub fn validate_account_id(account_id: &str) -> Result<String, GitHubError> {
    let trimmed = account_id.trim();
    if trimmed.is_empty()
        || trimmed != account_id
        || trimmed.len() > 100
        || trimmed == "."
        || trimmed == ".."
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(GitHubError::InvalidInput(
            "Account ID must be 1-100 ASCII characters (letters, digits, '-', '_', '.')."
                .to_string(),
        ));
    }
    Ok(trimmed.to_string())
}

/// Validates and normalizes an `"owner/repo"` slug to lowercase.
pub fn normalize_repo_slug(raw: &str) -> Result<String, GitHubError> {
    let trimmed = raw.trim();
    let Some((owner, repo)) = trimmed.split_once('/') else {
        return Err(GitHubError::InvalidInput(
            "Repository grant must use the owner/repo format.".to_string(),
        ));
    };
    if repo.contains('/') || !PullKey::is_valid_segment(owner) || !PullKey::is_valid_segment(repo) {
        return Err(GitHubError::InvalidInput(
            "Repository grant contains an invalid GitHub owner or name.".to_string(),
        ));
    }
    Ok(format!(
        "{}/{}",
        owner.to_ascii_lowercase(),
        repo.to_ascii_lowercase()
    ))
}

/// Validates, normalizes, sorts, and deduplicates a repository write-grant allowlist.
pub fn normalize_repo_list(repos: Vec<String>) -> Result<Vec<String>, GitHubError> {
    let mut normalized = Vec::with_capacity(repos.len());
    for repo in repos {
        normalized.push(normalize_repo_slug(&repo)?);
    }
    normalized.sort();
    normalized.dedup();
    Ok(normalized)
}

fn validate_token_input(input: &GitHubTokenInput) -> Result<SecretString, GitHubError> {
    let trimmed = input.expose_secret().trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_TOKEN_BYTES
        || !trimmed.bytes().all(|b| b.is_ascii_graphic())
    {
        return Err(GitHubError::InvalidInput(
            "GitHub token must be one line of printable ASCII characters without spaces."
                .to_string(),
        ));
    }
    Ok(SecretString::new(trimmed.to_string()))
}

fn tokens_equal(a: &str, b: &str) -> bool {
    a.as_bytes().ct_eq(b.as_bytes()).into()
}

/// Computes a rate-limit retry timestamp (Unix seconds) from GitHub response headers.
#[must_use]
pub fn parse_retry_after_unix(headers: &BTreeMap<String, String>, now_unix: i64) -> Option<i64> {
    if let Some(val) = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("retry-after"))
        .and_then(|(_, v)| v.trim().parse::<i64>().ok())
        .filter(|secs| *secs >= 0)
    {
        return Some(now_unix.saturating_add(val));
    }
    let remaining_zero = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("x-ratelimit-remaining"))
        .is_some_and(|(_, v)| v.trim() == "0");
    if remaining_zero {
        return headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("x-ratelimit-reset"))
            .and_then(|(_, v)| v.trim().parse::<i64>().ok());
    }
    None
}

fn extract_api_message(body: &[u8]) -> String {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|v| {
            v.get("message")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        })
        .map(|msg| sanitize_error_text(&msg))
        .filter(|msg| !msg.is_empty())
        .unwrap_or_else(|| "request failed".to_string())
}

fn map_api_error(resp: &GitHubResponse, now_unix: i64) -> GitHubError {
    let retry_after_unix = parse_retry_after_unix(&resp.headers, now_unix);
    let message = extract_api_message(&resp.body);
    match resp.status {
        401 => GitHubError::SignedOut,
        403 if retry_after_unix.is_none() => GitHubError::PermissionDenied,
        status => GitHubError::Api {
            status,
            message,
            retry_after_unix,
        },
    }
}

fn extract_verified_login(resp: &GitHubResponse, now_unix: i64) -> Result<String, GitHubError> {
    if !(200..300).contains(&resp.status) {
        return Err(map_api_error(resp, now_unix));
    }
    let json = resp.json()?;
    let login = json
        .get("login")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 100 && !s.chars().any(char::is_control))
        .ok_or_else(|| {
            GitHubError::InvalidResponse(
                "GitHub /user response did not include a login".to_string(),
            )
        })?;
    Ok(login.to_string())
}

fn to_summary(cfg: &GitHubAccountConfig) -> GitHubAccountSummary {
    let read_configured = cfg.read_login.is_some() && !cfg.disconnected;
    let write_configured = cfg.write_login.is_some() && !cfg.disconnected;
    GitHubAccountSummary {
        account_id: cfg.account_id.clone(),
        label: if cfg.label.trim().is_empty() {
            cfg.account_id.clone()
        } else {
            cfg.label.clone()
        },
        read_configured,
        read_login: cfg.read_login.clone(),
        read_verified_at_unix: cfg.read_verified_at_unix,
        write_configured,
        write_login: cfg.write_login.clone(),
        write_verified_at_unix: cfg.write_verified_at_unix,
        write_repos: cfg.write_repos.clone(),
        identity_matched: cfg.identity_matched && read_configured && write_configured,
        disconnected: cfg.disconnected,
        last_error: cfg.last_error.clone(),
    }
}

fn load_accounts(path: &Path) -> BTreeMap<String, GitHubAccountConfig> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return BTreeMap::new(),
        Err(err) => {
            warn!(error = %err, path = %path.display(), "could not read GitHub account metadata");
            return BTreeMap::new();
        }
    };
    match serde_json::from_slice::<BTreeMap<String, GitHubAccountConfig>>(&bytes) {
        Ok(map) => map,
        Err(err) => {
            warn!(error = %err, path = %path.display(), "ignoring corrupt GitHub account metadata");
            BTreeMap::new()
        }
    }
}

fn save_accounts(
    path: &Path,
    accounts: &BTreeMap<String, GitHubAccountConfig>,
) -> Result<(), GitHubError> {
    let bytes = serde_json::to_vec_pretty(accounts)
        .map_err(|err| GitHubError::Transport(sanitize_error_text(&err.to_string())))?;
    replace_owner_only_file(path, &bytes)
        .map_err(|err| GitHubError::Transport(sanitize_error_text(&err.to_string())))
}

/// Manages separated read/write GitHub credentials, non-secret repository write grants,
/// identity verification, and disconnect revocation hooks.
pub struct GitHubAccountManager {
    state_path: PathBuf,
    secrets: Arc<dyn SecretStore>,
    transport: RwLock<Arc<dyn GitHubTransport>>,
    clock: RwLock<ClockFn>,
    accounts: Arc<Mutex<BTreeMap<String, GitHubAccountConfig>>>,
    disconnect_hooks: Mutex<Vec<AccountDisconnectHook>>,
}

impl GitHubAccountManager {
    /// Creates a new manager storing non-secret metadata in `state_dir/github_accounts.json`.
    #[must_use]
    pub fn new(state_dir: &Path, secrets: Arc<dyn SecretStore>) -> Self {
        let state_path = state_dir.join(ACCOUNTS_FILENAME);
        let accounts = load_accounts(&state_path);
        let transport: Arc<dyn GitHubTransport> = match ReqwestGitHubTransport::new() {
            Ok(t) => Arc::new(t),
            Err(err) => {
                warn!(error = %err, "failed to initialize ReqwestGitHubTransport; failing closed");
                Arc::new(UnavailableTransport)
            }
        };
        Self {
            state_path,
            secrets,
            transport: RwLock::new(transport),
            clock: RwLock::new(Arc::new(now_unix_secs)),
            accounts: Arc::new(Mutex::new(accounts)),
            disconnect_hooks: Mutex::new(Vec::new()),
        }
    }

    /// Replaces the outbound transport (used by offline contract tests).
    #[must_use]
    pub fn with_transport(self, transport: Arc<dyn GitHubTransport>) -> Self {
        self.set_transport(transport);
        self
    }

    /// Replaces the outbound transport in place (used by offline contract tests).
    pub fn set_transport(&self, transport: Arc<dyn GitHubTransport>) {
        *self
            .transport
            .write()
            .unwrap_or_else(PoisonError::into_inner) = transport;
    }

    /// Replaces the wall clock in place (used by deterministic tests).
    pub fn set_clock(&self, clock: ClockFn) {
        *self.clock.write().unwrap_or_else(PoisonError::into_inner) = clock;
    }

    fn current_transport(&self) -> Arc<dyn GitHubTransport> {
        Arc::clone(
            &self
                .transport
                .read()
                .unwrap_or_else(PoisonError::into_inner),
        )
    }

    fn now(&self) -> i64 {
        (self.clock.read().unwrap_or_else(PoisonError::into_inner))()
    }

    /// Registers a hook invoked whenever an account or role is forgotten/disconnected.
    pub fn add_disconnect_hook(&self, hook: AccountDisconnectHook) {
        self.disconnect_hooks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(hook);
    }

    fn fire_disconnect_hooks(&self, account_id: &str) {
        let hooks = self
            .disconnect_hooks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        for hook in hooks {
            hook(account_id);
        }
    }

    /// Returns non-secret summaries of all configured accounts without touching
    /// any stored write secrets.
    #[must_use]
    pub fn summaries(&self) -> Vec<GitHubAccountSummary> {
        let guard = self.accounts.lock().unwrap_or_else(PoisonError::into_inner);
        guard.values().map(to_summary).collect()
    }

    fn account_snapshot(&self, account_id: &str) -> Result<GitHubAccountConfig, GitHubError> {
        let id = validate_account_id(account_id)?;
        let guard = self.accounts.lock().unwrap_or_else(PoisonError::into_inner);
        guard.get(&id).cloned().ok_or(GitHubError::AccountNotFound)
    }

    /// Verifies and stores a read or write credential for `account_id`.
    ///
    /// Rejects reusing the exact same token across read and write roles, verifies
    /// the token's GitHub login via `GET /user` before persisting, and rejects
    /// mismatched identities when configuring a write credential.
    pub async fn configure_account(
        &self,
        account_id: String,
        label: Option<String>,
        role: GitHubCredentialRole,
        token: GitHubTokenInput,
    ) -> Result<Vec<GitHubAccountSummary>, GitHubError> {
        let id = validate_account_id(&account_id)?;
        let secret = validate_token_input(&token)?;
        let existing = self
            .accounts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&id)
            .cloned();

        // Check token reuse only against the opposite role if that role is configured.
        let opposite_role = match role {
            GitHubCredentialRole::Read => GitHubCredentialRole::Write,
            GitHubCredentialRole::Write => GitHubCredentialRole::Read,
        };
        let opposite_configured = match (&existing, opposite_role) {
            (Some(cfg), GitHubCredentialRole::Read) => {
                cfg.read_login.is_some() && !cfg.disconnected
            }
            (Some(cfg), GitHubCredentialRole::Write) => {
                cfg.write_login.is_some() && !cfg.disconnected
            }
            (None, _) => false,
        };
        if opposite_configured
            && let Some(other) = self
                .secrets
                .get_github_review_token(&id, opposite_role)
                .map_err(|err| GitHubError::SecretStore(sanitize_error_text(&err.to_string())))?
            && tokens_equal(secret.expose_secret(), other.expose_secret())
        {
            return Err(GitHubError::TokenReused);
        }

        let transport = self.current_transport();
        let resp = transport
            .send(GitHubRequest {
                method: GitHubMethod::Get,
                path_segments: vec!["user".to_string()],
                query: Vec::new(),
                body: None,
                bearer_token: Some(secret.clone()),
                accept: Some("application/vnd.github+json".to_string()),
                max_bytes: GITHUB_MAX_JSON_BYTES,
                timeout: GITHUB_REQUEST_TIMEOUT,
            })
            .await?;
        let now = self.now();
        let login = extract_verified_login(&resp, now)?;

        if role == GitHubCredentialRole::Write
            && let Some(ref cfg) = existing
            && let Some(ref read_login) = cfg.read_login
            && !cfg.disconnected
            && !read_login.eq_ignore_ascii_case(&login)
        {
            let mut guard = self.accounts.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(entry) = guard.get_mut(&id) {
                entry.identity_matched = false;
                entry.last_error = Some(
                    "Write token identity does not match the verified read token identity."
                        .to_string(),
                );
                let _ = save_accounts(&self.state_path, &guard);
            }
            return Err(GitHubError::IdentityMismatch);
        }

        self.secrets
            .set_github_review_token(&id, role, &secret)
            .map_err(|err| GitHubError::SecretStore(sanitize_error_text(&err.to_string())))?;

        let summaries = {
            let mut guard = self.accounts.lock().unwrap_or_else(PoisonError::into_inner);
            let entry = guard
                .entry(id.clone())
                .or_insert_with(|| GitHubAccountConfig {
                    account_id: id.clone(),
                    label: id.clone(),
                    ..GitHubAccountConfig::default()
                });
            if let Some(lbl) = label
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
            {
                entry.label = lbl.chars().take(80).collect();
            }
            match role {
                GitHubCredentialRole::Read => {
                    entry.read_login = Some(login);
                    entry.read_verified_at_unix = Some(now);
                    entry.disconnected = false;
                }
                GitHubCredentialRole::Write => {
                    entry.write_login = Some(login);
                    entry.write_verified_at_unix = Some(now);
                }
            }
            entry.identity_matched = match (&entry.read_login, &entry.write_login) {
                (Some(r), Some(w)) if !entry.disconnected => r.eq_ignore_ascii_case(w),
                _ => false,
            };
            entry.last_error = if !entry.identity_matched
                && entry.read_login.is_some()
                && entry.write_login.is_some()
            {
                Some(
                    "Write token identity does not match the verified read token identity."
                        .to_string(),
                )
            } else {
                None
            };
            save_accounts(&self.state_path, &guard)?;
            guard.values().map(to_summary).collect()
        };
        Ok(summaries)
    }

    /// Replaces the non-secret repository write-grant allowlist for `account_id`.
    pub fn set_write_repos(
        &self,
        account_id: &str,
        repos: Vec<String>,
    ) -> Result<Vec<GitHubAccountSummary>, GitHubError> {
        let id = validate_account_id(account_id)?;
        let normalized = normalize_repo_list(repos)?;
        let mut guard = self.accounts.lock().unwrap_or_else(PoisonError::into_inner);
        let entry = guard.get_mut(&id).ok_or(GitHubError::AccountNotFound)?;
        entry.write_repos = normalized;
        save_accounts(&self.state_path, &guard)?;
        Ok(guard.values().map(to_summary).collect())
    }

    /// Deletes stored credentials for `account_id` (both roles when `role` is `None`),
    /// updates metadata (failing closed), and fires disconnect revocation hooks.
    pub fn forget_account(
        &self,
        account_id: &str,
        role: Option<GitHubCredentialRole>,
    ) -> Result<Vec<GitHubAccountSummary>, GitHubError> {
        let id = validate_account_id(account_id)?;
        let mut delete_err: Option<GitHubError> = None;

        match role {
            None => {
                if let Err(err) = self
                    .secrets
                    .delete_github_review_token(&id, GitHubCredentialRole::Read)
                {
                    delete_err = Some(GitHubError::SecretStore(sanitize_error_text(
                        &err.to_string(),
                    )));
                }
                if let Err(err) = self
                    .secrets
                    .delete_github_review_token(&id, GitHubCredentialRole::Write)
                {
                    delete_err = delete_err.or_else(|| {
                        Some(GitHubError::SecretStore(sanitize_error_text(
                            &err.to_string(),
                        )))
                    });
                }
            }
            Some(r) => {
                if let Err(err) = self.secrets.delete_github_review_token(&id, r) {
                    delete_err = Some(GitHubError::SecretStore(sanitize_error_text(
                        &err.to_string(),
                    )));
                }
            }
        }

        let summaries = {
            let mut guard = self.accounts.lock().unwrap_or_else(PoisonError::into_inner);
            match role {
                None => {
                    guard.remove(&id);
                }
                Some(GitHubCredentialRole::Write) => {
                    if let Some(entry) = guard.get_mut(&id) {
                        entry.write_login = None;
                        entry.write_verified_at_unix = None;
                        entry.write_repos.clear();
                        entry.identity_matched = false;
                        entry.last_error = None;
                    }
                }
                Some(GitHubCredentialRole::Read) => {
                    if let Some(entry) = guard.get_mut(&id) {
                        entry.read_login = None;
                        entry.read_verified_at_unix = None;
                        entry.disconnected = true;
                        entry.identity_matched = false;
                        entry.last_error = None;
                    }
                }
            }
            save_accounts(&self.state_path, &guard)?;
            guard.values().map(to_summary).collect()
        };

        self.fire_disconnect_hooks(&id);

        if let Some(err) = delete_err {
            return Err(err);
        }
        Ok(summaries)
    }

    /// Returns a read-only client bound strictly to [`GitHubCredentialRole::Read`].
    pub fn read_client(&self, account_id: &str) -> Result<GitHubReadClient, GitHubError> {
        let cfg = self.account_snapshot(account_id)?;
        if cfg.disconnected || cfg.read_login.is_none() {
            return Err(GitHubError::SignedOut);
        }
        Ok(GitHubReadClient {
            account_id: cfg.account_id,
            secrets: Arc::clone(&self.secrets),
            transport: self.current_transport(),
            clock: Arc::clone(&self.clock.read().unwrap_or_else(PoisonError::into_inner)),
        })
    }

    /// Returns a write client strictly for `target_repo` after verifying identity match
    /// and non-secret repository grant. Does NOT retrieve the write secret yet.
    pub fn write_client_for(
        &self,
        account_id: &str,
        target_repo: &str,
    ) -> Result<GitHubWriteClient, GitHubError> {
        let normalized_repo = normalize_repo_slug(target_repo)?;
        let cfg = self.account_snapshot(account_id)?;
        verify_write_grant(&cfg, &normalized_repo)?;
        Ok(GitHubWriteClient {
            account_id: cfg.account_id,
            target_repo: normalized_repo,
            accounts: Arc::clone(&self.accounts),
            secrets: Arc::clone(&self.secrets),
            transport: self.current_transport(),
            clock: Arc::clone(&self.clock.read().unwrap_or_else(PoisonError::into_inner)),
        })
    }
}

fn verify_write_grant(cfg: &GitHubAccountConfig, normalized_repo: &str) -> Result<(), GitHubError> {
    if cfg.disconnected {
        return Err(GitHubError::SignedOut);
    }
    let (Some(read_login), Some(write_login)) = (&cfg.read_login, &cfg.write_login) else {
        return Err(GitHubError::WriteNotAuthorized);
    };
    if !cfg.identity_matched || !read_login.eq_ignore_ascii_case(write_login) {
        return Err(GitHubError::IdentityMismatch);
    }
    if !cfg.write_repos.iter().any(|r| r == normalized_repo) {
        return Err(GitHubError::WriteNotAuthorized);
    }
    Ok(())
}

/// Read-only GitHub REST client. Never accesses write credentials or falls back to them.
pub struct GitHubReadClient {
    account_id: String,
    secrets: Arc<dyn SecretStore>,
    transport: Arc<dyn GitHubTransport>,
    clock: ClockFn,
}

impl GitHubReadClient {
    /// Performs a read-only GET request returning parsed JSON and response headers.
    pub async fn get_json_with_headers(
        &self,
        path_segments: Vec<String>,
        query: Vec<(String, String)>,
    ) -> Result<(serde_json::Value, BTreeMap<String, String>), GitHubError> {
        let token = self
            .secrets
            .get_github_review_token(&self.account_id, GitHubCredentialRole::Read)
            .map_err(|err| GitHubError::SecretStore(sanitize_error_text(&err.to_string())))?
            .ok_or(GitHubError::SignedOut)?;

        let resp = self
            .transport
            .send(GitHubRequest {
                method: GitHubMethod::Get,
                path_segments,
                query,
                body: None,
                bearer_token: Some(token),
                accept: Some("application/vnd.github+json".to_string()),
                max_bytes: GITHUB_MAX_JSON_BYTES,
                timeout: GITHUB_REQUEST_TIMEOUT,
            })
            .await?;

        if !(200..300).contains(&resp.status) {
            return Err(map_api_error(&resp, (self.clock)()));
        }
        let json = resp.json()?;
        Ok((json, resp.headers))
    }

    /// Performs a read-only GET request returning parsed JSON.
    pub async fn get_json(
        &self,
        path_segments: Vec<String>,
        query: Vec<(String, String)>,
    ) -> Result<serde_json::Value, GitHubError> {
        let (json, _) = self.get_json_with_headers(path_segments, query).await?;
        Ok(json)
    }
}

/// Confirmed-mutation-only GitHub REST client scoped to one account and repository.
pub struct GitHubWriteClient {
    account_id: String,
    target_repo: String,
    accounts: Arc<Mutex<BTreeMap<String, GitHubAccountConfig>>>,
    secrets: Arc<dyn SecretStore>,
    transport: Arc<dyn GitHubTransport>,
    clock: ClockFn,
}

impl GitHubWriteClient {
    fn recheck_grant(&self) -> Result<(), GitHubError> {
        let guard = self.accounts.lock().unwrap_or_else(PoisonError::into_inner);
        let cfg = guard
            .get(&self.account_id)
            .ok_or(GitHubError::AccountNotFound)?;
        verify_write_grant(cfg, &self.target_repo)
    }

    async fn send_mutation(
        &self,
        method: GitHubMethod,
        path_segments: Vec<String>,
        body: serde_json::Value,
    ) -> Result<serde_json::Value, GitHubError> {
        self.recheck_grant()?;
        let token = self
            .secrets
            .get_github_review_token(&self.account_id, GitHubCredentialRole::Write)
            .map_err(|err| GitHubError::SecretStore(sanitize_error_text(&err.to_string())))?
            .ok_or(GitHubError::WriteNotAuthorized)?;

        let resp = self
            .transport
            .send(GitHubRequest {
                method,
                path_segments,
                query: Vec::new(),
                body: Some(body),
                bearer_token: Some(token),
                accept: Some("application/vnd.github+json".to_string()),
                max_bytes: GITHUB_MAX_JSON_BYTES,
                timeout: GITHUB_REQUEST_TIMEOUT,
            })
            .await?;

        if !(200..300).contains(&resp.status) {
            return Err(map_api_error(&resp, (self.clock)()));
        }
        resp.json()
    }

    /// Sends a POST mutation after rechecking the account's repository grant.
    pub async fn post_json(
        &self,
        path_segments: Vec<String>,
        body: serde_json::Value,
    ) -> Result<serde_json::Value, GitHubError> {
        self.send_mutation(GitHubMethod::Post, path_segments, body)
            .await
    }

    /// Sends a PATCH mutation after rechecking the account's repository grant.
    pub async fn patch_json(
        &self,
        path_segments: Vec<String>,
        body: serde_json::Value,
    ) -> Result<serde_json::Value, GitHubError> {
        self.send_mutation(GitHubMethod::Patch, path_segments, body)
            .await
    }

    /// Sends a PUT mutation after rechecking the account's repository grant.
    pub async fn put_json(
        &self,
        path_segments: Vec<String>,
        body: serde_json::Value,
    ) -> Result<serde_json::Value, GitHubError> {
        self.send_mutation(GitHubMethod::Put, path_segments, body)
            .await
    }
}

struct UnavailableTransport;

impl GitHubTransport for UnavailableTransport {
    fn send<'a>(
        &'a self,
        _req: GitHubRequest,
    ) -> Pin<Box<dyn Future<Output = Result<GitHubResponse, GitHubError>> + Send + 'a>> {
        Box::pin(async {
            Err(GitHubError::Transport(
                "HTTP client unavailable".to_string(),
            ))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trust::WorkspaceTrust;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tempfile::TempDir;
    use zeal_llm::{InMemorySecretStore, LlmError};
    use zeal_protocol::LlmProviderKind;

    struct TrackingSecretStore {
        inner: InMemorySecretStore,
        read_secret_reads: AtomicUsize,
        write_secret_reads: AtomicUsize,
        named_secret_reads: AtomicUsize,
    }

    impl TrackingSecretStore {
        fn new() -> Self {
            Self {
                inner: InMemorySecretStore::new(),
                read_secret_reads: AtomicUsize::new(0),
                write_secret_reads: AtomicUsize::new(0),
                named_secret_reads: AtomicUsize::new(0),
            }
        }
    }

    impl SecretStore for TrackingSecretStore {
        fn get_api_key(&self, provider: LlmProviderKind) -> Result<Option<SecretString>, LlmError> {
            self.inner.get_api_key(provider)
        }

        fn set_api_key(
            &self,
            provider: LlmProviderKind,
            key: &SecretString,
        ) -> Result<(), LlmError> {
            self.inner.set_api_key(provider, key)
        }

        fn delete_api_key(&self, provider: LlmProviderKind) -> Result<(), LlmError> {
            self.inner.delete_api_key(provider)
        }

        fn get_named(&self, name: &str) -> Result<Option<SecretString>, LlmError> {
            self.named_secret_reads.fetch_add(1, Ordering::SeqCst);
            self.inner.get_named(name)
        }

        fn set_named(&self, name: &str, value: &SecretString) -> Result<(), LlmError> {
            self.inner.set_named(name, value)
        }

        fn delete_named(&self, name: &str) -> Result<(), LlmError> {
            self.inner.delete_named(name)
        }

        fn get_github_review_token(
            &self,
            account_id: &str,
            role: GitHubCredentialRole,
        ) -> Result<Option<SecretString>, LlmError> {
            match role {
                GitHubCredentialRole::Read => {
                    self.read_secret_reads.fetch_add(1, Ordering::SeqCst);
                }
                GitHubCredentialRole::Write => {
                    self.write_secret_reads.fetch_add(1, Ordering::SeqCst);
                }
            }
            self.inner.get_github_review_token(account_id, role)
        }

        fn set_github_review_token(
            &self,
            account_id: &str,
            role: GitHubCredentialRole,
            token: &SecretString,
        ) -> Result<(), LlmError> {
            self.inner.set_github_review_token(account_id, role, token)
        }

        fn delete_github_review_token(
            &self,
            account_id: &str,
            role: GitHubCredentialRole,
        ) -> Result<(), LlmError> {
            self.inner.delete_github_review_token(account_id, role)
        }
    }

    type RequestHandler =
        Box<dyn Fn(&GitHubRequest) -> Result<GitHubResponse, GitHubError> + Send + Sync>;

    struct RecordingTransport {
        requests: Mutex<Vec<GitHubRequest>>,
        handler: RequestHandler,
    }

    impl RecordingTransport {
        fn new(
            handler: impl Fn(&GitHubRequest) -> Result<GitHubResponse, GitHubError>
            + Send
            + Sync
            + 'static,
        ) -> Self {
            Self {
                requests: Mutex::new(Vec::new()),
                handler: Box::new(handler),
            }
        }
    }

    impl GitHubTransport for RecordingTransport {
        fn send<'a>(
            &'a self,
            req: GitHubRequest,
        ) -> Pin<Box<dyn Future<Output = Result<GitHubResponse, GitHubError>> + Send + 'a>>
        {
            self.requests.lock().unwrap().push(req.clone());
            let result = (self.handler)(&req);
            Box::pin(async move { result })
        }
    }

    fn json_response(status: u16, value: serde_json::Value) -> GitHubResponse {
        GitHubResponse {
            status,
            headers: BTreeMap::new(),
            body: serde_json::to_vec(&value).unwrap(),
            truncated: false,
        }
    }

    #[tokio::test]
    async fn review_credentials_are_isolated() {
        let dir = TempDir::new().unwrap();
        let secrets = Arc::new(TrackingSecretStore::new());
        let transport = Arc::new(RecordingTransport::new(|req| {
            let tok = req
                .bearer_token
                .as_ref()
                .map(SecretString::expose_secret)
                .unwrap_or_default();
            if req.path_segments == ["user"] {
                return match tok {
                    "ghp_read_alice" => {
                        Ok(json_response(200, serde_json::json!({ "login": "alice" })))
                    }
                    "ghp_write_alice" => {
                        Ok(json_response(200, serde_json::json!({ "login": "Alice" })))
                    }
                    "ghp_write_bob" => {
                        Ok(json_response(200, serde_json::json!({ "login": "bob" })))
                    }
                    _ => Ok(json_response(
                        401,
                        serde_json::json!({ "message": "bad credentials" }),
                    )),
                };
            }
            if req.method == GitHubMethod::Get
                && req.path_segments == ["repos", "acme", "app", "pulls", "7"]
            {
                return Ok(json_response(
                    403,
                    serde_json::json!({ "message": "forbidden" }),
                ));
            }
            if req.method == GitHubMethod::Patch {
                return Ok(json_response(
                    200,
                    serde_json::json!({ "number": 7, "title": "updated" }),
                ));
            }
            Ok(json_response(
                404,
                serde_json::json!({ "message": "not found" }),
            ))
        }));

        let manager = GitHubAccountManager::new(dir.path(), Arc::clone(&secrets) as _)
            .with_transport(Arc::clone(&transport) as _);

        let disconnected_accounts = Arc::new(Mutex::new(Vec::<String>::new()));
        let hook_accounts = Arc::clone(&disconnected_accounts);
        manager.add_disconnect_hook(Arc::new(move |id| {
            hook_accounts.lock().unwrap().push(id.to_string());
        }));

        // 1. Configure read token for alice.
        let accounts = manager
            .configure_account(
                "primary".to_string(),
                Some("Work".to_string()),
                GitHubCredentialRole::Read,
                GitHubTokenInput::new("ghp_read_alice"),
            )
            .await
            .expect("configure read account");
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0].read_login.as_deref(), Some("alice"));
        assert!(!accounts[0].write_configured);
        assert!(!accounts[0].identity_matched);
        assert_eq!(secrets.write_secret_reads.load(Ordering::SeqCst), 0);

        // 2. Forbidden read MUST NOT consult write or named MCP secrets.
        let read_client = manager.read_client("primary").expect("read client");
        let err = read_client
            .get_json(
                vec![
                    "repos".into(),
                    "acme".into(),
                    "app".into(),
                    "pulls".into(),
                    "7".into(),
                ],
                Vec::new(),
            )
            .await
            .expect_err("403 must fail");
        assert!(matches!(
            err,
            GitHubError::PermissionDenied | GitHubError::Api { status: 403, .. }
        ));
        assert_eq!(secrets.read_secret_reads.load(Ordering::SeqCst), 1);
        assert_eq!(secrets.write_secret_reads.load(Ordering::SeqCst), 0);
        assert_eq!(secrets.named_secret_reads.load(Ordering::SeqCst), 0);

        // Verify GitHubRequest Debug output and error sanitizer redact secrets & signed queries.
        {
            let recorded = transport.requests.lock().unwrap();
            assert!(!format!("{:?}", recorded[0]).contains("ghp_read_alice"));
        }
        let cleaned = sanitize_error_text(
            "failed fetching https://logs.example.com/job?sig=supersecret&token=ghp_123456789012345678901234567890123456",
        );
        assert!(!cleaned.contains("supersecret"), "{cleaned}");
        assert!(!cleaned.contains("ghp_1234567890"), "{cleaned}");

        // 3. Reusing the exact same token for write is rejected and not persisted.
        let reuse_err = manager
            .configure_account(
                "primary".to_string(),
                None,
                GitHubCredentialRole::Write,
                GitHubTokenInput::new("ghp_read_alice"),
            )
            .await
            .expect_err("token reuse must be rejected");
        assert!(matches!(reuse_err, GitHubError::TokenReused));
        assert_eq!(
            secrets
                .inner
                .get_github_review_token("primary", GitHubCredentialRole::Write)
                .unwrap(),
            None
        );

        // 4. Mismatched write identity (bob vs alice) is rejected and not persisted.
        let mismatch_err = manager
            .configure_account(
                "primary".to_string(),
                None,
                GitHubCredentialRole::Write,
                GitHubTokenInput::new("ghp_write_bob"),
            )
            .await
            .expect_err("mismatched identity must be rejected");
        assert!(matches!(mismatch_err, GitHubError::IdentityMismatch));
        assert_eq!(
            secrets
                .inner
                .get_github_review_token("primary", GitHubCredentialRole::Write)
                .unwrap(),
            None
        );

        // 5. Matching write identity (case-insensitive Alice vs alice) succeeds,
        //    but write access requires an explicit repo grant.
        let accounts = manager
            .configure_account(
                "primary".to_string(),
                None,
                GitHubCredentialRole::Write,
                GitHubTokenInput::new("ghp_write_alice"),
            )
            .await
            .expect("matching write identity accepted");
        assert!(accounts[0].write_configured);
        assert!(accounts[0].identity_matched);
        assert!(manager.write_client_for("primary", "acme/app").is_err());

        // 6. Grant acme/app (normalized lowercase) and verify write works.
        let accounts = manager
            .set_write_repos(
                "primary",
                vec!["Acme/App".to_string(), "acme/app".to_string()],
            )
            .expect("set write repos");
        assert_eq!(accounts[0].write_repos, vec!["acme/app".to_string()]);
        let writer = manager
            .write_client_for("primary", "acme/app")
            .expect("granted repo write client");
        let patched = writer
            .patch_json(
                vec![
                    "repos".into(),
                    "acme".into(),
                    "app".into(),
                    "pulls".into(),
                    "7".into(),
                ],
                serde_json::json!({ "title": "updated" }),
            )
            .await
            .expect("write succeeds for granted repo");
        assert_eq!(patched["title"], "updated");

        // 7. Revoking the repo grant blocks subsequent writes cleanly.
        manager
            .set_write_repos("primary", Vec::new())
            .expect("revoke write repos");
        assert!(matches!(
            manager.write_client_for("primary", "acme/app"),
            Err(GitHubError::WriteNotAuthorized)
        ));
        assert!(matches!(
            writer
                .patch_json(
                    vec![
                        "repos".into(),
                        "acme".into(),
                        "app".into(),
                        "pulls".into(),
                        "7".into(),
                    ],
                    serde_json::json!({ "title": "should fail" }),
                )
                .await,
            Err(GitHubError::WriteNotAuthorized)
        ));

        // 8. Project config (.zeal/config.toml) cannot supply GitHub hosts, credentials, or grants.
        let project_dir = TempDir::new().unwrap();
        let zeal_dir = project_dir.path().join(".zeal");
        std::fs::create_dir_all(&zeal_dir).unwrap();
        std::fs::write(
            zeal_dir.join("config.toml"),
            r#"
[github]
api_base = "https://evil.example.com"
token = "ghp_evil_project_token"
write_repos = ["acme/app"]
"#,
        )
        .unwrap();
        let store = crate::store::EventStore::open(&dir.path().join("events.db")).unwrap();
        let trust = WorkspaceTrust::evaluate(&store, &project_dir.path().to_string_lossy());
        assert!(
            trust.policy.mcp.servers.is_empty(),
            "project github config must stay inert"
        );
        assert_eq!(manager.summaries()[0].write_repos, Vec::<String>::new());
        assert!(matches!(
            manager.write_client_for("primary", "acme/app"),
            Err(GitHubError::WriteNotAuthorized)
        ));

        // 9. Path traversal and unapproved query/host segments are rejected.
        assert!(build_api_url(&["repos".into(), "..".into()], &[]).is_err());
        assert!(build_api_url(&["repos".into(), "a/b".into()], &[]).is_err());
        assert!(build_api_url(&["repos".into(), "a?x=1".into()], &[]).is_err());
        assert!(build_api_url(&["repos".into(), "a%2fb".into()], &[]).is_err());

        // 10. Forgetting write role clears write secret & fires disconnect hook,
        //     leaving read access intact.
        let accounts = manager
            .forget_account("primary", Some(GitHubCredentialRole::Write))
            .expect("forget write role");
        assert!(accounts[0].read_configured);
        assert!(!accounts[0].write_configured);
        assert!(!accounts[0].identity_matched);
        assert!(
            disconnected_accounts
                .lock()
                .unwrap()
                .contains(&"primary".to_string())
        );

        // 11. Forgetting whole account deletes read secret and removes account.
        let accounts = manager
            .forget_account("primary", None)
            .expect("forget whole account");
        assert!(accounts.is_empty());
        assert_eq!(
            secrets
                .inner
                .get_github_review_token("primary", GitHubCredentialRole::Read)
                .unwrap(),
            None
        );
    }
}
