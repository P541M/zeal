//! NUL-delimited JSON-RPC client for the Chrome DevTools Protocol (CDP) over pipes.

use crate::BrowserError;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};

/// Maximum size of a single CDP message (16 MiB). Larger messages close the client.
const MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;
/// Timeout for each CDP method call.
const CALL_TIMEOUT: Duration = Duration::from_secs(10);
/// Capacity of the inbound CDP event channel.
const EVENT_CHANNEL_CAPACITY: usize = 1024;

/// An asynchronous event emitted by Chromium over CDP.
#[derive(Debug, Clone)]
pub struct CdpEvent {
    pub session: Option<String>,
    pub method: String,
    pub params: Value,
}

type PendingMap = HashMap<u64, oneshot::Sender<Result<Value, BrowserError>>>;

struct CdpInner {
    next_id: AtomicU64,
    closed: AtomicBool,
    dropped_events: AtomicU64,
    pending: Mutex<PendingMap>,
    writer_tx: mpsc::UnboundedSender<Vec<u8>>,
}

impl CdpInner {
    fn mark_closed(&self) {
        self.closed.store(true, Ordering::Release);
        if let Ok(mut map) = self.pending.lock() {
            for (_, tx) in map.drain() {
                let _ = tx.send(Err(BrowserError::Closed));
            }
        }
    }
}

/// Cloneable handle to an active CDP pipe connection.
#[derive(Clone)]
pub struct CdpClient {
    inner: Arc<CdpInner>,
}

impl CdpClient {
    /// Starts background reader and writer tasks over `reader` and `writer`.
    pub fn start<R, W>(reader: R, writer: W) -> (Self, mpsc::Receiver<CdpEvent>)
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (writer_tx, writer_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let (event_tx, event_rx) = mpsc::channel::<CdpEvent>(EVENT_CHANNEL_CAPACITY);

        let inner = Arc::new(CdpInner {
            next_id: AtomicU64::new(1),
            closed: AtomicBool::new(false),
            dropped_events: AtomicU64::new(0),
            pending: Mutex::new(HashMap::new()),
            writer_tx,
        });

        tokio::spawn(writer_loop(writer, writer_rx, Arc::clone(&inner)));
        tokio::spawn(reader_loop(reader, event_tx, Arc::clone(&inner)));

        (Self { inner }, event_rx)
    }

    /// Sends a CDP command and waits up to 10 seconds for the matching reply.
    pub async fn call(
        &self,
        session: Option<&str>,
        method: &str,
        params: Value,
    ) -> Result<Value, BrowserError> {
        if self.is_closed() {
            return Err(BrowserError::Closed);
        }

        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        let payload = match session {
            Some(sid) => json!({
                "id": id,
                "sessionId": sid,
                "method": method,
                "params": params,
            }),
            None => json!({
                "id": id,
                "method": method,
                "params": params,
            }),
        };
        let mut bytes =
            serde_json::to_vec(&payload).map_err(|err| BrowserError::Cdp(err.to_string()))?;
        bytes.push(0);

        let (tx, rx) = oneshot::channel();
        {
            let Ok(mut map) = self.inner.pending.lock() else {
                return Err(BrowserError::Closed);
            };
            if self.is_closed() {
                return Err(BrowserError::Closed);
            }
            map.insert(id, tx);
        }

        if self.inner.writer_tx.send(bytes).is_err() {
            if let Ok(mut map) = self.inner.pending.lock() {
                map.remove(&id);
            }
            self.inner.mark_closed();
            return Err(BrowserError::Closed);
        }

        match tokio::time::timeout(CALL_TIMEOUT, rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(BrowserError::Closed),
            Err(_) => {
                if let Ok(mut map) = self.inner.pending.lock() {
                    map.remove(&id);
                }
                Err(BrowserError::Timeout)
            }
        }
    }

    /// Returns `true` if the underlying CDP connection has closed.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.inner.closed.load(Ordering::Acquire)
    }

    /// Number of droppable high-volume events dropped due to a full event channel.
    #[must_use]
    pub fn dropped_events(&self) -> u64 {
        self.inner.dropped_events.load(Ordering::Relaxed)
    }
}

async fn writer_loop<W>(
    mut writer: W,
    mut rx: mpsc::UnboundedReceiver<Vec<u8>>,
    inner: Arc<CdpInner>,
) where
    W: AsyncWrite + Unpin + Send + 'static,
{
    while let Some(frame) = rx.recv().await {
        if writer.write_all(&frame).await.is_err() || writer.flush().await.is_err() {
            inner.mark_closed();
            return;
        }
    }
    inner.mark_closed();
}

async fn reader_loop<R>(reader: R, event_tx: mpsc::Sender<CdpEvent>, inner: Arc<CdpInner>)
where
    R: AsyncRead + Unpin + Send + 'static,
{
    let mut buf_reader = BufReader::new(reader);
    let mut frame = Vec::new();

    loop {
        frame.clear();
        match read_nul_frame(&mut buf_reader, &mut frame, MAX_MESSAGE_BYTES).await {
            Ok(true) => {}
            Ok(false) | Err(()) => {
                inner.mark_closed();
                return;
            }
        }

        if frame.is_empty() {
            continue;
        }

        let Ok(value) = serde_json::from_slice::<Value>(&frame) else {
            inner.mark_closed();
            return;
        };

        if let Some(id) = value.get("id").and_then(Value::as_u64) {
            let reply = if let Some(err) = value.get("error") {
                let code = err.get("code").and_then(Value::as_i64);
                let message = err
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown CDP error");
                let text = match code {
                    Some(c) => format!("{message} (code {c})"),
                    None => message.to_string(),
                };
                Err(BrowserError::Cdp(text))
            } else {
                Ok(value.get("result").cloned().unwrap_or(Value::Null))
            };

            let sender = inner
                .pending
                .lock()
                .ok()
                .and_then(|mut map| map.remove(&id));
            if let Some(tx) = sender {
                let _ = tx.send(reply);
            }
        } else if let Some(method) = value.get("method").and_then(Value::as_str) {
            let event = CdpEvent {
                session: value
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .map(String::from),
                method: method.to_string(),
                params: value.get("params").cloned().unwrap_or(Value::Null),
            };
            if is_droppable_event(&event.method) {
                if let Err(mpsc::error::TrySendError::Full(_)) = event_tx.try_send(event) {
                    inner.dropped_events.fetch_add(1, Ordering::Relaxed);
                }
            } else {
                let _ = event_tx.send(event).await;
            }
        }
    }
}

fn is_droppable_event(method: &str) -> bool {
    matches!(method, "Page.screencastFrame" | "Runtime.consoleAPICalled")
}

/// Reads bytes up to the next NUL (`0x00`) terminator, strictly bounded by `max_bytes`.
///
/// Returns `Ok(true)` if a frame was read, `Ok(false)` on clean EOF, or `Err(())`
/// on I/O error or oversized frame.
async fn read_nul_frame<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
    out: &mut Vec<u8>,
    max_bytes: usize,
) -> Result<bool, ()> {
    loop {
        let available = reader.fill_buf().await.map_err(|_| ())?;
        if available.is_empty() {
            return if out.is_empty() { Ok(false) } else { Err(()) };
        }
        if let Some(pos) = available.iter().position(|&b| b == 0) {
            if out.len().saturating_add(pos) > max_bytes {
                return Err(());
            }
            out.extend_from_slice(&available[..pos]);
            reader.consume(pos + 1);
            return Ok(true);
        }
        let len = available.len();
        if out.len().saturating_add(len) > max_bytes {
            return Err(());
        }
        out.extend_from_slice(available);
        reader.consume(len);
    }
}
