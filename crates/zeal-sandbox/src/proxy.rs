//! Checking HTTP/1.1 forward proxy (`CONNECT` and absolute-form requests).
//!
//! Resolves each allowed hostname once, checks every returned address against
//! [`crate::net_policy::check_address`], and connects only to a checked address.

use std::collections::VecDeque;
use std::future::Future;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock, RwLock};
#[cfg(windows)]
use std::task::{Context, Poll};
use std::time::Duration;

use thiserror::Error;
#[cfg(windows)]
use tokio::io::ReadBuf;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::Handle;
use tokio::sync::{Semaphore, watch};
use tokio::task::JoinHandle;
use tokio::time::timeout;

use crate::chunked::ChunkScanner;
use crate::net_policy::{AddressRule, HostVerdict, NetPolicy, check_address};

/// Maximum allowed size of an HTTP request head (16 KiB).
pub const MAX_HEAD_BYTES: usize = 16 * 1024;
/// Maximum time allowed to receive the complete HTTP request head.
pub const HEAD_TIMEOUT: Duration = Duration::from_secs(10);
/// Maximum time allowed to establish an upstream TCP connection.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Maximum concurrent client connections accepted by one proxy instance.
pub const MAX_CONNECTIONS: usize = 256;
/// How much of a request body is read at once.
const BODY_BUFFER: usize = 16 * 1024;
/// Maximum number of refused `host:port` entries retained in memory.
pub const MAX_REFUSALS: usize = 50;
/// Pause after a failed `accept`, for example when the process has no free handles.
const ACCEPT_RETRY: Duration = Duration::from_millis(50);

/// Async byte stream returned by a [`Dialer`].
pub trait ProxyStream: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> ProxyStream for T {}

/// Abstraction for DNS resolution and upstream connection so tests can run
/// without network access.
pub trait Dialer: Send + Sync {
    /// Resolves `host:port` to one or more socket addresses.
    fn resolve<'a>(
        &'a self,
        host: &'a str,
        port: u16,
    ) -> Pin<Box<dyn Future<Output = io::Result<Vec<SocketAddr>>> + Send + 'a>>;

    /// Connects directly to an already-resolved and policy-checked socket address.
    #[allow(clippy::type_complexity)]
    fn connect<'a>(
        &'a self,
        addr: SocketAddr,
    ) -> Pin<Box<dyn Future<Output = io::Result<Box<dyn ProxyStream>>> + Send + 'a>>;
}

/// Production [`Dialer`] backed by `tokio::net`.
pub struct SystemDialer;

impl Dialer for SystemDialer {
    fn resolve<'a>(
        &'a self,
        host: &'a str,
        port: u16,
    ) -> Pin<Box<dyn Future<Output = io::Result<Vec<SocketAddr>>> + Send + 'a>> {
        Box::pin(async move {
            let trimmed = host
                .strip_prefix('[')
                .and_then(|s| s.strip_suffix(']'))
                .unwrap_or(host);
            if let Ok(ip) = trimmed.parse::<IpAddr>() {
                return Ok(vec![SocketAddr::new(ip, port)]);
            }
            let addrs = tokio::net::lookup_host((trimmed, port)).await?;
            Ok(addrs.collect())
        })
    }

    fn connect<'a>(
        &'a self,
        addr: SocketAddr,
    ) -> Pin<Box<dyn Future<Output = io::Result<Box<dyn ProxyStream>>> + Send + 'a>> {
        Box::pin(async move {
            let stream = timeout(CONNECT_TIMEOUT, TcpStream::connect(addr))
                .await
                .map_err(|_| {
                    io::Error::new(io::ErrorKind::TimedOut, "upstream connect timed out")
                })??;
            Ok(Box::new(stream) as Box<dyn ProxyStream>)
        })
    }
}

/// Told the host and port of each refused request, and nothing else of it.
pub type RefusalObserver = Box<dyn Fn(&str, u16) + Send + Sync>;

struct PolicyState {
    policy: NetPolicy,
    loopback_open: bool,
}

