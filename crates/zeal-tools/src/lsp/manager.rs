//! Per-workspace language server process lifecycle manager.

use crate::lsp::client::{ClientSetup, LspClient};
use crate::lsp::profile;
use crate::lsp::{LspReport, LspStatus};
use crate::search::{format_relative_posix, is_hard_excluded_relative};
use serde_json::json;
use std::collections::{HashMap, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tracing::{debug, warn};
use zeal_process::{ManagedChild, apply_scrubbed_env, resolve_outside_workspace};
use zeal_protocol::redact::redact_secrets;

const MAX_CONSECUTIVE_FAILURES: u32 = 3;
const STABLE_RUN_RESET: Duration = Duration::from_secs(60);
const SHUTDOWN_GRACE: Duration = Duration::from_secs(2);
const CLOSED_GRACE: Duration = Duration::from_millis(500);
const STOP_WAIT: Duration = Duration::from_secs(5);
/// How often the files that block the static profile are checked during the load,
/// and when a server that has not reported the end of its load counts as failed.
const LOAD_CHECK_INTERVAL: Duration = Duration::from_millis(250);
const MAX_LOAD_TIME: Duration = Duration::from_secs(300);
const MAX_OPEN_DOCS: usize = 32;
const MAX_DOC_BYTES: u64 = 1024 * 1024;
const STDERR_TAIL_BYTES: usize = 2048;

/// Configuration for one language server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerSpec {
    pub name: String,
    pub command: Vec<String>,
    pub extensions: Vec<String>,
    pub language_id: String,
    pub from_project: bool,
}

/// Active language server policy for one workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceServers {
    pub servers: Vec<ServerSpec>,
    pub run_project_code: bool,
    pub protected_globs: Vec<String>,
}

/// Callbacks notified when a language server process starts and exits.
#[derive(Clone)]
pub struct ProcessHooks {
    pub on_spawn: Arc<dyn Fn(u32) + Send + Sync>,
    pub on_exit: Arc<dyn Fn(u32) + Send + Sync>,
}

/// Decides from a workspace-relative `/` path and the protected globs whether a
/// file must not be sent to a language server.
pub type ExcludeFn = Arc<dyn Fn(&str, &[String]) -> bool + Send + Sync>;

struct OpenDoc {
    path: PathBuf,
    last_text: String,
    edited: bool,
}

struct RunningServer {
    generation: u64,
    client: Arc<LspClient>,
    last_activity: Arc<Mutex<Instant>>,
    stop_tx: mpsc::Sender<()>,
    stopped_rx: watch::Receiver<bool>,
    supervisor_task: JoinHandle<()>,
}

struct ServerSlot {
    spec: ServerSpec,
    run_project_code: bool,
    running: Option<RunningServer>,
    failures: u32,
    last_error: Option<String>,
    /// Failures of servers started before this one belong to earlier settings.
    first_generation: u64,
    open_docs: VecDeque<OpenDoc>,
    /// Edited files whose results were lost when the server was stopped during its
    /// load. They are sent again after the next start.
    unchecked: Vec<PathBuf>,
}

/// A server that has been told to stop and may not have exited yet.
struct StoppingServer {
    root: PathBuf,
    run_project_code: bool,
    client: Arc<LspClient>,
    stopped_rx: watch::Receiver<bool>,
}

struct ManagerState {
    /// Directories whose files are being replaced, see [`LspManager::pause`].
    paused: Vec<PathBuf>,
    next_gen: u64,
    workspaces: HashMap<PathBuf, WorkspaceServers>,
    servers: HashMap<(PathBuf, String), ServerSlot>,
    /// Kept until the process has exited, so that every stop can wait for it.
    stopping: Vec<StoppingServer>,
}

impl ManagerState {
    /// Tells the server of `key` to stop, if it is running.
    fn stop_server(&mut self, key: &(PathBuf, String)) {
        let Some(slot) = self.servers.get_mut(key) else {
            return;
        };
        let Some(server) = take_running(slot) else {
            return;
        };
        let _ = server.stop_tx.try_send(());
        // The channel closes when the supervisor has ended.
        self.stopping
            .retain(|s| !*s.stopped_rx.borrow() && s.stopped_rx.has_changed().is_ok());
        self.stopping.push(StoppingServer {
            root: key.0.clone(),
            run_project_code: slot.run_project_code,
            client: server.client,
            stopped_rx: server.stopped_rx,
        });
    }

