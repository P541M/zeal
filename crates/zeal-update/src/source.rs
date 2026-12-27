//! HTTP release sources with strict size, timeout, header, and redirect limits.

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use reqwest::StatusCode;
use semver::Version;
use tokio::io::{AsyncRead, ReadBuf};

use crate::UpdateError;
use crate::manifest::{Artifact, Decision, ReleaseKey, decide, verify_manifest};

/// Boxed `Send` future alias used by [`ReleaseSource`].
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Streaming byte reader returned by [`ReleaseSource::artifact`].
pub type ByteStream = Pin<Box<dyn AsyncRead + Send>>;

/// Maximum allowed size of `release.json` (64 KiB).
pub const MAX_MANIFEST_BYTES: usize = 64 * 1024;
/// Maximum allowed size of `release.json.sig` (1 KiB).
pub const MAX_SIGNATURE_BYTES: usize = 1024;
/// Maximum allowed size of a release binary (300 MiB).
pub const MAX_PROGRAM_BYTES: u64 = 300 * 1024 * 1024;
/// TCP/TLS connect timeout.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Maximum time allowed without receiving data.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(30);

const USER_AGENT: &str = "zeal-updater";
const MAX_REDIRECTS: usize = 5;

const GITHUB_MANIFEST_URL: &str =
    "https://github.com/P541M/zeal/releases/latest/download/release.json";
const GITHUB_SIGNATURE_URL: &str =
    "https://github.com/P541M/zeal/releases/latest/download/release.json.sig";
const GITHUB_DOWNLOAD_BASE: &str = "https://github.com/P541M/zeal/releases/download";

/// Source of signed release manifests and binary artifacts.
pub trait ReleaseSource: Send + Sync {
    /// Fetches `(manifest_bytes, signature_base64)` for the latest release.
    fn manifest<'a>(&'a self) -> BoxFuture<'a, Result<(Vec<u8>, String), UpdateError>>;

    /// Streams the release binary for `version` and `file`.
    fn artifact<'a>(
        &'a self,
        version: &'a Version,
        file: &'a str,
    ) -> BoxFuture<'a, Result<ByteStream, UpdateError>>;
}

/// Production release source targeting the fixed GitHub Releases URLs.
#[derive(Debug, Default, Clone, Copy)]
pub struct GithubReleases;

impl ReleaseSource for GithubReleases {
    fn manifest<'a>(&'a self) -> BoxFuture<'a, Result<(Vec<u8>, String), UpdateError>> {
        Box::pin(async move {
            let client = build_http_client()?;
            let manifest_bytes =
                fetch_bounded(&client, GITHUB_MANIFEST_URL, MAX_MANIFEST_BYTES).await?;
            let sig_bytes = fetch_bounded(&client, GITHUB_SIGNATURE_URL, MAX_SIGNATURE_BYTES)
                .await
                .map_err(missing_signature)?;
            let sig = String::from_utf8(sig_bytes).map_err(|_| UpdateError::BadSignature)?;
            Ok((manifest_bytes, sig))
        })
    }

    fn artifact<'a>(
        &'a self,
        version: &'a Version,
        file: &'a str,
    ) -> BoxFuture<'a, Result<ByteStream, UpdateError>> {
        Box::pin(async move {
            let client = build_http_client()?;
            let url = format!("{GITHUB_DOWNLOAD_BASE}/v{version}/{file}");
            let resp = send_get(&client, &url).await.map_err(missing_program)?;
            Ok(Box::pin(ResponseReader::new(resp)) as ByteStream)
        })
    }
}

/// Loopback-only HTTP release source for deterministic tests.
#[doc(hidden)]
pub struct LoopbackHttpSource {
    base: reqwest::Url,
}

/// Creates a loopback-only [`ReleaseSource`] for tests.
#[doc(hidden)]
pub fn http_source(base: reqwest::Url) -> impl ReleaseSource {
    LoopbackHttpSource { base }
}