/// Shared state passed to [`serve_connection`] and held by [`NetProxy`].
pub struct ProxyShared {
    state: RwLock<PolicyState>,
    dialer: Arc<dyn Dialer>,
    semaphore: Arc<Semaphore>,
    refusals: Mutex<VecDeque<String>>,
    observer: OnceLock<RefusalObserver>,
    /// Changes each time the local gate closes.
    gate_closed: watch::Sender<u64>,
}

impl ProxyShared {
    /// Creates a new shared proxy state with the given initial policy and dialer.
    #[must_use]
    pub fn new(policy: NetPolicy, dialer: Arc<dyn Dialer>) -> Self {
        Self {
            state: RwLock::new(PolicyState {
                policy,
                loopback_open: false,
            }),
            dialer,
            semaphore: Arc::new(Semaphore::new(MAX_CONNECTIONS)),
            refusals: Mutex::new(VecDeque::with_capacity(MAX_REFUSALS)),
            gate_closed: watch::Sender::new(0),
            observer: OnceLock::new(),
        }
    }

    fn record_refusal(&self, host: &str, port: u16) {
        let mut guard = self.refusals.lock().unwrap_or_else(|e| e.into_inner());
        if guard.len() >= MAX_REFUSALS {
            guard.pop_front();
        }
        guard.push_back(format!("{host}:{port}"));
        drop(guard);
        if let Some(observer) = self.observer.get() {
            observer(host, port);
        }
    }

    /// The rule for `host`, and whether only the open gate allows it. `None` if it is refused.
    fn check_host(&self, host: &str, port: u16) -> Option<(AddressRule, bool)> {
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
        let HostVerdict::Allow(rule) = guard.policy.check_host(host, port, guard.loopback_open)
        else {
            return None;
        };
        let without_gate = guard.policy.check_host(host, port, false);
        let needs_gate =
            rule.loopback && !matches!(without_gate, HostVerdict::Allow(r) if r.loopback);
        Some((rule, needs_gate))
    }

    fn blocks_any(&self, host: &str, addrs: &[SocketAddr]) -> bool {
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
        addrs
            .iter()
            .any(|addr| guard.policy.blocks_address(host, addr.ip(), addr.port()))
    }
}

/// Running forward proxy that stops all listeners when dropped.
pub struct NetProxy {
    port: u16,
    #[cfg_attr(not(any(unix, windows)), allow(dead_code))]
    handle: Handle,
    shared: Arc<ProxyShared>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
}

impl NetProxy {
    /// Starts a proxy on `127.0.0.1:0` using [`SystemDialer`]. Must be called inside a tokio runtime.
    pub fn start(policy: NetPolicy) -> io::Result<Self> {
        Self::start_with(policy, Arc::new(SystemDialer))
    }

    /// Starts a proxy on `127.0.0.1:0` with a custom [`Dialer`]. Must be called inside a tokio runtime.
    pub fn start_with(policy: NetPolicy, dialer: Arc<dyn Dialer>) -> io::Result<Self> {
        let handle = Handle::try_current()
            .map_err(|_| io::Error::other("NetProxy requires a tokio runtime"))?;
        let std_listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        std_listener.set_nonblocking(true)?;
        let port = std_listener.local_addr()?.port();
        let listener = TcpListener::from_std(std_listener)?;

        let shared = Arc::new(ProxyShared::new(policy, dialer));
        let shared_for_loop = Arc::clone(&shared);
        let handle_for_loop = handle.clone();
        let task = handle.spawn(async move {
            loop {
                match listener.accept().await {
                    Ok((stream, _peer)) => {
                        let shared = Arc::clone(&shared_for_loop);
                        handle_for_loop.spawn(serve_connection(stream, shared));
                    }
                    Err(_) => tokio::time::sleep(ACCEPT_RETRY).await,
                }
            }
        });

        Ok(Self {
            port,
            handle,
            shared,
            tasks: Mutex::new(vec![task]),
        })
    }