    fn keys_of(&self, root: &Path) -> Vec<(PathBuf, String)> {
        let keys = self.servers.keys();
        keys.filter(|(r, _)| r == root).cloned().collect()
    }
}

/// Used only if the setting cannot be read.
const DEFAULT_IDLE_STOP: Duration = Duration::from_secs(600);

struct ManagerInner {
    hooks: ProcessHooks,
    idle_stop: Mutex<Duration>,
    exclude: ExcludeFn,
    state: Mutex<ManagerState>,
}

/// Keeps static-profile servers stopped until it is dropped.
#[must_use]
pub struct LspPause {
    inner: Arc<ManagerInner>,
    dir: PathBuf,
}

impl Drop for LspPause {
    fn drop(&mut self) {
        if let Ok(mut state) = self.inner.state.lock()
            && let Some(at) = state.paused.iter().position(|dir| *dir == self.dir)
        {
            state.paused.swap_remove(at);
        }
    }
}

/// Manages one language server process per `(canonical_workspace, server_name)`.
pub struct LspManager {
    inner: Arc<ManagerInner>,
}

impl LspManager {
    /// Creates a new manager with the given process hooks, idle timeout, and
    /// protected-path predicate.
    #[must_use]
    pub fn new(hooks: ProcessHooks, idle_stop: Duration, exclude: ExcludeFn) -> Self {
        Self {
            inner: Arc::new(ManagerInner {
                hooks,
                idle_stop: Mutex::new(idle_stop),
                exclude,
                state: Mutex::new(ManagerState {
                    paused: Vec::new(),
                    next_gen: 1,
                    workspaces: HashMap::new(),
                    servers: HashMap::new(),
                    stopping: Vec::new(),
                }),
            }),
        }
    }

    /// Changes the idle time of servers that start from now on.
    pub fn set_idle_stop(&self, idle_stop: Duration) {
        if let Ok(mut slot) = self.inner.idle_stop.lock() {
            *slot = idle_stop;
        }
    }

    /// Applies the settings of a turn for `root`. Servers whose settings changed
    /// are stopped; `None` stops all servers for the workspace.
    pub fn configure(&self, root: &Path, servers: Option<WorkspaceServers>) {
        let canonical_root = canonicalize_root(root);
        let Ok(mut state) = self.inner.state.lock() else {
            return;
        };
        // The client filters with the globs it was started with.
        let globs_changed = match (state.workspaces.get(&canonical_root), &servers) {
            (Some(old), Some(new)) => old.protected_globs != new.protected_globs,
            _ => false,
        };
        for key in state.keys_of(&canonical_root) {
            let new = servers.as_ref().and_then(|cfg| {
                let spec = cfg.servers.iter().find(|spec| spec.name == key.1)?;
                Some((spec, cfg.run_project_code))
            });
            let Some((spec, run_project_code)) = new else {
                state.stop_server(&key);
                state.servers.remove(&key);
                continue;
            };
            let is_same = state.servers.get(&key).is_some_and(|slot| {
                !globs_changed && slot.spec == *spec && slot.run_project_code == run_project_code
            });
            if is_same {
                continue;
            }
            state.stop_server(&key);
            let next_generation = state.next_gen;
            // Files that still have to be checked are kept for the next server.
            if let Some(slot) = state.servers.get_mut(&key) {
                slot.spec = spec.clone();
                slot.run_project_code = run_project_code;
                slot.failures = 0;
                slot.last_error = None;
                slot.first_generation = next_generation;
                slot.open_docs.clear();
            }
        }
        match servers {
            Some(cfg) => state.workspaces.insert(canonical_root, cfg),
            None => state.workspaces.remove(&canonical_root),
        };
    }

    /// Stops all running servers for `root`, removes its configuration, and waits
    /// until their processes have exited and `on_exit` has been called.
    pub async fn stop_workspace(&self, root: &Path) {
        let canonical_root = canonicalize_root(root);
        self.configure(root, None);
        self.wait_until_stopped(|server| server.root == canonical_root)
            .await;
    }