fn ensure_loopback(url: &reqwest::Url) -> Result<(), UpdateError> {
    let is_loopback = match url.host_str() {
        Some(h) if h.eq_ignore_ascii_case("localhost") => true,
        Some(h) => {
            let stripped = h.trim_start_matches('[').trim_end_matches(']');
            stripped
                .parse::<std::net::IpAddr>()
                .map(|ip| ip.is_loopback())
                .unwrap_or(false)
        }
        None => false,
    };
    if !is_loopback {
        return Err(UpdateError::Network(
            "http_source only allows loopback addresses".to_string(),
        ));
    }
    Ok(())
}

impl ReleaseSource for LoopbackHttpSource {
    fn manifest<'a>(&'a self) -> BoxFuture<'a, Result<(Vec<u8>, String), UpdateError>> {
        Box::pin(async move {
            ensure_loopback(&self.base)?;
            let client = build_http_client()?;
            let base = self.base.as_str().trim_end_matches('/');
            let manifest_url = format!("{base}/release.json");
            let sig_url = format!("{base}/release.json.sig");
            let manifest_bytes = fetch_bounded(&client, &manifest_url, MAX_MANIFEST_BYTES).await?;
            let sig_bytes = fetch_bounded(&client, &sig_url, MAX_SIGNATURE_BYTES)
                .await
                .map_err(missing_signature)?;
            let sig = String::from_utf8(sig_bytes).map_err(|_| UpdateError::BadSignature)?;
            Ok((manifest_bytes, sig))
        })
    }

    fn artifact<'a>(
        &'a self,
        version: &'a Version,
        file: &'a str,
    ) -> BoxFuture<'a, Result<ByteStream, UpdateError>> {
        Box::pin(async move {
            ensure_loopback(&self.base)?;
            let client = build_http_client()?;
            let base = self.base.as_str().trim_end_matches('/');
            let url = format!("{base}/v{version}/{file}");
            let resp = send_get(&client, &url).await.map_err(missing_program)?;
            Ok(Box::pin(ResponseReader::new(resp)) as ByteStream)
        })
    }
}

fn build_http_client() -> Result<reqwest::Client, UpdateError> {
    let redirect_policy = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= MAX_REDIRECTS {
            return attempt.error("too many redirects");
        }
        if attempt.url().scheme() != "https" {
            return attempt.error("redirect to non-HTTPS URL refused");
        }
        attempt.follow()
    });

    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(CONNECT_TIMEOUT)
        .redirect(redirect_policy)
        .build()
        .map_err(|e| UpdateError::Network(format!("failed to build HTTP client: {e}")))
}

/// Only a missing `release.json` means that there is no release. A release without its
/// signature cannot be trusted.
fn missing_signature(err: UpdateError) -> UpdateError {
    match err {
        UpdateError::NoRelease => UpdateError::BadSignature,
        other => other,
    }
}

/// A signed release that names a program which cannot be found is broken.
fn missing_program(err: UpdateError) -> UpdateError {
    match err {
        UpdateError::NoRelease => {
            UpdateError::BadDownload("the release has no such file".to_string())
        }
        other => other,
    }
}

async fn send_get(client: &reqwest::Client, url: &str) -> Result<reqwest::Response, UpdateError> {
    let resp = tokio::time::timeout(IDLE_TIMEOUT, client.get(url).send())
        .await
        .map_err(|_| UpdateError::Network("request timed out".to_string()))?
        .map_err(|e| UpdateError::Network(e.to_string()))?;

    if resp.status() == StatusCode::NOT_FOUND {
        return Err(UpdateError::NoRelease);
    }
    if !resp.status().is_success() {
        return Err(UpdateError::Network(format!(
            "unexpected HTTP status {}",
            resp.status()
        )));
    }
    Ok(resp)
}

