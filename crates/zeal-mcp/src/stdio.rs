//! Stdio MCP transport: process spawning, environment scrubbing, framing, and supervision.

use crate::clean::Cleaner;
use crate::rpc::{
    ERR_METHOD_NOT_FOUND, IncomingMessage, LineRead, PROTOCOL_LEGACY, PROTOCOL_STATELESS, RpcError,
    RpcId, build_error_response, build_notification, build_request, build_result_response,
    extract_id_from_prefix, is_unsupported_version_error, parse_message, parse_tool_result,
    parse_tools_page, read_bounded_line,
};
use crate::{Limits, ManagerHooks, McpError, ServerSpec, ToolInfo, ToolResult};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tracing::debug;
use zeal_process::{ManagedChild, resolve_outside_workspace, scrubbed_child_env};

const STDERR_TAIL_BYTES: usize = 2048;

const PROVIDER_KEY_VARS: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "OPENAI_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
];

const SENSITIVE_SUBSTRINGS: &[&str] = &["TOKEN", "SECRET", "PASSWORD", "_KEY"];

/// Builds the scrubbed child environment for an MCP stdio server.
///
/// Removes `ZEAL_*`, provider API keys, and any variable whose name contains
/// `TOKEN`, `SECRET`, `PASSWORD`, or `_KEY`, then applies explicitly configured
/// `plain_env` (`env`) and `resolved_env` (`env_from`).
#[must_use]
pub fn build_child_env(
    base_env: Vec<(String, String)>,
    plain_env: &BTreeMap<String, String>,
    resolved_env: &BTreeMap<String, String>,
) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = scrubbed_child_env(base_env)
        .into_iter()
        .filter(|(k, _)| !is_sensitive_env_name(k))
        .collect();

    for (k, v) in plain_env {
        set_env_var(&mut env, k, v);
    }
    for (k, v) in resolved_env {
        set_env_var(&mut env, k, v);
    }
    env
}

fn is_sensitive_env_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    if PROVIDER_KEY_VARS.contains(&upper.as_str()) {
        return true;
    }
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

enum RpcResponseError {
    Rpc(RpcError),
    Transport(McpError),
}

type PendingMap = HashMap<RpcId, oneshot::Sender<Result<Value, RpcResponseError>>>;

/// Active stdio MCP server connection and process supervisor.
pub struct StdioClient {
    next_id: AtomicI64,
    pending: Arc<Mutex<PendingMap>>,
    tx: mpsc::UnboundedSender<Value>,
    closed: Arc<AtomicBool>,
    cleaner: Cleaner,
    stderr_tail: Arc<Mutex<Vec<u8>>>,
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

        let mut env_vars =
            build_child_env(std::env::vars().collect(), &spec.config.env, resolved_env);
        #[cfg(windows)]
        set_env_var(&mut env_vars, "NoDefaultCurrentDirectoryInExePath", "1");

        let mut cmd = Command::new(&resolved);
        cmd.args(&spec.config.command[1..]);
        cmd.current_dir(&spec.cwd);
        cmd.env_clear();
        cmd.envs(env_vars);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = ManagedChild::spawn(&mut cmd)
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

        let (tx, mut rx) = mpsc::unbounded_channel::<Value>();
        let (stop_tx, mut stop_rx) = mpsc::channel::<()>(1);
        let (stopped_tx, stopped_rx) = watch::channel(false);
        let pending: Arc<Mutex<PendingMap>> = Arc::new(Mutex::new(HashMap::new()));
        let closed = Arc::new(AtomicBool::new(false));
        let stderr_tail = Arc::new(Mutex::new(Vec::<u8>::new()));

