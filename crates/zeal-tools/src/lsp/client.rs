//! Asynchronous LSP client speaking over any AsyncRead / AsyncWrite pair.

use crate::lsp::diagnostics::{ProblemTracker, path_key, strip_verbatim_prefix};
use crate::lsp::wire::{read_message, write_message};
use crate::lsp::{LspReport, LspStatus, Problem, Severity};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, BufReader};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tracing::debug;
use url::Url;

const QUIET_WINDOW: Duration = Duration::from_millis(150);
const INITIALIZE_ID: i64 = 1;
const SHUTDOWN_ID: i64 = 2;

/// Configuration for a single [`LspClient`] connection.
pub(crate) struct ClientSetup {
    pub server: String,
    pub language_id: String,
    pub root: PathBuf,
    pub options: Value,
    pub accept: Arc<dyn Fn(&Path) -> bool + Send + Sync>,
}

struct DocState {
    uri: String,
    text: String,
    version: i64,
    sent_open: bool,
    pending_save: bool,
    first_edit_version: Option<i64>,
    confirmed: bool,
}

struct SharedState {
    initialized: bool,
    initialized_at: Option<Instant>,
    closed: bool,
    close_reason: Option<String>,
    any_edit_happened: bool,
    last_publish_at: Option<Instant>,
    docs: HashMap<String, DocState>,
    tracker: ProblemTracker,
}

impl SharedState {
    fn new() -> Self {
        Self {
            initialized: false,
            initialized_at: None,
            closed: false,
            close_reason: None,
            any_edit_happened: false,
            last_publish_at: None,
            docs: HashMap::new(),
            tracker: ProblemTracker::default(),
        }
    }
}

/// Asynchronous client managing one LSP server connection.
///
/// One background task owns the writer and one owns the reader; public methods
/// never hold a lock across an `.await` and never block on server I/O.
pub(crate) struct LspClient {
    server: String,
    language_id: String,
    state: Arc<Mutex<SharedState>>,
    tx: mpsc::UnboundedSender<Value>,
    watch_rx: watch::Receiver<u64>,
    reader_task: JoinHandle<()>,
    writer_task: JoinHandle<()>,
}

impl LspClient {
    /// Starts the reader and writer tasks and queues the `initialize` handshake.
    pub(crate) fn start<R, W>(reader: R, writer: W, setup: ClientSetup) -> Self
    where
        R: AsyncRead + Send + Unpin + 'static,
        W: AsyncWrite + Send + Unpin + 'static,
    {
        let (tx, mut rx) = mpsc::unbounded_channel::<Value>();
        let (watch_tx, watch_rx) = watch::channel(0u64);
        let state = Arc::new(Mutex::new(SharedState::new()));

        let root_uri = path_to_file_uri(&setup.root).unwrap_or_else(|| "file:///".to_string());
        let root_name = setup
            .root
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("workspace")
            .to_string();

        let init_msg = json!({
            "jsonrpc": "2.0",
            "id": INITIALIZE_ID,
            "method": "initialize",
            "params": {
                "processId": std::process::id(),
                "rootUri": root_uri,
                "workspaceFolders": [
                    { "uri": root_uri, "name": root_name }
                ],
                "initializationOptions": setup.options,
                "capabilities": {
                    "textDocument": {
                        "synchronization": {
                            "dynamicRegistration": false,
                            "didSave": true
                        },
                        "publishDiagnostics": {
                            "versionSupport": true
                        }
                    },
                    "workspace": {
                        "configuration": false,
                        "didChangeWatchedFiles": {
                            "dynamicRegistration": false
                        }
                    }
                }
            }
        });
        let _ = tx.send(init_msg);

        let writer_state = Arc::clone(&state);
        let writer_watch = watch_tx.clone();
        let writer_task = tokio::spawn(async move {
            let mut writer = writer;
            while let Some(msg) = rx.recv().await {
                if let Err(err) = write_message(&mut writer, &msg).await {
                    mark_closed(&writer_state, &writer_watch, format!("write failed: {err}"));
                    break;
                }
            }
        });

        let reader_state = Arc::clone(&state);
        let reader_tx = tx.clone();
        let reader_watch = watch_tx;
        let language_id = setup.language_id.clone();
        let accept = setup.accept;
        let reader_task = tokio::spawn(async move {
            let mut buf_reader = BufReader::new(reader);
            loop {
                match read_message(&mut buf_reader).await {
                    Ok(Some(msg)) => {
                        handle_incoming(
                            msg,
                            &reader_state,
                            &reader_tx,
                            &reader_watch,
                            &language_id,
                            &accept,
                        );
                    }
                    Ok(None) => {
                        mark_closed(
                            &reader_state,
                            &reader_watch,
                            "language server closed connection".to_string(),
                        );
                        break;
                    }
                    Err(err) => {
                        mark_closed(
                            &reader_state,
                            &reader_watch,
                            format!("language server protocol error: {err}"),
                        );
                        break;
                    }
                }
            }
        });

        Self {
            server: setup.server,
            language_id: setup.language_id,
            state,
            tx,
            watch_rx,
            reader_task,
            writer_task,
        }
    }

