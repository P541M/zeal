//! Stdio MCP transport: process spawning, environment scrubbing, framing, and supervision.

use crate::clean::Cleaner;
use crate::rpc::{
    ERR_METHOD_NOT_FOUND, ERR_UNSUPPORTED_VERSION, IncomingMessage, LineRead, PROTOCOL_LEGACY,
    RpcError, RpcId, VersionDecision, build_error_response, build_notification, build_request,
    build_result_response, decide_version, extract_discover_versions,
    extract_error_supported_versions, extract_id_from_prefix, format_unsupported_versions,
    parse_message, parse_tool_result, parse_tools_page, read_bounded_line, stateless_meta,
    with_stateless_meta,
};
use crate::{Limits, ManagerHooks, McpError, ServerSpec, ToolInfo, ToolResult};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tracing::debug;
use zeal_process::{is_provider_credential_env_name, resolve_outside_workspace, scrubbed_tool_env};
use zeal_sandbox::{SandboxPolicy, SandboxRunner};

const STDERR_TAIL_BYTES: usize = 2048;
/// Longest wait for the rest of stderr after a server ended.
const STDERR_WAIT: Duration = Duration::from_millis(500);

const SENSITIVE_SUBSTRINGS: &[&str] = &["TOKEN", "SECRET", "PASSWORD", "_KEY"];

/// Builds the scrubbed child environment for an MCP stdio server from UTF-8 pairs.
///
/// Removes `ZEAL_*`, known provider API credentials, and any variable whose name
/// contains `TOKEN`, `SECRET`, `PASSWORD`, or `_KEY`, then applies explicitly
/// configured `plain_env` (`env`) and `resolved_env` (`env_from`).
#[must_use]
pub fn build_child_env(
    base_env: Vec<(String, String)>,
    plain_env: &BTreeMap<String, String>,
    resolved_env: &BTreeMap<String, String>,
) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = scrubbed_tool_env(base_env)
        .into_iter()
        .filter(|(k, _)| !is_sensitive_env_name(OsStr::new(k)))
        .collect();

    for (k, v) in plain_env {
        set_env_var(&mut env, k, v);
    }
    for (k, v) in resolved_env {
        set_env_var(&mut env, k, v);
    }
    env
}

/// Builds the scrubbed child environment directly from `OsString` pairs (such as
/// `std::env::vars_os()`), never panicking on non-Unicode environment variables.
#[must_use]
pub(crate) fn build_child_env_os<I>(
    base_env: I,
    plain_env: &BTreeMap<String, String>,
    resolved_env: &BTreeMap<String, String>,
) -> Vec<(OsString, OsString)>
where
    I: IntoIterator<Item = (OsString, OsString)>,
{
    let base: Vec<(OsString, OsString)> = base_env.into_iter().collect();
    let mut env: Vec<(OsString, OsString)> = scrubbed_tool_env(base)
        .into_iter()
        .filter(|(k, _)| !is_sensitive_env_name(k))
        .collect();

    for (k, v) in plain_env {
        set_env_var_os(&mut env, k, v);
    }
    for (k, v) in resolved_env {
        set_env_var_os(&mut env, k, v);
    }
    env
}

fn is_sensitive_env_name(name: &OsStr) -> bool {
    if is_provider_credential_env_name(name) {
        return true;
    }
    let upper = name.to_string_lossy().to_ascii_uppercase();
    SENSITIVE_SUBSTRINGS
        .iter()
        .any(|needle| upper.contains(needle))
}

fn set_env_var(env: &mut Vec<(String, String)>, key: &str, value: &str) {
    #[cfg(windows)]
    env.retain(|(k, _)| !k.eq_ignore_ascii_case(key));
    #[cfg(not(windows))]
    env.retain(|(k, _)| k != key);
    env.push((key.to_string(), value.to_string()));
}

fn set_env_var_os(env: &mut Vec<(OsString, OsString)>, key: &str, value: &str) {
    #[cfg(windows)]
    env.retain(|(k, _)| !k.to_string_lossy().eq_ignore_ascii_case(key));
    #[cfg(not(windows))]
    env.retain(|(k, _)| k.as_os_str() != std::ffi::OsStr::new(key));
    env.push((OsString::from(key), OsString::from(value)));
}

