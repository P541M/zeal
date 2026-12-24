//! Per-workspace MCP server lifecycle manager.

use crate::client::McpClient;
use crate::{
    Limits, ManagerHooks, McpError, Resolver, ServerSpec, ServerStatus, ToolInfo, ToolResult,
};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use zeal_protocol::McpServerState;

struct ServerSlot {
    spec: ServerSpec,
    generation: u64,
    state: McpServerState,
    client: Option<Arc<McpClient>>,
    tools: Vec<ToolInfo>,
    last_tools: Option<Vec<ToolInfo>>,
    detail: Option<String>,
    consecutive_failures: u32,
    last_activity: Arc<Mutex<Instant>>,
    start_task: Option<JoinHandle<()>>,
    idle_task: Option<JoinHandle<()>>,
}

struct ManagerState {
    next_gen: u64,
    paused: HashMap<PathBuf, usize>,
    servers: HashMap<(PathBuf, String), ServerSlot>,
}

impl ManagerState {
    fn next_generation(&mut self) -> u64 {
        self.next_gen = self.next_gen.wrapping_add(1);
        self.next_gen
    }

    fn is_paused(&self, root: &Path) -> bool {
        self.paused.get(root).copied().unwrap_or(0) > 0
    }
}

struct ManagerInner {
    state: Mutex<ManagerState>,
    hooks: ManagerHooks,
    resolver: Resolver,
    limits: Limits,
    notify_tx: watch::Sender<u64>,
    notify_rx: watch::Receiver<u64>,
}

impl ManagerInner {
    fn bump_notify(&self) {
        let next = self.notify_tx.borrow().wrapping_add(1);
        let _ = self.notify_tx.send(next);
    }
}

/// Guard returned by [`McpManager::pause`]. While held, no `stdio` server starts for the
/// paused workspace. Dropping the guard resumes normal starts.
pub struct McpPause {
    inner: Arc<ManagerInner>,
    canonical_root: PathBuf,
}

impl Drop for McpPause {
    fn drop(&mut self) {
        if let Ok(mut state) = self.inner.state.lock()
            && let Some(count) = state.paused.get_mut(&self.canonical_root)
        {
            *count = count.saturating_sub(1);
            if *count == 0 {
                state.paused.remove(&self.canonical_root);
            }
        }
        self.inner.bump_notify();
    }
}

/// Manages MCP server connections and process lifetimes per workspace.
#[derive(Clone)]
pub struct McpManager {
    inner: Arc<ManagerInner>,
}

impl McpManager {
    /// Creates a new manager with the given lifecycle hooks, secret resolver, and limits.
    #[must_use]
    pub fn new(hooks: ManagerHooks, resolver: Resolver, limits: Limits) -> Self {
        let (notify_tx, notify_rx) = watch::channel(0u64);
        Self {
            inner: Arc::new(ManagerInner {
                state: Mutex::new(ManagerState {
                    next_gen: 0,
                    paused: HashMap::new(),
                    servers: HashMap::new(),
                }),
                hooks,
                resolver,
                limits,
                notify_tx,
                notify_rx,
            }),
        }
    }