    /// Queues document text for `path`. Before `initialize` completes, the text
    /// is only kept in memory and flushed once the handshake finishes.
    pub(crate) fn sync(&self, path: &Path, text: String, saved: bool) {
        let Some(uri) = path_to_file_uri(path) else {
            return;
        };
        let key = path_key(path);
        let mut to_send: Vec<Value> = Vec::new();

        {
            let Ok(mut guard) = self.state.lock() else {
                return;
            };
            if guard.closed {
                return;
            }
            if saved {
                guard.any_edit_happened = true;
            }

            let initialized = guard.initialized;
            let entry = guard.docs.entry(key).or_insert_with(|| DocState {
                uri: uri.clone(),
                text: String::new(),
                version: 0,
                sent_open: false,
                pending_save: false,
                first_edit_version: None,
                confirmed: false,
            });

            entry.text = text.clone();

            if !initialized {
                if saved {
                    entry.pending_save = true;
                    if entry.first_edit_version.is_none() {
                        entry.first_edit_version = Some(1);
                    }
                }
                entry.confirmed = false;
                return;
            }

            if !entry.sent_open {
                entry.version = 1;
                entry.sent_open = true;
                entry.pending_save = false;
                entry.confirmed = false;
                if saved && entry.first_edit_version.is_none() {
                    entry.first_edit_version = Some(entry.version);
                }
                to_send.push(did_open_msg(
                    &entry.uri,
                    &self.language_id,
                    entry.version,
                    &text,
                ));
            } else {
                entry.version += 1;
                entry.confirmed = false;
                if saved && entry.first_edit_version.is_none() {
                    entry.first_edit_version = Some(entry.version);
                }
                to_send.push(did_change_msg(&entry.uri, entry.version, &text));
            }

            if saved {
                to_send.push(did_save_msg(&entry.uri, &text));
            }
        }

        for msg in to_send {
            let _ = self.tx.send(msg);
        }
    }