    /// Starts the server for `path` in the background if needed and sends the
    /// current file content. Never blocks waiting for diagnostics.
    pub fn open(&self, root: &Path, path: &Path) {
        let canonical_root = canonicalize_root(root);
        let Ok(mut state) = self.inner.state.lock() else {
            return;
        };
        let Some(ws_cfg) = state.workspaces.get(&canonical_root).cloned() else {
            return;
        };
        let Some(spec) = match_server(&ws_cfg.servers, path).cloned() else {
            return;
        };
        let Some(real_path) = is_allowed_file(
            &canonical_root,
            path,
            &ws_cfg.protected_globs,
            &self.inner.exclude,
        ) else {
            return;
        };
        if !ws_cfg.run_project_code
            && let Some(reason) = static_profile_refusal(&canonical_root, &spec)
        {
            debug!("static profile refused open for {}: {reason}", spec.name);
            let key = (canonical_root, spec.name);
            state.stop_server(&key);
            return;
        }
        let Some(text) = read_capped_file(&real_path) else {
            return;
        };

        let key = (canonical_root.clone(), spec.name.clone());
        let Ok(client) =
            self.ensure_started_locked(&mut state, &key, &canonical_root, &spec, &ws_cfg)
        else {
            return;
        };

        if let Some(slot) = state.servers.get_mut(&key) {
            record_and_sync_doc(slot, &client, real_path, text, false);
            if let Some(running) = &slot.running {
                touch_activity(&running.last_activity);
            }
        }
    }

    /// Call before an edit is executed: calls `open`, or stops running static-profile
    /// servers and waits until they have exited if `path` is a static-profile blocker.
    /// A manifest is one too while a server loads, because it then runs `cargo` again.
    pub async fn before_edit(&self, root: &Path, path: &Path) {
        if profile::is_blocker_name(path) {
            self.stop_static_servers(&canonicalize_root(root), |_, _| true)
                .await;
        } else if profile::is_manifest_name(path) {
            self.stop_static_servers(&canonicalize_root(root), |_, client| {
                client.has_load_options()
            })
            .await;
        } else {
            self.open(root, path);
        }
    }

    /// Call before many files below `root` are replaced, for example by a merge, or by
    /// a program that does not announce its edits: stops the static-profile servers and
    /// keeps them stopped until the result is dropped. The new files may contain a
    /// blocker that no `before_edit` announced.
    pub async fn pause(&self, root: &Path) -> LspPause {
        let dir = canonicalize_root(root);
        if let Ok(mut state) = self.inner.state.lock() {
            state.paused.push(dir.clone());
        }
        // Created before the wait, so that a cancelled call ends the pause again.
        let pause = LspPause {
            inner: Arc::clone(&self.inner),
            dir,
        };
        self.stop_static_servers(&pause.dir, |_, _| true).await;
        pause
    }

    /// Stops the servers in the static profile that match `which` and waits until they
    /// have exited: those of the workspace, and of workspaces above and below it,
    /// because Cargo settings apply to all directories below them.
    ///
    /// A server that is already stopping is waited for as well.
    async fn stop_static_servers(
        &self,
        canonical_root: &Path,
        which: impl Fn(&Path, &LspClient) -> bool,
    ) {
        {
            let Ok(mut state) = self.inner.state.lock() else {
                return;
            };
            let matching: Vec<(PathBuf, String)> = state
                .servers
                .iter()
                .filter(|((root, _), slot)| {
                    !slot.run_project_code
                        && are_nested(root, canonical_root)
                        && slot
                            .running
                            .as_ref()
                            .is_some_and(|server| which(root, &server.client))
                })
                .map(|(key, _)| key.clone())
                .collect();
            for key in matching {
                state.stop_server(&key);
            }
        }
        self.wait_until_stopped(|server| {
            !server.run_project_code
                && are_nested(&server.root, canonical_root)
                && which(&server.root, &server.client)
        })
        .await;
    }

    /// Stops the servers whose own workspace has a blocker now. A blocker in a
    /// workspace below another one does not affect the server of the upper one.
    async fn stop_blocked_servers(&self, canonical_root: &Path) {
        if profile::static_blocker(canonical_root).is_some() {
            self.stop_static_servers(canonical_root, |root, _| {
                profile::static_blocker(root).is_some()
            })
            .await;
        }
    }

    /// Waits, for a limited time, until the stopping servers that match `which` have
    /// exited and `on_exit` has been called.
    async fn wait_until_stopped(&self, which: impl Fn(&StoppingServer) -> bool) {
        let waiting: Vec<watch::Receiver<bool>> = {
            let Ok(state) = self.inner.state.lock() else {
                return;
            };
            let stopping = state.stopping.iter().filter(|server| which(server));
            stopping.map(|server| server.stopped_rx.clone()).collect()
        };
        let deadline = Instant::now() + STOP_WAIT;
        for mut stopped_rx in waiting {
            let stopped = stopped_rx.wait_for(|&stopped| stopped);
            let _ = tokio::time::timeout_at(deadline, stopped).await;
        }
    }