    /// Starts missing servers of `root` and stops those not in `specs` or with a changed
    /// configuration. Returns after `wait` at the latest; slow starts continue in the background.
    pub async fn ensure(
        &self,
        root: &Path,
        specs: Vec<ServerSpec>,
        wait: Duration,
    ) -> Vec<ServerStatus> {
        let canonical_root = canonicalize_root(root);
        let mut to_stop: Vec<Arc<McpClient>> = Vec::new();
        let mut to_spawn: Vec<(String, ServerSpec, u64, Option<Arc<McpClient>>)> = Vec::new();

        {
            let Ok(mut state) = self.inner.state.lock() else {
                return Vec::new();
            };

            let wanted_names: HashSet<String> = specs.iter().map(|s| s.name.clone()).collect();
            let removed_keys: Vec<(PathBuf, String)> = state
                .servers
                .keys()
                .filter(|(r, name)| *r == canonical_root && !wanted_names.contains(name))
                .cloned()
                .collect();

            for key in removed_keys {
                if let Some(mut slot) = state.servers.remove(&key) {
                    abort_slot_tasks(&mut slot);
                    if let Some(client) = slot.client.take() {
                        to_stop.push(client);
                    }
                }
            }

            let paused = state.is_paused(&canonical_root);
            let max_failures = self.inner.limits.max_failed_starts;

            for spec in specs {
                let key = (canonical_root.clone(), spec.name.clone());
                let is_stdio = !spec.config.command.is_empty();

                let needs_start = match state.servers.get_mut(&key) {
                    Some(slot) if slot.spec != spec => {
                        // Configuration changed: stop old instance and restart.
                        abort_slot_tasks(slot);
                        let old_client = slot.client.take();
                        slot.spec = spec.clone();
                        slot.consecutive_failures = 0;
                        slot.detail = None;
                        slot.tools.clear();
                        if is_stdio && paused {
                            slot.state = McpServerState::Stopped;
                            if let Some(c) = old_client {
                                to_stop.push(c);
                            }
                            None
                        } else {
                            let generation = state.next_generation();
                            if let Some(slot) = state.servers.get_mut(&key) {
                                slot.generation = generation;
                                slot.state = McpServerState::Starting;
                            }
                            Some((generation, old_client))
                        }
                    }
                    Some(slot) => match slot.state {
                        McpServerState::Ready => {
                            let closed = slot.client.as_ref().is_none_or(|c| c.is_closed());
                            if closed {
                                abort_slot_tasks(slot);
                                let old_client = slot.client.take();
                                if is_stdio && paused {
                                    slot.state = McpServerState::Stopped;
                                    if let Some(c) = old_client {
                                        to_stop.push(c);
                                    }
                                    None
                                } else {
                                    let generation = state.next_generation();
                                    if let Some(slot) = state.servers.get_mut(&key) {
                                        slot.generation = generation;
                                        slot.state = McpServerState::Starting;
                                    }
                                    Some((generation, old_client))
                                }
                            } else {
                                None
                            }
                        }
                        McpServerState::Starting => None,
                        McpServerState::Failed => {
                            if slot.consecutive_failures >= max_failures {
                                None
                            } else if is_stdio && paused {
                                slot.state = McpServerState::Stopped;
                                None
                            } else {
                                abort_slot_tasks(slot);
                                let old_client = slot.client.take();
                                let generation = state.next_generation();
                                if let Some(slot) = state.servers.get_mut(&key) {
                                    slot.generation = generation;
                                    slot.state = McpServerState::Starting;
                                }
                                Some((generation, old_client))
                            }
                        }
                        McpServerState::Stopped
                        | McpServerState::Untrusted
                        | McpServerState::Disabled => {
                            if is_stdio && paused {
                                slot.state = McpServerState::Stopped;
                                None
                            } else {
                                abort_slot_tasks(slot);
                                let old_client = slot.client.take();
                                let generation = state.next_generation();
                                if let Some(slot) = state.servers.get_mut(&key) {
                                    slot.generation = generation;
                                    slot.state = McpServerState::Starting;
                                }
                                Some((generation, old_client))
                            }
                        }
                    },
                    None => {
                        let initial_state = if is_stdio && paused {
                            McpServerState::Stopped
                        } else {
                            McpServerState::Starting
                        };
                        let generation = state.next_generation();
                        state.servers.insert(
                            key.clone(),
                            ServerSlot {
                                spec: spec.clone(),
                                generation,
                                state: initial_state,
                                client: None,
                                tools: Vec::new(),
                                last_tools: None,
                                detail: None,
                                consecutive_failures: 0,
                                last_activity: Arc::new(Mutex::new(Instant::now())),
                                start_task: None,
                                idle_task: None,
                            },
                        );
                        if initial_state == McpServerState::Starting {
                            Some((generation, None))
                        } else {
                            None
                        }
                    }
                };

                if let Some((generation, old_client)) = needs_start {
                    to_spawn.push((spec.name.clone(), spec, generation, old_client));
                }
            }

            // Spawn start tasks and record their handles.
            for (name, spec, generation, old_client) in to_spawn {
                let key = (canonical_root.clone(), name);
                let handle = spawn_start_task(
                    Arc::clone(&self.inner),
                    key.clone(),
                    spec,
                    generation,
                    old_client,
                );
                if let Some(slot) = state.servers.get_mut(&key)
                    && slot.generation == generation
                {
                    slot.start_task = Some(handle);
                }
            }
        }

        // Stop removed servers outside the lock.
        for client in to_stop {
            client.stop().await;
        }

        // Wait up to `wait` for all `Starting` servers in this workspace to settle.
        self.wait_while_starting(&canonical_root, wait).await;
        self.status(&canonical_root)
    }