    /// Sends `textDocument/didClose` for `path` if currently open and removes it
    /// from tracked open documents.
    #[allow(dead_code)]
    pub(crate) fn close(&self, path: &Path) {
        let key = path_key(path);
        let close_uri = {
            let Ok(mut guard) = self.state.lock() else {
                return;
            };
            guard
                .docs
                .remove(&key)
                .filter(|doc| doc.sent_open)
                .map(|doc| doc.uri)
        };
        if let Some(uri) = close_uri {
            let _ = self.tx.send(json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didClose",
                "params": { "textDocument": { "uri": uri } }
            }));
        }
    }

    /// Waits up to `wait` for diagnostics confirming the latest sent version of
    /// `path`, plus a 150 ms quiet window for multi-stage publications.
    pub(crate) async fn check(&self, path: &Path, wait: Duration) -> LspReport {
        let key = path_key(path);
        let deadline = Instant::now() + wait;
        let mut rx = self.watch_rx.clone();

        let (confirmed, closed_reason) = loop {
            let (is_closed, close_reason, is_confirmed, last_publish) = {
                match self.state.lock() {
                    Ok(guard) => {
                        let conf = guard.docs.get(&key).is_some_and(|d| d.confirmed);
                        (
                            guard.closed,
                            guard.close_reason.clone(),
                            conf,
                            guard.last_publish_at,
                        )
                    }
                    Err(_) => (
                        true,
                        Some("LSP client state lock poisoned".to_string()),
                        false,
                        None,
                    ),
                }
            };

            if is_closed {
                break (
                    is_confirmed,
                    Some(close_reason.unwrap_or_else(|| "language server stopped".to_string())),
                );
            }

            let now = Instant::now();
            if is_confirmed {
                let quiet_target = last_publish.map_or(now, |t| t + QUIET_WINDOW).min(deadline);
                if now >= quiet_target {
                    break (true, None);
                }
                tokio::select! {
                    _ = tokio::time::sleep_until(quiet_target) => {}
                    changed = rx.changed() => {
                        if changed.is_err() {
                            break (true, None);
                        }
                    }
                }
            } else {
                if now >= deadline {
                    break (false, None);
                }
                tokio::select! {
                    _ = tokio::time::sleep_until(deadline) => {}
                    changed = rx.changed() => {
                        if changed.is_err() {
                            break (false, Some("language server stopped".to_string()));
                        }
                    }
                }
            }
        };

        let Ok(mut guard) = self.state.lock() else {
            return LspReport {
                server: self.server.clone(),
                status: LspStatus::Unavailable("LSP client state lock poisoned".to_string()),
                new: Vec::new(),
                compared: false,
            };
        };

        let compared = guard.tracker.has_baseline(path);
        let new = guard
            .tracker
            .take_new(Some(path), Severity::Warning, confirmed);
        let status = if let Some(reason) = closed_reason {
            if confirmed {
                LspStatus::Confirmed
            } else {
                LspStatus::Unavailable(reason)
            }
        } else if confirmed {
            LspStatus::Confirmed
        } else {
            LspStatus::NoResultYet
        };

        LspReport {
            server: self.server.clone(),
            status,
            new,
            compared,
        }
    }

    /// Waits up to `wait` for all edited documents to confirm and settle, then
    /// returns any newly introduced errors that have not yet been reported.
    #[allow(dead_code)]
    pub(crate) async fn unreported_errors(&self, wait: Duration) -> Option<LspReport> {
        let deadline = Instant::now() + wait;
        let mut rx = self.watch_rx.clone();

        let all_confirmed = loop {
            let (is_closed, all_conf, last_publish) = match self.state.lock() {
                Ok(guard) => {
                    let all_conf = guard
                        .docs
                        .values()
                        .filter(|d| d.first_edit_version.is_some())
                        .all(|d| d.confirmed);
                    (guard.closed, all_conf, guard.last_publish_at)
                }
                Err(_) => return None,
            };

            if is_closed {
                break all_conf;
            }

            let now = Instant::now();
            if all_conf {
                let quiet_target = last_publish.map_or(now, |t| t + QUIET_WINDOW).min(deadline);
                if now >= quiet_target {
                    break true;
                }
                tokio::select! {
                    _ = tokio::time::sleep_until(quiet_target) => {}
                    changed = rx.changed() => {
                        if changed.is_err() {
                            break true;
                        }
                    }
                }
            } else {
                if now >= deadline {
                    break false;
                }
                tokio::select! {
                    _ = tokio::time::sleep_until(deadline) => {}
                    changed = rx.changed() => {
                        if changed.is_err() {
                            break false;
                        }
                    }
                }
            }
        };

        let Ok(mut guard) = self.state.lock() else {
            return None;
        };
        let new = guard.tracker.take_new(None, Severity::Error, all_confirmed);
        if new.is_empty() {
            return None;
        }
        let status = if all_confirmed {
            LspStatus::Confirmed
        } else {
            LspStatus::NoResultYet
        };
        Some(LspReport {
            server: self.server.clone(),
            status,
            new,
            compared: true,
        })
    }

    /// Returns `true` if the underlying connection has closed.
    #[allow(dead_code)]
    pub(crate) fn is_closed(&self) -> bool {
        self.state.lock().map_or(true, |g| g.closed)
    }

    /// Returns when `initialize` completed, if it has.
    #[allow(dead_code)]
    pub(crate) fn initialized_at(&self) -> Option<Instant> {
        self.state.lock().ok().and_then(|g| g.initialized_at)
    }

    /// Sends `shutdown` and `exit` to request a clean server stop.
    #[allow(dead_code)]
    pub(crate) fn send_shutdown(&self) {
        let _ = self.tx.send(json!({
            "jsonrpc": "2.0",
            "id": SHUTDOWN_ID,
            "method": "shutdown",
            "params": null
        }));
        let _ = self.tx.send(json!({
            "jsonrpc": "2.0",
            "method": "exit"
        }));
    }
}

