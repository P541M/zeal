use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::str::FromStr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::Notify;
use tokio::time::timeout;

use zeal_sandbox::net_policy::{HostPattern, NetDefault, NetPolicy};
use zeal_sandbox::proxy::{Dialer, NetProxy, ProxyShared, ProxyStream, serve_connection};

const TEST_TIMEOUT: Duration = Duration::from_secs(5);

type ConnectHandler =
    Arc<dyn Fn(SocketAddr) -> io::Result<Box<dyn ProxyStream>> + Send + Sync + 'static>;

struct FakeDialer {
    answers: Mutex<HashMap<String, Vec<Vec<IpAddr>>>>,
    resolve_calls: AtomicUsize,
    connected_addrs: Mutex<Vec<SocketAddr>>,
    on_connect: ConnectHandler,
}

impl FakeDialer {
    fn new(
        answers: HashMap<String, Vec<Vec<IpAddr>>>,
        on_connect: impl Fn(SocketAddr) -> io::Result<Box<dyn ProxyStream>> + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::new(answers),
            resolve_calls: AtomicUsize::new(0),
            connected_addrs: Mutex::new(Vec::new()),
            on_connect: Arc::new(on_connect),
        })
    }

    fn resolve_count(&self) -> usize {
        self.resolve_calls.load(Ordering::SeqCst)
    }

    fn connected(&self) -> Vec<SocketAddr> {
        self.connected_addrs.lock().unwrap().clone()
    }
}

impl Dialer for FakeDialer {
    fn resolve<'a>(
        &'a self,
        host: &'a str,
        port: u16,
    ) -> Pin<Box<dyn Future<Output = io::Result<Vec<SocketAddr>>> + Send + 'a>> {
        let host = host.to_ascii_lowercase();
        Box::pin(async move {
            self.resolve_calls.fetch_add(1, Ordering::SeqCst);
            let mut map = self.answers.lock().unwrap();
            let seq = map.get_mut(&host).ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, format!("no answer for {host}"))
            })?;
            let ips = if seq.len() > 1 {
                seq.remove(0)
            } else {
                seq.first().cloned().unwrap_or_default()
            };
            Ok(ips
                .into_iter()
                .map(|ip| SocketAddr::new(ip, port))
                .collect())
        })
    }

    fn connect<'a>(
        &'a self,
        addr: SocketAddr,
    ) -> Pin<Box<dyn Future<Output = io::Result<Box<dyn ProxyStream>>> + Send + 'a>> {
        Box::pin(async move {
            self.connected_addrs.lock().unwrap().push(addr);
            (self.on_connect)(addr)
        })
    }
}

fn allow_policy(patterns: &[&str]) -> NetPolicy {
    NetPolicy {
        default: NetDefault::Deny,
        allow: patterns
            .iter()
            .map(|s| HostPattern::from_str(s).unwrap())
            .collect(),
        block: vec![],
        internal_allow: vec![],
        internal_deny: vec![],
    }
}

async fn send_and_read_all(port: u16, raw: &[u8]) -> String {
    let mut stream = timeout(TEST_TIMEOUT, TcpStream::connect(("127.0.0.1", port)))
        .await
        .expect("connect timed out")
        .expect("connect failed");
    timeout(TEST_TIMEOUT, stream.write_all(raw))
        .await
        .expect("write timed out")
        .expect("write failed");
    let mut buf = Vec::new();
    timeout(TEST_TIMEOUT, stream.read_to_end(&mut buf))
        .await
        .expect("read timed out")
        .expect("read failed");
    String::from_utf8_lossy(&buf).into_owned()
}