    /// Calls a tool on a ready MCP server.
    pub async fn call(
        &self,
        root: &Path,
        server: &str,
        tool: &str,
        args: Value,
        cancel: &CancellationToken,
    ) -> Result<ToolResult, McpError> {
        let canonical_root = canonicalize_root(root);
        let key = (canonical_root.clone(), server.to_string());

        let (client, timeout, generation) = {
            let Ok(state) = self.inner.state.lock() else {
                return Err(McpError::Stopped("manager lock poisoned".to_string()));
            };
            let Some(slot) = state.servers.get(&key) else {
                return Err(McpError::Stopped(format!(
                    "MCP server '{server}' is not configured"
                )));
            };
            if slot.state != McpServerState::Ready {
                let reason = slot
                    .detail
                    .clone()
                    .unwrap_or_else(|| format!("MCP server '{server}' is {:?}", slot.state));
                return Err(McpError::Stopped(reason));
            }
            let Some(ref client) = slot.client else {
                return Err(McpError::Stopped(format!(
                    "MCP server '{server}' is not running"
                )));
            };
            touch_activity(&slot.last_activity);
            let timeout = effective_call_timeout(&slot.spec, &self.inner.limits);
            (Arc::clone(client), timeout, slot.generation)
        };

        let result = client.call_tool(tool, args, timeout, cancel).await;

        // Touch activity again upon completion.
        if let Ok(state) = self.inner.state.lock()
            && let Some(slot) = state.servers.get(&key)
            && slot.generation == generation
        {
            touch_activity(&slot.last_activity);
        }

        match &result {
            Err(McpError::Timeout) if client.is_stdio() => {
                // Hanging stdio server is stopped on timeout.
                self.stop_slot_if_generation(&key, generation, Some("call timed out".to_string()))
                    .await;
            }
            Err(McpError::Stopped(reason)) if client.is_stdio() => {
                self.stop_slot_if_generation(&key, generation, Some(reason.clone()))
                    .await;
            }
            _ => {}
        }

        result
    }