impl Drop for LspClient {
    fn drop(&mut self) {
        self.reader_task.abort();
        self.writer_task.abort();
    }
}

fn mark_closed(state: &Arc<Mutex<SharedState>>, watch_tx: &watch::Sender<u64>, reason: String) {
    if let Ok(mut guard) = state.lock() {
        if !guard.closed {
            guard.closed = true;
            guard.close_reason = Some(reason);
        }
    }
    notify_watch(watch_tx);
}

fn notify_watch(watch_tx: &watch::Sender<u64>) {
    let next = watch_tx.borrow().wrapping_add(1);
    let _ = watch_tx.send(next);
}

fn handle_incoming(
    msg: Value,
    state: &Arc<Mutex<SharedState>>,
    tx: &mpsc::UnboundedSender<Value>,
    watch_tx: &watch::Sender<u64>,
    language_id: &str,
    accept: &Arc<dyn Fn(&Path) -> bool + Send + Sync>,
) {
    let has_method = msg.get("method").and_then(Value::as_str);
    let has_id = msg.get("id").filter(|v| !v.is_null());

    // 1. Server-to-client request (both id and method).
    if let (Some(id), Some(method)) = (has_id, has_method) {
        let reply = match method {
            "workspace/configuration" => {
                let count = msg
                    .get("params")
                    .and_then(|p| p.get("items"))
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": vec![Value::Null; count]
                })
            }
            "client/registerCapability" | "window/workDoneProgress/create" => {
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": null
                })
            }
            "workspace/applyEdit" => {
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": { "applied": false }
                })
            }
            _ => {
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": {
                        "code": -32601,
                        "message": format!("method not found: {method}")
                    }
                })
            }
        };
        let _ = tx.send(reply);
        return;
    }

    // 2. Response to our `initialize` request.
    if let Some(id) = has_id
        && has_method.is_none()
    {
        if id.as_i64() == Some(INITIALIZE_ID) {
            let mut flush_msgs = Vec::new();
            flush_msgs.push(json!({
                "jsonrpc": "2.0",
                "method": "initialized",
                "params": {}
            }));
            if let Ok(mut guard) = state.lock() {
                guard.initialized = true;
                guard.initialized_at = Some(Instant::now());
                for doc in guard.docs.values_mut() {
                    if !doc.sent_open {
                        doc.version = 1;
                        doc.sent_open = true;
                        flush_msgs.push(did_open_msg(
                            &doc.uri,
                            language_id,
                            doc.version,
                            &doc.text,
                        ));
                        if doc.pending_save {
                            doc.pending_save = false;
                            flush_msgs.push(did_save_msg(&doc.uri, &doc.text));
                        }
                    }
                }
            }
            for m in flush_msgs {
                let _ = tx.send(m);
            }
            notify_watch(watch_tx);
        }
        return;
    }

    // 3. Server-to-client notification.
    if let Some("textDocument/publishDiagnostics") = has_method {
        handle_publish_diagnostics(&msg, state, watch_tx, accept);
    }
}