    /// Returns the local TCP port the proxy is listening on.
    #[must_use]
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Replaces the active [`NetPolicy`] for all subsequent connections.
    pub fn set_policy(&self, policy: NetPolicy) {
        let mut guard = self.shared.state.write().unwrap_or_else(|e| e.into_inner());
        guard.policy = policy;
    }

    /// Opens or closes the local-host loopback gate (starts closed).
    ///
    /// Closing it also ends the connections that only the gate allowed: a browser could
    /// use them again for a public page.
    pub fn set_loopback(&self, open: bool) {
        {
            let mut guard = self.shared.state.write().unwrap_or_else(|e| e.into_inner());
            guard.loopback_open = open;
        }
        if !open {
            self.shared.gate_closed.send_modify(|count| *count += 1);
        }
    }

    /// Calls `observer` for every refusal from now on. The first call wins.
    pub fn on_refusal(&self, observer: impl Fn(&str, u16) + Send + Sync + 'static) {
        let _ = self.shared.observer.set(Box::new(observer));
    }

    /// Returns up to 50 recent refusals as `"host:port"`, newest last.
    #[must_use]
    pub fn refusals(&self) -> Vec<String> {
        let guard = self
            .shared
            .refusals
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.iter().cloned().collect()
    }

    /// Serves the named pipe `name`, which the user and the containers with
    /// [`NET_CAPABILITY`](crate::NET_CAPABILITY) may open.
    #[cfg(windows)]
    pub fn listen_pipe(&self, name: &str) -> io::Result<()> {
        // The pipe is tied to the runtime of the proxy.
        let _runtime = self.handle.enter();
        let (listener, mut server) = crate::appcontainer::listen_pipe(name)?;

        let shared_for_loop = Arc::clone(&self.shared);
        let handle_for_loop = self.handle.clone();
        let task = self.handle.spawn(async move {
            loop {
                let connected = server.connect().await;
                // The next instance comes first, so that clients always find one.
                let next = loop {
                    match listener.instance(false) {
                        Ok(next) => break next,
                        Err(_) => tokio::time::sleep(ACCEPT_RETRY).await,
                    }
                };
                let stream = std::mem::replace(&mut server, next);
                if connected.is_ok() {
                    let shared = Arc::clone(&shared_for_loop);
                    handle_for_loop.spawn(serve_connection(PipeStream(stream), shared));
                }
            }
        });
        self.tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(task);
        Ok(())
    }

    /// Binds an additional Unix domain socket listener (`0600`) that feeds into this proxy.
    #[cfg(unix)]
    pub fn listen_unix(&self, path: &std::path::Path) -> io::Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let std_listener = std::os::unix::net::UnixListener::bind(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        std_listener.set_nonblocking(true)?;
        let listener = tokio::net::UnixListener::from_std(std_listener)?;

        let shared_for_loop = Arc::clone(&self.shared);
        let handle_for_loop = self.handle.clone();
        let task = self.handle.spawn(async move {
            loop {
                match listener.accept().await {
                    Ok((stream, _addr)) => {
                        let shared = Arc::clone(&shared_for_loop);
                        handle_for_loop.spawn(serve_connection(stream, shared));
                    }
                    Err(_) => tokio::time::sleep(ACCEPT_RETRY).await,
                }
            }
        });
        self.tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(task);
        Ok(())
    }
}

impl Drop for NetProxy {
    fn drop(&mut self) {
        let mut tasks = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        for task in tasks.drain(..) {
            task.abort();
        }
    }
}

/// A connection over a named pipe, which cannot be closed in one direction. A write of no
/// bytes stands for that: the reader at the other end gets it as the end of the stream.
#[cfg(windows)]
struct PipeStream(tokio::net::windows::named_pipe::NamedPipeServer);

#[cfg(windows)]
impl AsyncRead for PipeStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