        let stderr_task = stderr.map(|mut err_pipe| {
            let tail = Arc::clone(&stderr_tail);
            tokio::spawn(async move {
                let mut buf = [0u8; 512];
                loop {
                    match err_pipe.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if let Ok(mut guard) = tail.lock() {
                                guard.extend_from_slice(&buf[..n]);
                                if guard.len() > STDERR_TAIL_BYTES {
                                    let excess = guard.len() - STDERR_TAIL_BYTES;
                                    guard.drain(..excess);
                                }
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
                        if let Some(id) = extract_id_from_prefix(&prefix) {
                            if let Ok(mut map) = reader_pending.lock()
                                && let Some(waiter) = map.remove(&id)
                            {
                                let _ = waiter.send(Err(RpcResponseError::Transport(
                                    McpError::Protocol(err_msg),
                                )));
                            }
                        } else {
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
                                if method == "ping" {
                                    let _ = reader_tx.send(build_result_response(&id, json!({})));
                                } else {
                                    debug!(method = %method, "refusing unsupported MCP server request");
                                    let _ = reader_tx.send(build_error_response(
                                        &id,
                                        ERR_METHOD_NOT_FOUND,
                                        "method not supported",
                                    ));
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
                    // Graceful wait before hard tree kill.
                    let exited = tokio::time::timeout(shutdown_timeout, child.wait()).await;
                    if exited.is_err() {
                        child.kill_tree();
                        let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
                    }
                }
                _ = child.wait() => {
                    // Ensure any lingering grandchildren are also cleaned up.
                    child.kill_tree();
                }
            }
            if let Some(t) = stderr_task {
                t.abort();
            }
            sup_closed.store(true, Ordering::SeqCst);
            (on_exit)(pid);
            let _ = stopped_tx.send(true);
        });

        let client = Self {
            next_id: AtomicI64::new(1),
            pending,
            tx,
            closed,
            cleaner,
            stderr_tail,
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

    /// Returns whether the stdio transport has closed.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// Returns a cleaned snippet of recent stderr output.
    #[must_use]
    pub fn stderr_snippet(&self) -> String {
        read_cleaned_stderr(&self.stderr_tail, &self.cleaner)
    }

    /// Stops the server process tree and waits for `on_exit` to finish.
    pub async fn stop(&self) {
        // Close stdin first so well-behaved servers exit gracefully on EOF.
        self.writer_task.abort();
        let _ = self.stop_tx.try_send(());
        let mut rx = self.stopped_rx.clone();
        let _ = tokio::time::timeout(Duration::from_secs(5), rx.wait_for(|&stopped| stopped)).await;
        self.reader_task.abort();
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

        let (req_id, rx) = self.send_request(
            "tools/call",
            json!({
                "name": tool,
                "arguments": args,
            }),
        )?;

        tokio::select! {
            biased;
            () = cancel.cancelled() => {
                self.remove_pending(&RpcId::Num(req_id));
                let _ = self.tx.send(build_notification(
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
        let (probe_id, mut probe_rx) = self.send_request(
            "server/discover",
            json!({ "protocolVersion": PROTOCOL_STATELESS }),
        )?;

        let remaining = deadline.saturating_duration_since(Instant::now());
        let first_wait = probe_timeout.min(remaining);

        match tokio::time::timeout(first_wait, &mut probe_rx).await {
            Ok(Ok(Ok(_))) => return Ok(()),
            Ok(Ok(Err(RpcResponseError::Rpc(err)))) if is_unsupported_version_error(&err) => {
                return Ok(());
            }
            Ok(Ok(Err(RpcResponseError::Transport(err)))) => {
                return Err(McpError::Start(err.to_string()));
            }
            Ok(Err(_)) => {
                return Err(McpError::Start(self.start_closed_error()));
            }
            Ok(Ok(Err(RpcResponseError::Rpc(_)))) => {
                // Probe returned a normal RPC error (e.g. -32601): fall back to legacy initialize.
                return self.run_legacy_initialize(deadline).await;
            }
            Err(_) => {
                // Probe timed out (silence): keep probe_rx open and send legacy initialize.
            }
        }

        let (init_id, mut init_rx) = self.send_request(
            "initialize",
            json!({
                "protocolVersion": PROTOCOL_LEGACY,
                "capabilities": {},
                "clientInfo": {
                    "name": "zeal",
                    "version": env!("CARGO_PKG_VERSION"),
                }
            }),
        )?;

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
                    res = tokio::time::timeout(rem, &mut probe_rx) => {
                        probe_open = false;
                        match res {
                            Ok(Ok(Ok(_))) => {
                                // Late probe succeeded -> modern stateless server!
                                self.remove_pending(&RpcId::Num(init_id));
                                return Ok(());
                            }
                            Ok(Ok(Err(RpcResponseError::Rpc(err)))) if is_unsupported_version_error(&err) => {
                                self.remove_pending(&RpcId::Num(init_id));
                                return Ok(());
                            }
                            Ok(Ok(Err(RpcResponseError::Transport(err)))) => {
                                self.remove_pending(&RpcId::Num(init_id));
                                return Err(McpError::Start(err.to_string()));
                            }
                            Ok(Err(_)) => {
                                self.remove_pending(&RpcId::Num(init_id));
                                return Err(McpError::Start(self.start_closed_error()));
                            }
                            Ok(Ok(Err(RpcResponseError::Rpc(_)))) => {
                                // Probe rejected; keep waiting for initialize.
                            }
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
                                let _ = self.tx.send(build_notification("notifications/initialized", None));
                                return Ok(());
                            }
                            Ok(Ok(Err(RpcResponseError::Transport(err)))) => {
                                self.remove_pending(&RpcId::Num(probe_id));
                                return Err(McpError::Start(err.to_string()));
                            }
                            Ok(Err(_)) => {
                                self.remove_pending(&RpcId::Num(probe_id));
                                return Err(McpError::Start(self.start_closed_error()));
                            }
                            Ok(Ok(Err(RpcResponseError::Rpc(err)))) => {
                                // Save error, but keep waiting briefly in case late probe arrives.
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
                // initialize already errored; give a short grace window for a late probe reply.
                let grace = rem.min(Duration::from_millis(500));
                match tokio::time::timeout(grace, &mut probe_rx).await {
                    Ok(Ok(Ok(_))) => return Ok(()),
                    Ok(Ok(Err(RpcResponseError::Rpc(err))))
                        if is_unsupported_version_error(&err) =>
                    {
                        return Ok(());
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
                // probe already rejected; wait for initialize.
                match tokio::time::timeout(rem, &mut init_rx).await {
                    Ok(Ok(Ok(_))) => {
                        let _ = self
                            .tx
                            .send(build_notification("notifications/initialized", None));
                        return Ok(());
                    }
                    Ok(Ok(Err(RpcResponseError::Rpc(err)))) => {
                        return Err(McpError::Start(self.cleaner.clean_detail(&err.message)));
                    }
                    Ok(Ok(Err(RpcResponseError::Transport(err)))) => {
                        return Err(McpError::Start(err.to_string()));
                    }
                    Ok(Err(_)) => return Err(McpError::Start(self.start_closed_error())),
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

    async fn run_legacy_initialize(&self, deadline: Instant) -> Result<(), McpError> {
        let (init_id, init_rx) = self.send_request(
            "initialize",
            json!({
                "protocolVersion": PROTOCOL_LEGACY,
                "capabilities": {},
                "clientInfo": {
                    "name": "zeal",
                    "version": env!("CARGO_PKG_VERSION"),
                }
            }),
        )?;
        let rem = deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(rem, init_rx).await {
            Ok(Ok(Ok(_))) => {
                let _ = self
                    .tx
                    .send(build_notification("notifications/initialized", None));
                Ok(())
            }
            Ok(Ok(Err(RpcResponseError::Rpc(err)))) => {
                Err(McpError::Start(self.cleaner.clean_detail(&err.message)))
            }
            Ok(Ok(Err(RpcResponseError::Transport(err)))) => Err(McpError::Start(err.to_string())),
            Ok(Err(_)) => Err(McpError::Start(self.start_closed_error())),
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
        let mut all_tools = Vec::new();
        let mut cursor: Option<String> = None;

        for _ in 0..max_pages.max(1) {
            let params = match &cursor {
                Some(c) => json!({ "cursor": c }),
                None => json!({}),
            };
            let (req_id, rx) = self.send_request("tools/list", params)?;
            let rem = deadline.saturating_duration_since(Instant::now());
            let val = match tokio::time::timeout(rem, rx).await {
                Ok(Ok(Ok(v))) => v,
                Ok(Ok(Err(RpcResponseError::Rpc(err)))) => {
                    return Err(McpError::Start(self.cleaner.clean_detail(&err.message)));
                }
                Ok(Ok(Err(RpcResponseError::Transport(err)))) => {
                    return Err(McpError::Start(err.to_string()));
                }
                Ok(Err(_)) => return Err(McpError::Start(self.start_closed_error())),
                Err(_) => {
                    self.remove_pending(&RpcId::Num(req_id));
                    return Err(McpError::Start("tools/list timed out".to_string()));
                }
            };

            let (page_tools, next_cursor) = parse_tools_page(&val, &self.cleaner)?;
            all_tools.extend(page_tools);
            match next_cursor {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }

        Ok(all_tools)
    }

    fn send_request(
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
        if self.tx.send(msg).is_err() {
            self.remove_pending(&RpcId::Num(id));
            return Err(McpError::Stopped(self.start_closed_error()));
        }
        Ok((id, rx))
    }

    fn remove_pending(&self, id: &RpcId) {
        if let Ok(mut map) = self.pending.lock() {
            map.remove(id);
        }
    }

    fn start_closed_error(&self) -> String {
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
        let _ = self.stop_tx.try_send(());
        self.reader_task.abort();
        self.writer_task.abort();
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

fn read_cleaned_stderr(tail: &Arc<Mutex<Vec<u8>>>, cleaner: &Cleaner) -> String {
    let raw = tail
        .lock()
        .ok()
        .map(|g| String::from_utf8_lossy(&g).into_owned())
        .unwrap_or_default();
    cleaner.clean_detail(&raw)
}