#[derive(Default)]
struct StderrBuffer {
    bytes: Vec<u8>,
    truncated: bool,
}

impl StderrBuffer {
    fn push(&mut self, chunk: &[u8]) {
        self.bytes.extend_from_slice(chunk);
        if self.bytes.len() > STDERR_TAIL_BYTES {
            let excess = self.bytes.len() - STDERR_TAIL_BYTES;
            self.bytes.drain(..excess);
            self.truncated = true;
        }
    }

    /// Returns the buffered stderr text, dropping the first (partial) line if the
    /// buffer was truncated so half a secret cannot survive at the boundary.
    fn complete_tail_text(&self) -> String {
        let slice = if self.truncated {
            match self.bytes.iter().position(|&b| b == b'\n') {
                Some(pos) => &self.bytes[pos + 1..],
                None => &[],
            }
        } else {
            &self.bytes[..]
        };
        String::from_utf8_lossy(slice).into_owned()
    }
}

/// Most messages that wait until the server reads its input.
const MAX_QUEUED_MESSAGES: usize = 64;
const INPUT_NOT_READ: &str = "server does not read its input (call may have run)";

enum RpcResponseError {
    Rpc(RpcError),
    Transport(McpError),
}

type PendingMap = HashMap<RpcId, oneshot::Sender<Result<Value, RpcResponseError>>>;

/// Active stdio MCP server connection and process supervisor.
pub struct StdioClient {
    next_id: AtomicI64,
    is_stateless: AtomicBool,
    pending: Arc<Mutex<PendingMap>>,
    tx: mpsc::Sender<Value>,
    closed: Arc<AtomicBool>,
    left_out: AtomicUsize,
    cleaner: Cleaner,
    stderr_tail: Arc<Mutex<StderrBuffer>>,
    /// Closes when stderr has been read to its end.
    stderr_done: watch::Receiver<()>,
    stop_tx: mpsc::Sender<()>,
    stopped_rx: watch::Receiver<bool>,
    reader_task: JoinHandle<()>,
    writer_task: JoinHandle<()>,
    supervisor_task: JoinHandle<()>,
}

