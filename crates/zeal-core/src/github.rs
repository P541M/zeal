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
use crate::extensions::sanitize_pull_text;
use crate::permissions::redact_secrets;
use crate::store::now_unix_secs;
use futures_util::StreamExt;
use std::collections::{BTreeMap, HashSet};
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
use zeal_protocol::{
    CheckAnnotation, CheckRunDetail, ChecksPage, DiscussionPage, GitHubAccountSummary,
    GitHubCredentialRole, GitHubTokenInput, IssueComment, JobLogExcerpt, LegacyStatusDetail,
    PullKey, RequestedReviewer, ReviewComment, ReviewFailureKind, ReviewSection, ReviewTarget,
    ReviewThread, SubmittedReview, WorkflowJobDetail,
};

/// Fixed GitHub.com REST API base URL (Enterprise hosts are out of scope).
pub const GITHUB_API_BASE: &str = "https://api.github.com";

/// Per-request deadline for GitHub API calls.
pub const GITHUB_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

/// Maximum response body size accepted for GitHub JSON API responses (1 MiB).
pub const GITHUB_MAX_JSON_BYTES: usize = 1024 * 1024;

/// Maximum decompressed byte count accepted for GitHub Actions job logs (1 MiB).
pub const GITHUB_MAX_LOG_BYTES: usize = 1024 * 1024;

/// Maximum rows requested per page for review checks and discussion queries.
pub const MAX_REVIEW_PAGE_SIZE: u32 = 50;

/// Maximum lines returned in one Actions job log excerpt.
pub const MAX_LOG_EXCERPT_LINES: usize = 200;

/// Maximum UTF-8 bytes returned in one Actions job log excerpt (32 KiB).
pub const MAX_LOG_EXCERPT_BYTES: usize = 32 * 1024;

/// Maximum annotations fetched for a single failed check run.
const MAX_ANNOTATIONS_PER_CHECK: usize = 20;

/// Maximum byte length preserved for remote comment/review/summary bodies.
const MAX_REMOTE_BODY_BYTES: usize = 8192;

/// Maximum cached `(session, account, pull, head_sha)` review snapshots kept in memory.
const MAX_REVIEW_CACHE_ENTRIES: usize = 64;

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

    /// Fetches a bounded raw response from an allowlisted HTTPS download URL using
    /// a fresh unauthenticated request (zero `Authorization` header, zero cookies,
    /// and redirects disabled).
    fn download_unauthenticated<'a>(
        &'a self,
        _url: Url,
        _max_bytes: usize,
        _timeout: Duration,
    ) -> Pin<Box<dyn Future<Output = Result<GitHubResponse, GitHubError>> + Send + 'a>> {
        Box::pin(async {
            Err(GitHubError::Transport(
                "unauthenticated download is not supported by this transport".to_string(),
            ))
        })
    }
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

    fn download_unauthenticated<'a>(
        &'a self,
        url: Url,
        max_bytes: usize,
        timeout: Duration,
    ) -> Pin<Box<dyn Future<Output = Result<GitHubResponse, GitHubError>> + Send + 'a>> {
        Box::pin(async move {
            let validated_url = validate_actions_log_download_url(url.as_str())?;
            let timeout = if timeout.is_zero() {
                GITHUB_REQUEST_TIMEOUT
            } else {
                timeout.min(GITHUB_REQUEST_TIMEOUT)
            };
            let cap = max_bytes.min(GITHUB_MAX_LOG_BYTES);

            // Fresh request: self.client disables redirects and has no cookie store,
            // and no Authorization or Cookie header is attached.
            let response = tokio::time::timeout(
                timeout,
                self.client
                    .get(validated_url)
                    .timeout(timeout)
                    .header(reqwest::header::USER_AGENT, "zeal-github-review")
                    .send(),
            )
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
            let mut truncated = false;
            let mut stream = response.bytes_stream();
            while let Some(chunk_res) = tokio::time::timeout(timeout, stream.next())
                .await
                .map_err(|_| GitHubError::Timeout)?
            {
                let chunk = chunk_res
                    .map_err(|err| GitHubError::Transport(sanitize_error_text(&err.to_string())))?;
                let remaining = cap.saturating_sub(body.len());
                if chunk.len() > remaining {
                    body.extend_from_slice(&chunk[..remaining]);
                    truncated = true;
                    break;
                }
                body.extend_from_slice(&chunk);
            }

            Ok(GitHubResponse {
                status,
                headers,
                body,
                truncated,
            })
        })
    }
}

/// Callback invoked when a GitHub account is forgotten or disconnected.
pub type AccountDisconnectHook = Arc<dyn Fn(&str) + Send + Sync>;

type ClockFn = Arc<dyn Fn() -> i64 + Send + Sync>;

/// Replaces query strings on any `http://` or `https://` URL (including inside
/// quotes, parens, brackets, or delimiters) with `?<redacted>`.
fn strip_url_query_strings(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while !rest.is_empty() {
        let next_http = rest.find("http://");
        let next_https = rest.find("https://");
        let start = match (next_http, next_https) {
            (Some(a), Some(b)) => a.min(b),
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (None, None) => {
                out.push_str(rest);
                break;
            }
        };
        out.push_str(&rest[..start]);
        let url_slice = &rest[start..];
        let url_end = url_slice
            .find(|c: char| {
                c.is_whitespace() || matches!(c, '"' | '\'' | ')' | ']' | '}' | '>' | '<' | '`')
            })
            .unwrap_or(url_slice.len());
        let url_text = &url_slice[..url_end];
        if let Some((base, _query)) = url_text.split_once('?') {
            out.push_str(base);
            out.push_str("?<redacted>");
        } else {
            out.push_str(url_text);
        }
        rest = &url_slice[url_end..];
    }
    out
}

/// Strips ANSI CSI/OSC escape sequences and control characters (preserving `\n` and `\t`).
#[must_use]
pub fn strip_ansi_and_controls(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == 0x1b {
            i += 1;
            if i >= bytes.len() {
                break;
            }
            match bytes[i] {
                // CSI: ESC [ params intermediates final(0x40..=0x7e)
                b'[' => {
                    i += 1;
                    while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                        i += 1;
                    }
                    if i < bytes.len() {
                        i += 1;
                    }
                }
                // OSC: ESC ] ... (BEL | ESC \)
                b']' => {
                    i += 1;
                    while i < bytes.len() {
                        if bytes[i] == 0x07 {
                            i += 1;
                            break;
                        }
                        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                            i += 2;
                            break;
                        }
                        i += 1;
                    }
                }
                // 2-byte escape sequence
                _ => {
                    i += 1;
                }
            }
            continue;
        }
        if b == b'\r' {
            if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                i += 1;
            }
            out.push('\n');
            i += 1;
            continue;
        }
        let ch = match raw[i..].chars().next() {
            Some(c) => c,
            None => break,
        };
        i += ch.len_utf8();
        if ch == '\n' || ch == '\t' || !ch.is_control() {
            out.push(ch);
        }
    }
    out
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> (&str, bool) {
    if s.len() <= max_bytes {
        return (s, false);
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    (&s[..end], true)
}

/// Sanitizes untrusted multiline remote text (comments, review summaries, annotations)
/// by stripping ANSI/controls, redacting signed URL queries and secrets, and bounding size.
#[must_use]
pub fn sanitize_multiline_text(raw: &str, max_bytes: usize) -> (String, bool) {
    let cleaned = strip_ansi_and_controls(raw);
    let no_query = strip_url_query_strings(&cleaned);
    let redacted = redact_secrets(&no_query);
    let did_redact = redacted != cleaned;
    let (bounded, _) = truncate_utf8_bytes(redacted.trim(), max_bytes);
    (bounded.to_string(), did_redact)
}

fn is_strong_failure_marker(line_lower: &str) -> bool {
    line_lower.contains("##[error]")
        || line_lower.contains("panicked at")
        || line_lower.contains("assertion failed")
        || line_lower.contains("test result: failed")
        || line_lower.contains("error[e")
        || line_lower.contains("fatal:")
        || line_lower.contains("traceback (most recent call last)")
}

fn is_general_failure_marker(line_lower: &str) -> bool {
    line_lower.contains("error:")
        || line_lower.contains("failed")
        || line_lower.contains("failure")
        || line_lower.contains("exception:")
}

/// Sanitizes raw Actions job log bytes and extracts a bounded excerpt (<= 200 lines,
/// <= 32 KiB) centered around the most relevant failure marker.
#[must_use]
pub fn sanitize_and_excerpt_log(
    raw_bytes: &[u8],
    stream_truncated: bool,
) -> (String, u32, bool, bool) {
    let mut truncated = stream_truncated || raw_bytes.len() > GITHUB_MAX_LOG_BYTES;
    let capped = if raw_bytes.len() > GITHUB_MAX_LOG_BYTES {
        &raw_bytes[..GITHUB_MAX_LOG_BYTES]
    } else {
        raw_bytes
    };
    let decoded = String::from_utf8_lossy(capped);
    let stripped = strip_ansi_and_controls(&decoded);
    let no_query = strip_url_query_strings(&stripped);
    let redacted_text = redact_secrets(&no_query);
    let redacted = redacted_text != stripped;

    let lines: Vec<&str> = redacted_text.lines().collect();
    if lines.is_empty() {
        return (String::new(), 0, truncated, redacted);
    }

    let marker_idx = lines
        .iter()
        .enumerate()
        .rev()
        .find(|(_, l)| is_strong_failure_marker(&l.to_ascii_lowercase()))
        .or_else(|| {
            lines
                .iter()
                .enumerate()
                .rev()
                .find(|(_, l)| is_general_failure_marker(&l.to_ascii_lowercase()))
        })
        .map(|(idx, _)| idx);

    let (mut start, mut end) = if lines.len() <= MAX_LOG_EXCERPT_LINES {
        (0, lines.len())
    } else {
        truncated = true;
        if let Some(m) = marker_idx {
            let before = (MAX_LOG_EXCERPT_LINES * 3) / 5; // 120 lines before
            let mut s = m.saturating_sub(before);
            let e = s.saturating_add(MAX_LOG_EXCERPT_LINES).min(lines.len());
            if e - s < MAX_LOG_EXCERPT_LINES {
                s = e.saturating_sub(MAX_LOG_EXCERPT_LINES);
            }
            (s, e)
        } else {
            (lines.len() - MAX_LOG_EXCERPT_LINES, lines.len())
        }
    };

    let joined_len = |s: usize, e: usize| -> usize {
        if s >= e {
            return 0;
        }
        lines[s..e].iter().map(|l| l.len()).sum::<usize>() + (e - s - 1)
    };

    while end - start > 1 && joined_len(start, end) > MAX_LOG_EXCERPT_BYTES {
        truncated = true;
        if let Some(m) = marker_idx {
            let dist_before = m.saturating_sub(start);
            let dist_after = end.saturating_sub(m + 1);
            if dist_before >= dist_after && start < m {
                start += 1;
            } else if end > m + 1 {
                end -= 1;
            } else {
                start += 1;
            }
        } else {
            start += 1;
        }
    }

    let mut text = lines[start..end].join("\n");
    if text.len() > MAX_LOG_EXCERPT_BYTES {
        let (bounded, did_trunc) = truncate_utf8_bytes(&text, MAX_LOG_EXCERPT_BYTES);
        text = bounded.to_string();
        truncated |= did_trunc;
    }
    let line_count = if text.is_empty() {
        0
    } else {
        u32::try_from(text.lines().count()).unwrap_or(MAX_LOG_EXCERPT_LINES as u32)
    };
    (text, line_count, truncated, redacted)
}

/// Strips tokens, signed URL query strings, and control characters from error text.
#[must_use]
pub fn sanitize_error_text(raw: &str) -> String {
    let stripped = strip_url_query_strings(raw);
    let redacted = redact_secrets(&stripped);
    let cleaned: String = redacted
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .take(300)
        .collect();
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Validates a Git commit SHA (7..=64 ASCII hex digits) and normalizes to lowercase.
pub fn validate_commit_sha(sha: &str) -> Result<String, GitHubError> {
    let trimmed = sha.trim();
    if !(7..=64).contains(&trimmed.len()) || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(GitHubError::InvalidInput("Invalid commit SHA.".to_string()));
    }
    Ok(trimmed.to_ascii_lowercase())
}

/// Validates a GitHub.com HTTPS HTML URL (no userinfo, default port, exact host).
#[must_use]
pub fn validate_github_html_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return None;
    }
    let url = Url::parse(trimmed).ok()?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some_and(|p| p != 443)
    {
        return None;
    }
    let host = url.host_str()?;
    if !host.eq_ignore_ascii_case("github.com") {
        return None;
    }
    Some(url.to_string())
}