#[cfg(windows)]
impl AsyncWrite for PipeStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_write(cx, &[]).map_ok(drop)
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
enum HeadError {
    #[error("malformed request line")]
    MalformedRequestLine,
    #[error("unsupported HTTP version")]
    UnsupportedVersion,
    #[error("invalid request target")]
    InvalidTarget,
    #[error("malformed header")]
    MalformedHeader,
    #[error("duplicate Host header")]
    DuplicateHost,
    #[error("Host header does not match target authority")]
    HostMismatch,
    #[error("conflicting Content-Length and Transfer-Encoding")]
    ConflictingFraming,
    #[error("unsupported Transfer-Encoding")]
    UnsupportedEncoding,
    #[error("invalid Content-Length")]
    InvalidContentLength,
    #[error("body framing not allowed on CONNECT")]
    ConnectWithBody,
}

#[derive(Debug, PartialEq, Eq)]
enum BodyFraming {
    None,
    ContentLength(u64),
    Chunked,
}

#[derive(Debug, PartialEq, Eq)]
enum RequestKind {
    Connect,
    PlainHttp {
        method: String,
        origin_path: String,
        headers: Vec<(String, String)>,
        framing: BodyFraming,
    },
}

#[derive(Debug, PartialEq, Eq)]
struct ProxyRequest {
    host: String,
    port: u16,
    kind: RequestKind,
}

