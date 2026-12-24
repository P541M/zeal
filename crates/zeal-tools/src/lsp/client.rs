//! Asynchronous LSP client speaking over any AsyncRead / AsyncWrite pair.

use crate::lsp::diagnostics::{ProblemTracker, path_key, strip_verbatim_prefix};
use crate::lsp::wire::{read_message, write_message};
use crate::lsp::{LspReport, LspStatus, Problem, Severity};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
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
/// Delay before a request that the server cancelled is sent again, and how often.
const RETRY_DELAY: Duration = Duration::from_millis(200);
const MAX_RETRIES: u32 = 100;
/// LSP error codes for requests outdated by a change in the server.
const CONTENT_MODIFIED: i64 = -32801;
const SERVER_CANCELLED: i64 = -32802;
/// Limit for the answer to `initialize`.
const INITIALIZE_TIMEOUT: Duration = Duration::from_secs(30);
/// Longest final wait for a server that does not report whether it has loaded: if it
/// publishes only changed results, there is nothing to wait for.
const FINAL_WAIT_WITHOUT_STATUS: Duration = Duration::from_secs(3);
const INITIALIZE_ID: i64 = 1;
const SHUTDOWN_ID: i64 = 2;
const FIRST_REQUEST_ID: i64 = 3;

/// Configuration for a single [`LspClient`] connection.
pub(crate) struct ClientSetup {
    pub server: String,
    pub language_id: String,
    pub root: PathBuf,
    pub options: Value,
    /// Replaces `options` as soon as the server has loaded the project.
    pub options_after_load: Option<Value>,
    pub accept: Arc<dyn Fn(&Path) -> bool + Send + Sync>,
}

struct DocState {
    uri: String,
    text: String,
    version: i64,
    sent_open: bool,
    pending_save: bool,
    first_edit_version: Option<i64>,
    /// Number of edits made when the document was opened. Until the next edit, its
    /// problems are its earlier state. `None` if it had unreported problems then.
    opened_at_edit: Option<u64>,
    confirmed: bool,
    /// Results for the latest version were published.
    published: bool,
    /// The request for the latest version failed, so a publish has to confirm it.
    request_failed: bool,
    /// Cancelled requests repeated for the latest version.
    retries: u32,
}

struct SharedState {
    initialized: bool,
    initialized_at: Option<Instant>,
    closed: bool,
    close_reason: Option<String>,
    /// Number of edits sent, in all documents.
    edits: u64,
    /// The server answers `textDocument/diagnostic`.
    answers_requests: bool,
    /// Whether the server has finished loading, if it reports that.
    loaded: Option<bool>,
    /// Options to switch to once the server has loaded.
    options_after_load: Option<Value>,
    /// Answer to `workspace/configuration`.
    configuration: Value,
    next_request_id: i64,
    /// Document key and version of each unanswered `textDocument/diagnostic`.
    requests: HashMap<i64, (String, i64)>,
    /// Progress tokens of project checks (`cargo check`) that are running.
    running_checks: HashSet<String>,
    last_publish_at: Option<Instant>,
    docs: HashMap<String, DocState>,
    tracker: ProblemTracker,
}

impl SharedState {
    fn new(options_after_load: Option<Value>) -> Self {
        Self {
            initialized: false,
            initialized_at: None,
            closed: false,
            close_reason: None,
            edits: 0,
            answers_requests: false,
            loaded: None,
            options_after_load,
            configuration: Value::Null,
            next_request_id: FIRST_REQUEST_ID,
            requests: HashMap::new(),
            running_checks: HashSet::new(),
            last_publish_at: None,
            docs: HashMap::new(),
            tracker: ProblemTracker::default(),
        }
    }