    /// Returns the current status snapshot for all servers configured in `root`.
    #[must_use]
    pub fn status(&self, root: &Path) -> Vec<ServerStatus> {
        let canonical_root = canonicalize_root(root);
        let Ok(state) = self.inner.state.lock() else {
            return Vec::new();
        };
        let mut out: Vec<ServerStatus> = state
            .servers
            .iter()
            .filter(|((r, _), _)| *r == canonical_root)
            .map(|((_, name), slot)| ServerStatus {
                name: name.clone(),
                state: slot.state,
                tools: slot.tools.clone(),
                detail: slot.detail.clone(),
            })
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    /// Resets failure count and restarts a named server in `root`, awaiting startup.
    pub async fn restart(&self, root: &Path, server: &str) -> Result<(), McpError> {
        let canonical_root = canonicalize_root(root);
        let key = (canonical_root.clone(), server.to_string());

        let (spec, generation, old_client) = {
            let Ok(mut state) = self.inner.state.lock() else {
                return Err(McpError::Stopped("manager lock poisoned".to_string()));
            };
            let paused = state.is_paused(&canonical_root);
            let generation = state.next_generation();
            let Some(slot) = state.servers.get_mut(&key) else {
                return Err(McpError::Start(format!(
                    "MCP server '{server}' is not configured"
                )));
            };
            if !slot.spec.config.command.is_empty() && paused {
                return Err(McpError::Stopped(
                    "workspace is paused; cannot start stdio server".to_string(),
                ));
            }
            abort_slot_tasks(slot);
            let old_client = slot.client.take();
            slot.consecutive_failures = 0;
            slot.detail = None;
            slot.tools.clear();
            slot.generation = generation;
            slot.state = McpServerState::Starting;
            let spec = slot.spec.clone();
            let handle = spawn_start_task(
                Arc::clone(&self.inner),
                key.clone(),
                spec.clone(),
                generation,
                old_client.clone(),
            );
            slot.start_task = Some(handle);
            (spec, generation, old_client)
        };
        let _ = (spec, old_client);

        let wait = self.inner.limits.start_timeout + Duration::from_secs(2);
        let mut rx = self.inner.notify_rx.clone();
        let _ = tokio::time::timeout(wait, async {
            loop {
                let done = {
                    let Ok(state) = self.inner.state.lock() else {
                        return;
                    };
                    state.servers.get(&key).is_none_or(|s| {
                        s.generation != generation || s.state != McpServerState::Starting
                    })
                };
                if done {
                    return;
                }
                if rx.changed().await.is_err() {
                    return;
                }
            }
        })
        .await;

        let Ok(state) = self.inner.state.lock() else {
            return Err(McpError::Stopped("manager lock poisoned".to_string()));
        };
        match state.servers.get(&key) {
            Some(slot) if slot.state == McpServerState::Ready => Ok(()),
            Some(slot) => {
                Err(McpError::Start(slot.detail.clone().unwrap_or_else(|| {
                    "MCP server failed to restart".to_string()
                })))
            }
            None => Err(McpError::Stopped("MCP server was removed".to_string())),
        }
    }

    /// Stops all servers in `root` matching `which` and waits for them to exit.
    pub async fn stop_where(&self, root: &Path, which: impl Fn(&ServerSpec) -> bool) {
        let canonical_root = canonicalize_root(root);
        let mut to_stop = Vec::new();
        {
            let Ok(mut state) = self.inner.state.lock() else {
                return;
            };
            let keys: Vec<(PathBuf, String)> = state
                .servers
                .iter()
                .filter(|((r, _), slot)| *r == canonical_root && which(&slot.spec))
                .map(|(k, _)| k.clone())
                .collect();
            for key in keys {
                let next_gen = state.next_generation();
                if let Some(slot) = state.servers.get_mut(&key) {
                    abort_slot_tasks(slot);
                    slot.generation = next_gen;
                    slot.state = McpServerState::Stopped;
                    if let Some(c) = slot.client.take() {
                        to_stop.push(c);
                    }
                }
            }
        }
        self.inner.bump_notify();
        for client in to_stop {
            client.stop().await;
        }
    }

    /// Stops all `stdio` servers in `root` and prevents any new `stdio` server from starting
    /// until the returned [`McpPause`] guard is dropped.
    pub async fn pause(&self, root: &Path) -> McpPause {
        let canonical_root = canonicalize_root(root);
        let mut to_stop = Vec::new();
        {
            let Ok(mut state) = self.inner.state.lock() else {
                return McpPause {
                    inner: Arc::clone(&self.inner),
                    canonical_root,
                };
            };
            *state.paused.entry(canonical_root.clone()).or_insert(0) += 1;
            let keys: Vec<(PathBuf, String)> = state
                .servers
                .iter()
                .filter(|((r, _), slot)| {
                    *r == canonical_root && !slot.spec.config.command.is_empty()
                })
                .map(|(k, _)| k.clone())
                .collect();
            for key in keys {
                let next_gen = state.next_generation();
                if let Some(slot) = state.servers.get_mut(&key) {
                    abort_slot_tasks(slot);
                    slot.generation = next_gen;
                    slot.state = McpServerState::Stopped;
                    if let Some(c) = slot.client.take() {
                        to_stop.push(c);
                    }
                }
            }
        }
        self.inner.bump_notify();
        for client in to_stop {
            client.stop().await;
        }
        McpPause {
            inner: Arc::clone(&self.inner),
            canonical_root,
        }
    }

    /// Stops every managed server across all workspaces and waits for exit.
    pub async fn shutdown(&self) {
        let mut to_stop = Vec::new();
        {
            let Ok(mut state) = self.inner.state.lock() else {
                return;
            };
            for (_, mut slot) in state.servers.drain() {
                abort_slot_tasks(&mut slot);
                if let Some(c) = slot.client.take() {
                    to_stop.push(c);
                }
            }
        }
        self.inner.bump_notify();
        for client in to_stop {
            client.stop().await;
        }
    }

    async fn wait_while_starting(&self, canonical_root: &Path, wait: Duration) {
        let mut rx = self.inner.notify_rx.clone();
        let _ = tokio::time::timeout(wait, async {
            loop {
                let any_starting = {
                    let Ok(state) = self.inner.state.lock() else {
                        return;
                    };
                    state.servers.iter().any(|((r, _), slot)| {
                        r == canonical_root && slot.state == McpServerState::Starting
                    })
                };
                if !any_starting {
                    return;
                }
                if rx.changed().await.is_err() {
                    return;
                }
            }
        })
        .await;
    }

    async fn stop_slot_if_generation(
        &self,
        key: &(PathBuf, String),
        generation: u64,
        detail: Option<String>,
    ) {
        let client = {
            let Ok(mut state) = self.inner.state.lock() else {
                return;
            };
            let next_gen = state.next_generation();
            let Some(slot) = state.servers.get_mut(key) else {
                return;
            };
            if slot.generation != generation {
                return;
            }
            abort_slot_tasks(slot);
            slot.generation = next_gen;
            slot.state = McpServerState::Stopped;
            slot.detail = detail;
            slot.client.take()
        };
        self.inner.bump_notify();
        if let Some(c) = client {
            c.stop().await;
        }
    }
}

fn spawn_start_task(
    inner: Arc<ManagerInner>,
    key: (PathBuf, String),
    spec: ServerSpec,
    generation: u64,
    old_client: Option<Arc<McpClient>>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        if let Some(old) = old_client {
            old.stop().await;
        }

        let connect_result =
            McpClient::connect(&spec, &inner.resolver, &inner.hooks, &inner.limits).await;

        let mut stale_client: Option<Arc<McpClient>> = None;
        let mut notify_tools_changed: Option<String> = None;

        {
            let Ok(mut state) = inner.state.lock() else {
                if let Ok((c, _)) = connect_result {
                    c.stop().await;
                }
                return;
            };

            let is_current = state
                .servers
                .get(&key)
                .is_some_and(|s| s.generation == generation);

            if !is_current {
                if let Ok((c, _)) = connect_result {
                    stale_client = Some(Arc::new(c));
                }
            } else if let Some(slot) = state.servers.get_mut(&key) {
                match connect_result {
                    Ok((client, tools)) => {
                        let client = Arc::new(client);
                        let changed = slot.last_tools.as_ref().is_some_and(|prev| *prev != tools);
                        if changed {
                            notify_tools_changed = Some(key.1.clone());
                        }
                        slot.last_tools = Some(tools.clone());
                        slot.tools = tools;
                        slot.client = Some(Arc::clone(&client));
                        slot.state = McpServerState::Ready;
                        slot.detail = None;
                        slot.consecutive_failures = 0;
                        touch_activity(&slot.last_activity);
                        let idle_handle = spawn_idle_watcher(
                            Arc::downgrade(&inner),
                            key.clone(),
                            generation,
                            Arc::clone(&slot.last_activity),
                            inner.limits.idle_timeout,
                        );
                        slot.idle_task = Some(idle_handle);
                    }
                    Err(err) => {
                        slot.state = McpServerState::Failed;
                        slot.consecutive_failures = slot.consecutive_failures.saturating_add(1);
                        slot.detail = Some(err.to_string());
                        slot.client = None;
                    }
                }
            }
        }

        inner.bump_notify();

        if let Some(c) = stale_client {
            c.stop().await;
        }
        if let Some(server_name) = notify_tools_changed {
            (inner.hooks.tools_changed)(&server_name);
        }
    })
}