/// Pure HTTP/1.1 proxy request-head parser. Any ambiguous or malformed input fails closed.
fn parse_head(bytes: &[u8]) -> Result<ProxyRequest, HeadError> {
    if bytes.is_empty() || bytes.contains(&0) {
        return Err(HeadError::MalformedRequestLine);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| HeadError::MalformedRequestLine)?;

    // Reject bare \r or bare \n; every line break must be \r\n.
    let mut lines = Vec::new();
    let mut rest = text;
    loop {
        match rest.find("\r\n") {
            Some(idx) => {
                let line = &rest[..idx];
                if line.contains('\r') || line.contains('\n') {
                    return Err(HeadError::MalformedHeader);
                }
                lines.push(line);
                rest = &rest[idx + 2..];
            }
            None => {
                if rest.contains('\r') || rest.contains('\n') {
                    return Err(HeadError::MalformedHeader);
                }
                lines.push(rest);
                break;
            }
        }
    }

    let request_line = lines
        .first()
        .copied()
        .ok_or(HeadError::MalformedRequestLine)?;
    let mut parts = request_line.split(' ');
    let method = parts.next().ok_or(HeadError::MalformedRequestLine)?;
    let target = parts.next().ok_or(HeadError::MalformedRequestLine)?;
    let version = parts.next().ok_or(HeadError::MalformedRequestLine)?;
    if parts.next().is_some() {
        return Err(HeadError::MalformedRequestLine);
    }

    if !is_valid_token(method) || target.is_empty() {
        return Err(HeadError::MalformedRequestLine);
    }
    if version != "HTTP/1.1" && version != "HTTP/1.0" {
        return Err(HeadError::UnsupportedVersion);
    }

    // Parse headers strictly.
    let mut raw_headers: Vec<(String, String)> = Vec::new();
    let mut host_header: Option<String> = None;
    let mut content_length: Option<u64> = None;
    let mut has_transfer_encoding = false;
    let mut connection_tokens: Vec<String> = Vec::new();

    for &line in &lines[1..] {
        if line.is_empty() {
            return Err(HeadError::MalformedHeader);
        }
        // Reject obs-fold (leading whitespace).
        if line.starts_with(' ') || line.starts_with('\t') {
            return Err(HeadError::MalformedHeader);
        }
        let Some(colon) = line.find(':') else {
            return Err(HeadError::MalformedHeader);
        };
        let name = &line[..colon];
        if !is_valid_token(name) {
            return Err(HeadError::MalformedHeader);
        }
        let value = line[colon + 1..].trim_matches(|c| c == ' ' || c == '\t');
        if !is_valid_header_value(value) {
            return Err(HeadError::MalformedHeader);
        }

        let lower = name.to_ascii_lowercase();
        if lower == "host" {
            if host_header.is_some() {
                return Err(HeadError::DuplicateHost);
            }
            host_header = Some(value.to_string());
            continue;
        }
        if lower == "content-length" {
            if content_length.is_some() {
                return Err(HeadError::ConflictingFraming);
            }
            if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
                return Err(HeadError::InvalidContentLength);
            }
            let n: u64 = value.parse().map_err(|_| HeadError::InvalidContentLength)?;
            content_length = Some(n);
        } else if lower == "transfer-encoding" {
            if has_transfer_encoding {
                return Err(HeadError::ConflictingFraming);
            }
            if !value.eq_ignore_ascii_case("chunked") {
                return Err(HeadError::UnsupportedEncoding);
            }
            has_transfer_encoding = true;
        } else if lower == "connection" {
            for tok in value.split(',') {
                let t = tok.trim().to_ascii_lowercase();
                if !t.is_empty() {
                    connection_tokens.push(t);
                }
            }
            continue;
        }

        raw_headers.push((name.to_string(), value.to_string()));
    }

    if content_length.is_some() && has_transfer_encoding {
        return Err(HeadError::ConflictingFraming);
    }

    if method == "CONNECT" {
        if content_length.is_some() || has_transfer_encoding {
            return Err(HeadError::ConnectWithBody);
        }
        let (host, port) = parse_authority(target, None)?;
        if let Some(ref h) = host_header {
            verify_host_header(h, &host, port, Some(port))?;
        }
        return Ok(ProxyRequest {
            host,
            port,
            kind: RequestKind::Connect,
        });
    }

    // Plain HTTP must use absolute-form with `http://`.
    let after_scheme = strip_http_scheme(target).ok_or(HeadError::InvalidTarget)?;
    if after_scheme.contains('#') {
        return Err(HeadError::InvalidTarget);
    }
    let (authority, origin_path) = match after_scheme.find(['/', '?']) {
        Some(idx) => {
            let auth = &after_scheme[..idx];
            let tail = &after_scheme[idx..];
            let path = if tail.starts_with('?') {
                format!("/{tail}")
            } else {
                tail.to_string()
            };
            (auth, path)
        }
        None => (after_scheme, "/".to_string()),
    };

    let (host, port) = parse_authority(authority, Some(80))?;
    if let Some(ref h) = host_header {
        verify_host_header(h, &host, port, Some(80))?;
    }

    // Strip hop-by-hop and Proxy-* headers.
    let mut forwarded = Vec::with_capacity(raw_headers.len());
    for (name, value) in raw_headers {
        let lower = name.to_ascii_lowercase();
        if lower.starts_with("proxy-")
            || matches!(
                lower.as_str(),
                "connection" | "keep-alive" | "te" | "trailers" | "upgrade"
            )
            || connection_tokens.iter().any(|t| t == &lower)
        {
            continue;
        }
        forwarded.push((name, value));
    }

    let framing = if has_transfer_encoding {
        BodyFraming::Chunked
    } else if let Some(n) = content_length {
        if n == 0 {
            BodyFraming::None
        } else {
            BodyFraming::ContentLength(n)
        }
    } else {
        BodyFraming::None
    };

    Ok(ProxyRequest {
        host,
        port,
        kind: RequestKind::PlainHttp {
            method: method.to_string(),
            origin_path,
            headers: forwarded,
            framing,
        },
    })
}

fn strip_http_scheme(target: &str) -> Option<&str> {
    let scheme = target.get(..7)?;
    scheme.eq_ignore_ascii_case("http://").then(|| &target[7..])
}