#[tokio::test]
async fn connect_tunnels_both_ways() {
    let mut answers = HashMap::new();
    answers.insert(
        "example.com".to_string(),
        vec![vec!["93.184.216.34".parse().unwrap()]],
    );

    let dialer = FakeDialer::new(answers, |_addr| {
        let (client_side, mut server_side) = tokio::io::duplex(1024);
        tokio::spawn(async move {
            let mut buf = [0u8; 64];
            if let Ok(n) = server_side.read(&mut buf).await {
                let mut reply = b"echo:".to_vec();
                reply.extend_from_slice(&buf[..n]);
                let _ = server_side.write_all(&reply).await;
                let _ = server_side.shutdown().await;
            }
        });
        Ok(Box::new(client_side))
    });

    let proxy = NetProxy::start_with(allow_policy(&["example.com"]), dialer).unwrap();
    let mut stream = timeout(
        TEST_TIMEOUT,
        TcpStream::connect(("127.0.0.1", proxy.port())),
    )
    .await
    .unwrap()
    .unwrap();

    stream
        .write_all(b"CONNECT example.com:443 HTTP/1.1\r\nHost: example.com:443\r\n\r\n")
        .await
        .unwrap();

    let mut head = [0u8; 128];
    let mut filled = 0;
    loop {
        let n = timeout(TEST_TIMEOUT, stream.read(&mut head[filled..]))
            .await
            .unwrap()
            .unwrap();
        assert!(n > 0);
        filled += n;
        if head[..filled].windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    let head_str = String::from_utf8_lossy(&head[..filled]);
    assert!(
        head_str.starts_with("HTTP/1.1 200"),
        "expected 200, got: {head_str}"
    );

    stream.write_all(b"hello-tunnel").await.unwrap();
    let mut reply = Vec::new();
    timeout(TEST_TIMEOUT, stream.read_to_end(&mut reply))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reply, b"echo:hello-tunnel");
}