impl StdioClient {
    /// Spawns the stdio server process, performs protocol version detection + handshake,
    /// and fetches the tool list.
    pub async fn start(
        spec: &ServerSpec,
        resolved_env: &BTreeMap<String, String>,
        cleaner: Cleaner,
        hooks: &ManagerHooks,
        limits: &Limits,
    ) -> Result<(Self, Vec<ToolInfo>), McpError> {
        let Some(program) = spec.config.command.first() else {
            return Err(McpError::Start("missing command program".to_string()));
        };

        let resolved = resolve_outside_workspace(Path::new(program), &spec.workspace_root)
            .map_err(|e| McpError::Start(cleaner.clean_detail(&e.to_string())))?;

        let env_vars = build_child_env_os(std::env::vars_os(), &spec.config.env, resolved_env);
        #[cfg(windows)]
        let mut env_vars = env_vars;
        #[cfg(windows)]
        set_env_var_os(&mut env_vars, "NoDefaultCurrentDirectoryInExePath", "1");

        let mut cmd = Command::new(&resolved);
        cmd.args(&spec.config.command[1..]);
        cmd.current_dir(&spec.cwd);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let default_policy = SandboxPolicy::off();
        let policy = spec.sandbox_policy.as_ref().unwrap_or(&default_policy);
        let mut child = SandboxRunner::spawn_with_env_os(&mut cmd, env_vars, policy)
            .map_err(|e| McpError::Start(cleaner.clean_detail(&e.to_string())))?;

        let pid = child.id().unwrap_or(0);
        // Register child PID with D18 tracker before any I/O.
        (hooks.on_spawn)(pid);

        let stdin = child.child_mut().stdin.take();
        let stdout = child.child_mut().stdout.take();
        let stderr = child.child_mut().stderr.take();
        let (Some(mut stdin), Some(stdout)) = (stdin, stdout) else {
            child.kill_tree();
            (hooks.on_exit)(pid);
            return Err(McpError::Start("stdio pipes unavailable".to_string()));
        };

        let (tx, mut rx) = mpsc::channel::<Value>(MAX_QUEUED_MESSAGES);
        let (stop_tx, mut stop_rx) = mpsc::channel::<()>(1);
        let (stopped_tx, stopped_rx) = watch::channel(false);
        let pending: Arc<Mutex<PendingMap>> = Arc::new(Mutex::new(HashMap::new()));
        let closed = Arc::new(AtomicBool::new(false));
        let stderr_tail = Arc::new(Mutex::new(StderrBuffer::default()));

        let (stderr_open, stderr_done) = watch::channel(());
        let stderr_task = stderr.map(|mut err_pipe| {
            let tail = Arc::clone(&stderr_tail);
            tokio::spawn(async move {
                let _open = stderr_open;
                let mut buf = [0u8; 512];
                loop {
                    match err_pipe.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if let Ok(mut guard) = tail.lock() {
                                guard.push(&buf[..n]);
                            }
                        }
                    }
                }
            })
        });

        let writer_closed = Arc::clone(&closed);
        let writer_task = tokio::spawn(async move {
            while let Some(msg) = rx.recv().await {
                let Ok(mut line) = serde_json::to_vec(&msg) else {
                    continue;
                };
                line.push(b'\n');
                if stdin.write_all(&line).await.is_err() || stdin.flush().await.is_err() {
                    break;
                }
            }
            let _ = stdin.shutdown().await;
            writer_closed.store(true, Ordering::SeqCst);
        });

        let reader_pending = Arc::clone(&pending);
        let reader_tx = tx.clone();
        let reader_closed = Arc::clone(&closed);
        let reader_stop_tx = stop_tx.clone();
        let reader_stderr = Arc::clone(&stderr_tail);
        let reader_stderr_done = stderr_done.clone();
        let reader_cleaner = cleaner.clone();
        let max_message_bytes = limits.max_message_bytes;
        let max_non_json_lines = limits.max_non_json_lines;

        let reader_task = tokio::spawn(async move {
            let mut reader = BufReader::new(stdout);
            let mut non_json_lines = 0usize;
            let mut stop_reason: Option<String> = None;

            loop {
                match read_bounded_line(&mut reader, max_message_bytes).await {
                    Ok(LineRead::Eof) => break,
                    Err(_) => break,
                    Ok(LineRead::Oversized { prefix }) => {
                        let err_msg =
                            "server sent an oversized message (call may have run)".to_string();
                        let waiter = extract_id_from_prefix(&prefix).and_then(|id| {
                            reader_pending
                                .lock()
                                .ok()
                                .and_then(|mut map| map.remove(&id))
                        });
                        if let Some(waiter) = waiter {
                            let _ = waiter.send(Err(RpcResponseError::Transport(
                                McpError::Protocol(err_msg),
                            )));
                        } else {
                            // The ID is missing or belongs to something inside the message.
                            fail_all_pending(&reader_pending, McpError::Protocol(err_msg));
                        }
                        continue;
                    }
                    Ok(LineRead::Line(bytes)) => {
                        if bytes.iter().all(u8::is_ascii_whitespace) {
                            continue;
                        }
                        let parsed = serde_json::from_slice::<Value>(&bytes);
                        let Ok(val) = parsed else {
                            non_json_lines += 1;
                            if non_json_lines >= max_non_json_lines {
                                stop_reason =
                                    Some("server exceeded non-JSON stdout line limit".to_string());
                                let _ = reader_stop_tx.try_send(());
                                break;
                            }
                            continue;
                        };
                        let Some(msg) = parse_message(val) else {
                            non_json_lines += 1;
                            if non_json_lines >= max_non_json_lines {
                                stop_reason =
                                    Some("server exceeded non-JSON stdout line limit".to_string());
                                let _ = reader_stop_tx.try_send(());
                                break;
                            }
                            continue;
                        };
                        match msg {
                            IncomingMessage::Response { id, result, error } => {
                                let waiter = reader_pending
                                    .lock()
                                    .ok()
                                    .and_then(|mut map| map.remove(&id));
                                if let Some(waiter) = waiter {
                                    let outcome = if let Some(err) = error {
                                        Err(RpcResponseError::Rpc(err))
                                    } else {
                                        Ok(result.unwrap_or(Value::Null))
                                    };
                                    let _ = waiter.send(outcome);
                                }
                            }
                            IncomingMessage::Request { id, method, .. } => {
                                let answer = if method == "ping" {
                                    build_result_response(&id, json!({}))
                                } else {
                                    debug!(method = %method, "refusing unsupported MCP server request");
                                    build_error_response(
                                        &id,
                                        ERR_METHOD_NOT_FOUND,
                                        "method not supported",
                                    )
                                };
                                if let Err(TrySendError::Full(_)) = reader_tx.try_send(answer) {
                                    stop_reason = Some(INPUT_NOT_READ.to_string());
                                    let _ = reader_stop_tx.try_send(());
                                    break;
                                }
                            }
                            IncomingMessage::Notification { .. } => {}
                        }
                    }
                }
            }

            reader_closed.store(true, Ordering::SeqCst);
            let reason = if let Some(r) = stop_reason {
                McpError::Protocol(r)
            } else {
                wait_for_stderr(&reader_stderr_done).await;
                let stderr_snippet = read_cleaned_stderr(&reader_stderr, &reader_cleaner);
                let msg = if stderr_snippet.is_empty() {
                    "server process exited unexpectedly (call may have run)".to_string()
                } else {
                    format!(
                        "server process exited unexpectedly (call may have run): {stderr_snippet}"
                    )
                };
                McpError::Stopped(msg)
            };
            fail_all_pending(&reader_pending, reason);
        });

        let shutdown_timeout = limits.shutdown_timeout;
        let on_exit = Arc::clone(&hooks.on_exit);
        let sup_closed = Arc::clone(&closed);
        let supervisor_task = tokio::spawn(async move {
            tokio::select! {
                _ = stop_rx.recv() => {
                    let exited = tokio::time::timeout(shutdown_timeout, child.wait()).await;
                    // Always kill the process tree (even after graceful root exit) BEFORE on_exit
                    // so no grandchild can outlive the exit notification.
                    child.kill_tree_and_wait().await;
                    if exited.is_err() {
                        let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
                    }
                }
                _ = child.wait() => {
                    child.kill_tree_and_wait().await;
                }
            }
            if let Some(t) = stderr_task {
                let _ = tokio::time::timeout(STDERR_WAIT, t).await;
            }
            sup_closed.store(true, Ordering::SeqCst);
            (on_exit)(pid);
            let _ = stopped_tx.send(true);
        });

        let client = Self {
            next_id: AtomicI64::new(1),
            is_stateless: AtomicBool::new(false),
            pending,
            tx,
            closed,
            left_out: AtomicUsize::new(0),
            cleaner,
            stderr_tail,
            stderr_done,
            stop_tx,
            stopped_rx,
            reader_task,
            writer_task,
            supervisor_task,
        };

        let tools = match client.handshake_and_list(limits).await {
            Ok(tools) => tools,
            Err(err) => {
                client.stop().await;
                return Err(err);
            }
        };

        Ok((client, tools))
    }

    /// Number of listed tools that can't be offered.
    #[must_use]
    pub fn left_out(&self) -> usize {
        self.left_out.load(Ordering::SeqCst)
    }

    /// Returns whether the stdio transport has closed.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// Returns a cleaned tail snippet of recent stderr output.
    #[must_use]
    pub fn stderr_snippet(&self) -> String {
        read_cleaned_stderr(&self.stderr_tail, &self.cleaner)
    }

    /// Stops the server process tree and waits for `on_exit` to finish.
    pub async fn stop(&self) {
        self.writer_task.abort();
        let _ = self.stop_tx.try_send(());
        let mut rx = self.stopped_rx.clone();
        let _ = tokio::time::timeout(Duration::from_secs(5), rx.wait_for(|&stopped| stopped)).await;
        self.reader_task.abort();
        // The reader may have had no time to do this.
        fail_all_pending(
            &self.pending,
            McpError::Stopped("server was stopped (call may have run)".to_string()),
        );
    }

    /// Calls `tools/call` with cancellation and timeout support.
    pub async fn call_tool(
        &self,
        tool: &str,
        args: Value,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<ToolResult, McpError> {
        if self.is_closed() {
            return Err(McpError::Stopped("server is not running".to_string()));
        }

        let mut params = json!({
            "name": tool,
            "arguments": args,
        });
        if self.is_stateless.load(Ordering::SeqCst) {
            params = with_stateless_meta(params);
        }

        let (req_id, rx) = self.send_request("tools/call", params).await?;

        tokio::select! {
            biased;
            () = cancel.cancelled() => {
                self.remove_pending(&RpcId::Num(req_id));
                let _ = self.tx.try_send(build_notification(
                    "notifications/cancelled",
                    Some(json!({
                        "requestId": req_id,
                        "reason": "cancelled",
                    })),
                ));
                Err(McpError::Cancelled)
            }
            res = tokio::time::timeout(timeout, rx) => {
                match res {
                    Err(_) => {
                        self.remove_pending(&RpcId::Num(req_id));
                        Err(McpError::Timeout)
                    }
                    Ok(Err(_)) => Err(McpError::Stopped(
                        "server closed connection (call may have run)".to_string(),
                    )),
                    Ok(Ok(Ok(val))) => parse_tool_result(&val, &self.cleaner),
                    Ok(Ok(Err(RpcResponseError::Rpc(err)))) => {
                        Err(McpError::Protocol(self.cleaner.clean_detail(&err.message)))
                    }
                    Ok(Ok(Err(RpcResponseError::Transport(err)))) => Err(err),
                }
            }
        }
    }

    async fn handshake_and_list(&self, limits: &Limits) -> Result<Vec<ToolInfo>, McpError> {
        let deadline = Instant::now() + limits.start_timeout;
        self.negotiate_version(limits.probe_timeout, deadline)
            .await?;
        self.list_tools(limits.max_tool_list_pages, deadline).await
    }

    async fn negotiate_version(
        &self,
        probe_timeout: Duration,
        deadline: Instant,
    ) -> Result<(), McpError> {
        // `server/discover` has ONLY `_meta` in `params`.
        let (probe_id, mut probe_rx) = self
            .send_request("server/discover", json!({ "_meta": stateless_meta() }))
            .await?;

        let remaining = deadline.saturating_duration_since(Instant::now());
        let first_wait = probe_timeout.min(remaining);

        match tokio::time::timeout(first_wait, &mut probe_rx).await {
            Ok(Ok(Ok(val))) => {
                return self.handle_discover_result(&val, deadline).await;
            }
            Ok(Ok(Err(RpcResponseError::Rpc(err)))) if err.code == ERR_UNSUPPORTED_VERSION => {
                return self.handle_32022_error(&err, deadline).await;
            }
            Ok(Ok(Err(RpcResponseError::Transport(err)))) => {
                return Err(McpError::Start(err.to_string()));
            }
            Ok(Err(_)) => {
                return Err(McpError::Start(self.start_closed_error().await));
            }
            Ok(Ok(Err(RpcResponseError::Rpc(_)))) => {
                self.is_stateless.store(false, Ordering::SeqCst);
                return self.run_legacy_initialize(PROTOCOL_LEGACY, deadline).await;
            }
            Err(_) => {
                // Probe timed out (silence): keep probe_rx open and send legacy initialize.
            }
        }

        let (init_id, mut init_rx) = self
            .send_request(
                "initialize",
                json!({
                    "protocolVersion": PROTOCOL_LEGACY,
                    "capabilities": {},
                    "clientInfo": {
                        "name": "zeal",
                        "version": env!("CARGO_PKG_VERSION"),
                    }
                }),
            )
            .await?;

        let mut probe_open = true;
        let mut init_open = true;
        let mut saved_init_err: Option<String> = None;

        while probe_open || init_open {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                self.remove_pending(&RpcId::Num(probe_id));
                self.remove_pending(&RpcId::Num(init_id));
                return Err(McpError::Start(
                    "MCP server handshake timed out".to_string(),
                ));
            }

            if probe_open && init_open {
                tokio::select! {
                    // A server that starts slowly answers both at once, the probe first. Its
                    // answer counts, or a modern server would be spoken to like an old one.
                    biased;
                    res = tokio::time::timeout(rem, &mut probe_rx) => {
                        probe_open = false;
                        match res {
                            Ok(Ok(Ok(val))) => {
                                self.remove_pending(&RpcId::Num(init_id));
                                return self.handle_discover_result(&val, deadline).await;
                            }
                            Ok(Ok(Err(RpcResponseError::Rpc(err)))) if err.code == ERR_UNSUPPORTED_VERSION => {
                                self.remove_pending(&RpcId::Num(init_id));
                                return self.handle_32022_error(&err, deadline).await;
                            }
                            Ok(Ok(Err(RpcResponseError::Transport(err)))) => {
                                self.remove_pending(&RpcId::Num(init_id));
                                return Err(McpError::Start(err.to_string()));
                            }
                            Ok(Err(_)) => {
                                self.remove_pending(&RpcId::Num(init_id));
                                return Err(McpError::Start(self.start_closed_error().await));
                            }
                            Ok(Ok(Err(RpcResponseError::Rpc(_)))) => {}
                            Err(_) => {
                                self.remove_pending(&RpcId::Num(probe_id));
                                self.remove_pending(&RpcId::Num(init_id));
                                return Err(McpError::Start("MCP server handshake timed out".to_string()));
                            }
                        }
                    }
                    res = tokio::time::timeout(rem, &mut init_rx) => {
                        init_open = false;
                        match res {
                            Ok(Ok(Ok(_))) => {
                                self.remove_pending(&RpcId::Num(probe_id));
                                self.is_stateless.store(false, Ordering::SeqCst);
                                let _ = self.tx.try_send(build_notification("notifications/initialized", None));
                                return Ok(());
                            }
                            Ok(Ok(Err(RpcResponseError::Transport(err)))) => {
                                self.remove_pending(&RpcId::Num(probe_id));
                                return Err(McpError::Start(err.to_string()));
                            }
                            Ok(Err(_)) => {
                                self.remove_pending(&RpcId::Num(probe_id));
                                return Err(McpError::Start(self.start_closed_error().await));
                            }
                            Ok(Ok(Err(RpcResponseError::Rpc(err)))) => {
                                saved_init_err = Some(self.cleaner.clean_detail(&err.message));
                            }
                            Err(_) => {
                                self.remove_pending(&RpcId::Num(probe_id));
                                self.remove_pending(&RpcId::Num(init_id));
                                return Err(McpError::Start("MCP server handshake timed out".to_string()));
                            }
                        }
                    }
                }
            } else if probe_open {
                let grace = rem.min(Duration::from_millis(500));
                match tokio::time::timeout(grace, &mut probe_rx).await {
                    Ok(Ok(Ok(val))) => return self.handle_discover_result(&val, deadline).await,
                    Ok(Ok(Err(RpcResponseError::Rpc(err))))
                        if err.code == ERR_UNSUPPORTED_VERSION =>
                    {
                        return self.handle_32022_error(&err, deadline).await;
                    }
                    _ => {
                        self.remove_pending(&RpcId::Num(probe_id));
                        return Err(McpError::Start(
                            saved_init_err
                                .unwrap_or_else(|| "MCP server handshake failed".to_string()),
                        ));
                    }
                }
            } else {
                match tokio::time::timeout(rem, &mut init_rx).await {
                    Ok(Ok(Ok(_))) => {
                        self.is_stateless.store(false, Ordering::SeqCst);
                        let _ = self
                            .tx
                            .try_send(build_notification("notifications/initialized", None));
                        return Ok(());
                    }
                    Ok(Ok(Err(RpcResponseError::Rpc(err)))) => {
                        return Err(McpError::Start(self.cleaner.clean_detail(&err.message)));
                    }
                    Ok(Ok(Err(RpcResponseError::Transport(err)))) => {
                        return Err(McpError::Start(err.to_string()));
                    }
                    Ok(Err(_)) => return Err(McpError::Start(self.start_closed_error().await)),
                    Err(_) => {
                        self.remove_pending(&RpcId::Num(init_id));
                        return Err(McpError::Start(
                            "MCP server handshake timed out".to_string(),
                        ));
                    }
                }
            }
        }

        Err(McpError::Start("MCP server handshake failed".to_string()))
    }

    async fn handle_discover_result(&self, val: &Value, deadline: Instant) -> Result<(), McpError> {
        let supported = extract_discover_versions(val);
        match decide_version(supported.as_deref()) {
            VersionDecision::Stateless => {
                self.is_stateless.store(true, Ordering::SeqCst);
                Ok(())
            }
            VersionDecision::Legacy(ver) => {
                self.is_stateless.store(false, Ordering::SeqCst);
                self.run_legacy_initialize(&ver, deadline).await
            }
            VersionDecision::Unsupported(versions) => {
                Err(format_unsupported_versions(&versions, &self.cleaner))
            }
        }
    }

    async fn handle_32022_error(&self, err: &RpcError, deadline: Instant) -> Result<(), McpError> {
        let supported = extract_error_supported_versions(err);
        match decide_version(Some(&supported)) {
            VersionDecision::Stateless => {
                self.is_stateless.store(true, Ordering::SeqCst);
                Ok(())
            }
            VersionDecision::Legacy(ver) => {
                self.is_stateless.store(false, Ordering::SeqCst);
                self.run_legacy_initialize(&ver, deadline).await
            }
            VersionDecision::Unsupported(versions) => {
                Err(format_unsupported_versions(&versions, &self.cleaner))
            }
        }
    }

    async fn run_legacy_initialize(
        &self,
        protocol_version: &str,
        deadline: Instant,
    ) -> Result<(), McpError> {
        let (init_id, init_rx) = self
            .send_request(
                "initialize",
                json!({
                    "protocolVersion": protocol_version,
                    "capabilities": {},
                    "clientInfo": {
                        "name": "zeal",
                        "version": env!("CARGO_PKG_VERSION"),
                    }
                }),
            )
            .await?;
        let rem = deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(rem, init_rx).await {
            Ok(Ok(Ok(_))) => {
                let _ = self
                    .tx
                    .try_send(build_notification("notifications/initialized", None));
                Ok(())
            }
            Ok(Ok(Err(RpcResponseError::Rpc(err)))) => {
                Err(McpError::Start(self.cleaner.clean_detail(&err.message)))
            }
            Ok(Ok(Err(RpcResponseError::Transport(err)))) => Err(McpError::Start(err.to_string())),
            Ok(Err(_)) => Err(McpError::Start(self.start_closed_error().await)),
            Err(_) => {
                self.remove_pending(&RpcId::Num(init_id));
                Err(McpError::Start(
                    "MCP server initialize timed out".to_string(),
                ))
            }
        }
    }

    async fn list_tools(
        &self,
        max_pages: usize,
        deadline: Instant,
    ) -> Result<Vec<ToolInfo>, McpError> {
        let stateless = self.is_stateless.load(Ordering::SeqCst);
        let mut all_tools = Vec::new();
        let mut cursor: Option<String> = None;

        for _ in 0..max_pages.max(1) {
            let mut params = match &cursor {
                Some(c) => json!({ "cursor": c }),
                None => json!({}),
            };
            if stateless {
                params = with_stateless_meta(params);
            }
            let (req_id, rx) = self.send_request("tools/list", params).await?;
            let rem = deadline.saturating_duration_since(Instant::now());
            let val = match tokio::time::timeout(rem, rx).await {
                Ok(Ok(Ok(v))) => v,
                Ok(Ok(Err(RpcResponseError::Rpc(err)))) => {
                    return Err(McpError::Start(self.cleaner.clean_detail(&err.message)));
                }
                Ok(Ok(Err(RpcResponseError::Transport(err)))) => {
                    return Err(McpError::Start(err.to_string()));
                }
                Ok(Err(_)) => return Err(McpError::Start(self.start_closed_error().await)),
                Err(_) => {
                    self.remove_pending(&RpcId::Num(req_id));
                    return Err(McpError::Start("tools/list timed out".to_string()));
                }
            };

            let page = parse_tools_page(&val, &self.cleaner, false)?;
            all_tools.extend(page.tools);
            self.left_out.fetch_add(page.left_out, Ordering::SeqCst);
            match page.next_cursor {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }

        Ok(all_tools)
    }

    async fn send_request(
        &self,
        method: &str,
        params: Value,
    ) -> Result<(i64, oneshot::Receiver<Result<Value, RpcResponseError>>), McpError> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        {
            let mut map = self
                .pending
                .lock()
                .map_err(|_| McpError::Stopped("internal lock poisoned".to_string()))?;
            map.insert(RpcId::Num(id), tx);
        }
        let msg = build_request(id, method, params);
        match self.tx.try_send(msg) {
            Ok(()) => Ok((id, rx)),
            Err(TrySendError::Full(_)) => {
                self.remove_pending(&RpcId::Num(id));
                Err(McpError::Stopped(INPUT_NOT_READ.to_string()))
            }
            Err(TrySendError::Closed(_)) => {
                self.remove_pending(&RpcId::Num(id));
                Err(McpError::Stopped(self.start_closed_error().await))
            }
        }
    }

    fn remove_pending(&self, id: &RpcId) {
        if let Ok(mut map) = self.pending.lock() {
            map.remove(id);
        }
    }

    async fn start_closed_error(&self) -> String {
        wait_for_stderr(&self.stderr_done).await;
        let stderr = self.stderr_snippet();
        if stderr.is_empty() {
            "MCP server exited during startup".to_string()
        } else {
            format!("MCP server exited during startup: {stderr}")
        }
    }
}