    /// Asks for the results of a document's latest version. Servers may publish
    /// nothing after an edit that changes no results, so the answer is what
    /// confirms it. While a server loads, its answers mean nothing.
    fn request_results(&mut self, key: &str, tx: &mpsc::UnboundedSender<Value>) {
        if !self.answers_requests || self.loaded != Some(true) {
            return;
        }
        let Some(doc) = self.docs.get(key).filter(|doc| doc.sent_open) else {
            return;
        };
        let id = self.next_request_id;
        self.next_request_id += 1;
        self.requests.insert(id, (key.to_string(), doc.version));
        let _ = tx.send(json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "textDocument/diagnostic",
            "params": { "textDocument": { "uri": doc.uri } }
        }));
    }

    /// Returns the document whose request must be repeated.
    fn handle_answer(&mut self, id: i64, answer: &Value) -> Option<String> {
        let (key, version) = self.requests.remove(&id)?;
        let doc = self.docs.get_mut(&key)?;
        if self.loaded != Some(true) || doc.version != version {
            return None;
        }
        let Some(result) = answer.get("result") else {
            let cancelled = matches!(
                answer.pointer("/error/code").and_then(Value::as_i64),
                Some(CONTENT_MODIFIED | SERVER_CANCELLED)
            );
            if !cancelled || doc.retries >= MAX_RETRIES {
                doc.request_failed = true;
                doc.confirmed |= doc.published;
                return None;
            }
            doc.retries += 1;
            return Some(key);
        };
        doc.confirmed = true;
        self.last_publish_at = Some(Instant::now());
        // The same results may be published only later, or not at all.
        if let Some(path) = uri_to_file_path(&doc.uri) {
            let problems = parse_problems(&path, result.get("items"));
            let is_earlier_state = doc.opened_at_edit == Some(self.edits);
            self.tracker
                .answer(&path, problems, self.edits, is_earlier_state);
        }
        None
    }

    /// Repeats a cancelled request unless it was answered or replaced meanwhile.
    fn repeat_request(&mut self, key: &str, tx: &mpsc::UnboundedSender<Value>) {
        let waiting = self.docs.get(key).is_some_and(|doc| !doc.confirmed)
            && !self
                .requests
                .values()
                .any(|(requested, _)| requested == key);
        if waiting {
            self.request_results(key, tx);
        }
    }

    fn handle_server_status(&mut self, loaded: bool, tx: &mpsc::UnboundedSender<Value>) {
        let was_loaded = self.loaded.replace(loaded);
        if loaded && was_loaded != Some(true) {
            self.switch_options(tx);
            let waiting: Vec<String> = self
                .docs
                .iter()
                .filter(|(_, doc)| !doc.confirmed)
                .map(|(key, _)| key.clone())
                .collect();
            for key in waiting {
                self.request_results(&key, tx);
            }
        }
    }

    /// Sends the options for the time after the load, once.
    fn switch_options(&mut self, tx: &mpsc::UnboundedSender<Value>) {
        if let Some(options) = self.options_after_load.take() {
            // Servers fetch the new options with `workspace/configuration`.
            self.configuration = options.clone();
            let _ = tx.send(json!({
                "jsonrpc": "2.0",
                "method": "workspace/didChangeConfiguration",
                "params": { "settings": options }
            }));
        }
    }

    fn handle_progress(&mut self, params: &Value) {
        let Some(token) = params.get("token").and_then(Value::as_str) else {
            return;
        };
        if !token.contains("flycheck") {
            return;
        }
        match params.pointer("/value/kind").and_then(Value::as_str) {
            Some("begin") => {
                self.running_checks.insert(token.to_string());
            }
            Some("end") => {
                self.running_checks.remove(token);
                self.last_publish_at = Some(Instant::now());
            }
            _ => {}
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
        let state = Arc::new(Mutex::new(SharedState::new(setup.options_after_load)));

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
                    },
                    "window": { "workDoneProgress": true },
                    "experimental": { "serverStatusNotification": true }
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
            let initialize_deadline = Instant::now() + INITIALIZE_TIMEOUT;
            loop {
                let next = read_message(&mut buf_reader);
                let initialized = reader_state.lock().is_ok_and(|guard| guard.initialized);
                let next = if initialized {
                    next.await
                } else if let Ok(next) = tokio::time::timeout_at(initialize_deadline, next).await {
                    next
                } else {
                    mark_closed(
                        &reader_state,
                        &reader_watch,
                        "no answer to 'initialize'".to_string(),
                    );
                    break;
                };
                match next {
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
        let Ok(mut guard) = self.state.lock() else {
            return;
        };
        let state = &mut *guard;
        if state.closed {
            return;
        }
        // Problems nobody has seen yet must not become the file's earlier state.
        let opened_at_edit = (!state.tracker.has_unreported(path)).then_some(state.edits);
        if saved {
            state.edits += 1;
        }

        let doc = state.docs.entry(key.clone()).or_insert_with(|| DocState {
            uri,
            text: String::new(),
            version: 0,
            sent_open: false,
            pending_save: false,
            first_edit_version: None,
            opened_at_edit,
            confirmed: false,
            published: false,
            request_failed: false,
            retries: 0,
        });
        doc.text = text;
        doc.confirmed = false;
        doc.published = false;
        doc.request_failed = false;
        doc.retries = 0;

        if !state.initialized {
            if saved {
                doc.pending_save = true;
                doc.first_edit_version.get_or_insert(1);
            }
            return;
        }

        doc.version += 1;
        if saved {
            doc.first_edit_version.get_or_insert(doc.version);
        }
        // Sent under the lock, so that no other message can overtake it.
        let _ = self.tx.send(if doc.sent_open {
            did_change_msg(&doc.uri, doc.version, &doc.text)
        } else {
            did_open_msg(&doc.uri, &self.language_id, doc.version, &doc.text)
        });
        doc.sent_open = true;
        if saved {
            let _ = self.tx.send(did_save_msg(&doc.uri, &doc.text));
        }
        state.request_results(&key, &self.tx);
    }

    /// Sends `textDocument/didClose` for `path` if currently open and removes it
    /// from tracked open documents.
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

    /// Closes a file that no longer exists or may no longer be read, and forgets
    /// its problems.
    pub(crate) fn forget(&self, path: &Path) {
        self.close(path);
        if let Ok(mut guard) = self.state.lock() {
            guard.tracker.forget(path);
        }
    }

    /// Returns `true` until the options for the time after the load are sent.
    pub(crate) fn has_load_options(&self) -> bool {
        self.state
            .lock()
            .is_ok_and(|guard| guard.options_after_load.is_some())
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
                        let conf = guard.running_checks.is_empty()
                            && guard.docs.get(&key).is_some_and(|d| d.confirmed);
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

        let has_baseline = guard.tracker.has_baseline(path);
        let new = guard
            .tracker
            .take_new(Some(path), Severity::Warning, confirmed);
        // `take_new` counts a confirmed check of `path` as an earlier state.
        let compared = has_baseline && guard.tracker.have_baseline(&new);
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
    pub(crate) async fn unreported_errors(&self, wait: Duration) -> Option<LspReport> {
        let start = Instant::now();
        let mut rx = self.watch_rx.clone();

        let all_confirmed = loop {
            let (is_closed, all_conf, last_publish, silent_since) = match self.state.lock() {
                Ok(guard) => {
                    let all_conf = guard.running_checks.is_empty()
                        && guard
                            .docs
                            .values()
                            .filter(|d| d.first_edit_version.is_some())
                            .all(|d| d.confirmed);
                    // When a server without a load status was ready.
                    let silent_since = guard.initialized_at.filter(|_| guard.loaded.is_none());
                    (guard.closed, all_conf, guard.last_publish_at, silent_since)
                }
                Err(_) => return None,
            };
            let deadline = silent_since.map_or(start + wait, |ready| {
                (start + wait).min(ready.max(start) + FINAL_WAIT_WITHOUT_STATUS)
            });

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
            compared: guard.tracker.have_baseline(&new),
            new,
        })
    }

    /// Returns `true` if the underlying connection has closed.
    pub(crate) fn is_closed(&self) -> bool {
        self.state.lock().map_or(true, |g| g.closed)
    }

    /// Waits until the connection has closed and returns the reason.
    pub(crate) async fn closed(&self) -> String {
        let mut rx = self.watch_rx.clone();
        loop {
            match self.state.lock() {
                Ok(guard) if guard.closed => {
                    return guard.close_reason.clone().unwrap_or_default();
                }
                Ok(_) => {}
                Err(_) => return "LSP client state lock poisoned".to_string(),
            }
            if rx.changed().await.is_err() {
                return "language server stopped".to_string();
            }
        }
    }

    /// Returns when `initialize` completed, if it has.
    pub(crate) fn initialized_at(&self) -> Option<Instant> {
        self.state.lock().ok().and_then(|g| g.initialized_at)
    }

    /// Sends `shutdown` and `exit` to request a clean server stop.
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
                let configuration = state
                    .lock()
                    .map_or(Value::Null, |guard| guard.configuration.clone());
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": vec![configuration; count]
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
            if let Ok(mut guard) = state.lock() {
                let _ = tx.send(json!({
                    "jsonrpc": "2.0",
                    "method": "initialized",
                    "params": {}
                }));
                guard.answers_requests = msg
                    .pointer("/result/capabilities/diagnosticProvider")
                    .is_some_and(|provider| !provider.is_null());
                guard.initialized = true;
                guard.initialized_at = Some(Instant::now());
                for doc in guard.docs.values_mut() {
                    if !doc.sent_open {
                        doc.version = 1;
                        doc.sent_open = true;
                        let _ =
                            tx.send(did_open_msg(&doc.uri, language_id, doc.version, &doc.text));
                        if doc.pending_save {
                            doc.pending_save = false;
                            let _ = tx.send(did_save_msg(&doc.uri, &doc.text));
                        }
                    }
                }
            }
            notify_watch(watch_tx);
        } else if let Some(id) = id.as_i64()
            && let Ok(mut guard) = state.lock()
        {
            let repeat = guard.handle_answer(id, &msg);
            drop(guard);
            if let Some(key) = repeat {
                let state = Arc::downgrade(state);
                let tx = tx.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(RETRY_DELAY).await;
                    if let Some(state) = state.upgrade()
                        && let Ok(mut guard) = state.lock()
                    {
                        guard.repeat_request(&key, &tx);
                    }
                });
            }
            notify_watch(watch_tx);
        }
        return;
    }

    // 3. Server-to-client notification.
    let params = msg.get("params").unwrap_or(&Value::Null);
    match has_method {
        Some("textDocument/publishDiagnostics") => {
            handle_publish_diagnostics(&msg, state, watch_tx, accept);
        }
        Some("experimental/serverStatus") => {
            if let Some(loaded) = params.get("quiescent").and_then(Value::as_bool)
                && let Ok(mut guard) = state.lock()
            {
                guard.handle_server_status(loaded, tx);
            }
            notify_watch(watch_tx);
        }
        Some("$/progress") => {
            if let Ok(mut guard) = state.lock() {
                guard.handle_progress(params);
            }
            notify_watch(watch_tx);
        }
        _ => {}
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
    // An empty list also clears the problems of a file that no longer exists.
    let cleared = params
        .get("diagnostics")
        .and_then(Value::as_array)
        .is_some_and(Vec::is_empty);
    if !cleared && !accept(&path) {
        return;
    }

    let version = params.get("version").and_then(Value::as_i64);
    let problems = parse_problems(&path, params.get("diagnostics"));

    if let Ok(mut guard) = state.lock() {
        let state = &mut *guard;
        let mut is_earlier_state = state.edits == 0;
        if let Some(doc) = state.docs.get_mut(&path_key(&path)) {
            is_earlier_state = doc.opened_at_edit == Some(state.edits);
            if version.is_some_and(|v| v < doc.version) {
                // Too old to confirm anything, but it may show the state before
                // the first edit.
                if doc.opened_at_edit.is_some()
                    && doc
                        .first_edit_version
                        .is_some_and(|edit| version < Some(edit))
                {
                    state.tracker.publish(path, problems, state.edits, true);
                }
                return;
            }
            // Results that arrive while the server loads may be incomplete, and so
            // may the first of several stages: an expected answer confirms instead.
            if doc.sent_open
                && version.is_none_or(|v| v == doc.version)
                && state.loaded != Some(false)
            {
                doc.published = true;
                let answer_expected =
                    state.answers_requests && state.loaded.is_some() && !doc.request_failed;
                doc.confirmed |= !answer_expected;
            }
        }
        state.last_publish_at = Some(Instant::now());
        state
            .tracker
            .publish(path, problems, state.edits, is_earlier_state);
    }
    notify_watch(watch_tx);
}