#[tokio::test]
async fn plain_http_is_rewritten() {
    let mut answers = HashMap::new();
    answers.insert(
        "example.com".to_string(),
        vec![vec!["93.184.216.34".parse().unwrap()]],
    );

    let captured = Arc::new(Mutex::new(String::new()));
    let captured_clone = Arc::clone(&captured);

    let dialer = FakeDialer::new(answers, move |_addr| {
        let (client_side, mut server_side) = tokio::io::duplex(4096);
        let captured = Arc::clone(&captured_clone);
        tokio::spawn(async move {
            let mut req = Vec::new();
            let mut tmp = [0u8; 512];
            loop {
                let n = server_side.read(&mut tmp).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                req.extend_from_slice(&tmp[..n]);
                if req.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            *captured.lock().unwrap() = String::from_utf8_lossy(&req).into_owned();
            let _ = server_side
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                .await;
            let _ = server_side.shutdown().await;
        });
        Ok(Box::new(client_side))
    });

    let proxy = NetProxy::start_with(allow_policy(&["example.com"]), dialer).unwrap();
    let resp = send_and_read_all(
        proxy.port(),
        b"GET http://example.com/path/to/file?x=1 HTTP/1.1\r\n\
          Host: example.com\r\n\
          Proxy-Authorization: Basic secret\r\n\
          Proxy-Connection: keep-alive\r\n\
          Connection: keep-alive, X-Hop\r\n\
          X-Hop: drop-me\r\n\
          X-Keep: yes\r\n\r\n",
    )
    .await;

    assert!(resp.starts_with("HTTP/1.1 200 OK"), "resp: {resp}");
    assert!(resp.ends_with("ok"), "resp: {resp}");

    let forwarded = captured.lock().unwrap().clone();
    assert!(
        forwarded.starts_with("GET /path/to/file?x=1 HTTP/1.1\r\n"),
        "expected origin-form request line, got:\n{forwarded}"
    );
    let lower = forwarded.to_ascii_lowercase();
    assert_eq!(
        lower.matches("\r\nhost:").count(),
        1,
        "forwarded:\n{forwarded}"
    );
    assert!(
        lower.contains("\r\nhost: example.com\r\n"),
        "forwarded:\n{forwarded}"
    );
    assert!(
        !lower.contains("proxy-"),
        "Proxy-* header leaked:\n{forwarded}"
    );
    assert!(
        !lower.contains("x-hop:"),
        "hop-by-hop header leaked:\n{forwarded}"
    );
    assert!(
        lower.contains("\r\nconnection: close\r\n"),
        "forwarded:\n{forwarded}"
    );
    assert!(
        lower.contains("\r\nx-keep: yes\r\n"),
        "forwarded:\n{forwarded}"
    );
}

#[tokio::test]
async fn one_bad_answer_refuses_the_request() {
    let mut answers = HashMap::new();
    answers.insert(
        "mixed.example.com".to_string(),
        vec![vec![
            "93.184.216.34".parse().unwrap(),
            "169.254.169.254".parse().unwrap(),
        ]],
    );

    let dialer = FakeDialer::new(answers, |_addr| {
        panic!("dialer.connect must not be called when any resolved address is bad");
    });

    let proxy = NetProxy::start_with(allow_policy(&["mixed.example.com"]), dialer.clone()).unwrap();
    let resp = send_and_read_all(
        proxy.port(),
        b"CONNECT mixed.example.com:443 HTTP/1.1\r\nHost: mixed.example.com:443\r\n\r\n",
    )
    .await;

    assert!(resp.starts_with("HTTP/1.1 403"), "resp: {resp}");
    assert!(resp.contains("mixed.example.com:443"), "resp: {resp}");
    assert!(dialer.connected().is_empty());
    assert_eq!(proxy.refusals(), vec!["mixed.example.com:443".to_string()]);
}

#[tokio::test]
async fn the_checked_address_is_dialled() {
    let public_ip: IpAddr = "93.184.216.34".parse().unwrap();
    let rebind_ip: IpAddr = "127.0.0.1".parse().unwrap();

    let mut answers = HashMap::new();
    // First lookup returns public IP, second lookup would return 127.0.0.1.
    answers.insert(
        "rebind.example.com".to_string(),
        vec![vec![public_ip], vec![rebind_ip]],
    );

    let dialer = FakeDialer::new(answers, |_addr| {
        let (client_side, mut server_side) = tokio::io::duplex(256);
        tokio::spawn(async move {
            let _ = server_side.shutdown().await;
        });
        Ok(Box::new(client_side))
    });

    let proxy =
        NetProxy::start_with(allow_policy(&["rebind.example.com"]), dialer.clone()).unwrap();
    let resp = send_and_read_all(
        proxy.port(),
        b"CONNECT rebind.example.com:443 HTTP/1.1\r\nHost: rebind.example.com:443\r\n\r\n",
    )
    .await;

    assert!(resp.starts_with("HTTP/1.1 200"), "resp: {resp}");
    assert_eq!(
        dialer.resolve_count(),
        1,
        "resolve must be called only once"
    );
    assert_eq!(
        dialer.connected(),
        vec![SocketAddr::new(public_ip, 443)],
        "must dial the checked address"
    );
}

#[tokio::test]
async fn refused_hosts_get_403_with_the_name() {
    let dialer = FakeDialer::new(HashMap::new(), |_addr| {
        panic!("dialer.connect must not be called for refused host");
    });

    let proxy =
        NetProxy::start_with(allow_policy(&["allowed.example.com"]), dialer.clone()).unwrap();
    let resp = send_and_read_all(
        proxy.port(),
        b"CONNECT denied.example.com:443 HTTP/1.1\r\nHost: denied.example.com:443\r\n\r\n",
    )
    .await;

    assert!(resp.starts_with("HTTP/1.1 403"), "resp: {resp}");
    assert!(
        resp.contains("Zeal network policy: denied.example.com:443 is not allowed"),
        "resp: {resp}"
    );
    assert_eq!(
        dialer.resolve_count(),
        0,
        "denied host must not trigger DNS"
    );
    assert_eq!(proxy.refusals(), vec!["denied.example.com:443".to_string()]);
}

#[tokio::test]
async fn ambiguous_requests_get_400() {
    let mut answers = HashMap::new();
    answers.insert(
        "example.com".to_string(),
        vec![vec!["93.184.216.34".parse().unwrap()]],
    );

    let dialer = FakeDialer::new(answers, |_addr| {
        let (client_side, mut server_side) = tokio::io::duplex(1024);
        tokio::spawn(async move {
            let mut buf = [0u8; 512];
            let _ = server_side.read(&mut buf).await;
            let _ = server_side
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                .await;
            let _ = server_side.shutdown().await;
        });
        Ok(Box::new(client_side))
    });

    let proxy = NetProxy::start_with(allow_policy(&["example.com"]), dialer).unwrap();

    // 1. Two Host headers
    let resp = send_and_read_all(
        proxy.port(),
        b"GET http://example.com/ HTTP/1.1\r\nHost: example.com\r\nHost: evil.com\r\n\r\n",
    )
    .await;
    assert!(resp.starts_with("HTTP/1.1 400"), "two hosts: {resp}");

    // 2. Content-Length with Transfer-Encoding
    let resp = send_and_read_all(
        proxy.port(),
        b"POST http://example.com/ HTTP/1.1\r\nHost: example.com\r\nContent-Length: 0\r\nTransfer-Encoding: chunked\r\n\r\n",
    )
    .await;
    assert!(resp.starts_with("HTTP/1.1 400"), "CL + TE: {resp}");

    // 3. Authority with user name
    let resp = send_and_read_all(
        proxy.port(),
        b"GET http://user@example.com/ HTTP/1.1\r\nHost: example.com\r\n\r\n",
    )
    .await;
    assert!(resp.starts_with("HTTP/1.1 400"), "userinfo: {resp}");

    // 4. Pipelined second request on one connection
    let resp = send_and_read_all(
        proxy.port(),
        b"GET http://example.com/a HTTP/1.1\r\nHost: example.com\r\n\r\n\
          GET http://example.com/b HTTP/1.1\r\nHost: example.com\r\n\r\n",
    )
    .await;
    assert!(
        resp.starts_with("HTTP/1.1 400") || resp.is_empty(),
        "pipelined second request: {resp}"
    );

    // 5. Sequential second request on one connection: connection is closed after first response.
    let mut stream = timeout(
        TEST_TIMEOUT,
        TcpStream::connect(("127.0.0.1", proxy.port())),
    )
    .await
    .unwrap()
    .unwrap();
    stream
        .write_all(b"GET http://example.com/first HTTP/1.1\r\nHost: example.com\r\n\r\n")
        .await
        .unwrap();
    let mut first = Vec::new();
    timeout(TEST_TIMEOUT, stream.read_to_end(&mut first))
        .await
        .unwrap()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&first).starts_with("HTTP/1.1 200"),
        "first response should succeed"
    );
    // Connection is already at EOF; a second request cannot get a second response.
    let _ = stream
        .write_all(b"GET http://example.com/second HTTP/1.1\r\nHost: example.com\r\n\r\n")
        .await;
    let mut second = [0u8; 32];
    let second_read = timeout(TEST_TIMEOUT, stream.read(&mut second))
        .await
        .unwrap();
    assert!(
        matches!(second_read, Ok(0) | Err(_)),
        "second request on same connection must be closed, got: {second_read:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_large_or_slow_head_is_closed() {
    let dialer = FakeDialer::new(HashMap::new(), |_addr| {
        panic!("dialer must not be called for invalid head");
    });
    let shared = Arc::new(ProxyShared::new(allow_policy(&["example.com"]), dialer));

    // Large head (> 16 KiB without \r\n\r\n)
    let (mut large_client, large_server) = tokio::io::duplex(32 * 1024);
    let large_task = tokio::spawn(serve_connection(large_server, Arc::clone(&shared)));
    let big = vec![b'A'; 20 * 1024];
    let _ = large_client.write_all(&big).await;
    let mut buf = Vec::new();
    let n = timeout(Duration::from_secs(2), large_client.read_to_end(&mut buf))
        .await
        .expect("large head should close promptly")
        .unwrap();
    assert_eq!(n, 0, "large head should be closed without a response");
    timeout(Duration::from_secs(2), large_task)
        .await
        .expect("large task should finish")
        .unwrap();

    // Slow head (> 10 s without completing \r\n\r\n)
    let (mut slow_client, slow_server) = tokio::io::duplex(1024);
    let slow_task = tokio::spawn(serve_connection(slow_server, shared));
    slow_client
        .write_all(b"GET http://example.com/ ")
        .await
        .unwrap();
    tokio::task::yield_now().await;
    tokio::time::advance(Duration::from_secs(11)).await;
    let mut slow_buf = Vec::new();
    let n = timeout(
        Duration::from_secs(2),
        slow_client.read_to_end(&mut slow_buf),
    )
    .await
    .expect("slow head should be closed after timeout")
    .unwrap();
    assert_eq!(n, 0, "slow head should be closed without a response");
    timeout(Duration::from_secs(2), slow_task)
        .await
        .expect("slow task should finish")
        .unwrap();
}