impl Drop for StdioClient {
    fn drop(&mut self) {
        // Close stdin first, then trigger supervisor tree kill.
        self.writer_task.abort();
        let _ = self.stop_tx.try_send(());
        self.reader_task.abort();
        let _ = &self.supervisor_task;
    }
}

fn fail_all_pending(pending: &Arc<Mutex<PendingMap>>, err: McpError) {
    if let Ok(mut map) = pending.lock() {
        for (_, waiter) in map.drain() {
            let _ = waiter.send(Err(RpcResponseError::Transport(err.clone())));
        }
    }
}

/// The last lines on stderr tell why a server ended. They can arrive after stdout closed.
/// The wait is short because a child process may keep the pipe open.
async fn wait_for_stderr(done: &watch::Receiver<()>) {
    let mut done = done.clone();
    let _ =
        tokio::time::timeout(STDERR_WAIT, async { while done.changed().await.is_ok() {} }).await;
}

fn read_cleaned_stderr(tail: &Arc<Mutex<StderrBuffer>>, cleaner: &Cleaner) -> String {
    let raw = tail
        .lock()
        .ok()
        .map(|g| g.complete_tail_text())
        .unwrap_or_default();
    cleaner.clean_stderr_tail(&raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_child_env_os_handles_non_utf8_without_panicking() {
        #[cfg(windows)]
        let bad_val = {
            use std::os::windows::ffi::OsStringExt;
            OsString::from_wide(&[0xD800, b'a' as u16])
        };
        #[cfg(unix)]
        let bad_val = {
            use std::os::unix::ffi::OsStringExt;
            OsString::from_vec(vec![0xff, b'a'])
        };

        let base = vec![
            (OsString::from("KEEP_VAR"), bad_val.clone()),
            (OsString::from("ZEAL_TOKEN"), OsString::from("secret")),
            (OsString::from("MY_SECRET"), OsString::from("secret")),
            (
                OsString::from("OPENROUTER_API_KEY"),
                OsString::from("synth-or"),
            ),
        ];
        let plain = BTreeMap::from([("MCP_PLAIN".to_string(), "ok".to_string())]);
        let resolved = BTreeMap::from([("MCP_RESOLVED".to_string(), "synth-res".to_string())]);
        let out = build_child_env_os(base, &plain, &resolved);
        assert_eq!(out.len(), 3);
        assert!(out.contains(&(OsString::from("KEEP_VAR"), bad_val)));
        assert!(out.contains(&(OsString::from("MCP_PLAIN"), OsString::from("ok"))));
        assert!(out.contains(&(OsString::from("MCP_RESOLVED"), OsString::from("synth-res"))));
    }
}