/// Errors and warnings in a list of LSP diagnostics.
fn parse_problems(path: &Path, diagnostics: Option<&Value>) -> Vec<Problem> {
    let mut problems = Vec::new();
    if let Some(diags) = diagnostics.and_then(Value::as_array) {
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
                path: path.to_path_buf(),
                line,
                column,
                severity,
                code,
                message,
            });
        }
    }
    problems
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
            options_after_load: None,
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

    struct Peer {
        reader: BufReader<tokio::io::DuplexStream>,
        writer: tokio::io::DuplexStream,
    }

    impl Peer {
        /// Connects a client to a server that answers diagnostic requests and
        /// reports whether it has finished loading.
        async fn connect(name: &str) -> (LspClient, Self, PathBuf) {
            Self::connect_with(name, None).await
        }

        async fn connect_with(name: &str, after_load: Option<Value>) -> (LspClient, Self, PathBuf) {
            let (client_read, writer) = tokio::io::duplex(65_536);
            let (server_read, client_write) = tokio::io::duplex(65_536);
            let root = std::env::temp_dir().join(name);
            let mut setup = test_setup(root.clone());
            setup.options_after_load = after_load;
            let client = LspClient::start(client_read, client_write, setup);
            let mut peer = Self {
                reader: BufReader::new(server_read),
                writer,
            };
            let init = read_next(&mut peer.reader).await;
            peer.send(json!({"jsonrpc": "2.0", "id": init["id"], "result": {
                "capabilities": {"diagnosticProvider": {"interFileDependencies": true}}
            }}))
            .await;
            peer.expect("initialized").await;
            (client, peer, root.join("src"))
        }

        async fn send(&mut self, msg: Value) {
            send_msg(&mut self.writer, &msg).await;
        }

        async fn expect(&mut self, method: &str) -> Value {
            let msg = read_next(&mut self.reader).await;
            assert_eq!(msg["method"], method, "{msg}");
            msg
        }

        async fn loaded(&mut self, quiescent: bool) {
            self.send(
                json!({"jsonrpc": "2.0", "method": "experimental/serverStatus",
                "params": {"health": "ok", "quiescent": quiescent}}),
            )
            .await;
            settle().await;
        }

        async fn progress(&mut self, kind: &str) {
            self.send(json!({"jsonrpc": "2.0", "method": "$/progress",
                "params": {"token": "rust-analyzer/flycheck/0", "value": {"kind": kind}}}))
                .await;
        }

        async fn answer_request(&mut self) {
            self.answer_request_with(json!([])).await;
        }

        async fn answer_request_with(&mut self, items: Value) {
            let msg = self.expect("textDocument/diagnostic").await;
            self.send(json!({"jsonrpc": "2.0", "id": msg["id"],
                "result": {"kind": "full", "items": items}}))
                .await;
        }

        async fn publish(&mut self, path: &Path, version: i64, diags: Value) {
            self.send(diag_notification(&file_uri(path), Some(version), diags))
                .await;
        }
    }

    /// Lets the client handle everything sent so far; time is paused.
    async fn settle() {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }

    const WAIT: Duration = Duration::from_millis(800);

    #[tokio::test(start_paused = true)]
    async fn an_edit_that_changes_no_results_is_confirmed_without_a_publish() {
        let (client, mut peer, src) = Peer::connect("zeal-lsp-test-pull").await;
        peer.loaded(true).await;
        let file = src.join("lib.rs");
        client.sync(&file, "// 1".into(), false);
        peer.expect("textDocument/didOpen").await;
        peer.answer_request().await;

        client.sync(&file, "// 2".into(), true);
        let start = tokio::time::Instant::now();
        let (report, ()) = tokio::join!(client.check(&file, WAIT), async {
            peer.expect("textDocument/didChange").await;
            peer.expect("textDocument/didSave").await;
            peer.answer_request().await;
        });
        assert_eq!(report.status, LspStatus::Confirmed);
        assert!(start.elapsed() < WAIT, "{:?}", start.elapsed());
    }

    #[tokio::test(start_paused = true)]
    async fn nothing_is_confirmed_while_the_server_is_loading() {
        let (client, mut peer, src) = Peer::connect("zeal-lsp-test-loading").await;
        peer.loaded(false).await;
        let file = src.join("lib.rs");
        client.sync(&file, "// 1".into(), true);
        peer.expect("textDocument/didOpen").await;
        peer.expect("textDocument/didSave").await;
        peer.publish(&file, 1, json!([])).await;
        let report = client.check(&file, WAIT).await;
        assert_eq!(report.status, LspStatus::NoResultYet);

        peer.loaded(true).await;
        let (report, ()) = tokio::join!(client.check(&file, WAIT), peer.answer_request());
        assert_eq!(report.status, LspStatus::Confirmed);
    }

    #[tokio::test(start_paused = true)]
    async fn options_change_once_when_the_server_has_loaded() {
        let after = json!({"cargo": {"autoreload": false}});
        let (_client, mut peer, _) =
            Peer::connect_with("zeal-lsp-test-options", Some(after.clone())).await;
        let ask = json!({"jsonrpc": "2.0", "id": 7, "method": "workspace/configuration",
            "params": {"items": [{"section": "rust-analyzer"}]}});
        peer.loaded(false).await;
        peer.send(ask.clone()).await;
        assert_eq!(read_next(&mut peer.reader).await["result"], json!([null]));

        peer.loaded(true).await;
        peer.expect("workspace/didChangeConfiguration").await;
        peer.send(ask.clone()).await;
        assert_eq!(read_next(&mut peer.reader).await["result"], json!([after]));

        // Applying the options can count as loading; they are not sent again.
        peer.loaded(false).await;
        peer.loaded(true).await;
        peer.send(ask).await;
        assert_eq!(read_next(&mut peer.reader).await["result"], json!([after]));
    }

    #[tokio::test(start_paused = true)]
    async fn a_cancelled_request_is_repeated() {
        let (client, mut peer, src) = Peer::connect("zeal-lsp-test-cancelled").await;
        peer.loaded(true).await;
        let file = src.join("lib.rs");
        client.sync(&file, "// 1".into(), true);
        let (report, ()) = tokio::join!(client.check(&file, WAIT), async {
            peer.expect("textDocument/didOpen").await;
            peer.expect("textDocument/didSave").await;
            let msg = peer.expect("textDocument/diagnostic").await;
            peer.send(json!({"jsonrpc": "2.0", "id": msg["id"], "error": {
                "code": -32802, "message": "server cancelled the request",
                "data": {"retriggerRequest": true}}}))
                .await;
            peer.answer_request().await;
        });
        assert_eq!(report.status, LspStatus::Confirmed);
    }

    #[tokio::test(start_paused = true)]
    async fn errors_in_an_answer_are_reported_before_they_are_published() {
        let (client, mut peer, src) = Peer::connect("zeal-lsp-test-items").await;
        peer.loaded(true).await;
        let file = src.join("lib.rs");
        client.sync(&file, "// 1".into(), true);
        let (report, ()) = tokio::join!(client.check(&file, WAIT), async {
            peer.expect("textDocument/didOpen").await;
            peer.expect("textDocument/didSave").await;
            let msg = peer.expect("textDocument/diagnostic").await;
            peer.send(json!({"jsonrpc": "2.0", "id": msg["id"], "result":
                {"kind": "full", "items": [err_diag(0, "E0308", "in the answer")]}}))
                .await;
        });
        assert_eq!(report.status, LspStatus::Confirmed);
        assert_eq!(report.new.len(), 1, "{report:?}");

        // The same error in a publish is not reported twice.
        peer.publish(&file, 1, json!([err_diag(0, "E0308", "in the answer")]))
            .await;
        settle().await;
        assert!(client.unreported_errors(WAIT).await.is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn an_answer_keeps_published_errors_it_does_not_contain() {
        let (client, mut peer, src) = Peer::connect("zeal-lsp-test-keep").await;
        peer.loaded(true).await;
        let file = src.join("lib.rs");
        client.sync(&file, "// 1".into(), true);
        let (report, ()) = tokio::join!(client.check(&file, WAIT), async {
            peer.expect("textDocument/didOpen").await;
            peer.expect("textDocument/didSave").await;
            peer.publish(&file, 1, json!([err_diag(0, "E0425", "from cargo check")]))
                .await;
            peer.answer_request().await;
        });
        assert_eq!(report.new.len(), 1, "{report:?}");
    }

    /// Lets the server answer an edit of `file` with `items`.
    async fn edit_answered_with(
        client: &LspClient,
        peer: &mut Peer,
        file: &Path,
        items: Value,
    ) -> crate::lsp::LspReport {
        client.sync(file, "// edit".into(), true);
        let (report, ()) = tokio::join!(client.check(file, WAIT), async {
            read_next(&mut peer.reader).await; // didOpen or didChange
            peer.expect("textDocument/didSave").await;
            peer.answer_request_with(items).await;
        });
        assert_eq!(report.status, LspStatus::Confirmed);
        report
    }

    #[tokio::test(start_paused = true)]
    async fn an_answer_replaces_the_previous_one() {
        let (client, mut peer, src) = Peer::connect("zeal-lsp-test-replace").await;
        peer.loaded(true).await;
        let file = src.join("lib.rs");
        let broken = json!([err_diag(0, "E0308", "boom")]);
        // The error may also be published, but the fix is only in the answer.
        for published in [false, true] {
            let report = edit_answered_with(&client, &mut peer, &file, broken.clone()).await;
            assert_eq!(report.new.len(), 1, "published before: {published}");
            peer.publish(&file, 100, broken.clone()).await;
            settle().await;
            let report = edit_answered_with(&client, &mut peer, &file, json!([])).await;
            assert_eq!(report.new, Vec::new());
        }
        let report = edit_answered_with(&client, &mut peer, &file, broken).await;
        assert_eq!(report.new.len(), 1, "broken again");
    }

    #[tokio::test(start_paused = true)]
    async fn a_first_stage_publish_confirms_nothing_while_a_request_is_open() {
        let (client, mut peer, src) = Peer::connect("zeal-lsp-test-stage").await;
        peer.loaded(true).await;
        let file = src.join("lib.rs");
        client.sync(&file, "// 1".into(), true);
        let (report, ()) = tokio::join!(client.check(&file, WAIT), async {
            peer.expect("textDocument/didOpen").await;
            peer.expect("textDocument/didSave").await;
            peer.publish(&file, 1, json!([])).await;
            tokio::time::sleep(Duration::from_millis(400)).await;
            peer.answer_request_with(json!([err_diag(0, "E0308", "boom")]))
                .await;
            // A stage that arrives late does not hide the answer.
            peer.publish(&file, 1, json!([])).await;
        });
        assert_eq!(report.status, LspStatus::Confirmed);
        assert_eq!(report.new.len(), 1, "{report:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_publish_confirms_when_the_request_fails() {
        let (client, mut peer, src) = Peer::connect("zeal-lsp-test-failed").await;
        peer.loaded(true).await;
        let file = src.join("lib.rs");
        client.sync(&file, "// 1".into(), true);
        let (report, ()) = tokio::join!(client.check(&file, WAIT), async {
            peer.expect("textDocument/didOpen").await;
            peer.expect("textDocument/didSave").await;
            peer.publish(&file, 1, json!([])).await;
            let msg = peer.expect("textDocument/diagnostic").await;
            peer.send(json!({"jsonrpc": "2.0", "id": msg["id"],
                "error": {"code": -32603, "message": "internal error"}}))
                .await;
        });
        assert_eq!(report.status, LspStatus::Confirmed);
    }

    #[tokio::test(start_paused = true)]
    async fn errors_without_an_earlier_state_are_marked() {
        let (client, mut peer, src) = Peer::connect("zeal-lsp-test-marked").await;
        peer.loaded(false).await;
        let (a, b) = (src.join("a.rs"), src.join("b.rs"));
        client.sync(&a, "// 1".into(), false);
        client.sync(&b, "// 1".into(), false);
        client.sync(&a, "// 2".into(), true);
        for _ in 0..4 {
            read_next(&mut peer.reader).await;
        }
        peer.loaded(true).await;
        let (report, ()) = tokio::join!(client.unreported_errors(WAIT), async {
            for _ in 0..2 {
                peer.answer_request_with(json!([err_diag(0, "E0308", "old?")]))
                    .await;
            }
        });
        let report = report.expect("report");
        assert_eq!(report.new.len(), 2);
        assert!(!report.compared);
    }

    #[tokio::test(start_paused = true)]
    async fn the_final_wait_is_short_without_a_load_status() {
        let (client, mut peer, src) = Peer::connect("zeal-lsp-test-short").await;
        settle().await;
        client.sync(&src.join("lib.rs"), "// 1".into(), true);
        peer.expect("textDocument/didOpen").await;
        let start = tokio::time::Instant::now();
        let wait = Duration::from_secs(15);
        assert!(client.unreported_errors(wait).await.is_none());
        assert!(start.elapsed() <= Duration::from_secs(3));

        peer.loaded(false).await;
        let start = tokio::time::Instant::now();
        assert!(client.unreported_errors(wait).await.is_none());
        assert_eq!(start.elapsed(), wait);
    }

    #[tokio::test(start_paused = true)]
    async fn the_short_final_wait_starts_after_initialize() {
        let (client_read, writer) = tokio::io::duplex(65_536);
        let (server_read, client_write) = tokio::io::duplex(65_536);
        let root = std::env::temp_dir().join("zeal-lsp-test-slow");
        let client = LspClient::start(client_read, client_write, test_setup(root.clone()));
        let mut peer = Peer {
            reader: BufReader::new(server_read),
            writer,
        };
        client.sync(&root.join("lib.rs"), "// 1".into(), true);
        let (report, ()) = tokio::join!(client.unreported_errors(Duration::from_secs(15)), async {
            let init = peer.expect("initialize").await;
            tokio::time::sleep(Duration::from_secs(4)).await;
            peer.send(json!({"jsonrpc": "2.0", "id": init["id"], "result": {
                "capabilities": {"diagnosticProvider": {}}}}))
                .await;
            for _ in 0..3 {
                read_next(&mut peer.reader).await; // initialized, didOpen, didSave
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
            peer.loaded(true).await;
            peer.answer_request_with(json!([err_diag(0, "E0308", "boom")]))
                .await;
        });
        assert_eq!(report.expect("report").new.len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_stage_with_a_fixed_error_does_not_hide_its_return() {
        let (client, mut peer, src) = Peer::connect("zeal-lsp-test-return").await;
        peer.loaded(true).await;
        let file = src.join("lib.rs");
        let broken = json!([err_diag(0, "E0308", "boom")]);
        edit_answered_with(&client, &mut peer, &file, broken.clone()).await;

        client.sync(&file, "// fixed".into(), true);
        let (_, ()) = tokio::join!(client.check(&file, WAIT), async {
            peer.expect("textDocument/didChange").await;
            peer.expect("textDocument/didSave").await;
            peer.publish(&file, 2, broken.clone()).await;
            peer.answer_request().await;
        });
        let report = edit_answered_with(&client, &mut peer, &file, broken).await;
        assert_eq!(report.new.len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_server_that_never_answers_initialize_is_closed() {
        let (client_read, _writer) = tokio::io::duplex(65_536);
        let (_reader, client_write) = tokio::io::duplex(65_536);
        let root = std::env::temp_dir().join("zeal-lsp-test-mute");
        let client = LspClient::start(client_read, client_write, test_setup(root));
        let reason = tokio::time::timeout(Duration::from_secs(60), client.closed())
            .await
            .expect("closed");
        assert!(reason.contains("initialize"), "{reason}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_running_project_check_is_awaited() {
        let (client, mut peer, src) = Peer::connect("zeal-lsp-test-progress").await;
        peer.loaded(true).await;
        let file = src.join("lib.rs");
        client.sync(&file, "// 1".into(), true);
        let (report, ()) = tokio::join!(client.check(&file, WAIT), async {
            peer.expect("textDocument/didOpen").await;
            peer.expect("textDocument/didSave").await;
            peer.progress("begin").await;
            peer.answer_request().await;
            tokio::time::sleep(Duration::from_millis(400)).await;
            peer.publish(&file, 1, json!([err_diag(0, "E0308", "from the check")]))
                .await;
            peer.progress("end").await;
        });
        assert_eq!(report.status, LspStatus::Confirmed);
        assert_eq!(report.new.len(), 1, "{report:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn an_error_caused_in_another_open_file_is_new() {
        let (client, mut peer, src) = Peer::connect("zeal-lsp-test-other").await;
        let (a, b) = (src.join("a.rs"), src.join("b.rs"));
        for file in [&a, &b] {
            client.sync(file, "// 1".into(), false);
            peer.expect("textDocument/didOpen").await;
            peer.publish(file, 1, json!([])).await;
        }
        settle().await;

        client.sync(&a, "// 2".into(), true);
        peer.publish(&b, 1, json!([err_diag(0, "E0308", "caused by a")]))
            .await;
        peer.publish(&a, 2, json!([])).await;
        let report = client.check(&a, WAIT).await;
        assert_eq!(report.status, LspStatus::Confirmed);
        assert_eq!(report.new.len(), 1, "{report:?}");
        assert_eq!(report.new[0].message, "caused by a");
    }

    #[tokio::test(start_paused = true)]
    async fn old_errors_of_a_file_opened_after_an_edit_are_not_new() {
        let (client, mut peer, src) = Peer::connect("zeal-lsp-test-later").await;
        let (a, b) = (src.join("a.rs"), src.join("b.rs"));
        client.sync(&a, "// 1".into(), false);
        client.sync(&a, "// 2".into(), true);
        client.sync(&b, "// 1".into(), false);
        // Published in two stages, as servers do.
        peer.publish(&b, 1, json!([])).await;
        peer.publish(&b, 1, json!([err_diag(0, "E0308", "old")]))
            .await;
        settle().await;

        client.sync(&a, "// 3".into(), true);
        peer.publish(&a, 3, json!([])).await;
        let report = client.check(&a, WAIT).await;
        assert_eq!(report.status, LspStatus::Confirmed);
        assert_eq!(report.new, Vec::new());
    }

    #[tokio::test(start_paused = true)]
    async fn an_unreported_error_is_not_lost_when_its_file_is_opened() {
        let (client, mut peer, src) = Peer::connect("zeal-lsp-test-unreported").await;
        let (a, b) = (src.join("a.rs"), src.join("b.rs"));
        client.sync(&a, "// 1".into(), true);
        peer.publish(&b, 0, json!([err_diag(0, "E0308", "caused by a")]))
            .await;
        settle().await;
        client.sync(&b, "// 1".into(), false);
        peer.publish(&b, 1, json!([err_diag(0, "E0308", "caused by a")]))
            .await;
        peer.publish(&a, 1, json!([])).await;
        let report = client.unreported_errors(WAIT).await.expect("report");
        assert_eq!(report.new.len(), 1);
    }
}