fn handle_publish_diagnostics(
    msg: &Value,
    state: &Arc<Mutex<SharedState>>,
    watch_tx: &watch::Sender<u64>,
    accept: &Arc<dyn Fn(&Path) -> bool + Send + Sync>,
) {
    let Some(params) = msg.get("params") else {
        return;
    };
    let Some(uri) = params.get("uri").and_then(Value::as_str) else {
        return;
    };
    let Some(path) = uri_to_file_path(uri) else {
        debug!("ignoring publishDiagnostics with non-file URI: {uri}");
        return;
    };
    if !accept(&path) {
        return;
    }

    let version = params.get("version").and_then(Value::as_i64);
    let mut problems = Vec::new();
    if let Some(diags) = params.get("diagnostics").and_then(Value::as_array) {
        for diag in diags {
            let severity = match diag.get("severity").and_then(Value::as_u64) {
                Some(1) => Severity::Error,
                Some(2) => Severity::Warning,
                _ => continue,
            };
            let start = diag.get("range").and_then(|r| r.get("start"));
            let line = start
                .and_then(|s| s.get("line"))
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .map_or(1, |v| v.saturating_add(1));
            let column = start
                .and_then(|s| s.get("character"))
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .map_or(1, |v| v.saturating_add(1));
            let code = match diag.get("code") {
                Some(Value::String(s)) => Some(s.clone()),
                Some(Value::Number(n)) => Some(n.to_string()),
                _ => None,
            };
            let message = diag
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();

            problems.push(Problem {
                path: path.clone(),
                line,
                column,
                severity,
                code,
                message,
            });
        }
    }

    let key = path_key(&path);
    let now = Instant::now();
    if let Ok(mut guard) = state.lock() {
        let any_edit = guard.any_edit_happened;
        if let Some(doc) = guard.docs.get_mut(&key) {
            match version {
                Some(v) if v < doc.version => {
                    // If this publish is for a pre-edit version, record it as baseline,
                    // but never confirm the newer version.
                    if doc.first_edit_version.is_some_and(|fev| v < fev) {
                        guard.tracker.publish(path, problems, true);
                    }
                    return;
                }
                Some(v) if v == doc.version => {
                    let before_first_edit = doc.first_edit_version.is_none();
                    doc.confirmed = true;
                    guard.last_publish_at = Some(now);
                    guard.tracker.publish(path, problems, before_first_edit);
                }
                Some(_) => {
                    // Future version (unusual); treat as current without confirming stale state.
                    let before_first_edit = doc.first_edit_version.is_none();
                    guard.last_publish_at = Some(now);
                    guard.tracker.publish(path, problems, before_first_edit);
                }
                None => {
                    let before_first_edit = doc.first_edit_version.is_none();
                    if doc.sent_open {
                        doc.confirmed = true;
                    }
                    guard.last_publish_at = Some(now);
                    guard.tracker.publish(path, problems, before_first_edit);
                }
            }
        } else {
            guard.last_publish_at = Some(now);
            guard.tracker.publish(path, problems, !any_edit);
        }
    }
    notify_watch(watch_tx);
}

fn did_open_msg(uri: &str, language_id: &str, version: i64, text: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "textDocument/didOpen",
        "params": {
            "textDocument": {
                "uri": uri,
                "languageId": language_id,
                "version": version,
                "text": text
            }
        }
    })
}

fn did_change_msg(uri: &str, version: i64, text: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "textDocument/didChange",
        "params": {
            "textDocument": {
                "uri": uri,
                "version": version
            },
            "contentChanges": [
                { "text": text }
            ]
        }
    })
}

fn did_save_msg(uri: &str, text: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "textDocument/didSave",
        "params": {
            "textDocument": {
                "uri": uri
            },
            "text": text
        }
    })
}

pub(crate) fn path_to_file_uri(path: &Path) -> Option<String> {
    let clean = strip_verbatim_prefix(path);
    Url::from_file_path(&clean).ok().map(Into::into)
}

fn uri_to_file_path(uri: &str) -> Option<PathBuf> {
    Url::parse(uri).ok()?.to_file_path().ok()
}

#[cfg(test)]
mod tests {
    use super::{ClientSetup, LspClient};
    use crate::lsp::wire::{read_message, write_message};
    use crate::lsp::{LspStatus, Severity};
    use serde_json::{Value, json};
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::io::BufReader;

