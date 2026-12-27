//! Carries the connections of a sandbox to the proxy outside it.

use std::future::Future;
use std::io;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::time::timeout;

/// Longest answer head that is read from the proxy.
const MAX_ANSWER_BYTES: usize = 16 * 1024;
const ANSWER_TIMEOUT: Duration = Duration::from_secs(30);
/// Pause after a failed `accept`, for example when the process has no free handles.
const ACCEPT_RETRY: Duration = Duration::from_millis(50);

/// Copies both ways between `inside` and `upstream`, the proxy.
///
/// With `connect_to`, the relay first asks the proxy for that loopback port of the host, so
/// that the connection reaches what listens there.
pub async fn relay<A, B>(mut inside: A, mut upstream: B, connect_to: Option<u16>) -> io::Result<()>
where
    A: AsyncRead + AsyncWrite + Unpin,
    B: AsyncRead + AsyncWrite + Unpin,
{
    if let Some(port) = connect_to {
        timeout(ANSWER_TIMEOUT, open_tunnel(&mut upstream, port))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "the proxy did not answer"))??;
    }
    tokio::io::copy_bidirectional(&mut inside, &mut upstream).await?;
    Ok(())
}

async fn open_tunnel<S: AsyncRead + AsyncWrite + Unpin>(
    proxy: &mut S,
    port: u16,
) -> io::Result<()> {
    let authority = format!("127.0.0.1:{port}");
    let request = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n\r\n");
    proxy.write_all(request.as_bytes()).await?;
    proxy.flush().await?;
    // One byte at a time: what follows the head belongs to the connection.
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() >= MAX_ANSWER_BYTES {
            return Err(io::Error::other("the answer of the proxy is too long"));
        }
        head.push(proxy.read_u8().await?);
    }
    if head.starts_with(b"HTTP/1.1 200 ") {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::ConnectionRefused,
            format!("the proxy refused {authority}"),
        ))
    }
}

/// Relays every connection to `listener` over a new connection from `upstream`. Ends only
/// with the runtime.
pub async fn serve_relay<B, F, U>(listener: TcpListener, connect_to: Option<u16>, upstream: F)
where
    F: Fn() -> U,
    U: Future<Output = io::Result<B>> + Send + 'static,
    B: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    loop {
        match listener.accept().await {
            Ok((inside, _)) => {
                let upstream = upstream();
                tokio::spawn(async move {
                    // A failure closes the connection, which is what the program sees.
                    if let Ok(upstream) = upstream.await {
                        let _ = relay(inside, upstream, connect_to).await;
                    }
                });
            }
            Err(_) => tokio::time::sleep(ACCEPT_RETRY).await,
        }
    }
}
