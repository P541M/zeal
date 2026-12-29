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

/// Time to kill a server and read its last output, on top of the time it gets to stop itself.
const STOP_MARGIN: Duration = Duration::from_secs(3);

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
    /// Workspaces whose servers must not stop as idle, with the number of guards.
    in_use: HashMap<PathBuf, usize>,
    servers: HashMap<(PathBuf, String), ServerSlot>,
    /// Count of live spawned child processes per `(canonical_root, server_name)`.
    live_procs: HashMap<(PathBuf, String), usize>,
}

impl ManagerState {
    fn next_generation(&mut self) -> u64 {
        self.next_gen = self.next_gen.wrapping_add(1);
        self.next_gen
    }

    fn is_paused(&self, root: &Path) -> bool {
        self.paused.get(root).copied().unwrap_or(0) > 0
    }

    fn live_count(&self, key: &(PathBuf, String)) -> usize {
        self.live_procs.get(key).copied().unwrap_or(0)
    }
}

struct ManagerInner {
    state: Mutex<ManagerState>,
    hooks: ManagerHooks,
    resolver: Resolver,
    limits: Limits,
    /// Start tasks that still exist. An aborted task can get as far as spawning its process
    /// before it ends, so waiting for processes alone is not enough. [`StartGuard`] may drop
    /// while `state` is locked, so `state` is never locked while this is.
    starting: Mutex<HashMap<(PathBuf, String), usize>>,
    notify_tx: watch::Sender<u64>,
    notify_rx: watch::Receiver<u64>,
}

/// Counts one start task until its future is dropped, also when it is aborted.
struct StartGuard {
    inner: Arc<ManagerInner>,
    key: (PathBuf, String),
}

impl StartGuard {
    fn new(inner: Arc<ManagerInner>, key: (PathBuf, String)) -> Self {
        if let Ok(mut starting) = inner.starting.lock() {
            *starting.entry(key.clone()).or_insert(0) += 1;
        }
        Self { inner, key }
    }
}

impl Drop for StartGuard {
    fn drop(&mut self) {
        if let Ok(mut starting) = self.inner.starting.lock()
            && let Some(count) = starting.get_mut(&self.key)
        {
            *count = count.saturating_sub(1);
            if *count == 0 {
                starting.remove(&self.key);
            }
        }
        self.inner.bump_notify();
    }
}

impl ManagerInner {
    /// Servers of `root`, or of all workspaces, that left the configuration but have not
    /// ended yet. Another caller is stopping them.
    fn leaving(&self, state: &ManagerState, root: Option<&Path>) -> Vec<(PathBuf, String)> {
        let starting: Vec<(PathBuf, String)> = self
            .starting
            .lock()
            .map(|starting| starting.keys().cloned().collect())
            .unwrap_or_default();
        state
            .live_procs
            .keys()
            .cloned()
            .chain(starting)
            .filter(|key| root.is_none_or(|root| key.0 == root))
            .filter(|key| !state.servers.contains_key(key))
            .collect()
    }

    fn has_start_task(&self, key: &(PathBuf, String)) -> bool {
        self.starting
            .lock()
            .is_ok_and(|starting| starting.contains_key(key))
    }

    fn bump_notify(&self) {
        let next = self.notify_tx.borrow().wrapping_add(1);
        let _ = self.notify_tx.send(next);
    }

    /// Returns `ManagerHooks` wrapped to track live child process counts for `key`.
    fn tracked_hooks(self: &Arc<Self>, key: (PathBuf, String)) -> ManagerHooks {
        let inner_spawn = Arc::clone(self);
        let key_spawn = key.clone();
        let inner_exit = Arc::clone(self);
        let key_exit = key;
        ManagerHooks {
            on_spawn: Arc::new(move |pid| {
                if let Ok(mut state) = inner_spawn.state.lock() {
                    *state.live_procs.entry(key_spawn.clone()).or_insert(0) += 1;
                }
                inner_spawn.bump_notify();
                (inner_spawn.hooks.on_spawn)(pid);
            }),
            on_exit: Arc::new(move |pid| {
                (inner_exit.hooks.on_exit)(pid);
                if let Ok(mut state) = inner_exit.state.lock()
                    && let Some(count) = state.live_procs.get_mut(&key_exit)
                {
                    *count = count.saturating_sub(1);
                    if *count == 0 {
                        state.live_procs.remove(&key_exit);
                    }
                }
                inner_exit.bump_notify();
            }),
            tools_changed: Arc::clone(&self.hooks.tools_changed),
        }
    }
}