    /// Sends the updated file to its matching language server and waits up to `wait`
    /// for newly introduced diagnostics. Returns `None` if no server handles `path`
    /// or `path` is excluded/protected.
    pub async fn after_edit(&self, root: &Path, path: &Path, wait: Duration) -> Option<LspReport> {
        let canonical_root = canonicalize_root(root);
        // The edit, or a hook after it, may have created a blocker in any file type.
        self.stop_blocked_servers(&canonical_root).await;
        self.restart_unchecked(&canonical_root);

        let (key, real_path, client, mut stopped_rx) = {
            let Ok(mut state) = self.inner.state.lock() else {
                return None;
            };
            let ws_cfg = state.workspaces.get(&canonical_root)?.clone();
            let spec = match_server(&ws_cfg.servers, path)?.clone();
            let real_path = is_allowed_file(
                &canonical_root,
                path,
                &ws_cfg.protected_globs,
                &self.inner.exclude,
            )?;

            let key = (canonical_root.clone(), spec.name.clone());

            if !ws_cfg.run_project_code
                && let Some(reason) = static_profile_refusal(&canonical_root, &spec)
            {
                state.stop_server(&key);
                return Some(LspReport {
                    server: spec.name,
                    status: LspStatus::Unavailable(reason),
                    new: Vec::new(),
                    compared: false,
                });
            }

            let client =
                match self.ensure_started_locked(&mut state, &key, &canonical_root, &spec, &ws_cfg)
                {
                    Ok(c) => c,
                    Err(reason) => {
                        return Some(LspReport {
                            server: spec.name,
                            status: LspStatus::Unavailable(reason),
                            new: Vec::new(),
                            compared: false,
                        });
                    }
                };

            let slot = state.servers.get_mut(&key)?;

            // Sync any other open documents that changed on disk.
            sync_dirty_open_docs(
                slot,
                &client,
                &canonical_root,
                Some(&real_path),
                &ws_cfg.protected_globs,
                &self.inner.exclude,
            );

            // Sync the edited file itself.
            let Some(text) = read_capped_file(&real_path) else {
                return Some(LspReport {
                    server: spec.name,
                    status: LspStatus::Unavailable(
                        "file is too large or not valid UTF-8".to_string(),
                    ),
                    new: Vec::new(),
                    compared: false,
                });
            };
            record_and_sync_doc(slot, &client, real_path.clone(), text, true);

            let stopped_rx = slot.running.as_ref().map(|r| r.stopped_rx.clone());
            if let Some(running) = &slot.running {
                touch_activity(&running.last_activity);
            }

            (key, real_path, client, stopped_rx)
        };

        let mut report = client.check(&real_path, wait).await;

        if matches!(report.status, LspStatus::Unavailable(_)) || client.is_closed() {
            if let Some(ref mut rx) = stopped_rx {
                let _ =
                    tokio::time::timeout(Duration::from_secs(2), rx.wait_for(|&stopped| stopped))
                        .await;
            }
            if let Ok(state) = self.inner.state.lock()
                && let Some(slot) = state.servers.get(&key)
                && let Some(ref reason) = slot.last_error
            {
                report.status = LspStatus::Unavailable(reason.clone());
            }
        }

        Some(report)
    }

    /// Checks all currently running servers for `root` for unreported errors, after
    /// sending them the open files that have changed on disk since.
    pub async fn unreported_errors(&self, root: &Path, wait: Duration) -> Vec<LspReport> {
        let canonical_root = canonicalize_root(root);
        self.stop_blocked_servers(&canonical_root).await;
        self.restart_unchecked(&canonical_root);
        let clients: Vec<Arc<LspClient>> = {
            let Ok(mut state) = self.inner.state.lock() else {
                return Vec::new();
            };
            let Some(ws_cfg) = state.workspaces.get(&canonical_root).cloned() else {
                return Vec::new();
            };
            let mut clients = Vec::new();
            for ((slot_root, _), slot) in &mut state.servers {
                if *slot_root != canonical_root {
                    continue;
                }
                let Some(client) = slot.running.as_ref().map(|r| Arc::clone(&r.client)) else {
                    continue;
                };
                sync_dirty_open_docs(
                    slot,
                    &client,
                    &canonical_root,
                    None,
                    &ws_cfg.protected_globs,
                    &self.inner.exclude,
                );
                clients.push(client);
            }
            clients
        };

        let deadline = Instant::now() + wait;
        let mut reports = Vec::new();
        for client in clients {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if let Some(rep) = client.unreported_errors(remaining).await {
                reports.push(rep);
            }
        }
        reports
    }