#[tokio::test]
async fn the_257th_connection_is_refused() {
    let mut answers = HashMap::new();
    answers.insert(
        "example.com".to_string(),
        vec![vec!["93.184.216.34".parse().unwrap()]],
    );

    let release = Arc::new(Notify::new());
    let release_clone = Arc::clone(&release);

    let dialer = FakeDialer::new(answers, move |_addr| {
        let (client_side, server_side) = tokio::io::duplex(256);
        let notify = Arc::clone(&release_clone);
        tokio::spawn(async move {
            notify.notified().await;
            drop(server_side);
        });
        Ok(Box::new(client_side))
    });

    let proxy = NetProxy::start_with(allow_policy(&["example.com"]), dialer).unwrap();
    let mut held = Vec::with_capacity(256);

    for _ in 0..256 {
        let mut s = timeout(
            TEST_TIMEOUT,
            TcpStream::connect(("127.0.0.1", proxy.port())),
        )
        .await
        .unwrap()
        .unwrap();
        s.write_all(b"CONNECT example.com:443 HTTP/1.1\r\nHost: example.com:443\r\n\r\n")
            .await
            .unwrap();
        let mut head = [0u8; 64];
        let n = timeout(TEST_TIMEOUT, s.read(&mut head))
            .await
            .unwrap()
            .unwrap();
        assert!(
            String::from_utf8_lossy(&head[..n]).starts_with("HTTP/1.1 200"),
            "first 256 connections should succeed"
        );
        held.push(s);
    }

    // 257th connection must be refused (closed or 503).
    let mut extra = timeout(
        TEST_TIMEOUT,
        TcpStream::connect(("127.0.0.1", proxy.port())),
    )
    .await
    .unwrap()
    .unwrap();
    let _ = extra
        .write_all(b"CONNECT example.com:443 HTTP/1.1\r\nHost: example.com:443\r\n\r\n")
        .await;
    let mut extra_buf = Vec::new();
    let read_res = timeout(TEST_TIMEOUT, extra.read_to_end(&mut extra_buf))
        .await
        .expect("257th connection must not hang");
    match read_res {
        Ok(0) | Err(_) => {}
        Ok(_) => {
            let text = String::from_utf8_lossy(&extra_buf);
            assert!(
                text.starts_with("HTTP/1.1 503"),
                "expected 503 or close for 257th connection, got: {text}"
            );
        }
    }

    release.notify_waiters();
    drop(held);
}