fn parse_authority(authority: &str, default_port: Option<u16>) -> Result<(String, u16), HeadError> {
    if authority.is_empty()
        || authority.contains('@')
        || authority.contains('/')
        || authority.contains('\\')
        || authority.contains('?')
        || authority.contains('#')
        || authority
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control() || !b.is_ascii())
    {
        return Err(HeadError::InvalidTarget);
    }

    let (host, port_opt) = if let Some(rest) = authority.strip_prefix('[') {
        let close = rest.find(']').ok_or(HeadError::InvalidTarget)?;
        let v6_str = &rest[..close];
        let after = &rest[close + 1..];
        let v6: std::net::Ipv6Addr = v6_str.parse().map_err(|_| HeadError::InvalidTarget)?;
        let port = parse_authority_port(after)?;
        (v6.to_string(), port)
    } else {
        if authority.contains('[') || authority.contains(']') {
            return Err(HeadError::InvalidTarget);
        }
        match authority.find(':') {
            Some(idx) => {
                let h = &authority[..idx];
                let after = &authority[idx..];
                if after[1..].contains(':') {
                    return Err(HeadError::InvalidTarget);
                }
                (h.to_ascii_lowercase(), parse_authority_port(after)?)
            }
            None => (authority.to_ascii_lowercase(), None),
        }
    };

    if host.is_empty() {
        return Err(HeadError::InvalidTarget);
    }

    let port = match (port_opt, default_port) {
        (Some(p), _) => p,
        (None, Some(d)) => d,
        (None, None) => return Err(HeadError::InvalidTarget),
    };

    Ok((host, port))
}

fn parse_authority_port(after: &str) -> Result<Option<u16>, HeadError> {
    if after.is_empty() {
        return Ok(None);
    }
    let digits = after.strip_prefix(':').ok_or(HeadError::InvalidTarget)?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(HeadError::InvalidTarget);
    }
    let port: u16 = digits.parse().map_err(|_| HeadError::InvalidTarget)?;
    if port == 0 {
        return Err(HeadError::InvalidTarget);
    }
    Ok(Some(port))
}

fn verify_host_header(
    header_val: &str,
    expected_host: &str,
    expected_port: u16,
    default_port: Option<u16>,
) -> Result<(), HeadError> {
    let (h, p) = parse_authority(header_val, default_port).map_err(|_| HeadError::HostMismatch)?;
    if !h.eq_ignore_ascii_case(expected_host) || p != expected_port {
        return Err(HeadError::HostMismatch);
    }
    Ok(())
}

fn is_valid_token(s: &str) -> bool {
    !s.is_empty()
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'!' | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | b'\''
                        | b'*'
                        | b'+'
                        | b'-'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                )
        })
}

fn is_valid_header_value(s: &str) -> bool {
    s.bytes().all(|b| b == b'\t' || (0x20..=0x7e).contains(&b))
}