/// Validates an external HTTPS link (for third-party checks/statuses) while
/// stripping sensitive query parameters.
#[must_use]
pub fn validate_external_https_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return None;
    }
    let mut url = Url::parse(trimmed).ok()?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some_and(|p| p != 443)
    {
        return None;
    }
    let host = url.host_str()?;
    if host.is_empty()
        || host.ends_with('.')
        || host.eq_ignore_ascii_case("localhost")
        || host.parse::<std::net::IpAddr>().is_ok()
    {
        return None;
    }
    let has_sensitive_query = url.query_pairs().any(|(k, _)| {
        let lower = k.to_ascii_lowercase();
        matches!(
            lower.as_str(),
            "sig"
                | "signature"
                | "token"
                | "access_token"
                | "x-amz-signature"
                | "x-amz-credential"
                | "x-amz-security-token"
                | "sv"
                | "se"
        )
    });
    if has_sensitive_query {
        url.set_query(None);
    }
    Some(url.to_string())
}

fn is_valid_dns_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= 63
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// Strictly validates a GitHub Actions job-log redirect download URL against
/// an explicit HTTPS host allowlist. Rejects non-HTTPS, userinfo, non-443 ports,
/// trailing dots, and all unapproved hosts.
pub fn validate_actions_log_download_url(raw: &str) -> Result<Url, GitHubError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err(GitHubError::InvalidUrl(
            "invalid Actions log download URL".to_string(),
        ));
    }
    let url = Url::parse(trimmed)
        .map_err(|_| GitHubError::InvalidUrl("invalid Actions log download URL".to_string()))?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some_and(|p| p != 443)
    {
        return Err(GitHubError::InvalidUrl(
            "Actions log download URL failed HTTPS security checks".to_string(),
        ));
    }
    let Some(host_raw) = url.host_str() else {
        return Err(GitHubError::InvalidUrl(
            "Actions log download URL is missing a host".to_string(),
        ));
    };
    if host_raw.ends_with('.') {
        return Err(GitHubError::InvalidUrl(
            "Actions log download URL host is not allowlisted".to_string(),
        ));
    }
    let host = host_raw.to_ascii_lowercase();
    let allowed = host == "pipelines.actions.githubusercontent.com"
        || host == "objects.githubusercontent.com"
        || host
            .strip_suffix(".actions.githubusercontent.com")
            .is_some_and(|sub| !sub.contains('.') && is_valid_dns_label(sub))
        || host
            .strip_suffix(".blob.core.windows.net")
            .is_some_and(|sub| {
                !sub.contains('.')
                    && is_valid_dns_label(sub)
                    && sub.starts_with("productionresultssa")
            });
    if !allowed {
        return Err(GitHubError::InvalidUrl(
            "Actions log download host is not allowlisted".to_string(),
        ));
    }
    Ok(url)
}

/// Maps a [`GitHubError`] to a typed [`ReviewFailureKind`] and sanitized message.
#[must_use]
pub fn map_github_error(err: &GitHubError) -> (ReviewFailureKind, String) {
    match err {
        GitHubError::SignedOut | GitHubError::AccountNotFound => (
            ReviewFailureKind::SignedOut,
            "GitHub account is signed out. Reconnect in Settings.".to_string(),
        ),
        GitHubError::PermissionDenied => (
            ReviewFailureKind::PermissionDenied,
            "GitHub denied access to this resource with the current read token.".to_string(),
        ),
        GitHubError::Api {
            status: 429,
            retry_after_unix,
            message,
        } => (
            ReviewFailureKind::RateLimited {
                retry_after_unix: *retry_after_unix,
            },
            format!("GitHub rate limit reached: {message}"),
        ),
        GitHubError::Api {
            status: 403,
            retry_after_unix: Some(ts),
            message,
        } => (
            ReviewFailureKind::RateLimited {
                retry_after_unix: Some(*ts),
            },
            format!("GitHub rate limit reached: {message}"),
        ),
        GitHubError::Api {
            status: 403,
            retry_after_unix: None,
            message,
        } => (
            ReviewFailureKind::PermissionDenied,
            format!("GitHub denied access: {message}"),
        ),
        GitHubError::InvalidInput(msg) | GitHubError::InvalidUrl(msg) => {
            (ReviewFailureKind::InvalidTarget, sanitize_error_text(msg))
        }
        GitHubError::Api {
            status: 404,
            message,
            ..
        } => (
            ReviewFailureKind::Unavailable,
            format!("GitHub resource was not found: {message}"),
        ),
        GitHubError::Timeout => (
            ReviewFailureKind::Unavailable,
            "GitHub request timed out.".to_string(),
        ),
        GitHubError::ResponseTooLarge { limit } => (
            ReviewFailureKind::Unavailable,
            format!("GitHub response exceeded the {limit}-byte limit."),
        ),
        GitHubError::Api { message, .. }
        | GitHubError::Transport(message)
        | GitHubError::InvalidResponse(message)
        | GitHubError::SecretStore(message) => {
            (ReviewFailureKind::Unavailable, sanitize_error_text(message))
        }
        GitHubError::IdentityMismatch
        | GitHubError::TokenReused
        | GitHubError::WriteNotAuthorized => (
            ReviewFailureKind::PermissionDenied,
            sanitize_error_text(&err.to_string()),
        ),
    }
}

fn parse_actions_run_and_job_from_url(raw: &str) -> Option<(u64, u64)> {
    let url = Url::parse(raw).ok()?;
    if url.scheme() != "https" || !url.host_str()?.eq_ignore_ascii_case("github.com") {
        return None;
    }
    let segs: Vec<&str> = url.path_segments()?.collect();
    if segs.len() < 7 || segs[2] != "actions" || segs[3] != "runs" {
        return None;
    }
    if segs[5] != "job" && segs[5] != "jobs" {
        return None;
    }
    let run_id = segs[4].parse::<u64>().ok().filter(|n| *n > 0)?;
    let job_id = segs[6].parse::<u64>().ok().filter(|n| *n > 0)?;
    Some((run_id, job_id))
}

fn parse_has_more(headers: &BTreeMap<String, String>, items_len: usize, per_page: u32) -> bool {
    if let Some(link) = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("link"))
        .map(|(_, v)| v.as_str())
    {
        return link.contains("rel=\"next\"");
    }
    items_len >= per_page as usize
}