async fn fetch_bounded(
    client: &reqwest::Client,
    url: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, UpdateError> {
    let mut resp = send_get(client, url).await?;
    let mut out = Vec::new();
    loop {
        let next = tokio::time::timeout(IDLE_TIMEOUT, resp.chunk())
            .await
            .map_err(|_| UpdateError::Network("timed out waiting for response data".to_string()))?
            .map_err(|e| UpdateError::Network(e.to_string()))?;
        let Some(chunk) = next else {
            break;
        };
        if out.len().saturating_add(chunk.len()) > max_bytes {
            return Err(UpdateError::BadDownload(format!(
                "response exceeded maximum allowed size of {max_bytes} bytes"
            )));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

type ChunkFuture = Pin<
    Box<dyn Future<Output = (reqwest::Response, Result<Option<Vec<u8>>, std::io::Error>)> + Send>,
>;

enum ReaderState {
    Idle(Option<reqwest::Response>),
    Reading(ChunkFuture),
    Done,
}

struct ResponseReader {
    state: ReaderState,
    buf: Vec<u8>,
    pos: usize,
}

impl ResponseReader {
    fn new(resp: reqwest::Response) -> Self {
        Self {
            state: ReaderState::Idle(Some(resp)),
            buf: Vec::new(),
            pos: 0,
        }
    }
}

impl AsyncRead for ResponseReader {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        dst: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        loop {
            if self.pos < self.buf.len() {
                let remaining = &self.buf[self.pos..];
                let to_copy = remaining.len().min(dst.remaining());
                dst.put_slice(&remaining[..to_copy]);
                self.pos += to_copy;
                if self.pos == self.buf.len() {
                    self.buf.clear();
                    self.pos = 0;
                }
                return Poll::Ready(Ok(()));
            }

            match &mut self.state {
                ReaderState::Done => return Poll::Ready(Ok(())),
                ReaderState::Idle(slot) => {
                    let Some(mut resp) = slot.take() else {
                        self.state = ReaderState::Done;
                        return Poll::Ready(Ok(()));
                    };
                    let fut: ChunkFuture = Box::pin(async move {
                        let res = match tokio::time::timeout(IDLE_TIMEOUT, resp.chunk()).await {
                            Ok(Ok(Some(bytes))) => Ok(Some(bytes.to_vec())),
                            Ok(Ok(None)) => Ok(None),
                            Ok(Err(e)) => Err(std::io::Error::other(e.to_string())),
                            Err(_) => Err(std::io::Error::new(
                                std::io::ErrorKind::TimedOut,
                                "timed out waiting for response data",
                            )),
                        };
                        (resp, res)
                    });
                    self.state = ReaderState::Reading(fut);
                }
                ReaderState::Reading(fut) => match fut.as_mut().poll(cx) {
                    Poll::Pending => return Poll::Pending,
                    Poll::Ready((resp, Ok(Some(chunk)))) => {
                        self.state = ReaderState::Idle(Some(resp));
                        if !chunk.is_empty() {
                            self.buf = chunk;
                            self.pos = 0;
                        }
                    }
                    Poll::Ready((_resp, Ok(None))) => {
                        self.state = ReaderState::Done;
                        return Poll::Ready(Ok(()));
                    }
                    Poll::Ready((_resp, Err(err))) => {
                        self.state = ReaderState::Done;
                        return Poll::Ready(Err(err));
                    }
                },
            }
        }
    }
}

/// Checks `source` for a signed update newer than `current` for [`crate::TARGET`].
pub async fn check(
    source: &dyn ReleaseSource,
    key: &ReleaseKey,
    current: &Version,
) -> Result<Option<(Version, Artifact)>, UpdateError> {
    let (bytes, sig) = source.manifest().await?;
    let manifest = verify_manifest(&bytes, &sig, key)?;
    match decide(&manifest, current, crate::TARGET)? {
        Decision::UpToDate => Ok(None),
        Decision::Newer { version, artifact } => Ok(Some((version, artifact.clone()))),
    }
}