    fn ensure_started_locked(
        &self,
        state: &mut ManagerState,
        key: &(PathBuf, String),
        canonical_root: &Path,
        spec: &ServerSpec,
        ws_cfg: &WorkspaceServers,
    ) -> Result<Arc<LspClient>, String> {
        if let Some(running) = state.servers.get(key).and_then(|s| s.running.as_ref()) {
            if !running.client.is_closed() {
                return Ok(Arc::clone(&running.client));
            }
            state.stop_server(key);
        }

        let slot = state
            .servers
            .entry(key.clone())
            .or_insert_with(|| ServerSlot {
                spec: spec.clone(),
                run_project_code: ws_cfg.run_project_code,
                running: None,
                failures: 0,
                last_error: None,
                first_generation: 0,
                open_docs: VecDeque::new(),
                unchecked: Vec::new(),
            });

        let is_paused = |dir: &PathBuf| are_nested(dir, canonical_root);
        if !ws_cfg.run_project_code && state.paused.iter().any(is_paused) {
            return Err(
                "paused while another agent or a merge may change project settings".to_string(),
            );
        }

        if slot.failures >= MAX_CONSECUTIVE_FAILURES {
            let msg = slot
                .last_error
                .clone()
                .unwrap_or_else(|| format!("'{}' stopped after repeated failures", spec.name));
            return Err(msg);
        }

        let resolved = match resolve_server_program(spec, canonical_root) {
            Ok(p) => p,
            Err(err) => {
                let msg = format!("cannot start '{}': {err}", spec.name);
                slot.failures += 1;
                slot.last_error = Some(msg.clone());
                return Err(msg);
            }
        };

        let cwd = if ws_cfg.run_project_code {
            canonical_root.to_path_buf()
        } else {
            resolved
                .parent()
                .map_or_else(|| canonical_root.to_path_buf(), Path::to_path_buf)
        };

        let mut cmd = Command::new(&resolved);
        cmd.args(&spec.command[1..]);
        cmd.current_dir(&cwd);
        apply_scrubbed_env(&mut cmd);
        cmd.env("NoDefaultCurrentDirectoryInExePath", "1");
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = match ManagedChild::spawn(&mut cmd) {
            Ok(c) => c,
            Err(err) => {
                let msg = format!("failed to spawn '{}': {err}", spec.name);
                slot.failures += 1;
                slot.last_error = Some(msg.clone());
                return Err(msg);
            }
        };

        let pid = child.id().unwrap_or(0);
        // Register PID BEFORE the first message is sent.
        (self.inner.hooks.on_spawn)(pid);

        let stdin = child.child_mut().stdin.take();
        let stdout = child.child_mut().stdout.take();
        let stderr = child.child_mut().stderr.take();
        let (Some(stdin), Some(stdout)) = (stdin, stdout) else {
            child.kill_tree();
            (self.inner.hooks.on_exit)(pid);
            let msg = format!("'{}' stdio pipes unavailable", spec.name);
            slot.failures += 1;
            slot.last_error = Some(msg.clone());
            return Err(msg);
        };

        let (options, options_after_load) = if spec.name == "rust" {
            profile::rust_analyzer_options(ws_cfg.run_project_code, canonical_root)
        } else {
            (json!({}), None)
        };

        let accept_root = canonical_root.to_path_buf();
        let accept_globs = ws_cfg.protected_globs.clone();
        let accept_exclude = Arc::clone(&self.inner.exclude);
        let accept = Arc::new(move |p: &Path| {
            is_allowed_file(&accept_root, p, &accept_globs, &accept_exclude).is_some()
        });

        let client = Arc::new(LspClient::start(
            stdout,
            stdin,
            ClientSetup {
                server: spec.name.clone(),
                language_id: spec.language_id.clone(),
                root: canonical_root.to_path_buf(),
                options,
                options_after_load,
                accept,
            },
        ));

        let stderr_tail = Arc::new(Mutex::new(Vec::<u8>::new()));
        let stderr_handle = stderr.map(|mut err_pipe| {
            let tail = Arc::clone(&stderr_tail);
            AbortOnDrop(tokio::spawn(async move {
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
            }))
        });

        let generation = state.next_gen;
        state.next_gen = state.next_gen.wrapping_add(1);

        let last_activity = Arc::new(Mutex::new(Instant::now()));
        let (stop_tx, stop_rx) = mpsc::channel::<()>(1);
        let (stopped_tx, stopped_rx) = watch::channel(false);

        let program_display = spec
            .command
            .first()
            .cloned()
            .unwrap_or_else(|| spec.name.clone());

        let supervisor_task = spawn_supervisor(SupervisorArgs {
            weak_inner: Arc::downgrade(&self.inner),
            key: key.clone(),
            generation,
            pid,
            program_display,
            child,
            client: Arc::clone(&client),
            stderr_tail,
            stderr_handle,
            stop_rx,
            stopped_tx,
            idle_stop: self
                .inner
                .idle_stop
                .lock()
                .map_or(DEFAULT_IDLE_STOP, |idle_stop| *idle_stop),
            last_activity: Arc::clone(&last_activity),
            hooks: self.inner.hooks.clone(),
        });

        // Re-open any previously tracked docs only if this is a fresh start.
        slot.open_docs.clear();
        slot.running = Some(RunningServer {
            generation,
            client: Arc::clone(&client),
            last_activity,
            stop_tx,
            stopped_rx,
            supervisor_task,
        });
        for path in std::mem::take(&mut slot.unchecked) {
            let globs = &ws_cfg.protected_globs;
            if let Some(path) = is_allowed_file(canonical_root, &path, globs, &self.inner.exclude)
                && let Some(text) = read_capped_file(&path)
            {
                record_and_sync_doc(slot, &client, path, text, true);
            }
        }

        Ok(client)
    }