fn format_host_header(host: &str, port: u16) -> String {
    let is_v6 = host.contains(':');
    if port == 80 {
        if is_v6 {
            format!("[{host}]")
        } else {
            host.to_string()
        }
    } else if is_v6 {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

fn format_plain_head(
    method: &str,
    origin_path: &str,
    host: &str,
    port: u16,
    headers: &[(String, String)],
) -> Vec<u8> {
    let mut out = String::new();
    out.push_str(method);
    out.push(' ');
    out.push_str(origin_path);
    out.push_str(" HTTP/1.1\r\n");
    out.push_str("Host: ");
    out.push_str(&format_host_header(host, port));
    out.push_str("\r\n");
    for (name, value) in headers {
        out.push_str(name);
        out.push_str(": ");
        out.push_str(value);
        out.push_str("\r\n");
    }
    out.push_str("Connection: close\r\n\r\n");
    out.into_bytes()
}

async fn write_response<S: AsyncWrite + Unpin>(stream: &mut S, status: &str, body: &str) {
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(resp.as_bytes()).await;
    let _ = stream.shutdown().await;
}

enum HeadReadResult {
    Complete { head: Vec<u8>, leftover: Vec<u8> },
    Closed,
    TooLarge,
    TimedOut,
}

async fn read_head<S: AsyncRead + Unpin>(stream: &mut S) -> HeadReadResult {
    let read_fut = async {
        let mut buf = Vec::with_capacity(1024);
        let mut chunk = [0u8; 1024];
        loop {
            let max_read = (MAX_HEAD_BYTES + 4).saturating_sub(buf.len());
            if max_read == 0 {
                return HeadReadResult::TooLarge;
            }
            let to_read = chunk.len().min(max_read);
            let n = match stream.read(&mut chunk[..to_read]).await {
                Ok(0) => return HeadReadResult::Closed,
                Ok(n) => n,
                Err(_) => return HeadReadResult::Closed,
            };
            buf.extend_from_slice(&chunk[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                if pos > MAX_HEAD_BYTES {
                    return HeadReadResult::TooLarge;
                }
                let leftover = buf.split_off(pos + 4);
                buf.truncate(pos);
                return HeadReadResult::Complete {
                    head: buf,
                    leftover,
                };
            }
            if buf.len() > MAX_HEAD_BYTES {
                return HeadReadResult::TooLarge;
            }
        }
    };

    match timeout(HEAD_TIMEOUT, read_fut).await {
        Ok(res) => res,
        Err(_) => HeadReadResult::TimedOut,
    }
}

/// Serves a single client connection through the checking forward proxy.
pub async fn serve_connection<S: AsyncRead + AsyncWrite + Unpin + Send + 'static>(
    mut stream: S,
    shared: Arc<ProxyShared>,
) {
    let Ok(_permit) = shared.semaphore.clone().try_acquire_owned() else {
        write_response(
            &mut stream,
            "503 Service Unavailable",
            "too many connections",
        )
        .await;
        return;
    };

    let (head, leftover) = match read_head(&mut stream).await {
        HeadReadResult::Complete { head, leftover } => (head, leftover),
        HeadReadResult::Closed | HeadReadResult::TooLarge | HeadReadResult::TimedOut => {
            let _ = stream.shutdown().await;
            return;
        }
    };

    let req = match parse_head(&head) {
        Ok(req) => req,
        Err(err) => {
            write_response(&mut stream, "400 Bad Request", &err.to_string()).await;
            return;
        }
    };

    // Reject pipelined second requests on bodyless or over-buffered plain HTTP requests.
    if let RequestKind::PlainHttp { ref framing, .. } = req.kind {
        match framing {
            BodyFraming::None if !leftover.is_empty() => {
                write_response(
                    &mut stream,
                    "400 Bad Request",
                    "multiple requests on one connection are not allowed",
                )
                .await;
                return;
            }
            BodyFraming::ContentLength(n) if (leftover.len() as u64) > *n => {
                write_response(
                    &mut stream,
                    "400 Bad Request",
                    "multiple requests on one connection are not allowed",
                )
                .await;
                return;
            }
            _ => {}
        }
    }

    // Before the check, so that a gate that closes in between is seen.
    let mut gate_closed = shared.gate_closed.subscribe();
    let Some((rule, needs_gate)) = shared.check_host(&req.host, req.port) else {
        shared.record_refusal(&req.host, req.port);
        let msg = format!(
            "Zeal network policy: {}:{} is not allowed",
            req.host, req.port
        );
        write_response(&mut stream, "403 Forbidden", &msg).await;
        return;
    };

    let exchange = forward(stream, req, leftover, rule, &shared);
    if needs_gate {
        tokio::select! {
            () = exchange => {}
            _ = gate_closed.changed() => {}
        }
    } else {
        exchange.await;
    }
}

/// Connects to a checked address and carries the request and its answer.
async fn forward<S: AsyncRead + AsyncWrite + Unpin>(
    mut stream: S,
    req: ProxyRequest,
    leftover: Vec<u8>,
    rule: AddressRule,
    shared: &ProxyShared,
) {
    // Resolve ONCE and check EVERY returned address before connecting.
    let addrs = match shared.dialer.resolve(&req.host, req.port).await {
        Ok(addrs) if !addrs.is_empty() => addrs,
        _ => {
            write_response(&mut stream, "502 Bad Gateway", "name resolution failed").await;
            return;
        }
    };

    if !addrs.iter().all(|addr| check_address(addr.ip(), rule))
        || shared.blocks_any(&req.host, &addrs)
    {
        shared.record_refusal(&req.host, req.port);
        let msg = format!(
            "Zeal network policy: {}:{} is not allowed",
            req.host, req.port
        );
        write_response(&mut stream, "403 Forbidden", &msg).await;
        return;
    }

    // Connect ONLY to the checked addresses — never trigger a second lookup.
    let mut upstream_opt: Option<Box<dyn ProxyStream>> = None;
    for addr in addrs {
        if let Ok(conn) = shared.dialer.connect(addr).await {
            upstream_opt = Some(conn);
            break;
        }
    }
    let Some(mut upstream) = upstream_opt else {
        write_response(&mut stream, "502 Bad Gateway", "upstream connection failed").await;
        return;
    };

    match req.kind {
        RequestKind::Connect => {
            if stream
                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .await
                .is_err()
            {
                return;
            }
            if !leftover.is_empty() && upstream.write_all(&leftover).await.is_err() {
                return;
            }
            let _ = tokio::io::copy_bidirectional(&mut stream, &mut *upstream).await;
        }
        RequestKind::PlainHttp {
            method,
            origin_path,
            headers,
            framing,
        } => {
            let rewritten = format_plain_head(&method, &origin_path, &req.host, req.port, &headers);
            if upstream.write_all(&rewritten).await.is_err() {
                return;
            }
            exchange_plain(stream, upstream, leftover, framing).await;
        }
    }
}

/// Carries the body to the server and the answer to the client, side by side: a server may
/// answer before it has read all of the body.
///
/// The server sees an end of stream only after the client ended its side, because many
/// servers cancel a request then. More data from the client would be a second request, which
/// was not checked, so it ends the connection, and so does a body with broken framing.
async fn exchange_plain<S: AsyncRead + AsyncWrite + Unpin>(
    stream: S,
    upstream: Box<dyn ProxyStream>,
    leftover: Vec<u8>,
    framing: BodyFraming,
) {
    let (mut client_read, mut client_write) = tokio::io::split(stream);
    let (mut upstream_read, mut upstream_write) = tokio::io::split(upstream);
    let answer = async {
        let _ = tokio::io::copy(&mut upstream_read, &mut client_write).await;
        let _ = client_write.shutdown().await;
    };
    let client = async {
        let mut body = BodyEnd::new(&framing);
        let mut buffer = leftover;
        loop {
            let Some(part) = body.part_of(&buffer) else {
                return;
            };
            if !part.is_empty() && upstream_write.write_all(part).await.is_err() {
                // The server may still have an answer.
                break;
            }
            if part.len() < buffer.len() {
                return;
            }
            buffer.resize(BODY_BUFFER, 0);
            match client_read.read(&mut buffer).await {
                Ok(0) => {
                    let _ = upstream_write.shutdown().await;
                    break;
                }
                Ok(read) => buffer.truncate(read),
                Err(_) => return,
            }
        }
        std::future::pending::<()>().await;
    };
    tokio::select! {
        () = answer => {}
        () = client => {}
    }
}

/// Where the body of a request ends.
enum BodyEnd {
    After(u64),
    Chunked(ChunkScanner),
}

impl BodyEnd {
    fn new(framing: &BodyFraming) -> Self {
        match framing {
            BodyFraming::None => Self::After(0),
            BodyFraming::ContentLength(length) => Self::After(*length),
            BodyFraming::Chunked => Self::Chunked(ChunkScanner::new()),
        }
    }

    /// The start of `data` that belongs to the body. `None` if the framing is broken.
    fn part_of<'a>(&mut self, data: &'a [u8]) -> Option<&'a [u8]> {
        let len = match self {
            Self::After(left) => {
                let len = data.len().min(usize::try_from(*left).unwrap_or(usize::MAX));
                *left -= len as u64;
                len
            }
            Self::Chunked(scanner) => scanner.scan(data).ok()?,
        };
        Some(&data[..len])
    }
}