fn clamp_review_page_size(per_page: u32) -> u32 {
    if per_page == 0 {
        MAX_REVIEW_PAGE_SIZE
    } else {
        per_page.min(MAX_REVIEW_PAGE_SIZE)
    }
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

fn pull_tab_page(
    section: zeal_protocol::PullTabSection,
    json: &serde_json::Value,
) -> Result<zeal_protocol::PullTabPage, GitHubError> {
    use zeal_protocol::{PullTabPage, PullTabSection::*};
    let field = |v: &serde_json::Value, path: &str| {
        let value = v.pointer(path);
        let text = value
            .and_then(|x| x.as_str())
            .map(str::to_owned)
            .or_else(|| value.and_then(|x| x.as_u64()).map(|n| n.to_string()))
            .unwrap_or_default();
        zeal_protocol::sanitize_single_line_text(&text)
            .chars()
            .take(300)
            .collect::<String>()
    };
    if section == Summary {
        let get = |path| field(json, path);
        let title = get("/title");
        if title.is_empty() {
            return Err(GitHubError::InvalidInput("Invalid pull response".into()));
        }
        let mut body = sanitize_multiline_text(json["body"].as_str().unwrap_or_default(), 65536).0;
        if body.trim().is_empty() {
            body = "No description provided.".into();
        }
        let state = if json["merged"].as_bool() == Some(true) {
            "Merged"
        } else if get("/state") == "closed" {
            "Closed"
        } else if json["draft"].as_bool() == Some(true) {
            "Draft"
        } else {
            "Open"
        };
        return Ok(PullTabPage::Summary(Box::new(
            zeal_protocol::PullTabSummary {
                title,
                body,
                state: state.into(),
                author: get("/user/login"),
                updated: get("/updated_at"),
                base: get("/base/ref"),
                head: get("/head/ref"),
                files: json["changed_files"].as_u64().unwrap_or_default(),
                additions: json["additions"].as_u64().unwrap_or_default(),
                deletions: json["deletions"].as_u64().unwrap_or_default(),
            },
        )));
    }
    let rows = json
        .as_array()
        .ok_or_else(|| GitHubError::InvalidInput("Invalid pull response".into()))?;
    let rows = rows.iter().take(30);
    if section == Code {
        return Ok(PullTabPage::Code(
            rows.map(|row| {
                let (patch, _) =
                    sanitize_multiline_text(row["patch"].as_str().unwrap_or_default(), usize::MAX);
                let (patch, truncated) = truncate_utf8_bytes(&patch, 12288);
                zeal_protocol::PullTabFile {
                    path: field(row, "/filename"),
                    additions: row["additions"].as_u64().unwrap_or_default(),
                    deletions: row["deletions"].as_u64().unwrap_or_default(),
                    patch: patch.to_string(),
                    truncated,
                }
            })
            .collect(),
        ));
    }
    Ok(PullTabPage::Timeline(
        rows.map(|row| {
            let first = |paths: &[&str]| {
                paths
                    .iter()
                    .map(|path| field(row, path))
                    .find(|v| !v.is_empty())
                    .unwrap_or_default()
            };
            zeal_protocol::PullTabEvent {
                author: first(&["/actor/login", "/user/login", "/author/name"]),
                date: first(&["/created_at", "/author/date", "/submitted_at"]),
                action: field(row, "/event").replace('_', " "),
                text: first(&["/message", "/body", "/label/name", "/state"]),
                sha: field(row, "/sha").chars().take(7).collect(),
            }
        })
        .collect(),
    ))
}

impl GitHubAccountManager {
    /// Only an explicit tab activation can request these fixed, read-only GitHub routes.
    pub async fn pull_tab(
        &self,
        key: &PullKey,
        section: zeal_protocol::PullTabSection,
    ) -> Result<zeal_protocol::PullTabPage, GitHubError> {
        use zeal_protocol::PullTabSection::*;
        let key = key
            .validated()
            .ok_or_else(|| GitHubError::InvalidInput("Invalid pull request".into()))?;
        let mut path = vec![
            "repos".into(),
            key.owner,
            key.repo,
            if section == Timeline {
                "issues"
            } else {
                "pulls"
            }
            .into(),
            key.number.to_string(),
        ];
        match section {
            Summary => {}
            Timeline => path.push("timeline".into()),
            Code => path.push("files".into()),
        }
        let accounts: Vec<_> = self
            .summaries()
            .into_iter()
            .filter(|a| a.read_configured)
            .collect();
        let json = if let [account] = accounts.as_slice() {
            self.read_client(&account.account_id)?
                .get_json(path, vec![])
                .await?
        } else {
            let response = self
                .current_transport()
                .send(GitHubRequest {
                    method: GitHubMethod::Get,
                    path_segments: path,
                    query: vec![],
                    body: None,
                    bearer_token: None,
                    accept: None,
                    max_bytes: 2_000_000,
                    timeout: std::time::Duration::from_secs(12),
                })
                .await?;
            if response.status != 200 {
                return Err(map_api_error(&response, self.now()));
            }
            response.json()?
        };
        pull_tab_page(section, &json)
    }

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

    /// Returns the current Unix timestamp from the account manager's clock.
    #[must_use]
    pub fn now(&self) -> i64 {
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

    /// Verifies identity match and non-secret repository grant without reading
    /// the write secret. Returns `(normalized_repo, verified_login)`.
    pub fn check_write_grant(
        &self,
        account_id: &str,
        target_repo: &str,
    ) -> Result<(String, String), GitHubError> {
        let normalized_repo = normalize_repo_slug(target_repo)?;
        let cfg = self.account_snapshot(account_id)?;
        verify_write_grant(&cfg, &normalized_repo)?;
        let login = cfg
            .write_login
            .or(cfg.read_login)
            .ok_or(GitHubError::SignedOut)?;
        Ok((normalized_repo, login))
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

/// Fresh PR metadata retrieved before loading revision-specific review details.
#[derive(Debug, Clone)]
pub struct FetchedPullMeta {
    pub head_sha: String,
    pub state: String,
    pub draft: bool,
    pub merged: bool,
    pub mergeable: Option<bool>,
    pub mergeable_state: Option<String>,
    pub title: String,
    pub body: String,
    pub html_url: String,
    pub requested_reviewers: Vec<RequestedReviewer>,
    pub base_ref: String,
    pub head_ref: String,
    pub head_owner: Option<String>,
    pub head_repo: Option<String>,
}

/// Summary of an existing open PR discovered for a branch pair.
#[derive(Debug, Clone)]
pub struct OpenPullSummary {
    pub pull: PullKey,
    pub head_sha: Option<String>,
    pub html_url: String,
    pub title: String,
}

/// One checks page together with validated GitHub Actions job URLs and any partial error.
#[derive(Debug, Clone)]
pub struct ChecksPageResult {
    pub page: ChecksPage,
    pub job_urls: BTreeMap<u64, String>,
    pub partial_error: Option<String>,
}

/// One discussion page together with any partial section error.
#[derive(Debug, Clone)]
pub struct DiscussionPageResult {
    pub page: DiscussionPage,
    pub partial_error: Option<String>,
}

/// Outcome of an on-demand GitHub Actions job log excerpt request.
#[derive(Debug, Clone)]
pub struct JobLogOutcome {
    pub excerpt: Option<JobLogExcerpt>,
    pub failure: Option<ReviewFailureKind>,
    pub message: Option<String>,
    pub safe_url: Option<String>,
}

#[derive(Debug, Clone)]
struct ParsedActionsJob {
    run_id: u64,
    run_attempt: u32,
    job_id: u64,
    workflow_name: Option<String>,
    name: String,
    status: String,
    conclusion: Option<String>,
    failed_step: Option<String>,
    log_available: bool,
    safe_url: Option<String>,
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
        let resp = self
            .get_raw_with_headers(path_segments, query, "application/vnd.github+json")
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

    async fn get_raw_with_headers(
        &self,
        path_segments: Vec<String>,
        query: Vec<(String, String)>,
        accept: &str,
    ) -> Result<GitHubResponse, GitHubError> {
        let token = self
            .secrets
            .get_github_review_token(&self.account_id, GitHubCredentialRole::Read)
            .map_err(|err| GitHubError::SecretStore(sanitize_error_text(&err.to_string())))?
            .ok_or(GitHubError::SignedOut)?;

        self.transport
            .send(GitHubRequest {
                method: GitHubMethod::Get,
                path_segments,
                query,
                body: None,
                bearer_token: Some(token),
                accept: Some(accept.to_string()),
                max_bytes: GITHUB_MAX_JSON_BYTES,
                timeout: GITHUB_REQUEST_TIMEOUT,
            })
            .await
    }

    /// Fetches the fresh pull request summary (head SHA, requested reviewers, branches, state).
    pub async fn fetch_pull_summary(&self, pull: &PullKey) -> Result<FetchedPullMeta, GitHubError> {
        let valid = pull
            .validated()
            .ok_or_else(|| GitHubError::InvalidInput("Invalid pull request key.".to_string()))?;
        let val = self
            .get_json(
                vec![
                    "repos".to_string(),
                    valid.owner.clone(),
                    valid.repo.clone(),
                    "pulls".to_string(),
                    valid.number.to_string(),
                ],
                Vec::new(),
            )
            .await?;

        let raw_sha = val
            .pointer("/head/sha")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| {
                GitHubError::InvalidResponse("PR response did not include head.sha".to_string())
            })?;
        let head_sha = validate_commit_sha(raw_sha)?;
        let draft = val
            .get("draft")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let merged = val.get("merged").and_then(serde_json::Value::as_bool) == Some(true)
            || val.get("merged_at").is_some_and(|v| !v.is_null());
        let state = if merged {
            "merged".to_string()
        } else {
            val.get("state")
                .and_then(serde_json::Value::as_str)
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_else(|| "open".to_string())
        };
        let mergeable = val.get("mergeable").and_then(serde_json::Value::as_bool);
        let mergeable_state = val
            .get("mergeable_state")
            .and_then(serde_json::Value::as_str)
            .map(|s| s.to_ascii_lowercase());
        let title = val
            .get("title")
            .and_then(serde_json::Value::as_str)
            .map(sanitize_pull_text)
            .unwrap_or_default();
        let body = val
            .get("body")
            .and_then(serde_json::Value::as_str)
            .map(|b| sanitize_multiline_text(b, MAX_REMOTE_BODY_BYTES).0)
            .unwrap_or_default();
        let html_url = val
            .get("html_url")
            .and_then(serde_json::Value::as_str)
            .and_then(validate_github_html_url)
            .unwrap_or_else(|| valid.canonical_url());

        let mut requested_reviewers = Vec::new();
        if let Some(users) = val
            .get("requested_reviewers")
            .and_then(serde_json::Value::as_array)
        {
            for u in users {
                if let Some(login) = u.get("login").and_then(serde_json::Value::as_str) {
                    let safe_url = u
                        .get("html_url")
                        .and_then(serde_json::Value::as_str)
                        .and_then(validate_github_html_url);
                    requested_reviewers.push(RequestedReviewer::User {
                        login: sanitize_pull_text(login),
                        safe_url,
                    });
                }
            }
        }
        if let Some(teams) = val
            .get("requested_teams")
            .and_then(serde_json::Value::as_array)
        {
            for t in teams {
                if let Some(slug) = t.get("slug").and_then(serde_json::Value::as_str) {
                    let name = t
                        .get("name")
                        .and_then(serde_json::Value::as_str)
                        .map(sanitize_pull_text)
                        .unwrap_or_else(|| sanitize_pull_text(slug));
                    let safe_url = t
                        .get("html_url")
                        .and_then(serde_json::Value::as_str)
                        .and_then(validate_github_html_url);
                    requested_reviewers.push(RequestedReviewer::Team {
                        name,
                        slug: sanitize_pull_text(slug),
                        safe_url,
                    });
                }
            }
        }

        let base_ref = val
            .pointer("/base/ref")
            .and_then(serde_json::Value::as_str)
            .map(sanitize_pull_text)
            .unwrap_or_default();
        let head_ref = val
            .pointer("/head/ref")
            .and_then(serde_json::Value::as_str)
            .map(sanitize_pull_text)
            .unwrap_or_default();
        let head_owner = val
            .pointer("/head/repo/owner/login")
            .and_then(serde_json::Value::as_str)
            .map(sanitize_pull_text);
        let head_repo = val
            .pointer("/head/repo/name")
            .and_then(serde_json::Value::as_str)
            .map(sanitize_pull_text);

        Ok(FetchedPullMeta {
            head_sha,
            state,
            draft,
            merged,
            mergeable,
            mergeable_state,
            title,
            body,
            html_url,
            requested_reviewers,
            base_ref,
            head_ref,
            head_owner,
            head_repo,
        })
    }

    /// Lists open pull requests matching `(head_owner:head_branch, base_branch)`
    /// against `(repo_owner, repo_name)` using read credentials only.
    pub async fn find_open_pull_by_branch_pair(
        &self,
        repo_owner: &str,
        repo_name: &str,
        head_owner: &str,
        head_branch: &str,
        base_branch: &str,
    ) -> Result<Option<OpenPullSummary>, GitHubError> {
        let valid_repo = (PullKey {
            owner: repo_owner.to_string(),
            repo: repo_name.to_string(),
            number: 1,
        })
        .validated()
        .ok_or_else(|| GitHubError::InvalidInput("Invalid target repository.".to_string()))?;
        let head_owner = head_owner.trim();
        let head_branch = head_branch.trim();
        let base_branch = base_branch.trim();
        if head_owner.is_empty() || head_branch.is_empty() || base_branch.is_empty() {
            return Err(GitHubError::InvalidInput(
                "Branch pair fields must not be empty.".to_string(),
            ));
        }
        let val = self
            .get_json(
                vec![
                    "repos".to_string(),
                    valid_repo.owner.clone(),
                    valid_repo.repo.clone(),
                    "pulls".to_string(),
                ],
                vec![
                    ("state".to_string(), "open".to_string()),
                    ("head".to_string(), format!("{head_owner}:{head_branch}")),
                    ("base".to_string(), base_branch.to_string()),
                    ("per_page".to_string(), "5".to_string()),
                ],
            )
            .await?;
        let Some(items) = val.as_array() else {
            return Ok(None);
        };
        for item in items {
            let Some(number) = item
                .get("number")
                .and_then(serde_json::Value::as_u64)
                .filter(|n| *n >= 1)
            else {
                continue;
            };
            let pull = PullKey {
                owner: valid_repo.owner.clone(),
                repo: valid_repo.repo.clone(),
                number,
            };
            let head_sha = item
                .pointer("/head/sha")
                .and_then(serde_json::Value::as_str)
                .and_then(|s| validate_commit_sha(s).ok());
            let html_url = item
                .get("html_url")
                .and_then(serde_json::Value::as_str)
                .and_then(validate_github_html_url)
                .unwrap_or_else(|| pull.canonical_url());
            let title = item
                .get("title")
                .and_then(serde_json::Value::as_str)
                .map(sanitize_pull_text)
                .unwrap_or_default();
            return Ok(Some(OpenPullSummary {
                pull,
                head_sha,
                html_url,
                title,
            }));
        }
        Ok(None)
    }

    /// Fetches the current published commit SHA for `branch` on `(owner, repo)`.
    pub async fn fetch_branch_head_sha(
        &self,
        owner: &str,
        repo: &str,
        branch: &str,
    ) -> Result<String, GitHubError> {
        let valid_repo = (PullKey {
            owner: owner.to_string(),
            repo: repo.to_string(),
            number: 1,
        })
        .validated()
        .ok_or_else(|| GitHubError::InvalidInput("Invalid head repository.".to_string()))?;
        let branch = branch.trim();
        if branch.is_empty() || branch.chars().any(char::is_control) {
            return Err(GitHubError::InvalidInput(
                "Invalid branch name.".to_string(),
            ));
        }
        let val = self
            .get_json(
                vec![
                    "repos".to_string(),
                    valid_repo.owner,
                    valid_repo.repo,
                    "branches".to_string(),
                    branch.to_string(),
                ],
                Vec::new(),
            )
            .await?;
        let raw_sha = val
            .pointer("/commit/sha")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| {
                GitHubError::InvalidResponse(
                    "branch response did not include commit.sha".to_string(),
                )
            })?;
        validate_commit_sha(raw_sha)
    }

    /// Fetches one page of check runs, legacy statuses, and Actions jobs for `head_sha`,
    /// correlating jobs strictly by verified `(run_id, run_attempt, job_id)` — never by name.
    pub async fn fetch_checks_page(
        &self,
        pull: &PullKey,
        head_sha: &str,
        page: u32,
        per_page: u32,
    ) -> Result<ChecksPageResult, GitHubError> {
        let valid = pull
            .validated()
            .ok_or_else(|| GitHubError::InvalidInput("Invalid pull request key.".to_string()))?;
        let sha = validate_commit_sha(head_sha)?;
        let page = page.max(1);
        let per_page = clamp_review_page_size(per_page);
        let pagination = vec![
            ("per_page".to_string(), per_page.to_string()),
            ("page".to_string(), page.to_string()),
        ];

        let mut partial_errors = Vec::new();
        let mut any_ok = false;
        let mut first_err: Option<GitHubError> = None;
        let mut has_more = false;
        let mut truncated = false;
        let mut check_runs = Vec::new();
        let mut legacy_statuses = Vec::new();
        let mut job_urls = BTreeMap::new();
        let mut actions_jobs: BTreeMap<u64, ParsedActionsJob> = BTreeMap::new();

        // 1. Check runs
        match self
            .get_json_with_headers(
                vec![
                    "repos".to_string(),
                    valid.owner.clone(),
                    valid.repo.clone(),
                    "commits".to_string(),
                    sha.clone(),
                    "check-runs".to_string(),
                ],
                pagination.clone(),
            )
            .await
        {
            Ok((json, headers)) => {
                any_ok = true;
                let items = json
                    .get("check_runs")
                    .and_then(serde_json::Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                has_more |= parse_has_more(&headers, items.len(), per_page);
                if items.len() > per_page as usize {
                    truncated = true;
                }
                for item in items.into_iter().take(per_page as usize) {
                    let Some(id) = item.get("id").and_then(serde_json::Value::as_u64) else {
                        continue;
                    };
                    let name = item
                        .get("name")
                        .and_then(serde_json::Value::as_str)
                        .map(sanitize_pull_text)
                        .unwrap_or_else(|| format!("check-{id}"));
                    let app_slug = item
                        .pointer("/app/slug")
                        .and_then(serde_json::Value::as_str)
                        .map(|s| s.to_ascii_lowercase());
                    let provider = item
                        .pointer("/app/name")
                        .and_then(serde_json::Value::as_str)
                        .map(sanitize_pull_text)
                        .or_else(|| app_slug.as_deref().map(sanitize_pull_text));
                    let status = item
                        .get("status")
                        .and_then(serde_json::Value::as_str)
                        .map(sanitize_pull_text)
                        .unwrap_or_else(|| "unknown".to_string());
                    let conclusion = item
                        .get("conclusion")
                        .and_then(serde_json::Value::as_str)
                        .map(sanitize_pull_text);
                    let summary = item
                        .pointer("/output/summary")
                        .and_then(serde_json::Value::as_str)
                        .map(|s| sanitize_multiline_text(s, MAX_REMOTE_BODY_BYTES).0)
                        .filter(|s| !s.is_empty());
                    let raw_details_url =
                        item.get("details_url").and_then(serde_json::Value::as_str);
                    let raw_html_url = item.get("html_url").and_then(serde_json::Value::as_str);
                    let safe_url = raw_details_url
                        .and_then(validate_external_https_url)
                        .or_else(|| raw_html_url.and_then(validate_external_https_url));

                    let is_failed = matches!(
                        conclusion
                            .as_deref()
                            .map(|s| s.to_ascii_lowercase())
                            .as_deref(),
                        Some("failure" | "timed_out" | "action_required" | "cancelled")
                    );
                    let annotations_count = item
                        .pointer("/output/annotations_count")
                        .and_then(serde_json::Value::as_u64)
                        .unwrap_or(0);
                    let mut annotations = Vec::new();
                    if is_failed && annotations_count > 0 {
                        match self
                            .get_json(
                                vec![
                                    "repos".to_string(),
                                    valid.owner.clone(),
                                    valid.repo.clone(),
                                    "check-runs".to_string(),
                                    id.to_string(),
                                    "annotations".to_string(),
                                ],
                                vec![(
                                    "per_page".to_string(),
                                    MAX_ANNOTATIONS_PER_CHECK.to_string(),
                                )],
                            )
                            .await
                        {
                            Ok(ann_json) => {
                                if let Some(arr) = ann_json.as_array() {
                                    for ann in arr.iter().take(MAX_ANNOTATIONS_PER_CHECK) {
                                        let message = ann
                                            .get("message")
                                            .and_then(serde_json::Value::as_str)
                                            .map(|m| sanitize_multiline_text(m, 2048).0)
                                            .unwrap_or_default();
                                        let level = ann
                                            .get("annotation_level")
                                            .and_then(serde_json::Value::as_str)
                                            .map(sanitize_pull_text)
                                            .unwrap_or_else(|| "notice".to_string());
                                        annotations.push(CheckAnnotation {
                                            path: ann
                                                .get("path")
                                                .and_then(serde_json::Value::as_str)
                                                .map(sanitize_pull_text),
                                            start_line: ann
                                                .get("start_line")
                                                .and_then(serde_json::Value::as_u64)
                                                .and_then(|v| u32::try_from(v).ok()),
                                            end_line: ann
                                                .get("end_line")
                                                .and_then(serde_json::Value::as_u64)
                                                .and_then(|v| u32::try_from(v).ok()),
                                            level,
                                            title: ann
                                                .get("title")
                                                .and_then(serde_json::Value::as_str)
                                                .map(sanitize_pull_text)
                                                .filter(|s| !s.is_empty()),
                                            message,
                                        });
                                    }
                                    if arr.len() > MAX_ANNOTATIONS_PER_CHECK {
                                        truncated = true;
                                    }
                                }
                            }
                            Err(GitHubError::SignedOut) => return Err(GitHubError::SignedOut),
                            Err(err) => {
                                partial_errors.push(format!(
                                    "Annotations unavailable for {name}: {}",
                                    sanitize_error_text(&err.to_string())
                                ));
                            }
                        }
                    }

                    let url_ids = raw_details_url
                        .and_then(parse_actions_run_and_job_from_url)
                        .or_else(|| raw_html_url.and_then(parse_actions_run_and_job_from_url));

                    check_runs.push((
                        CheckRunDetail {
                            id,
                            name,
                            provider,
                            status,
                            conclusion,
                            summary,
                            annotations,
                            workflow_name: None,
                            run_id: None,
                            run_attempt: None,
                            job_id: None,
                            failed_step: None,
                            log_available: false,
                            safe_url,
                        },
                        app_slug,
                        url_ids,
                    ));
                }
            }
            Err(GitHubError::SignedOut) => return Err(GitHubError::SignedOut),
            Err(err) => {
                partial_errors.push(format!(
                    "Check runs unavailable: {}",
                    sanitize_error_text(&err.to_string())
                ));
                if first_err.is_none() {
                    first_err = Some(err);
                }
            }
        }

        // 2. Legacy commit statuses (kept separate from check runs)
        match self
            .get_json_with_headers(
                vec![
                    "repos".to_string(),
                    valid.owner.clone(),
                    valid.repo.clone(),
                    "commits".to_string(),
                    sha.clone(),
                    "statuses".to_string(),
                ],
                pagination.clone(),
            )
            .await
        {
            Ok((json, headers)) => {
                any_ok = true;
                let items = json.as_array().cloned().unwrap_or_default();
                has_more |= parse_has_more(&headers, items.len(), per_page);
                if items.len() > per_page as usize {
                    truncated = true;
                }
                for item in items.into_iter().take(per_page as usize) {
                    let Some(id) = item.get("id").and_then(serde_json::Value::as_u64) else {
                        continue;
                    };
                    legacy_statuses.push(LegacyStatusDetail {
                        id,
                        context: item
                            .get("context")
                            .and_then(serde_json::Value::as_str)
                            .map(sanitize_pull_text)
                            .unwrap_or_else(|| format!("status-{id}")),
                        state: item
                            .get("state")
                            .and_then(serde_json::Value::as_str)
                            .map(sanitize_pull_text)
                            .unwrap_or_else(|| "pending".to_string()),
                        description: item
                            .get("description")
                            .and_then(serde_json::Value::as_str)
                            .map(sanitize_pull_text)
                            .filter(|s| !s.is_empty()),
                        safe_url: item
                            .get("target_url")
                            .and_then(serde_json::Value::as_str)
                            .and_then(validate_external_https_url),
                        updated_at: item
                            .get("updated_at")
                            .and_then(serde_json::Value::as_str)
                            .map(sanitize_pull_text),
                    });
                }
            }
            Err(GitHubError::SignedOut) => return Err(GitHubError::SignedOut),
            Err(err) => {
                partial_errors.push(format!(
                    "Commit statuses unavailable: {}",
                    sanitize_error_text(&err.to_string())
                ));
                if first_err.is_none() {
                    first_err = Some(err);
                }
            }
        }

        // 3. GitHub Actions workflow runs for this exact head_sha, then jobs per (run_id, run_attempt)
        let mut runs_query = pagination.clone();
        runs_query.push(("head_sha".to_string(), sha.clone()));
        match self
            .get_json_with_headers(
                vec![
                    "repos".to_string(),
                    valid.owner.clone(),
                    valid.repo.clone(),
                    "actions".to_string(),
                    "runs".to_string(),
                ],
                runs_query,
            )
            .await
        {
            Ok((json, headers)) => {
                any_ok = true;
                let runs = json
                    .get("workflow_runs")
                    .and_then(serde_json::Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                has_more |= parse_has_more(&headers, runs.len(), per_page);
                for run in runs.into_iter().take(per_page as usize) {
                    let Some(run_head) = run.get("head_sha").and_then(serde_json::Value::as_str)
                    else {
                        continue;
                    };
                    if !run_head.eq_ignore_ascii_case(&sha) {
                        // Never mix runs from a different commit SHA.
                        continue;
                    }
                    let Some(run_id) = run.get("id").and_then(serde_json::Value::as_u64) else {
                        continue;
                    };
                    let run_attempt = run
                        .get("run_attempt")
                        .and_then(serde_json::Value::as_u64)
                        .and_then(|v| u32::try_from(v).ok())
                        .filter(|a| *a >= 1)
                        .unwrap_or(1);
                    let workflow_name = run
                        .get("name")
                        .and_then(serde_json::Value::as_str)
                        .map(sanitize_pull_text);

                    match self
                        .get_json(
                            vec![
                                "repos".to_string(),
                                valid.owner.clone(),
                                valid.repo.clone(),
                                "actions".to_string(),
                                "runs".to_string(),
                                run_id.to_string(),
                                "attempts".to_string(),
                                run_attempt.to_string(),
                                "jobs".to_string(),
                            ],
                            vec![("per_page".to_string(), per_page.to_string())],
                        )
                        .await
                    {
                        Ok(jobs_json) => {
                            let jobs = jobs_json
                                .get("jobs")
                                .and_then(serde_json::Value::as_array)
                                .cloned()
                                .unwrap_or_default();
                            if jobs.len() > per_page as usize {
                                truncated = true;
                            }
                            for job in jobs.into_iter().take(per_page as usize) {
                                let Some(job_id) =
                                    job.get("id").and_then(serde_json::Value::as_u64)
                                else {
                                    continue;
                                };
                                let resp_run_id = job
                                    .get("run_id")
                                    .and_then(serde_json::Value::as_u64)
                                    .unwrap_or(run_id);
                                let resp_attempt = job
                                    .get("run_attempt")
                                    .and_then(serde_json::Value::as_u64)
                                    .and_then(|v| u32::try_from(v).ok())
                                    .unwrap_or(run_attempt);
                                if resp_run_id != run_id || resp_attempt != run_attempt {
                                    continue;
                                }
                                let status = job
                                    .get("status")
                                    .and_then(serde_json::Value::as_str)
                                    .map(sanitize_pull_text)
                                    .unwrap_or_else(|| "unknown".to_string());
                                let conclusion = job
                                    .get("conclusion")
                                    .and_then(serde_json::Value::as_str)
                                    .map(sanitize_pull_text);
                                let failed_step = job
                                    .get("steps")
                                    .and_then(serde_json::Value::as_array)
                                    .and_then(|steps| {
                                        steps.iter().find(|s| {
                                            matches!(
                                                s.get("conclusion")
                                                    .and_then(serde_json::Value::as_str)
                                                    .map(|c| c.to_ascii_lowercase())
                                                    .as_deref(),
                                                Some("failure" | "timed_out" | "cancelled")
                                            )
                                        })
                                    })
                                    .and_then(|s| s.get("name").and_then(serde_json::Value::as_str))
                                    .map(sanitize_pull_text);
                                let safe_url = job
                                    .get("html_url")
                                    .and_then(serde_json::Value::as_str)
                                    .and_then(validate_github_html_url);
                                if let Some(ref u) = safe_url {
                                    job_urls.insert(job_id, u.clone());
                                }
                                let log_available = status.eq_ignore_ascii_case("completed");
                                actions_jobs.insert(
                                    job_id,
                                    ParsedActionsJob {
                                        run_id,
                                        run_attempt,
                                        job_id,
                                        workflow_name: workflow_name.clone(),
                                        name: job
                                            .get("name")
                                            .and_then(serde_json::Value::as_str)
                                            .map(sanitize_pull_text)
                                            .unwrap_or_else(|| format!("job-{job_id}")),
                                        status,
                                        conclusion,
                                        failed_step,
                                        log_available,
                                        safe_url,
                                    },
                                );
                            }
                        }
                        Err(GitHubError::SignedOut) => return Err(GitHubError::SignedOut),
                        Err(err) => {
                            partial_errors.push(format!(
                                "Actions jobs unavailable for run {run_id}: {}",
                                sanitize_error_text(&err.to_string())
                            ));
                        }
                    }
                }
            }
            Err(GitHubError::SignedOut) => return Err(GitHubError::SignedOut),
            Err(err) => {
                partial_errors.push(format!(
                    "Actions runs unavailable: {}",
                    sanitize_error_text(&err.to_string())
                ));
                if first_err.is_none() {
                    first_err = Some(err);
                }
            }
        }

        if !any_ok {
            return Err(first_err.unwrap_or_else(|| {
                GitHubError::Transport("failed to load checks page".to_string())
            }));
        }

        // Strict ID join: correlate ONLY when job_id == check_run.id (never by name),
        // app slug is GitHub Actions (or omitted), and any run/job ID encoded in the URL matches.
        let mut matched_job_ids = HashSet::new();
        let mut final_check_runs = Vec::with_capacity(check_runs.len());
        for (mut detail, app_slug, url_ids) in check_runs {
            let is_actions_app = app_slug
                .as_deref()
                .is_none_or(|slug| slug == "github-actions");
            if is_actions_app && let Some(job) = actions_jobs.get(&detail.id) {
                let url_matches =
                    url_ids.is_none_or(|(u_run, u_job)| u_run == job.run_id && u_job == job.job_id);
                if url_matches {
                    matched_job_ids.insert(job.job_id);
                    detail.workflow_name = job.workflow_name.clone();
                    detail.run_id = Some(job.run_id);
                    detail.run_attempt = Some(job.run_attempt);
                    detail.job_id = Some(job.job_id);
                    detail.failed_step = job.failed_step.clone();
                    detail.log_available = job.log_available;
                    if detail.safe_url.is_none() {
                        detail.safe_url = job.safe_url.clone();
                    }
                }
            }
            final_check_runs.push(detail);
        }

        let unmatched_jobs = actions_jobs
            .into_values()
            .filter(|j| !matched_job_ids.contains(&j.job_id))
            .map(|j| WorkflowJobDetail {
                run_id: j.run_id,
                run_attempt: j.run_attempt,
                job_id: j.job_id,
                name: j.name,
                workflow_name: j.workflow_name,
                status: j.status,
                conclusion: j.conclusion,
                failed_step: j.failed_step,
                log_available: j.log_available,
                safe_url: j.safe_url,
            })
            .collect();

        let partial_error = if partial_errors.is_empty() {
            None
        } else {
            Some(partial_errors.join("; "))
        };

        Ok(ChecksPageResult {
            page: ChecksPage {
                page,
                per_page,
                has_more,
                truncated,
                check_runs: final_check_runs,
                legacy_statuses,
                unmatched_jobs,
            },
            job_urls,
            partial_error,
        })
    }

    /// Fetches one page of PR discussion: requested reviewers, submitted reviews
    /// (preserving `DISMISSED`), conversation comments, and threaded inline comments.
    pub async fn fetch_discussion_page(
        &self,
        pull: &PullKey,
        requested_reviewers: Vec<RequestedReviewer>,
        page: u32,
        per_page: u32,
    ) -> Result<DiscussionPageResult, GitHubError> {
        let valid = pull
            .validated()
            .ok_or_else(|| GitHubError::InvalidInput("Invalid pull request key.".to_string()))?;
        let page = page.max(1);
        let per_page = clamp_review_page_size(per_page);
        let pagination = vec![
            ("per_page".to_string(), per_page.to_string()),
            ("page".to_string(), page.to_string()),
        ];

        let mut partial_errors = Vec::new();
        let mut any_ok = false;
        let mut first_err: Option<GitHubError> = None;
        let mut has_more = false;
        let mut truncated = false;
        let mut reviews = Vec::new();
        let mut issue_comments = Vec::new();
        let mut inline_comments = Vec::new();

        // 1. Submitted reviews (including DISMISSED)
        match self
            .get_json_with_headers(
                vec![
                    "repos".to_string(),
                    valid.owner.clone(),
                    valid.repo.clone(),
                    "pulls".to_string(),
                    valid.number.to_string(),
                    "reviews".to_string(),
                ],
                pagination.clone(),
            )
            .await
        {
            Ok((json, headers)) => {
                any_ok = true;
                let items = json.as_array().cloned().unwrap_or_default();
                has_more |= parse_has_more(&headers, items.len(), per_page);
                if items.len() > per_page as usize {
                    truncated = true;
                }
                for item in items.into_iter().take(per_page as usize) {
                    let Some(id) = item.get("id").and_then(serde_json::Value::as_u64) else {
                        continue;
                    };
                    let author = item
                        .pointer("/user/login")
                        .and_then(serde_json::Value::as_str)
                        .map(sanitize_pull_text)
                        .unwrap_or_else(|| "unknown".to_string());
                    let state = item
                        .get("state")
                        .and_then(serde_json::Value::as_str)
                        .map(|s| sanitize_pull_text(s).to_ascii_uppercase())
                        .unwrap_or_else(|| "COMMENTED".to_string());
                    let dismissed = state == "DISMISSED";
                    let body = item
                        .get("body")
                        .and_then(serde_json::Value::as_str)
                        .map(|b| sanitize_multiline_text(b, MAX_REMOTE_BODY_BYTES).0)
                        .unwrap_or_default();
                    let submitted_at = item
                        .get("submitted_at")
                        .and_then(serde_json::Value::as_str)
                        .map(sanitize_pull_text);
                    let safe_url = item
                        .get("html_url")
                        .and_then(serde_json::Value::as_str)
                        .and_then(validate_github_html_url);
                    reviews.push(SubmittedReview {
                        id,
                        author,
                        state,
                        body,
                        submitted_at,
                        dismissed,
                        safe_url,
                    });
                }
            }
            Err(GitHubError::SignedOut) => return Err(GitHubError::SignedOut),
            Err(err) => {
                partial_errors.push(format!(
                    "Submitted reviews unavailable: {}",
                    sanitize_error_text(&err.to_string())
                ));
                if first_err.is_none() {
                    first_err = Some(err);
                }
            }
        }

        // 2. Top-level conversation (issue) comments
        match self
            .get_json_with_headers(
                vec![
                    "repos".to_string(),
                    valid.owner.clone(),
                    valid.repo.clone(),
                    "issues".to_string(),
                    valid.number.to_string(),
                    "comments".to_string(),
                ],
                pagination.clone(),
            )
            .await
        {
            Ok((json, headers)) => {
                any_ok = true;
                let items = json.as_array().cloned().unwrap_or_default();
                has_more |= parse_has_more(&headers, items.len(), per_page);
                if items.len() > per_page as usize {
                    truncated = true;
                }
                for item in items.into_iter().take(per_page as usize) {
                    let Some(id) = item.get("id").and_then(serde_json::Value::as_u64) else {
                        continue;
                    };
                    issue_comments.push(IssueComment {
                        id,
                        author: item
                            .pointer("/user/login")
                            .and_then(serde_json::Value::as_str)
                            .map(sanitize_pull_text)
                            .unwrap_or_else(|| "unknown".to_string()),
                        body: item
                            .get("body")
                            .and_then(serde_json::Value::as_str)
                            .map(|b| sanitize_multiline_text(b, MAX_REMOTE_BODY_BYTES).0)
                            .unwrap_or_default(),
                        created_at: item
                            .get("created_at")
                            .and_then(serde_json::Value::as_str)
                            .map(sanitize_pull_text),
                        updated_at: item
                            .get("updated_at")
                            .and_then(serde_json::Value::as_str)
                            .map(sanitize_pull_text),
                        safe_url: item
                            .get("html_url")
                            .and_then(serde_json::Value::as_str)
                            .and_then(validate_github_html_url),
                    });
                }
            }
            Err(GitHubError::SignedOut) => return Err(GitHubError::SignedOut),
            Err(err) => {
                partial_errors.push(format!(
                    "Conversation comments unavailable: {}",
                    sanitize_error_text(&err.to_string())
                ));
                if first_err.is_none() {
                    first_err = Some(err);
                }
            }
        }

        // 3. Inline file review comments grouped by `in_reply_to_id`
        match self
            .get_json_with_headers(
                vec![
                    "repos".to_string(),
                    valid.owner.clone(),
                    valid.repo.clone(),
                    "pulls".to_string(),
                    valid.number.to_string(),
                    "comments".to_string(),
                ],
                pagination,
            )
            .await
        {
            Ok((json, headers)) => {
                any_ok = true;
                let items = json.as_array().cloned().unwrap_or_default();
                has_more |= parse_has_more(&headers, items.len(), per_page);
                if items.len() > per_page as usize {
                    truncated = true;
                }
                for item in items.into_iter().take(per_page as usize) {
                    let Some(id) = item.get("id").and_then(serde_json::Value::as_u64) else {
                        continue;
                    };
                    let in_reply_to_id = item
                        .get("in_reply_to_id")
                        .and_then(serde_json::Value::as_u64);
                    let line = item
                        .get("line")
                        .and_then(serde_json::Value::as_u64)
                        .and_then(|v| u32::try_from(v).ok());
                    let original_line = item
                        .get("original_line")
                        .and_then(serde_json::Value::as_u64)
                        .and_then(|v| u32::try_from(v).ok());
                    let position = item.get("position").and_then(serde_json::Value::as_u64);
                    let explicit_outdated = item
                        .get("outdated")
                        .and_then(serde_json::Value::as_bool)
                        .unwrap_or(false);
                    let outdated = explicit_outdated
                        || (line.is_none() && original_line.is_some() && position.is_none());
                    inline_comments.push(ReviewComment {
                        id,
                        in_reply_to_id,
                        author: item
                            .pointer("/user/login")
                            .and_then(serde_json::Value::as_str)
                            .map(sanitize_pull_text)
                            .unwrap_or_else(|| "unknown".to_string()),
                        body: item
                            .get("body")
                            .and_then(serde_json::Value::as_str)
                            .map(|b| sanitize_multiline_text(b, MAX_REMOTE_BODY_BYTES).0)
                            .unwrap_or_default(),
                        path: item
                            .get("path")
                            .and_then(serde_json::Value::as_str)
                            .map(sanitize_pull_text)
                            .unwrap_or_default(),
                        line,
                        original_line,
                        outdated,
                        created_at: item
                            .get("created_at")
                            .and_then(serde_json::Value::as_str)
                            .map(sanitize_pull_text),
                        safe_url: item
                            .get("html_url")
                            .and_then(serde_json::Value::as_str)
                            .and_then(validate_github_html_url),
                    });
                }
            }
            Err(GitHubError::SignedOut) => return Err(GitHubError::SignedOut),
            Err(err) => {
                partial_errors.push(format!(
                    "Inline review comments unavailable: {}",
                    sanitize_error_text(&err.to_string())
                ));
                if first_err.is_none() {
                    first_err = Some(err);
                }
            }
        }

        if !any_ok {
            return Err(first_err.unwrap_or_else(|| {
                GitHubError::Transport("failed to load discussion page".to_string())
            }));
        }

        let threads = group_review_threads(inline_comments);
        let partial_error = if partial_errors.is_empty() {
            None
        } else {
            Some(partial_errors.join("; "))
        };

        Ok(DiscussionPageResult {
            page: DiscussionPage {
                page,
                per_page,
                has_more,
                truncated,
                requested_reviewers,
                reviews,
                issue_comments,
                threads,
            },
            partial_error,
        })
    }

    /// Fetches a bounded, redacted Actions job log excerpt on demand.
    ///
    /// Disables automatic redirects, strictly validates the redirect destination
    /// against the HTTPS Actions download allowlist, fetches it with zero auth
    /// and zero cookies, caps raw bytes at 1 MiB, strips ANSI/control characters,
    /// masks secrets and signed query strings, and windows around failure markers.
    pub async fn fetch_job_log_excerpt(
        &self,
        pull: &PullKey,
        run_id: u64,
        run_attempt: u32,
        job_id: u64,
        fallback_job_url: Option<String>,
    ) -> JobLogOutcome {
        let Some(valid) = pull.validated() else {
            return JobLogOutcome {
                excerpt: None,
                failure: Some(ReviewFailureKind::InvalidTarget),
                message: Some("Invalid pull request key.".to_string()),
                safe_url: None,
            };
        };
        let safe_fallback = fallback_job_url
            .as_deref()
            .and_then(validate_github_html_url)
            .unwrap_or_else(|| valid.canonical_url());
        if job_id == 0 {
            return JobLogOutcome {
                excerpt: None,
                failure: Some(ReviewFailureKind::InvalidTarget),
                message: Some("Invalid Actions job ID.".to_string()),
                safe_url: Some(safe_fallback),
            };
        }

        let resp = match self
            .get_raw_with_headers(
                vec![
                    "repos".to_string(),
                    valid.owner.clone(),
                    valid.repo.clone(),
                    "actions".to_string(),
                    "jobs".to_string(),
                    job_id.to_string(),
                    "logs".to_string(),
                ],
                Vec::new(),
                "application/vnd.github+json",
            )
            .await
        {
            Ok(r) => r,
            Err(err) => {
                let (failure, message) = map_github_error(&err);
                return JobLogOutcome {
                    excerpt: None,
                    failure: Some(failure),
                    message: Some(message),
                    safe_url: Some(safe_fallback),
                };
            }
        };

        let log_resp = if matches!(resp.status, 302 | 307) {
            let Some(location) = resp.header("location") else {
                return JobLogOutcome {
                    excerpt: None,
                    failure: Some(ReviewFailureKind::Unavailable),
                    message: Some(
                        "GitHub log redirect did not include a download location. Open the job on GitHub."
                            .to_string(),
                    ),
                    safe_url: Some(safe_fallback),
                };
            };
            let validated_url = match validate_actions_log_download_url(location) {
                Ok(u) => u,
                Err(_) => {
                    return JobLogOutcome {
                        excerpt: None,
                        failure: Some(ReviewFailureKind::Unavailable),
                        message: Some(
                            "GitHub returned an unapproved log download destination. Open the job on GitHub."
                                .to_string(),
                        ),
                        safe_url: Some(safe_fallback),
                    };
                }
            };
            match self
                .transport
                .download_unauthenticated(
                    validated_url,
                    GITHUB_MAX_LOG_BYTES,
                    GITHUB_REQUEST_TIMEOUT,
                )
                .await
            {
                Ok(r) => {
                    if !(200..300).contains(&r.status) {
                        return JobLogOutcome {
                            excerpt: None,
                            failure: Some(ReviewFailureKind::Unavailable),
                            message: Some(
                                "Actions log download failed or redirected. Open the job on GitHub."
                                    .to_string(),
                            ),
                            safe_url: Some(safe_fallback),
                        };
                    }
                    r
                }
                Err(err) => {
                    let (failure, message) = map_github_error(&err);
                    return JobLogOutcome {
                        excerpt: None,
                        failure: Some(failure),
                        message: Some(message),
                        safe_url: Some(safe_fallback),
                    };
                }
            }
        } else if (200..300).contains(&resp.status) {
            resp
        } else {
            let err = map_api_error(&resp, (self.clock)());
            let (failure, message) = map_github_error(&err);
            return JobLogOutcome {
                excerpt: None,
                failure: Some(failure),
                message: Some(message),
                safe_url: Some(safe_fallback),
            };
        };

        let (text, line_count, truncated, redacted) =
            sanitize_and_excerpt_log(&log_resp.body, log_resp.truncated);
        JobLogOutcome {
            excerpt: Some(JobLogExcerpt {
                run_id,
                run_attempt,
                job_id,
                text,
                line_count,
                truncated,
                redacted,
            }),
            failure: None,
            message: None,
            safe_url: Some(safe_fallback),
        }
    }
}

fn group_review_threads(comments: Vec<ReviewComment>) -> Vec<ReviewThread> {
    let parent_map: BTreeMap<u64, u64> = comments
        .iter()
        .filter_map(|c| c.in_reply_to_id.map(|p| (c.id, p)))
        .collect();
    let present_ids: HashSet<u64> = comments.iter().map(|c| c.id).collect();

    let mut roots: BTreeMap<u64, ReviewThread> = BTreeMap::new();
    let mut replies: Vec<(u64, ReviewComment)> = Vec::new();

    for comment in comments {
        if let Some(parent_id) = comment.in_reply_to_id
            && present_ids.contains(&parent_id)
        {
            // Walk up to the root comment in case a reply references another reply.
            let mut root_id = parent_id;
            let mut visited = HashSet::new();
            visited.insert(comment.id);
            while let Some(&next) = parent_map.get(&root_id) {
                if !present_ids.contains(&next) || !visited.insert(next) {
                    break;
                }
                root_id = next;
            }
            replies.push((root_id, comment));
        } else {
            roots.insert(
                comment.id,
                ReviewThread {
                    root: comment,
                    replies: Vec::new(),
                },
            );
        }
    }

    for (root_id, reply) in replies {
        if let Some(thread) = roots.get_mut(&root_id) {
            thread.replies.push(reply);
        } else {
            roots.insert(
                reply.id,
                ReviewThread {
                    root: reply,
                    replies: Vec::new(),
                },
            );
        }
    }

    for thread in roots.values_mut() {
        thread.replies.sort_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a.id.cmp(&b.id))
        });
    }
    roots.into_values().collect()
}

/// Key scoping cached review snapshots to one session, account, PR, and commit SHA.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ReviewCacheKey {
    pub session_id: String,
    pub account_id: String,
    pub owner_lower: String,
    pub repo_lower: String,
    pub number: u64,
    pub head_sha: String,
}