fn spawn_idle_watcher(
    weak_inner: Weak<ManagerInner>,
    key: (PathBuf, String),
    generation: u64,
    last_activity: Arc<Mutex<Instant>>,
    idle_timeout: Duration,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let last = last_activity
                .lock()
                .map(|g| *g)
                .unwrap_or_else(|_| Instant::now());
            let deadline = last + idle_timeout;
            if Instant::now() < deadline {
                tokio::time::sleep_until(deadline).await;
                continue;
            }

            let Some(inner) = weak_inner.upgrade() else {
                return;
            };

            let client_to_stop = {
                let Ok(mut state) = inner.state.lock() else {
                    return;
                };
                // Re-check activity under lock.
                let latest = last_activity
                    .lock()
                    .map(|g| *g)
                    .unwrap_or_else(|_| Instant::now());
                if Instant::now() < latest + idle_timeout {
                    continue;
                }
                let next_gen = state.next_generation();
                let Some(slot) = state.servers.get_mut(&key) else {
                    return;
                };
                if slot.generation != generation || slot.state != McpServerState::Ready {
                    return;
                }
                slot.generation = next_gen;
                slot.state = McpServerState::Stopped;
                slot.client.take()
            };

            inner.bump_notify();
            if let Some(c) = client_to_stop {
                c.stop().await;
            }
            return;
        }
    })
}

fn abort_slot_tasks(slot: &mut ServerSlot) {
    if let Some(t) = slot.start_task.take() {
        t.abort();
    }
    if let Some(t) = slot.idle_task.take() {
        t.abort();
    }
}

fn touch_activity(last_activity: &Arc<Mutex<Instant>>) {
    if let Ok(mut guard) = last_activity.lock() {
        *guard = Instant::now();
    }
}

fn effective_call_timeout(spec: &ServerSpec, limits: &Limits) -> Duration {
    match spec.config.timeout_secs {
        Some(secs) => Duration::from_secs(secs).min(limits.max_call_timeout),
        None => limits.call_timeout.min(limits.max_call_timeout),
    }
}

fn canonicalize_root(root: &Path) -> PathBuf {
    std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf())
}