/// Guard returned by [`McpManager::pause`]. While held, no `stdio` server starts for the
/// paused workspace. Dropping the guard resumes normal starts.
pub struct McpPause {
    inner: Arc<ManagerInner>,
    canonical_root: PathBuf,
    all_stopped: bool,
}

impl McpPause {
    /// Whether every `stdio` server of the workspace has ended. If not, one may still use files.
    #[must_use]
    pub fn all_stopped(&self) -> bool {
        self.all_stopped
    }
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

/// Guard returned by [`McpManager::keep_running`]. While held, no server of the workspace
/// stops for being idle.
pub struct McpInUse {
    inner: Arc<ManagerInner>,
    canonical_root: PathBuf,
}

impl Drop for McpInUse {
    fn drop(&mut self) {
        let Ok(mut state) = self.inner.state.lock() else {
            return;
        };
        if let Some(count) = state.in_use.get_mut(&self.canonical_root) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                state.in_use.remove(&self.canonical_root);
            }
        }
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
                    in_use: HashMap::new(),
                    servers: HashMap::new(),
                    live_procs: HashMap::new(),
                }),
                hooks,
                resolver,
                limits,
                starting: Mutex::new(HashMap::new()),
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
        self.apply(&canonical_root, specs, true).await;
        self.wait_while_starting(&canonical_root, None, wait).await;
        self.status(&canonical_root)
    }

    /// Like [`ensure`](Self::ensure) for a single server; leaves all others alone.
    pub async fn ensure_one(
        &self,
        root: &Path,
        spec: ServerSpec,
        wait: Duration,
    ) -> Option<ServerStatus> {
        let canonical_root = canonicalize_root(root);
        let server = spec.name.clone();
        self.apply(&canonical_root, vec![spec], false).await;
        self.wait_for(&canonical_root, &server, wait).await
    }

    /// Waits until `server` is no longer starting, for `wait` at most, and returns its status.
    pub async fn wait_for(
        &self,
        root: &Path,
        server: &str,
        wait: Duration,
    ) -> Option<ServerStatus> {
        let canonical_root = canonicalize_root(root);
        self.wait_while_starting(&canonical_root, Some(server), wait)
            .await;
        self.status(&canonical_root)
            .into_iter()
            .find(|status| status.name == server)
    }

    /// Longest time that a server may take to start.
    #[must_use]
    pub fn start_timeout(&self) -> Duration {
        self.inner.limits.start_timeout
    }

    async fn apply(&self, canonical_root: &Path, specs: Vec<ServerSpec>, stop_missing: bool) {
        let canonical_root = canonical_root.to_path_buf();
        let mut to_stop: Vec<Arc<McpClient>> = Vec::new();
        let mut removed_keys_to_wait: Vec<(PathBuf, String)> = Vec::new();
        let mut to_spawn: Vec<(String, ServerSpec, u64, Option<Arc<McpClient>>)> = Vec::new();

        {
            let Ok(mut state) = self.inner.state.lock() else {
                return;
            };

            let wanted_names: HashSet<String> = specs.iter().map(|s| s.name.clone()).collect();
            let removed_keys: Vec<(PathBuf, String)> = state
                .servers
                .keys()
                .filter(|(r, name)| {
                    stop_missing && *r == canonical_root && !wanted_names.contains(name)
                })
                .cloned()
                .collect();

            for key in removed_keys {
                if let Some(mut slot) = state.servers.remove(&key) {
                    abort_slot_tasks(&mut slot);
                    if let Some(client) = slot.client.take() {
                        to_stop.push(client);
                    }
                    removed_keys_to_wait.push(key);
                }
            }

            let paused = state.is_paused(&canonical_root);
            let max_failures = self.inner.limits.max_failed_starts;

            for spec in specs {
                let key = (canonical_root.clone(), spec.name.clone());
                let is_stdio = !spec.config.command.is_empty();

                let needs_start = match state.servers.get_mut(&key) {
                    Some(slot) if slot.spec != spec => {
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

        for client in to_stop {
            client.stop().await;
        }
        if !removed_keys_to_wait.is_empty() {
            self.wait_or_warn(&removed_keys_to_wait).await;
        }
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

        if let Ok(state) = self.inner.state.lock()
            && let Some(slot) = state.servers.get(&key)
            && slot.generation == generation
        {
            touch_activity(&slot.last_activity);
        }

        match &result {
            Err(McpError::Timeout) if client.is_stdio() => {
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

    /// Keeps the servers of `root` from stopping as idle until the guard drops. A turn holds
    /// it, because an approval or a long command can take longer than the idle limit.
    #[must_use]
    pub fn keep_running(&self, root: &Path) -> McpInUse {
        let canonical_root = canonicalize_root(root);
        if let Ok(mut state) = self.inner.state.lock() {
            *state.in_use.entry(canonical_root.clone()).or_insert(0) += 1;
        }
        McpInUse {
            inner: Arc::clone(&self.inner),
            canonical_root,
        }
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
                left_out: slot.client.as_ref().map_or(0, |client| client.left_out()),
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

        let generation = {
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
                spec,
                generation,
                old_client,
            );
            slot.start_task = Some(handle);
            generation
        };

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

    /// Stops all servers in `root` matching `which` and waits until every affected
    /// process (including any still in handshake) has exited.
    pub async fn stop_where(&self, root: &Path, which: impl Fn(&ServerSpec) -> bool) {
        let canonical_root = canonicalize_root(root);
        let mut to_stop = Vec::new();
        let mut affected_keys = Vec::new();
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
                    affected_keys.push(key);
                }
            }
            affected_keys.extend(self.inner.leaving(&state, Some(&canonical_root)));
        }
        self.inner.bump_notify();
        for client in to_stop {
            client.stop().await;
        }
        self.wait_or_warn(&affected_keys).await;
    }

    /// Stops any server whose name is in `names` across all workspaces and waits until
    /// every affected process (including any still in handshake) has exited.
    pub async fn stop_named_all(&self, names: &[String]) {
        if names.is_empty() {
            return;
        }
        let wanted: HashSet<&str> = names.iter().map(String::as_str).collect();
        let mut to_stop = Vec::new();
        let mut affected_keys = Vec::new();
        {
            let Ok(mut state) = self.inner.state.lock() else {
                return;
            };
            let keys: Vec<(PathBuf, String)> = state
                .servers
                .keys()
                .filter(|(_, name)| wanted.contains(name.as_str()))
                .cloned()
                .collect();
            for key in keys {
                if let Some(mut slot) = state.servers.remove(&key) {
                    abort_slot_tasks(&mut slot);
                    if let Some(c) = slot.client.take() {
                        to_stop.push(c);
                    }
                    affected_keys.push(key);
                }
            }
            affected_keys.extend(
                self.inner
                    .leaving(&state, None)
                    .into_iter()
                    .filter(|(_, name)| wanted.contains(name.as_str())),
            );
        }
        self.inner.bump_notify();
        for client in to_stop {
            client.stop().await;
        }
        self.wait_or_warn(&affected_keys).await;
    }

    /// Stops all `stdio` servers in `root` (waiting until every process, including any
    /// still in handshake, has exited) and blocks new `stdio` starts until [`McpPause`] drops.
    pub async fn pause(&self, root: &Path) -> McpPause {
        let canonical_root = canonicalize_root(root);
        let mut to_stop = Vec::new();
        let mut affected_keys = Vec::new();
        {
            let Ok(mut state) = self.inner.state.lock() else {
                return McpPause {
                    inner: Arc::clone(&self.inner),
                    canonical_root,
                    all_stopped: false,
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
                    affected_keys.push(key);
                }
            }
            affected_keys.extend(self.inner.leaving(&state, Some(&canonical_root)));
        }
        self.inner.bump_notify();
        for client in to_stop {
            client.stop().await;
        }
        let all_stopped = self.wait_for_live_procs(&affected_keys).await;
        McpPause {
            inner: Arc::clone(&self.inner),
            canonical_root,
            all_stopped,
        }
    }

    /// Stops every managed server across all workspaces and waits until all processes exit.
    pub async fn shutdown(&self) {
        let mut to_stop = Vec::new();
        let mut all_keys = Vec::new();
        {
            let Ok(mut state) = self.inner.state.lock() else {
                return;
            };
            for (key, mut slot) in state.servers.drain() {
                abort_slot_tasks(&mut slot);
                if let Some(c) = slot.client.take() {
                    to_stop.push(c);
                }
                all_keys.push(key);
            }
            all_keys.extend(self.inner.leaving(&state, None));
        }
        self.inner.bump_notify();
        for client in to_stop {
            client.stop().await;
        }
        self.wait_or_warn(&all_keys).await;
    }

    async fn wait_or_warn(&self, keys: &[(PathBuf, String)]) {
        if !self.wait_for_live_procs(keys).await {
            tracing::warn!("an MCP server did not stop in time");
        }
    }

    /// Waits until nothing of `keys` starts or runs. Returns whether that happened in time.
    async fn wait_for_live_procs(&self, keys: &[(PathBuf, String)]) -> bool {
        if keys.is_empty() {
            return true;
        }
        let mut rx = self.inner.notify_rx.clone();
        let wait = self.inner.limits.shutdown_timeout + STOP_MARGIN;
        tokio::time::timeout(wait, async {
            loop {
                // Start tasks first: one that ends has already counted its process.
                let any_starting = keys.iter().any(|k| self.inner.has_start_task(k));
                let any_live = {
                    let Ok(state) = self.inner.state.lock() else {
                        return false;
                    };
                    keys.iter().any(|k| state.live_count(k) > 0)
                };
                if !any_starting && !any_live {
                    return true;
                }
                if rx.changed().await.is_err() {
                    return false;
                }
            }
        })
        .await
        .unwrap_or(false)
    }

    async fn wait_while_starting(
        &self,
        canonical_root: &Path,
        server: Option<&str>,
        wait: Duration,
    ) {
        let mut rx = self.inner.notify_rx.clone();
        let _ = tokio::time::timeout(wait, async {
            loop {
                let any_starting = {
                    let Ok(state) = self.inner.state.lock() else {
                        return;
                    };
                    state.servers.iter().any(|((r, name), slot)| {
                        r == canonical_root
                            && server.is_none_or(|server| server == name)
                            && slot.state == McpServerState::Starting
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
    let guard = StartGuard::new(Arc::clone(&inner), key.clone());
    tokio::spawn(async move {
        let _guard = guard;
        if let Some(old) = old_client {
            old.stop().await;
        }

        let tracked_hooks = inner.tracked_hooks(key.clone());
        let connect_result =
            McpClient::connect(&spec, &inner.resolver, &tracked_hooks, &inner.limits).await;

        match connect_result {
            Ok((client, tools)) => {
                let client = Arc::new(client);

                // Phase 1: check generation and whether tools changed (including a new slot
                // with no earlier list) BEFORE becoming Ready.
                let should_notify = {
                    let Ok(state) = inner.state.lock() else {
                        client.stop().await;
                        return;
                    };
                    match state.servers.get(&key) {
                        Some(slot) if slot.generation == generation => {
                            Some(slot.last_tools.as_ref() != Some(&tools))
                        }
                        _ => None,
                    }
                };

                let Some(notify_changed) = should_notify else {
                    client.stop().await;
                    return;
                };

                // Run `tools_changed` WITHOUT holding the lock and BEFORE setting `Ready`.
                if notify_changed {
                    (inner.hooks.tools_changed)(&key.1);
                }

                // Phase 2: re-check generation and transition to Ready.
                let mut stale = false;
                {
                    let Ok(mut state) = inner.state.lock() else {
                        client.stop().await;
                        return;
                    };
                    if let Some(slot) = state.servers.get_mut(&key)
                        && slot.generation == generation
                    {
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
                    } else {
                        stale = true;
                    }
                }

                inner.bump_notify();
                if stale {
                    client.stop().await;
                }
            }
            Err(err) => {
                if let Ok(mut state) = inner.state.lock()
                    && let Some(slot) = state.servers.get_mut(&key)
                    && slot.generation == generation
                {
                    slot.state = McpServerState::Failed;
                    slot.consecutive_failures = slot.consecutive_failures.saturating_add(1);
                    slot.detail = Some(err.to_string());
                    slot.client = None;
                }
                inner.bump_notify();
            }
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
                if state.in_use.contains_key(&key.0) {
                    touch_activity(&last_activity);
                    continue;
                }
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