impl ReviewCacheKey {
    #[must_use]
    pub fn new(session_id: &str, account_id: &str, pull: &PullKey, head_sha: &str) -> Self {
        Self {
            session_id: session_id.to_string(),
            account_id: account_id.to_string(),
            owner_lower: pull.owner.to_ascii_lowercase(),
            repo_lower: pull.repo.to_ascii_lowercase(),
            number: pull.number,
            head_sha: head_sha.to_ascii_lowercase(),
        }
    }
}

/// Cached revision-scoped review snapshot held strictly in memory (never in SQLite).
#[derive(Debug, Clone)]
pub struct CachedReviewSnapshot {
    pub target: ReviewTarget,
    pub head_sha: String,
    pub fetched_at_unix: i64,
    pub checks_pages: BTreeMap<u32, ChecksPage>,
    pub discussion_pages: BTreeMap<u32, DiscussionPage>,
    pub job_urls: BTreeMap<u64, String>,
    pub job_logs: BTreeMap<(u64, u32, u64), JobLogExcerpt>,
}

/// Bounded in-memory cache of revision-specific GitHub review details.
///
/// Cleared immediately on account disconnect/forget, session deletion, or PR unlink.
#[derive(Default)]
pub struct ReviewCache {
    entries: Mutex<BTreeMap<ReviewCacheKey, CachedReviewSnapshot>>,
}