    fn test_setup(root: PathBuf) -> ClientSetup {
        ClientSetup {
            server: "rust".to_string(),
            language_id: "rust".to_string(),
            root,
            options: json!({}),
            accept: Arc::new(|_| true),
        }
    }

    fn file_uri(path: &Path) -> String {
        url::Url::from_file_path(path)
            .expect("file url")
            .to_string()
    }

    async fn read_next(reader: &mut BufReader<tokio::io::DuplexStream>) -> Value {
        tokio::time::timeout(Duration::from_secs(5), read_message(reader))
            .await
            .expect("peer read timeout")
            .expect("peer read ok")
            .expect("peer got message")
    }

    async fn send_msg(writer: &mut tokio::io::DuplexStream, msg: &Value) {
        tokio::time::timeout(Duration::from_secs(5), write_message(writer, msg))
            .await
            .expect("peer write timeout")
            .expect("peer write ok");
    }

    async fn handshake(
        reader: &mut BufReader<tokio::io::DuplexStream>,
        writer: &mut tokio::io::DuplexStream,
    ) {
        let init = read_next(reader).await;
        assert_eq!(init["method"], "initialize");
        let id = init["id"].clone();
        send_msg(
            writer,
            &json!({"jsonrpc": "2.0", "id": id, "result": {"capabilities": {}}}),
        )
        .await;
        let initialized = read_next(reader).await;
        assert_eq!(initialized["method"], "initialized");
    }

    fn diag_notification(uri: &str, version: Option<i64>, diags: Value) -> Value {
        let mut params = json!({
            "uri": uri,
            "diagnostics": diags,
        });
        if let Some(v) = version {
            params["version"] = json!(v);
        }
        json!({
            "jsonrpc": "2.0",
            "method": "textDocument/publishDiagnostics",
            "params": params,
        })
    }

    fn err_diag(line: u32, code: &str, msg: &str) -> Value {
        json!({
            "range": {
                "start": {"line": line, "character": 0},
                "end": {"line": line, "character": 5}
            },
            "severity": 1,
            "code": code,
            "message": msg
        })
    }

    #[tokio::test(start_paused = true)]
    async fn check_reports_only_problems_introduced_by_the_edit() {
        let (client_read, mut server_write) = tokio::io::duplex(16_384);
        let (server_read, client_write) = tokio::io::duplex(16_384);

        let root = std::env::temp_dir().join("zeal-lsp-test-1");
        let file = root.join("src").join("lib.rs");
        let uri = file_uri(&file);

        let client = LspClient::start(client_read, client_write, test_setup(root));
        let mut sread = BufReader::new(server_read);

        let peer = tokio::spawn(async move {
            handshake(&mut sread, &mut server_write).await;
            let open = read_next(&mut sread).await;
            assert_eq!(open["method"], "textDocument/didOpen");
            send_msg(
                &mut server_write,
                &diag_notification(&uri, Some(1), json!([err_diag(0, "E0001", "old error")])),
            )
            .await;

            let change = read_next(&mut sread).await;
            assert_eq!(change["method"], "textDocument/didChange");
            let save = read_next(&mut sread).await;
            assert_eq!(save["method"], "textDocument/didSave");

            send_msg(
                &mut server_write,
                &diag_notification(
                    &uri,
                    Some(2),
                    json!([
                        err_diag(0, "E0001", "old error"),
                        err_diag(4, "E0308", "mismatched types")
                    ]),
                ),
            )
            .await;
            (sread, server_write)
        });

        client.sync(&file, "fn main() {}".into(), false);
        // Allow baseline publish to arrive before the edit.
        tokio::time::sleep(Duration::from_millis(20)).await;

        client.sync(&file, "fn main() { let x: u32 = \"a\"; }".into(), true);
        let report = client.check(&file, Duration::from_millis(800)).await;
        assert_eq!(report.status, LspStatus::Confirmed);
        assert!(report.compared);
        assert_eq!(report.new.len(), 1);
        assert_eq!(report.new[0].severity, Severity::Error);
        assert_eq!(report.new[0].code.as_deref(), Some("E0308"));
        assert_eq!(report.new[0].message, "mismatched types");

        let _ = peer.await.expect("peer join");
    }