    /// Starts the servers again that were stopped before they had checked an edit.
    fn restart_unchecked(&self, canonical_root: &Path) {
        let Ok(mut state) = self.inner.state.lock() else {
            return;
        };
        let Some(ws_cfg) = state.workspaces.get(canonical_root).cloned() else {
            return;
        };
        for spec in &ws_cfg.servers {
            let key = (canonical_root.to_path_buf(), spec.name.clone());
            let is_waiting = state
                .servers
                .get(&key)
                .is_some_and(|slot| !slot.unchecked.is_empty());
            if !is_waiting
                || (!ws_cfg.run_project_code
                    && static_profile_refusal(canonical_root, spec).is_some())
            {
                continue;
            }
            // A failure is kept in the slot and reported after the next edit.
            let _ = self.ensure_started_locked(&mut state, &key, canonical_root, spec, &ws_cfg);
        }
    }
}

impl Drop for LspManager {
    fn drop(&mut self) {
        let Ok(mut state) = self.inner.state.lock() else {
            return;
        };
        for slot in state.servers.values_mut() {
            if let Some(running) = slot.running.take() {
                let _ = running.stop_tx.try_send(());
                running.supervisor_task.abort();
            }
        }
    }
}

struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct SupervisorArgs {
    weak_inner: Weak<ManagerInner>,
    key: (PathBuf, String),
    generation: u64,
    pid: u32,
    program_display: String,
    child: ManagedChild,
    client: Arc<LspClient>,
    stderr_tail: Arc<Mutex<Vec<u8>>>,
    stderr_handle: Option<AbortOnDrop>,
    stop_rx: mpsc::Receiver<()>,
    stopped_tx: watch::Sender<bool>,
    idle_stop: Duration,
    last_activity: Arc<Mutex<Instant>>,
    hooks: ProcessHooks,
}