impl ReviewCache {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn evict_if_needed(map: &mut BTreeMap<ReviewCacheKey, CachedReviewSnapshot>) {
        while map.len() > MAX_REVIEW_CACHE_ENTRIES {
            let oldest = map
                .iter()
                .min_by_key(|(_, v)| v.fetched_at_unix)
                .map(|(k, _)| k.clone());
            if let Some(key) = oldest {
                map.remove(&key);
            } else {
                break;
            }
        }
    }

    pub fn record_checks_page(
        &self,
        target: &ReviewTarget,
        head_sha: &str,
        page: ChecksPage,
        job_urls: BTreeMap<u64, String>,
        fetched_at_unix: i64,
    ) {
        let key = ReviewCacheKey::new(
            &target.session_id,
            &target.account_id,
            &target.pull,
            head_sha,
        );
        let mut map = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let entry = map.entry(key).or_insert_with(|| CachedReviewSnapshot {
            target: target.clone(),
            head_sha: head_sha.to_ascii_lowercase(),
            fetched_at_unix,
            checks_pages: BTreeMap::new(),
            discussion_pages: BTreeMap::new(),
            job_urls: BTreeMap::new(),
            job_logs: BTreeMap::new(),
        });
        entry.fetched_at_unix = fetched_at_unix;
        entry.job_urls.extend(job_urls);
        entry.checks_pages.insert(page.page, page);
        Self::evict_if_needed(&mut map);
    }