    #[tokio::test(start_paused = true)]
    async fn check_waits_for_the_second_stage() {
        let (client_read, mut server_write) = tokio::io::duplex(16_384);
        let (server_read, client_write) = tokio::io::duplex(16_384);

        let root = std::env::temp_dir().join("zeal-lsp-test-2");
        let file = root.join("src").join("lib.rs");
        let uri = file_uri(&file);

        let client = LspClient::start(client_read, client_write, test_setup(root));
        let mut sread = BufReader::new(server_read);

        let peer = tokio::spawn(async move {
            handshake(&mut sread, &mut server_write).await;
            let _open = read_next(&mut sread).await;
            send_msg(
                &mut server_write,
                &diag_notification(&uri, Some(1), json!([])),
            )
            .await;

            let _change = read_next(&mut sread).await;
            let _save = read_next(&mut sread).await;

            // Stage 1: empty publish for version 2.
            send_msg(
                &mut server_write,
                &diag_notification(&uri, Some(2), json!([])),
            )
            .await;
            // Stage 2: 50 ms later, error arrives for version 2.
            tokio::time::sleep(Duration::from_millis(50)).await;
            send_msg(
                &mut server_write,
                &diag_notification(&uri, Some(2), json!([err_diag(1, "E0308", "stage 2")])),
            )
            .await;
            (sread, server_write)
        });

        client.sync(&file, "fn main() {}".into(), false);
        tokio::time::sleep(Duration::from_millis(20)).await;

        client.sync(&file, "fn main() { broken }".into(), true);
        let report = client.check(&file, Duration::from_millis(800)).await;
        assert_eq!(report.status, LspStatus::Confirmed);
        assert_eq!(report.new.len(), 1);
        assert_eq!(report.new[0].message, "stage 2");

        let _ = peer.await.expect("peer join");
    }