#[tokio::test]
async fn a_new_policy_applies_to_new_connections() {
    let mut answers = HashMap::new();
    answers.insert(
        "new.example.com".to_string(),
        vec![vec!["93.184.216.34".parse().unwrap()]],
    );

    let dialer = FakeDialer::new(answers, |_addr| {
        let (client_side, mut server_side) = tokio::io::duplex(256);
        tokio::spawn(async move {
            let _ = server_side.shutdown().await;
        });
        Ok(Box::new(client_side))
    });

    let proxy = NetProxy::start_with(allow_policy(&[]), dialer).unwrap();

    let resp1 = send_and_read_all(
        proxy.port(),
        b"CONNECT new.example.com:443 HTTP/1.1\r\nHost: new.example.com:443\r\n\r\n",
    )
    .await;
    assert!(resp1.starts_with("HTTP/1.1 403"), "before update: {resp1}");

    proxy.set_policy(allow_policy(&["new.example.com"]));

    let resp2 = send_and_read_all(
        proxy.port(),
        b"CONNECT new.example.com:443 HTTP/1.1\r\nHost: new.example.com:443\r\n\r\n",
    )
    .await;
    assert!(resp2.starts_with("HTTP/1.1 200"), "after update: {resp2}");
}

#[tokio::test]
async fn dropping_the_proxy_closes_the_port() {
    let dialer = FakeDialer::new(HashMap::new(), |_addr| Err(io::Error::other("unused")));
    let proxy = NetProxy::start_with(allow_policy(&[]), dialer).unwrap();
    let port = proxy.port();
    drop(proxy);

    // Give the runtime a tick to drop the aborted accept task if needed.
    tokio::task::yield_now().await;

    let mut closed = false;
    for _ in 0..20 {
        match TcpStream::connect(("127.0.0.1", port)).await {
            Err(_) => {
                closed = true;
                break;
            }
            Ok(mut s) => {
                let mut buf = [0u8; 8];
                if matches!(
                    timeout(Duration::from_millis(200), s.read(&mut buf)).await,
                    Ok(Ok(0)) | Ok(Err(_))
                ) {
                    closed = true;
                    break;
                }
                tokio::task::yield_now().await;
            }
        }
    }
    assert!(closed, "port {port} remained open after dropping NetProxy");
}