    pub fn record_discussion_page(
        &self,
        target: &ReviewTarget,
        head_sha: &str,
        page: DiscussionPage,
        fetched_at_unix: i64,
    ) {
        let key = ReviewCacheKey::new(
            &target.session_id,
            &target.account_id,
            &target.pull,
            head_sha,
        );
        let mut map = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let entry = map.entry(key).or_insert_with(|| CachedReviewSnapshot {
            target: target.clone(),
            head_sha: head_sha.to_ascii_lowercase(),
            fetched_at_unix,
            checks_pages: BTreeMap::new(),
            discussion_pages: BTreeMap::new(),
            job_urls: BTreeMap::new(),
            job_logs: BTreeMap::new(),
        });
        entry.fetched_at_unix = fetched_at_unix;
        entry.discussion_pages.insert(page.page, page);
        Self::evict_if_needed(&mut map);
    }

    pub fn record_job_log(
        &self,
        target: &ReviewTarget,
        head_sha: &str,
        excerpt: JobLogExcerpt,
        fetched_at_unix: i64,
    ) {
        let key = ReviewCacheKey::new(
            &target.session_id,
            &target.account_id,
            &target.pull,
            head_sha,
        );
        let mut map = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let entry = map.entry(key).or_insert_with(|| CachedReviewSnapshot {
            target: target.clone(),
            head_sha: head_sha.to_ascii_lowercase(),
            fetched_at_unix,
            checks_pages: BTreeMap::new(),
            discussion_pages: BTreeMap::new(),
            job_urls: BTreeMap::new(),
            job_logs: BTreeMap::new(),
        });
        entry.fetched_at_unix = fetched_at_unix;
        entry.job_logs.insert(
            (excerpt.run_id, excerpt.run_attempt, excerpt.job_id),
            excerpt,
        );
        Self::evict_if_needed(&mut map);
    }