fn spawn_supervisor(mut args: SupervisorArgs) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut exited_by_itself = false;
        let mut exit_status_desc = String::new();
        let started = Instant::now();

        loop {
            let next_idle = args
                .last_activity
                .lock()
                .map_or_else(|_| Instant::now() + args.idle_stop, |t| *t + args.idle_stop);

            tokio::select! {
                res = args.child.wait() => {
                    exited_by_itself = true;
                    exit_status_desc = match res {
                        Ok(status) => status.to_string(),
                        Err(err) => err.to_string(),
                    };
                    break;
                }
                reason = args.client.closed() => {
                    // Usually the process is ending. One that only broke the
                    // protocol is ended here and counts as failed too.
                    exited_by_itself = true;
                    exit_status_desc = match tokio::time::timeout(
                        CLOSED_GRACE,
                        args.child.wait(),
                    )
                    .await
                    {
                        Ok(Ok(status)) => status.to_string(),
                        _ => reason,
                    };
                    break;
                }
                _ = args.stop_rx.recv() => {
                    graceful_stop(&mut args.child, &args.client).await;
                    break;
                }
                () = tokio::time::sleep(LOAD_CHECK_INTERVAL), if args.client.has_load_options() => {
                    if profile::static_blocker(&args.key.0).is_some() {
                        // Ended at once: the server may be about to run `cargo`.
                        break;
                    }
                    if started.elapsed() >= MAX_LOAD_TIME {
                        exited_by_itself = true;
                        exit_status_desc = "it did not finish loading the project".to_string();
                        break;
                    }
                }
                _ = tokio::time::sleep_until(next_idle) => {
                    let elapsed = args
                        .last_activity
                        .lock()
                        .map_or(args.idle_stop, |t| t.elapsed());
                    if elapsed >= args.idle_stop {
                        graceful_stop(&mut args.child, &args.client).await;
                        break;
                    }
                }
            }
        }

        if let Some(mut handle) = args.stderr_handle.take() {
            let _ = tokio::time::timeout(Duration::from_millis(200), &mut handle.0).await;
        }

        // Notify on_exit ONLY AFTER the process has ended, and its children with it:
        // they are recognized by its PID.
        args.child.kill_tree();
        let _ = args.child.wait().await;
        (args.hooks.on_exit)(args.pid);

        if let Some(inner) = args.weak_inner.upgrade()
            && let Ok(mut state) = inner.state.lock()
        {
            state
                .stopping
                .retain(|server| !Arc::ptr_eq(&server.client, &args.client));
            let Some(slot) = state.servers.get_mut(&args.key) else {
                let _ = args.stopped_tx.send(true);
                return;
            };
            if exited_by_itself && args.generation >= slot.first_generation {
                let finished_loading = !args.client.has_load_options();
                let ran_for = args.client.initialized_at().map(|t| t.elapsed());
                slot.failures = failures_after_stop(slot.failures, ran_for, finished_loading);

                let last_stderr = last_stderr_line(&args.stderr_tail);
                let reason = match last_stderr {
                    Some(line) => format!("'{}' stopped: {line}", args.program_display),
                    None => format!("'{}' stopped ({exit_status_desc})", args.program_display),
                };
                warn!(
                    "language server {}: {}",
                    args.key.1,
                    redact_secrets(&reason)
                );
                slot.last_error = Some(reason);
            }

            if slot
                .running
                .as_ref()
                .is_some_and(|r| r.generation == args.generation)
            {
                take_running(slot);
            }
        }

        let _ = args.stopped_tx.send(true);
    })
}

/// Removes the running server from its slot. If it was still loading, the files that
/// it should have checked are remembered for the next one.
fn take_running(slot: &mut ServerSlot) -> Option<RunningServer> {
    let server = slot.running.take()?;
    if server.client.has_load_options() {
        let edited = slot.open_docs.drain(..).filter(|doc| doc.edited);
        slot.unchecked.extend(edited.map(|doc| doc.path));
    }
    Some(server)
}

/// Returns `true` if one directory is the other one or below it.
fn are_nested(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

/// Number of failed starts after a server ended by itself, `ran_for` after it had
/// answered `initialize`. A stable run clears them, unless it was spent loading.
fn failures_after_stop(failures: u32, ran_for: Option<Duration>, finished_loading: bool) -> u32 {
    if finished_loading && ran_for.is_some_and(|time| time >= STABLE_RUN_RESET) {
        0
    } else {
        failures.saturating_add(1)
    }
}

async fn graceful_stop(child: &mut ManagedChild, client: &LspClient) {
    client.send_shutdown();
    if tokio::time::timeout(SHUTDOWN_GRACE, child.wait())
        .await
        .is_err()
    {
        child.kill_tree();
    }
}

fn last_stderr_line(tail: &Arc<Mutex<Vec<u8>>>) -> Option<String> {
    let bytes = tail.lock().ok()?.clone();
    let text = String::from_utf8_lossy(&bytes);
    text.lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_string)
}

fn static_profile_refusal(canonical_root: &Path, spec: &ServerSpec) -> Option<String> {
    if spec.name != "rust" {
        return Some(format!(
            "'{}' needs run_project_code = true in [lsp]",
            spec.name
        ));
    }
    if !canonical_root.join("Cargo.toml").is_file() {
        return Some("no Cargo.toml in workspace root".to_string());
    }
    if let Some(blocker) = profile::static_blocker(canonical_root) {
        return Some(format!(
            "static profile blocked by {blocker}; set run_project_code = true in [lsp] to enable"
        ));
    }
    None
}