/// A dialer for `localhost` and `example.com` whose connections stay open and echo.
fn echo_dialer() -> Arc<FakeDialer> {
    let answers = HashMap::from([
        (
            "localhost".to_string(),
            vec![vec!["127.0.0.1".parse().unwrap()]],
        ),
        (
            "example.com".to_string(),
            vec![vec!["93.184.216.34".parse().unwrap()]],
        ),
    ]);
    FakeDialer::new(answers, |_addr| {
        let (client_side, server_side) = tokio::io::duplex(1024);
        tokio::spawn(async move {
            let (mut read, mut write) = tokio::io::split(server_side);
            let _ = tokio::io::copy(&mut read, &mut write).await;
        });
        Ok(Box::new(client_side))
    })
}

async fn open_tunnel(port: u16, authority: &str) -> TcpStream {
    let mut stream = timeout(TEST_TIMEOUT, TcpStream::connect(("127.0.0.1", port)))
        .await
        .unwrap()
        .unwrap();
    let request = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let byte = timeout(TEST_TIMEOUT, stream.read_u8())
            .await
            .unwrap()
            .unwrap();
        head.push(byte);
    }
    assert!(head.starts_with(b"HTTP/1.1 200"));
    stream
}

async fn assert_echoes(stream: &mut TcpStream) {
    stream.write_all(b"ping").await.unwrap();
    let mut reply = [0u8; 4];
    timeout(TEST_TIMEOUT, stream.read_exact(&mut reply))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&reply, b"ping");
}

#[tokio::test]
async fn closing_the_gate_ends_open_local_tunnels() {
    let mut policy = allow_policy(&[]);
    policy.default = NetDefault::Public;
    let proxy = NetProxy::start_with(policy, echo_dialer()).unwrap();
    proxy.set_loopback(true);

    let mut local = open_tunnel(proxy.port(), "localhost:3000").await;
    let mut public = open_tunnel(proxy.port(), "example.com:443").await;
    assert_echoes(&mut local).await;

    // A browser may use an open connection again for another page.
    proxy.set_loopback(false);

    let mut rest = Vec::new();
    // Closed or reset, but in any case over.
    let _ = timeout(TEST_TIMEOUT, local.read_to_end(&mut rest))
        .await
        .expect("the local tunnel is still open");
    assert!(rest.is_empty());
    assert_echoes(&mut public).await;
}

#[tokio::test]
async fn closing_the_gate_keeps_tunnels_that_do_not_need_it() {
    let mut policy = allow_policy(&["localhost:3000"]);
    policy.internal_allow = vec![4000];
    let proxy = NetProxy::start_with(policy, echo_dialer()).unwrap();
    proxy.set_loopback(true);
    let mut listed = open_tunnel(proxy.port(), "localhost:3000").await;
    let mut internal = open_tunnel(proxy.port(), "localhost:4000").await;

    proxy.set_loopback(false);

    assert_echoes(&mut listed).await;
    assert_echoes(&mut internal).await;
}