    #[must_use]
    pub fn get_job_url(
        &self,
        session_id: &str,
        account_id: &str,
        pull: &PullKey,
        head_sha: &str,
        job_id: u64,
    ) -> Option<String> {
        let key = ReviewCacheKey::new(session_id, account_id, pull, head_sha);
        let map = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        map.get(&key)?.job_urls.get(&job_id).cloned()
    }

    #[must_use]
    pub fn has_page(
        &self,
        session_id: &str,
        account_id: &str,
        pull: &PullKey,
        head_sha: &str,
        section: ReviewSection,
        page: u32,
    ) -> bool {
        let key = ReviewCacheKey::new(session_id, account_id, pull, head_sha);
        let map = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(entry) = map.get(&key) else {
            return false;
        };
        match section {
            ReviewSection::Checks => entry.checks_pages.contains_key(&page),
            ReviewSection::Discussion => entry.discussion_pages.contains_key(&page),
        }
    }

    #[must_use]
    pub fn get_snapshot(
        &self,
        session_id: &str,
        account_id: &str,
        pull: &PullKey,
        head_sha: &str,
    ) -> Option<CachedReviewSnapshot> {
        let key = ReviewCacheKey::new(session_id, account_id, pull, head_sha);
        let map = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        map.get(&key).cloned()
    }

    pub fn clear_account(&self, account_id: &str) {
        let mut map = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        map.retain(|k, _| k.account_id != account_id);
    }

    pub fn clear_session_pull(&self, session_id: &str, pull: &PullKey) {
        let owner_lower = pull.owner.to_ascii_lowercase();
        let repo_lower = pull.repo.to_ascii_lowercase();
        let mut map = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        map.retain(|k, _| {
            !(k.session_id == session_id
                && k.owner_lower == owner_lower
                && k.repo_lower == repo_lower
                && k.number == pull.number)
        });
    }