    #[tokio::test(start_paused = true)]
    async fn check_ends_when_the_server_is_silent() {
        let (client_read, mut server_write) = tokio::io::duplex(16_384);
        let (server_read, client_write) = tokio::io::duplex(16_384);

        let root = std::env::temp_dir().join("zeal-lsp-test-3");
        let file = root.join("src").join("lib.rs");

        let client = LspClient::start(client_read, client_write, test_setup(root));
        let mut sread = BufReader::new(server_read);

        let peer = tokio::spawn(async move {
            handshake(&mut sread, &mut server_write).await;
            let _open = read_next(&mut sread).await;
            let _save = read_next(&mut sread).await;
            // Stay open and silent.
            tokio::time::sleep(Duration::from_secs(10)).await;
            (sread, server_write)
        });

        let wait = Duration::from_millis(800);
        client.sync(&file, "fn main() {}".into(), true);
        let start = tokio::time::Instant::now();
        let report = client.check(&file, wait).await;
        let elapsed = start.elapsed();

        assert_eq!(report.status, LspStatus::NoResultYet);
        assert_eq!(elapsed, wait);
        peer.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn stale_version_is_not_a_confirmation() {
        let (client_read, mut server_write) = tokio::io::duplex(16_384);
        let (server_read, client_write) = tokio::io::duplex(16_384);

        let root = std::env::temp_dir().join("zeal-lsp-test-4");
        let file = root.join("src").join("lib.rs");
        let uri = file_uri(&file);

        let client = LspClient::start(client_read, client_write, test_setup(root));
        let mut sread = BufReader::new(server_read);

        let peer = tokio::spawn(async move {
            handshake(&mut sread, &mut server_write).await;
            let _open = read_next(&mut sread).await;
            let _change = read_next(&mut sread).await;
            let _save = read_next(&mut sread).await;
            // Publish version 1 after version 2 was sent.
            send_msg(
                &mut server_write,
                &diag_notification(&uri, Some(1), json!([])),
            )
            .await;
            tokio::time::sleep(Duration::from_secs(10)).await;
            (sread, server_write)
        });

        client.sync(&file, "v1".into(), false);
        tokio::time::sleep(Duration::from_millis(10)).await;
        client.sync(&file, "v2".into(), true);

        let report = client.check(&file, Duration::from_millis(500)).await;
        assert_eq!(report.status, LspStatus::NoResultYet);
        peer.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn server_requests_are_answered() {
        let (client_read, mut server_write) = tokio::io::duplex(16_384);
        let (server_read, client_write) = tokio::io::duplex(16_384);

        let root = std::env::temp_dir().join("zeal-lsp-test-5");
        let _client = LspClient::start(client_read, client_write, test_setup(root));
        let mut sread = BufReader::new(server_read);

        handshake(&mut sread, &mut server_write).await;

        send_msg(
            &mut server_write,
            &json!({
                "jsonrpc": "2.0",
                "id": 42,
                "method": "workspace/configuration",
                "params": {"items": [{"section": "a"}, {"section": "b"}]}
            }),
        )
        .await;
        let resp1 = read_next(&mut sread).await;
        assert_eq!(resp1["id"], 42);
        assert_eq!(resp1["result"], json!([null, null]));

        send_msg(
            &mut server_write,
            &json!({
                "jsonrpc": "2.0",
                "id": 43,
                "method": "custom/unknown",
                "params": {}
            }),
        )
        .await;
        let resp2 = read_next(&mut sread).await;
        assert_eq!(resp2["id"], 43);
        assert_eq!(resp2["error"]["code"], -32601);
    }

    #[tokio::test(start_paused = true)]
    async fn closed_connection_ends_a_pending_check() {
        let (client_read, mut server_write) = tokio::io::duplex(16_384);
        let (server_read, client_write) = tokio::io::duplex(16_384);

        let root = std::env::temp_dir().join("zeal-lsp-test-6");
        let file = root.join("src").join("lib.rs");

        let client = LspClient::start(client_read, client_write, test_setup(root));
        let mut sread = BufReader::new(server_read);

        let peer = tokio::spawn(async move {
            handshake(&mut sread, &mut server_write).await;
            let _open = read_next(&mut sread).await;
            let _save = read_next(&mut sread).await;
            tokio::time::sleep(Duration::from_millis(50)).await;
            drop(server_write);
            drop(sread);
        });

        client.sync(&file, "fn main() {}".into(), true);
        let start = tokio::time::Instant::now();
        let report = client.check(&file, Duration::from_secs(5)).await;
        assert!(
            matches!(report.status, LspStatus::Unavailable(_)),
            "expected Unavailable, got {:?}",
            report.status
        );
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "should end promptly without waiting full timeout: {:?}",
            start.elapsed()
        );
        peer.await.expect("peer join");
    }

    #[cfg(windows)]
    #[tokio::test(start_paused = true)]
    async fn encoded_windows_uri_matches_the_opened_file() {
        let (client_read, mut server_write) = tokio::io::duplex(16_384);
        let (server_read, client_write) = tokio::io::duplex(16_384);

        let root = PathBuf::from(r"C:\Temp\ZealWs");
        let file = root.join("src").join("lib.rs");

        let client = LspClient::start(client_read, client_write, test_setup(root));
        let mut sread = BufReader::new(server_read);

        let peer = tokio::spawn(async move {
            handshake(&mut sread, &mut server_write).await;
            let _open = read_next(&mut sread).await;
            let _save = read_next(&mut sread).await;
            // Percent-encoded drive colon and different letter case.
            send_msg(
                &mut server_write,
                &diag_notification(
                    "file:///c%3A/temp/zealws/src/lib.rs",
                    Some(1),
                    json!([err_diag(2, "E0308", "case match")]),
                ),
            )
            .await;
            (sread, server_write)
        });

        client.sync(&file, "broken".into(), true);
        let report = client.check(&file, Duration::from_millis(800)).await;
        assert_eq!(report.status, LspStatus::Confirmed);
        assert_eq!(report.new.len(), 1);
        assert_eq!(report.new[0].message, "case match");
        let _ = peer.await.expect("peer join");
    }
}