fn resolve_server_program(spec: &ServerSpec, canonical_root: &Path) -> io::Result<PathBuf> {
    let Some(raw) = spec.command.first().filter(|s| !s.is_empty()) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "empty language server command",
        ));
    };
    let prog = Path::new(raw);

    if spec.from_project && !prog.is_absolute() && has_path_separator(raw) {
        let joined = canonical_root.join(prog);
        let real = std::fs::canonicalize(&joined)?;
        if !real.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "project language server is not a file",
            ));
        }
        if !real.starts_with(canonical_root) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "project language server resolves outside the workspace",
            ));
        }
        return Ok(real);
    }

    resolve_outside_workspace(prog, canonical_root)
}

fn has_path_separator(raw: &str) -> bool {
    raw.contains('/') || raw.contains('\\')
}

fn canonicalize_root(root: &Path) -> PathBuf {
    std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf())
}

fn match_server<'a>(servers: &'a [ServerSpec], path: &Path) -> Option<&'a ServerSpec> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    servers.iter().find(|spec| {
        spec.extensions
            .iter()
            .any(|e| e.trim_start_matches('.').eq_ignore_ascii_case(&ext))
    })
}

fn is_allowed_file(
    canonical_root: &Path,
    path: &Path,
    protected_globs: &[String],
    exclude: &ExcludeFn,
) -> Option<PathBuf> {
    let real = std::fs::canonicalize(path).ok()?;
    if !real.is_file() || !real.starts_with(canonical_root) {
        return None;
    }
    if is_hard_excluded_relative(canonical_root, &real) {
        return None;
    }
    let rel = format_relative_posix(canonical_root, &real);
    if exclude(&rel, protected_globs) {
        return None;
    }
    Some(real)
}

fn read_capped_file(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() > MAX_DOC_BYTES {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

fn record_and_sync_doc(
    slot: &mut ServerSlot,
    client: &LspClient,
    path: PathBuf,
    text: String,
    saved: bool,
) {
    let mut edited = saved;
    if let Some(pos) = slot.open_docs.iter().position(|d| d.path == path) {
        let known = slot.open_docs.remove(pos);
        edited |= known.as_ref().is_some_and(|doc| doc.edited);
        if let Some(doc) = known.filter(|doc| !saved && doc.last_text == text) {
            slot.open_docs.push_back(doc);
            return;
        }
    } else if slot.open_docs.len() >= MAX_OPEN_DOCS
        && let Some(oldest) = slot.open_docs.pop_front()
    {
        client.close(&oldest.path);
    }
    slot.open_docs.push_back(OpenDoc {
        path: path.clone(),
        last_text: text.clone(),
        edited,
    });
    client.sync(&path, text, saved);
}

fn sync_dirty_open_docs(
    slot: &mut ServerSlot,
    client: &LspClient,
    canonical_root: &Path,
    edited_path: Option<&Path>,
    protected_globs: &[String],
    exclude: &ExcludeFn,
) {
    let mut kept = VecDeque::with_capacity(slot.open_docs.len());
    while let Some(mut doc) = slot.open_docs.pop_front() {
        if Some(doc.path.as_path()) == edited_path {
            kept.push_back(doc);
            continue;
        }
        if is_allowed_file(canonical_root, &doc.path, protected_globs, exclude).is_none() {
            client.forget(&doc.path);
            continue;
        }
        match read_capped_file(&doc.path) {
            Some(new_text) => {
                if new_text != doc.last_text {
                    client.sync(&doc.path, new_text.clone(), true);
                    doc.last_text = new_text;
                    doc.edited = true;
                }
                kept.push_back(doc);
            }
            None => {
                client.forget(&doc.path);
            }
        }
    }
    slot.open_docs = kept;
}

fn touch_activity(last_activity: &Arc<Mutex<Instant>>) {
    if let Ok(mut guard) = last_activity.lock() {
        *guard = Instant::now();
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_LOAD_TIME, STABLE_RUN_RESET, failures_after_stop};
    use std::time::Duration;

    #[test]
    fn a_load_that_never_ends_counts_as_a_failure() {
        assert_eq!(failures_after_stop(2, Some(STABLE_RUN_RESET), true), 0);
        assert_eq!(failures_after_stop(2, Some(Duration::ZERO), true), 3);
        assert_eq!(failures_after_stop(2, None, true), 3);
        assert_eq!(failures_after_stop(2, Some(MAX_LOAD_TIME), false), 3);
    }
}