#[tokio::test]
async fn the_server_does_not_see_an_end_of_stream_before_it_answers() {
    let answers = HashMap::from([(
        "example.com".to_string(),
        vec![vec!["93.184.216.34".parse().unwrap()]],
    )]);
    // Like servers that cancel a request when its connection ends.
    let dialer = FakeDialer::new(answers, |_addr| {
        let (client_side, mut server_side) = tokio::io::duplex(4096);
        tokio::spawn(async move {
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(server_side.read_u8().await.unwrap());
            }
            let mut byte = [0u8; 1];
            let ended = timeout(Duration::from_millis(200), server_side.read(&mut byte)).await;
            let answer: &[u8] = if ended.is_ok() {
                b"HTTP/1.1 499 Cancelled\r\n\r\n"
            } else {
                b"HTTP/1.1 200 OK\r\n\r\ndone"
            };
            let _ = server_side.write_all(answer).await;
        });
        Ok(Box::new(client_side))
    });
    let proxy = NetProxy::start_with(allow_policy(&["example.com"]), dialer).unwrap();

    let response = send_and_read_all(
        proxy.port(),
        b"GET http://example.com/ HTTP/1.1\r\nHost: example.com\r\n\r\n",
    )
    .await;

    assert_eq!(response, "HTTP/1.1 200 OK\r\n\r\ndone");
}

/// The body of a chunked request, with an extension and a trailer.
const CHUNKED_BODY: &str = "5;note=x\r\nhello\r\n0A\r\n0123456789\r\n0\r\nX-Sum: 1\r\n\r\n";

/// Sends the `parts` one after the other, and returns what the server got and what the client
/// got. The server answers once `answer_after` has arrived.
async fn chunked_exchange(parts: &[&str], answer_after: &'static str) -> (String, String) {
    let received = Arc::new(Mutex::new(String::new()));
    let seen = Arc::clone(&received);
    let answers = HashMap::from([(
        "example.com".to_string(),
        vec![vec!["93.184.216.34".parse().unwrap()]],
    )]);
    let dialer = FakeDialer::new(answers, move |_addr| {
        let (client_side, mut server_side) = tokio::io::duplex(1024);
        let seen = Arc::clone(&seen);
        tokio::spawn(async move {
            let mut buf = [0u8; 512];
            let mut answered = false;
            while let Ok(n @ 1..) = server_side.read(&mut buf).await {
                let all = {
                    let mut all = seen.lock().unwrap();
                    all.push_str(std::str::from_utf8(&buf[..n]).unwrap());
                    all.clone()
                };
                if !answered && all.contains(answer_after) {
                    answered = true;
                    let _ = server_side
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                        .await;
                }
            }
        });
        Ok(Box::new(client_side))
    });
    let proxy = NetProxy::start_with(allow_policy(&["example.com"]), dialer).unwrap();
    let mut stream = TcpStream::connect(("127.0.0.1", proxy.port()))
        .await
        .unwrap();
    stream.set_nodelay(true).unwrap();
    stream
        .write_all(
            b"POST http://example.com/first HTTP/1.1\r\nHost: example.com\r\n\
              Transfer-Encoding: chunked\r\n\r\n",
        )
        .await
        .unwrap();
    let mut answer = Vec::new();
    for part in parts {
        // The proxy may have ended the connection already.
        let _ = stream.write_all(part.as_bytes()).await;
        if answer.is_empty() && received.lock().unwrap().contains(answer_after) {
            let mut buf = [0u8; 64];
            let n = timeout(TEST_TIMEOUT, stream.read(&mut buf)).await.unwrap();
            answer.extend_from_slice(&buf[..n.unwrap_or(0)]);
        }
    }
    let _ = stream.shutdown().await;
    let _ = timeout(TEST_TIMEOUT, stream.read_to_end(&mut answer))
        .await
        .expect("the connection ends");
    drop(proxy);
    let received = received.lock().unwrap().clone();
    (received, String::from_utf8_lossy(&answer).into_owned())
}