    pub fn clear_session(&self, session_id: &str) {
        let mut map = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        map.retain(|k, _| k.session_id != session_id);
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

    /// Creates a new pull request on the authorized target repository.
    #[allow(clippy::too_many_arguments)]
    pub async fn create_pull(
        &self,
        repo_owner: &str,
        repo_name: &str,
        base_branch: &str,
        head_spec: &str,
        title: &str,
        body: &str,
    ) -> Result<(PullKey, String, Option<String>), GitHubError> {
        let valid = (PullKey {
            owner: repo_owner.to_string(),
            repo: repo_name.to_string(),
            number: 1,
        })
        .validated()
        .ok_or_else(|| GitHubError::InvalidInput("Invalid target repository.".to_string()))?;
        let payload = serde_json::json!({
            "title": title,
            "body": body,
            "head": head_spec,
            "base": base_branch,
        });
        let val = self
            .post_json(
                vec![
                    "repos".to_string(),
                    valid.owner.clone(),
                    valid.repo.clone(),
                    "pulls".to_string(),
                ],
                payload,
            )
            .await?;
        let number = val
            .get("number")
            .and_then(serde_json::Value::as_u64)
            .filter(|n| *n >= 1)
            .ok_or_else(|| {
                GitHubError::InvalidResponse(
                    "create PR response did not include a valid number".to_string(),
                )
            })?;
        let created = PullKey {
            owner: valid.owner,
            repo: valid.repo,
            number,
        };
        let url = val
            .get("html_url")
            .and_then(serde_json::Value::as_str)
            .and_then(validate_github_html_url)
            .unwrap_or_else(|| created.canonical_url());
        let head_sha = val
            .pointer("/head/sha")
            .and_then(serde_json::Value::as_str)
            .and_then(|s| validate_commit_sha(s).ok());
        Ok((created, url, head_sha))
    }

    /// Patches only the changed `title` and/or `body` fields on a pull request.
    pub async fn update_pull(
        &self,
        pull: &PullKey,
        title: Option<&str>,
        body: Option<&str>,
    ) -> Result<(String, Option<String>), GitHubError> {
        let valid = pull
            .validated()
            .ok_or_else(|| GitHubError::InvalidInput("Invalid pull request key.".to_string()))?;
        let mut obj = serde_json::Map::new();
        if let Some(t) = title {
            obj.insert(
                "title".to_string(),
                serde_json::Value::String(t.to_string()),
            );
        }
        if let Some(b) = body {
            obj.insert("body".to_string(), serde_json::Value::String(b.to_string()));
        }
        if obj.is_empty() {
            return Err(GitHubError::InvalidInput(
                "No changed fields to update.".to_string(),
            ));
        }
        let val = self
            .patch_json(
                vec![
                    "repos".to_string(),
                    valid.owner.clone(),
                    valid.repo.clone(),
                    "pulls".to_string(),
                    valid.number.to_string(),
                ],
                serde_json::Value::Object(obj),
            )
            .await?;
        let url = val
            .get("html_url")
            .and_then(serde_json::Value::as_str)
            .and_then(validate_github_html_url)
            .unwrap_or_else(|| valid.canonical_url());
        let head_sha = val
            .pointer("/head/sha")
            .and_then(serde_json::Value::as_str)
            .and_then(|s| validate_commit_sha(s).ok());
        Ok((url, head_sha))
    }

    /// Merges a pull request with the expected head SHA and explicit method.
    /// Never bypasses branch protections and never deletes the head branch.
    pub async fn merge_pull(
        &self,
        pull: &PullKey,
        expected_head_sha: &str,
        merge_method: &str,
    ) -> Result<Option<String>, GitHubError> {
        let valid = pull
            .validated()
            .ok_or_else(|| GitHubError::InvalidInput("Invalid pull request key.".to_string()))?;
        let sha = validate_commit_sha(expected_head_sha)?;
        if !matches!(merge_method, "merge" | "squash" | "rebase") {
            return Err(GitHubError::InvalidInput(
                "Unsupported merge method.".to_string(),
            ));
        }
        let payload = serde_json::json!({
            "sha": sha,
            "merge_method": merge_method,
        });
        let val = self
            .put_json(
                vec![
                    "repos".to_string(),
                    valid.owner,
                    valid.repo,
                    "pulls".to_string(),
                    valid.number.to_string(),
                    "merge".to_string(),
                ],
                payload,
            )
            .await?;
        if val.get("merged").and_then(serde_json::Value::as_bool) != Some(true) {
            let msg = val
                .get("message")
                .and_then(serde_json::Value::as_str)
                .map(sanitize_error_text)
                .unwrap_or_else(|| "GitHub did not confirm the merge.".to_string());
            return Err(GitHubError::Api {
                status: 405,
                message: msg,
                retry_after_unix: None,
            });
        }
        let merged_sha = val
            .get("sha")
            .and_then(serde_json::Value::as_str)
            .and_then(|s| validate_commit_sha(s).ok());
        Ok(merged_sha)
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

    #[test]
    fn pull_tab_projects_only_readable_fields() {
        use zeal_protocol::PullTabSection::*;
        let page=pull_tab_page(Summary,&serde_json::json!({"title":"Fix","body":"## Notes\nDone","head":{"ref":"fix"},"base":{"ref":"main"}})).unwrap();
        let zeal_protocol::PullTabPage::Summary(page) = page else {
            panic!("expected summary")
        };
        assert_eq!(page.body, "## Notes\nDone");
        assert_eq!(page.base, "main");
        assert_eq!(page.head, "fix");
        let files = pull_tab_page(
            Code,
            &serde_json::json!([{"filename":"a.rs","additions":3,"deletions":1}]),
        )
        .unwrap();
        assert!(matches!(files,zeal_protocol::PullTabPage::Code(rows) if rows[0].path=="a.rs"));
        assert!(pull_tab_page(Timeline, &serde_json::json!({})).is_err());
        let long = serde_json::json!([{"patch":"x".repeat(12289)}]);
        assert!(matches!(
            pull_tab_page(Code, &long),
            Ok(zeal_protocol::PullTabPage::Code(rows)) if rows[0].truncated
        ));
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

    #[tokio::test]
    async fn review_log_bounds() {
        // 1. Validate strict HTTPS Actions log download host allowlist.
        for bad in [
            "http://pipelines.actions.githubusercontent.com/logs/1?sig=secret",
            "https://evil.example/log?sig=secret",
            "https://user:pass@pipelines.actions.githubusercontent.com/logs/1",
            "https://pipelines.actions.githubusercontent.com:8443/logs/1",
            "https://pipelines.actions.githubusercontent.com.evil.example/logs/1",
            "https://productionresultssa0.blob.core.windows.net.evil.com/logs/1",
            "https://productionresultssa.extra.blob.core.windows.net/logs/1",
            "https://objects.githubusercontent.com./logs/1",
            "ftp://objects.githubusercontent.com/logs/1",
        ] {
            assert!(
                validate_actions_log_download_url(bad).is_err(),
                "expected download URL to be rejected: {bad}"
            );
        }
        for good in [
            "https://pipelines.actions.githubusercontent.com/abc/logs?sig=secret",
            "https://pipelinesghubeus1.actions.githubusercontent.com/abc/logs?sig=secret",
            "https://objects.githubusercontent.com/github-production-release-asset/1?sig=secret",
            "https://productionresultssa12.blob.core.windows.net/actions-results/log?sv=2021&sig=secret",
        ] {
            assert!(
                validate_actions_log_download_url(good).is_ok(),
                "expected download URL to be accepted: {good}"
            );
        }

        // 2. Unapproved redirect host is NEVER followed and falls back to validated GitHub job URL.
        let dir = TempDir::new().unwrap();
        let secrets = Arc::new(TrackingSecretStore::new());
        let download_calls = Arc::new(Mutex::new(Vec::<(Url, usize)>::new()));
        let download_calls_ref = Arc::clone(&download_calls);
        let api_requests = Arc::new(Mutex::new(Vec::<GitHubRequest>::new()));
        let api_requests_ref = Arc::clone(&api_requests);

        struct LogTestTransport {
            api_requests: Arc<Mutex<Vec<GitHubRequest>>>,
            download_calls: Arc<Mutex<Vec<(Url, usize)>>>,
            redirect_location: Mutex<String>,
            download_body: Mutex<Vec<u8>>,
        }

        impl GitHubTransport for LogTestTransport {
            fn send<'a>(
                &'a self,
                req: GitHubRequest,
            ) -> Pin<Box<dyn Future<Output = Result<GitHubResponse, GitHubError>> + Send + 'a>>
            {
                self.api_requests.lock().unwrap().push(req.clone());
                let resp = if req.path_segments == ["user"] {
                    json_response(200, serde_json::json!({ "login": "alice" }))
                } else if req.path_segments.ends_with(&["logs".to_string()]) {
                    let mut headers = BTreeMap::new();
                    headers.insert(
                        "location".to_string(),
                        self.redirect_location.lock().unwrap().clone(),
                    );
                    GitHubResponse {
                        status: 302,
                        headers,
                        body: Vec::new(),
                        truncated: false,
                    }
                } else {
                    json_response(404, serde_json::json!({ "message": "not found" }))
                };
                Box::pin(async move { Ok(resp) })
            }

            fn download_unauthenticated<'a>(
                &'a self,
                url: Url,
                max_bytes: usize,
                _timeout: Duration,
            ) -> Pin<Box<dyn Future<Output = Result<GitHubResponse, GitHubError>> + Send + 'a>>
            {
                self.download_calls.lock().unwrap().push((url, max_bytes));
                let raw = self.download_body.lock().unwrap().clone();
                let truncated = raw.len() > max_bytes;
                let body = raw.into_iter().take(max_bytes).collect();
                Box::pin(async move {
                    Ok(GitHubResponse {
                        status: 200,
                        headers: BTreeMap::new(),
                        body,
                        truncated,
                    })
                })
            }
        }

        let transport = Arc::new(LogTestTransport {
            api_requests: api_requests_ref,
            download_calls: download_calls_ref,
            redirect_location: Mutex::new(
                "https://evil.example/log?sig=LEAKED_SIGNED_SIG".to_string(),
            ),
            download_body: Mutex::new(Vec::new()),
        });

        let manager = GitHubAccountManager::new(dir.path(), Arc::clone(&secrets) as _)
            .with_transport(Arc::clone(&transport) as _);
        manager
            .configure_account(
                "primary".to_string(),
                None,
                GitHubCredentialRole::Read,
                GitHubTokenInput::new("ghp_read_alice"),
            )
            .await
            .unwrap();
        let reader = manager.read_client("primary").unwrap();
        let pull = PullKey {
            owner: "acme".to_string(),
            repo: "app".to_string(),
            number: 7,
        };
        let fallback_url = "https://github.com/acme/app/actions/runs/100/job/200".to_string();

        let bad_outcome = reader
            .fetch_job_log_excerpt(&pull, 100, 1, 200, Some(fallback_url.clone()))
            .await;
        assert!(
            download_calls.lock().unwrap().is_empty(),
            "unapproved redirect host must never be requested"
        );
        assert!(bad_outcome.excerpt.is_none());
        assert_eq!(bad_outcome.failure, Some(ReviewFailureKind::Unavailable));
        assert_eq!(bad_outcome.safe_url.as_deref(), Some(fallback_url.as_str()));
        let bad_msg = bad_outcome.message.unwrap_or_default();
        assert!(
            !bad_msg.contains("LEAKED_SIGNED_SIG") && !bad_msg.contains("evil.example/log?"),
            "redirect URL/query leaked in message: {bad_msg}"
        );

        // 3. Approved Actions download host gets unauthenticated request (no Authorization),
        //    bounded at 1 MiB, ANSI/control stripped, secrets masked, and windowed around failure.
        *transport.redirect_location.lock().unwrap() =
            "https://pipelines.actions.githubusercontent.com/abc/logs?sig=TOP_SECRET_SIG"
                .to_string();
        let mut oversized = String::new();
        for i in 0..350 {
            if i == 180 {
                oversized.push_str(
                    "\x1b[31m##[error]\x1b[0m failed calling \"https://storage.example/blob?sig=BLOBSIG123\" with Bearer eyJhbGciOiJIUzI1NiJ9.secret and ghp_123456789012345678901234567890123456 and sk-proj-ABCDEFGHIJKLMNOPQRSTUVWXYZ123456\x07\x00\n",
                );
            } else {
                oversized.push_str(&format!("info line {i}: ok\n"));
            }
        }
        // Pad past 1 MiB to prove truncation cap.
        while oversized.len() < GITHUB_MAX_LOG_BYTES + 4096 {
            oversized.push_str("trailing filler line padding for oversized log check\n");
        }
        *transport.download_body.lock().unwrap() = oversized.into_bytes();

        let ok_outcome = reader
            .fetch_job_log_excerpt(&pull, 100, 1, 200, Some(fallback_url.clone()))
            .await;
        assert_eq!(download_calls.lock().unwrap().len(), 1);
        assert_eq!(download_calls.lock().unwrap()[0].1, GITHUB_MAX_LOG_BYTES);
        assert_eq!(secrets.write_secret_reads.load(Ordering::SeqCst), 0);

        let excerpt = ok_outcome.excerpt.expect("expected sanitized excerpt");
        assert!(excerpt.truncated, "oversized log must be marked truncated");
        assert!(excerpt.redacted, "secrets must be marked redacted");
        assert!(
            excerpt.line_count as usize <= MAX_LOG_EXCERPT_LINES,
            "excerpt exceeded line bound: {}",
            excerpt.line_count
        );
        assert!(
            excerpt.text.len() <= MAX_LOG_EXCERPT_BYTES,
            "excerpt exceeded byte bound: {}",
            excerpt.text.len()
        );
        assert!(
            excerpt.text.contains("##[error]"),
            "window should center on failure marker: {}",
            excerpt.text
        );
        for leaked in [
            "\x1b[",
            "\x07",
            "\x00",
            "TOP_SECRET_SIG",
            "BLOBSIG123",
            "eyJhbGciOiJIUzI1NiJ9",
            "ghp_1234567890",
            "sk-proj-ABCDEFGHIJKL",
        ] {
            assert!(
                !excerpt.text.contains(leaked),
                "excerpt leaked {leaked:?}: {}",
                excerpt.text
            );
        }

        // Also ensure sanitize_error_text strips query strings inside quotes/parens.
        let quoted_err = sanitize_error_text(
            "request failed (\"https://pipelines.actions.githubusercontent.com/x?sig=HIDDEN&se=1\")",
        );
        assert!(!quoted_err.contains("HIDDEN"), "{quoted_err}");
        assert!(!quoted_err.contains("se=1"), "{quoted_err}");
    }
}