#[tokio::test]
async fn a_chunked_body_arrives_and_is_answered() {
    let bytes: Vec<String> = CHUNKED_BODY.chars().map(String::from).collect();
    let bytes: Vec<&str> = bytes.iter().map(String::as_str).collect();
    for parts in [&[CHUNKED_BODY][..], &bytes] {
        let (received, answer) = chunked_exchange(parts, "X-Sum: 1\r\n\r\n").await;
        assert!(received.ends_with(CHUNKED_BODY), "{received:?}");
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer:?}");
    }
}

/// The second request was not checked, and could name any host.
#[tokio::test]
async fn nothing_is_forwarded_after_a_chunked_body() {
    let second = "GET http://example.com/second HTTP/1.1\r\nHost: other.test\r\n\r\n";
    let joined = format!("{CHUNKED_BODY}{second}");
    for parts in [&[joined.as_str()][..], &[CHUNKED_BODY, second]] {
        let (received, _) = chunked_exchange(parts, "X-Sum: 1\r\n\r\n").await;
        assert!(received.contains("/first"), "{received:?}");
        assert!(!received.contains("/second"), "{received:?}");
    }
}

/// The server could read such a body in another way than the proxy, and find a second request.
#[tokio::test]
async fn a_chunked_body_with_odd_framing_ends_the_connection() {
    for start in [
        "5\nhello\r\n",
        "+5\r\nhello\r\n",
        " 5\r\nhello\r\n",
        "0x5\r\nhello\r\n",
        "\r\n5\r\nhello\r\n",
        "5\r\nhelloo\r\n",
        "5\r\nhello\n",
        "5;a\nb\r\nhello\r\n",
        "11112222333344445\r\nhello\r\n",
        "0\r\nX: 1\n\r\n",
    ] {
        let parts = [start, "0\r\n\r\nGET /second HTTP/1.1\r\n\r\n"];
        let (received, _) = chunked_exchange(&parts, "no answer").await;
        assert!(!received.contains("/second"), "{start:?}: {received:?}");
    }
}

#[tokio::test]
async fn odd_targets_and_encodings_get_400() {
    let proxy = NetProxy::start_with(allow_policy(&["example.com"]), echo_dialer()).unwrap();
    for request in [
        // The seventh byte is inside a character.
        "GET aaaaaa\u{e9}aa HTTP/1.1\r\n\r\n",
        "POST http://example.com/ HTTP/1.1\r\nHost: example.com\r\nTransfer-Encoding: gzip\r\n\r\n",
        "POST http://example.com/ HTTP/1.1\r\nHost: example.com\r\nTransfer-Encoding: chunked, identity\r\n\r\n",
    ] {
        let response = send_and_read_all(proxy.port(), request.as_bytes()).await;
        assert!(
            response.starts_with("HTTP/1.1 400"),
            "{request:?} got {response:?}"
        );
    }
}

#[tokio::test]
async fn a_blocked_address_is_refused_under_every_name() {
    let blocked: IpAddr = "93.184.216.34".parse().unwrap();
    let mapped: IpAddr = "::ffff:93.184.216.34".parse().unwrap();
    let names = [
        ("1572395042", blocked),
        ("0x5db8d822", blocked),
        ("alias.example.com", blocked),
        ("mapped.example.com", mapped),
    ];
    let answers = names
        .iter()
        .map(|(name, ip)| ((*name).to_string(), vec![vec![*ip]]))
        .collect();
    let dialer = FakeDialer::new(answers, |_addr| {
        panic!("dialer.connect must not be called for a blocked address");
    });
    let policy = NetPolicy {
        default: NetDefault::Public,
        allow: vec![],
        block: vec![HostPattern::from_str("93.184.216.34").unwrap()],
        internal_allow: vec![],
        internal_deny: vec![],
    };
    let proxy = NetProxy::start_with(policy, dialer.clone()).unwrap();

    for (name, _) in names {
        let request = format!("CONNECT {name}:8443 HTTP/1.1\r\nHost: {name}:8443\r\n\r\n");
        let resp = send_and_read_all(proxy.port(), request.as_bytes()).await;
        assert!(resp.starts_with("HTTP/1.1 403"), "{name}: {resp}");
    }
    assert!(dialer.connected().is_empty());
}
