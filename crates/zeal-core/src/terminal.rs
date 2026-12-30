//! Managed interactive PTY terminal sessions for Zeal (`TerminalManager`).
//!
//! Each session owns at most one interactive shell inside a ConPTY (Windows) or
//! PTY (Unix), with `ZEAL_*` environment scrubbing, sandbox policy enforcement,
//! immediate `ChildPidCallback` registration/unregistration (D18), non-blocking
//! bounded input queuing, UTF-8 / ConPTY DSR handling, chunk coalescing, a
//! bounded 256 KiB recent-output tail for client re-attach, and RAII
//! process-tree cleanup on close or drop.

use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc as std_mpsc};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{broadcast, mpsc, oneshot};
use tracing::warn;
use zeal_protocol::{DetectedShell, EventEnvelope, SandboxMode, ServerEvent};
use zeal_sandbox::{SandboxPolicy, SandboxRunner};

/// Minimum allowed terminal columns or rows.
pub const MIN_TERMINAL_DIM: u16 = 1;

/// Maximum allowed terminal columns or rows.
pub const MAX_TERMINAL_DIM: u16 = 1000;

/// Maximum input bytes accepted in a single `RunTerminalInput` command.
pub const MAX_TERMINAL_INPUT_BYTES: usize = 64 * 1024;

/// Maximum recent output bytes kept per terminal for re-attaching clients.
pub const MAX_TERMINAL_TAIL_BYTES: usize = 256 * 1024;

/// Bounded capacity of the dedicated terminal live-event broadcast channel.
pub const TERMINAL_BROADCAST_CAPACITY: usize = 256;

/// Bounded capacity of the per-terminal non-blocking writer queue.
const WRITE_QUEUE_CAPACITY: usize = 128;

/// Maximum coalesced output chunk size emitted per `TerminalOutput` event.
const COALESCE_MAX_BYTES: usize = 16 * 1024;

/// Coalescing window for joining rapid small PTY reads.
const COALESCE_WINDOW: Duration = Duration::from_millis(4);

/// Callback invoked with the child OS PID on spawn or exit.
pub type TerminalPidCallback = Arc<dyn Fn(u32) + Send + Sync>;

/// How long the last output may take after the shell ended. A program that left the
/// terminal's session can hold it open for as long as it runs.
const DRAIN_AFTER_EXIT: Duration = Duration::from_secs(2);

/// What a client needs to show a running terminal and to continue with its live output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalSnapshot {
    pub terminal_id: u64,
    /// Number of the last output included in `tail`.
    pub output_seq: u64,
    /// Recent output, at most [`MAX_TERMINAL_TAIL_BYTES`].
    pub tail: String,
}

impl TerminalSnapshot {
    /// The event that tells a client about this terminal.
    #[must_use]
    pub fn into_event(self, session_id: String) -> ServerEvent {
        ServerEvent::TerminalStarted {
            session_id,
            terminal_id: self.terminal_id,
            output_seq: self.output_seq,
            tail: self.tail,
        }
    }
}

/// The terminals one client was told about, so it can catch up after it missed events.
#[derive(Debug, Default)]
pub struct TerminalFollower {
    shown: HashMap<String, u64>,
}

impl TerminalFollower {
    /// Must see every event sent to the client.
    pub fn note(&mut self, event: &ServerEvent) {
        match event {
            ServerEvent::TerminalStarted {
                session_id,
                terminal_id,
                ..
            }
            | ServerEvent::TerminalOutput {
                session_id,
                terminal_id,
                ..
            } => {
                let shown = self.shown.entry(session_id.clone()).or_default();
                *shown = (*shown).max(*terminal_id);
            }
            // The end of an earlier terminal can arrive after a new one started.
            ServerEvent::TerminalExited {
                session_id,
                terminal_id,
                ..
            } if self
                .shown
                .get(session_id)
                .is_some_and(|shown| shown <= terminal_id) =>
            {
                self.shown.remove(session_id);
            }
            _ => {}
        }
    }

    /// Events that replace what the client missed: the recent output of terminals that still
    /// run, and the end of the others.
    #[must_use]
    pub fn catch_up(
        &self,
        running: impl Fn(&str) -> Option<TerminalSnapshot>,
    ) -> Vec<EventEnvelope> {
        self.shown
            .iter()
            .map(|(session_id, terminal_id)| EventEnvelope {
                session_id: session_id.clone(),
                seq: 0,
                event: match running(session_id) {
                    Some(snapshot) => snapshot.into_event(session_id.clone()),
                    None => ServerEvent::TerminalExited {
                        session_id: session_id.clone(),
                        terminal_id: *terminal_id,
                        exit_code: None,
                    },
                },
            })
            .collect()
    }
}

/// Validates terminal dimensions (`1..=1000`).
pub fn validate_dimensions(cols: u16, rows: u16) -> Result<(), String> {
    if !(MIN_TERMINAL_DIM..=MAX_TERMINAL_DIM).contains(&cols)
        || !(MIN_TERMINAL_DIM..=MAX_TERMINAL_DIM).contains(&rows)
    {
        return Err(format!(
            "terminal dimensions must be within {MIN_TERMINAL_DIM}..={MAX_TERMINAL_DIM} (got {cols}x{rows})"
        ));
    }
    Ok(())
}

/// Validates interactive input payload size.
pub fn validate_input_size(data: &str) -> Result<(), String> {
    if data.len() > MAX_TERMINAL_INPUT_BYTES {
        return Err(format!(
            "terminal input exceeds maximum size of {MAX_TERMINAL_INPUT_BYTES} bytes"
        ));
    }
    Ok(())
}

struct TerminalHandleState {
    master: Option<Box<dyn MasterPty + Send>>,
    killer: Option<Box<dyn ChildKiller + Send + Sync>>,
    writer_tx: Option<std_mpsc::SyncSender<Vec<u8>>>,
    #[cfg(windows)]
    job_guard: Option<zeal_sandbox::JobObjectGuard>,
}

#[derive(Default)]
struct RecentOutput {
    seq: u64,
    tail: String,
}

struct TerminalSession {
    id: u64,
    #[cfg(unix)]
    pid: Option<u32>,
    state: Mutex<TerminalHandleState>,
    /// Output is sent to clients while this is locked, so a snapshot includes exactly the
    /// output up to its number.
    recent: Mutex<RecentOutput>,
    closed: AtomicBool,
}

impl TerminalSession {
    fn terminate(&self) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        let handles = self.state.lock().ok().map(|mut guard| {
            // Without the writer channel the writer thread ends.
            guard.writer_tx.take();
            #[cfg(windows)]
            let job = guard.job_guard.take();
            #[cfg(not(windows))]
            let job = ();
            (job, guard.killer.take(), guard.master.take())
        });
        // Closing these can take a while, so it happens without the lock.
        let Some((job, killer, master)) = handles else {
            return;
        };
        // Dropping the job ends the whole process tree.
        #[cfg(windows)]
        drop(job);
        #[cfg(not(windows))]
        let () = job;
        // An interactive shell gives every job its own process group. All of them stay in
        // the session of the shell.
        #[cfg(unix)]
        if let Some(pid) = self.pid {
            zeal_agents::process::kill_session(pid);
        }
        if let Some(mut killer) = killer {
            let _ = killer.kill();
        }
        // Lets the blocking reader thread end.
        drop(master);
    }

    fn write_bytes(&self, data: Vec<u8>) -> Result<(), String> {
        let tx = {
            let guard = self
                .state
                .lock()
                .map_err(|_| "terminal state lock poisoned".to_string())?;
            guard.writer_tx.clone()
        };
        let Some(tx) = tx else {
            return Err("terminal is closed".to_string());
        };
        match tx.try_send(data) {
            Ok(()) => Ok(()),
            Err(std_mpsc::TrySendError::Full(_)) => {
                Err("terminal input queue is full; shell is not reading".to_string())
            }
            Err(std_mpsc::TrySendError::Disconnected(_)) => Err("terminal is closed".to_string()),
        }
    }

    fn resize(&self, cols: u16, rows: u16) -> Result<(), String> {
        let guard = self
            .state
            .lock()
            .map_err(|_| "terminal state lock poisoned".to_string())?;
        let Some(master) = guard.master.as_ref() else {
            return Err("terminal is closed".to_string());
        };
        master
            .resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|err| format!("failed to resize terminal: {err}"))
    }

    fn snapshot(&self) -> TerminalSnapshot {
        let (output_seq, tail) = self
            .recent
            .lock()
            .map(|recent| (recent.seq, recent.tail.clone()))
            .unwrap_or_default();
        TerminalSnapshot {
            terminal_id: self.id,
            output_seq,
            tail,
        }
    }
}

/// Manages daemon-owned interactive PTY terminals, at most one per session.
pub struct TerminalManager {
    sessions: Arc<Mutex<HashMap<String, Arc<TerminalSession>>>>,
    terminal_tx: broadcast::Sender<EventEnvelope>,
    next_id: AtomicU64,
}

impl TerminalManager {
    /// Creates a new [`TerminalManager`] publishing ephemeral live events to `terminal_tx`.
    #[must_use]
    pub fn new(terminal_tx: broadcast::Sender<EventEnvelope>) -> Self {
        // Ids also have to grow when the daemon restarts, because clients stay open.
        let first_id = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|now| u64::try_from(now.as_millis()).ok())
            .unwrap_or_default();
        Self {
            sessions: Arc::new(Mutex::new(HashMap::new())),
            terminal_tx,
            next_id: AtomicU64::new(first_id),
        }
    }

    /// The running terminal of `session_id`, if there is one.
    #[must_use]
    pub fn snapshot(&self, session_id: &str) -> Option<TerminalSnapshot> {
        self.running(session_id).map(|session| session.snapshot())
    }

    fn running(&self, session_id: &str) -> Option<Arc<TerminalSession>> {
        let map = self.sessions.lock().ok()?;
        map.get(session_id)
            .filter(|session| !session.closed.load(Ordering::SeqCst))
            .cloned()
    }

    /// Starts an interactive terminal for `session_id` in `cwd`, or changes the one that is
    /// already running to the new size.
    ///
    /// Must be invoked on a blocking thread (`tokio::task::spawn_blocking`) so
    /// PTY setup never blocks the async runtime.
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        &self,
        session_id: &str,
        cwd: &Path,
        cols: u16,
        rows: u16,
        shell: Option<&str>,
        policy: &SandboxPolicy,
        on_spawn: TerminalPidCallback,
        on_pid_exit: TerminalPidCallback,
        runtime: tokio::runtime::Handle,
    ) -> Result<TerminalSnapshot, String> {
        validate_dimensions(cols, rows)?;

        // If a live terminal already exists for this session, do not spawn a second shell.
        if let Some(existing) = self.running(session_id) {
            if let Err(err) = existing.resize(cols, rows) {
                warn!(error = %err, "failed to resize the running terminal");
            }
            return Ok(existing.snapshot());
        }

        if !cwd.is_dir() {
            return Err(format!(
                "terminal working directory '{}' does not exist or is not a directory",
                cwd.display()
            ));
        }

        // Resolve the requested shell against trusted detected paths before creating any
        // temp directory or PTY. Running terminals are unaffected by config changes.
        let resolved_shell = resolve_shell_program(shell)?;

        // The shell would be started first and contained afterwards, and it is not known
        // whether it can use a pseudo console in a container. So nothing is started.
        if cfg!(windows) && policy.app_container && policy.mode != SandboxMode::Off {
            return Err(
                "The terminal is not available with app_container; set sandbox.app_container = \
                 false or sandbox.mode = \"off\" to use the interactive terminal"
                    .to_string(),
            );
        }
        SandboxRunner::validate_policy(policy).map_err(|err| err.to_string())?;
        #[cfg(windows)]
        let sandbox_enabled = policy.mode != SandboxMode::Off;
        // The shell gets it as its temporary directory in every mode.
        if !policy.temp_dir.as_os_str().is_empty() {
            SandboxRunner::create_private_temp_dir(&policy.temp_dir)
                .map_err(|err| err.to_string())?;
        }

        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|err| format!("failed to open PTY: {err}"))?;

        let cmd = build_interactive_shell_command(
            cwd,
            policy,
            std::env::vars_os().collect(),
            &resolved_shell,
        );
        let mut child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|err| format!("failed to spawn interactive shell: {err}"))?;
        drop(pair.slave);

        let pid = child.process_id();

        #[cfg(windows)]
        let job_guard = match pid {
            Some(p) => match zeal_sandbox::attach_pid_to_sandbox_job(p, policy) {
                Ok(guard) => Some(guard),
                Err(err) => {
                    if sandbox_enabled {
                        let mut killer = child.clone_killer();
                        let _ = killer.kill();
                        drop(pair.master);
                        return Err(err.to_string());
                    }
                    warn!(pid = p, error = %err, "failed to attach unsandboxed terminal to kill job");
                    None
                }
            },
            None if sandbox_enabled => {
                let mut killer = child.clone_killer();
                let _ = killer.kill();
                drop(pair.master);
                return Err("spawned sandboxed terminal has no process ID".to_string());
            }
            None => None,
        };

        // Register child PID immediately after spawn so D18 ancestry checks apply at once.
        if let Some(p) = pid {
            on_spawn(p);
        }

        let mut reader = match pair.master.try_clone_reader() {
            Ok(r) => r,
            Err(err) => {
                let mut killer = child.clone_killer();
                let _ = killer.kill();
                #[cfg(windows)]
                drop(job_guard);
                drop(pair.master);
                if let Some(p) = pid {
                    on_pid_exit(p);
                }
                return Err(format!("failed to clone PTY reader: {err}"));
            }
        };
        let mut writer = match pair.master.take_writer() {
            Ok(w) => w,
            Err(err) => {
                let mut killer = child.clone_killer();
                let _ = killer.kill();
                #[cfg(windows)]
                drop(job_guard);
                drop(pair.master);
                if let Some(p) = pid {
                    on_pid_exit(p);
                }
                return Err(format!("failed to take PTY writer: {err}"));
            }
        };

        let killer = child.clone_killer();
        let (writer_tx, writer_rx) = std_mpsc::sync_channel::<Vec<u8>>(WRITE_QUEUE_CAPACITY);
        let dsr_writer_tx = writer_tx.clone();

        let session = Arc::new(TerminalSession {
            id: self.next_id.fetch_add(1, Ordering::SeqCst),
            #[cfg(unix)]
            pid,
            state: Mutex::new(TerminalHandleState {
                master: Some(pair.master),
                killer: Some(killer),
                writer_tx: Some(writer_tx),
                #[cfg(windows)]
                job_guard,
            }),
            recent: Mutex::new(RecentOutput::default()),
            closed: AtomicBool::new(false),
        });

        // Insert into active map, double-checking for concurrent StartTerminal races.
        {
            let mut map = self
                .sessions
                .lock()
                .map_err(|_| "terminal manager lock poisoned".to_string())?;
            if let Some(existing) = map.get(session_id)
                && !existing.closed.load(Ordering::SeqCst)
            {
                let snapshot = existing.snapshot();
                drop(map);
                session.terminate();
                if let Some(p) = pid {
                    on_pid_exit(p);
                }
                return Ok(snapshot);
            }
            map.insert(session_id.to_string(), Arc::clone(&session));
        }

        // Dedicated non-blocking writer thread.
        let _ = std::thread::Builder::new()
            .name("zeal-pty-writer".to_string())
            .spawn(move || {
                while let Ok(bytes) = writer_rx.recv() {
                    if writer.write_all(&bytes).is_err() || writer.flush().is_err() {
                        break;
                    }
                }
            });

        // Bounded raw chunk channel from reader thread -> tokio coalescer task.
        let (raw_tx, mut raw_rx) = mpsc::channel::<String>(64);
        let _ = std::thread::Builder::new()
            .name("zeal-pty-reader".to_string())
            .spawn(move || {
                let mut decoder = PtyChunkDecoder {
                    // Only ConPTY itself asks; elsewhere a program wants the real position.
                    answers_cursor_queries: cfg!(windows),
                    ..PtyChunkDecoder::default()
                };
                let mut buf = [0u8; 4096];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) | Err(_) => {
                            let tail = decoder.finish();
                            if !tail.is_empty() {
                                let _ = raw_tx.blocking_send(tail);
                            }
                            break;
                        }
                        Ok(n) => {
                            let (text, dsr_count) = decoder.push(&buf[..n]);
                            for _ in 0..dsr_count {
                                let _ = dsr_writer_tx.try_send(b"\x1b[1;1R".to_vec());
                            }
                            if !text.is_empty() && raw_tx.blocking_send(text).is_err() {
                                break;
                            }
                        }
                    }
                }
            });

        // Wait thread: terminates any leftover tree, unregisters the PID, removes the session.
        let (exit_tx, mut exit_rx) = oneshot::channel::<Option<i32>>();
        let sessions_ref = Arc::clone(&self.sessions);
        let session_ref = Arc::clone(&session);
        let sid_wait = session_id.to_string();
        let _ = std::thread::Builder::new()
            .name("zeal-pty-wait".to_string())
            .spawn(move || {
                let code = child.wait().ok().map(|s| s.exit_code() as i32);
                // First, because what is left of the tree is recognized by this PID (D18).
                session_ref.terminate();
                if let Some(p) = pid {
                    on_pid_exit(p);
                }
                if let Ok(mut map) = sessions_ref.lock()
                    && map
                        .get(&sid_wait)
                        .is_some_and(|cur| Arc::ptr_eq(cur, &session_ref))
                {
                    map.remove(&sid_wait);
                }
                let _ = exit_tx.send(code);
            });

        // Coalescer task: joins small reads, updates 256 KiB tail, broadcasts live events.
        let terminal_tx = self.terminal_tx.clone();
        let session_out = Arc::clone(&session);
        let sid_out = session_id.to_string();
        runtime.spawn(async move {
            let mut exit_code = None;
            // Set once the shell ended.
            let mut drain_until: Option<tokio::time::Instant> = None;
            loop {
                let next = if let Some(until) = drain_until {
                    tokio::time::timeout_at(until, raw_rx.recv())
                        .await
                        .ok()
                        .flatten()
                } else {
                    tokio::select! {
                        chunk = raw_rx.recv() => chunk,
                        code = &mut exit_rx => {
                            exit_code = code.ok().flatten();
                            drain_until = Some(tokio::time::Instant::now() + DRAIN_AFTER_EXIT);
                            continue;
                        }
                    }
                };
                let Some(mut batch) = next else {
                    break;
                };
                let deadline = tokio::time::Instant::now() + COALESCE_WINDOW;
                while batch.len() < COALESCE_MAX_BYTES {
                    let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
                    if rem.is_zero() {
                        break;
                    }
                    match tokio::time::timeout(rem, raw_rx.recv()).await {
                        Ok(Some(more)) => batch.push_str(&more),
                        Ok(None) | Err(_) => break,
                    }
                }

                let Ok(mut recent) = session_out.recent.lock() else {
                    break;
                };
                recent.seq += 1;
                append_tail_bounded(&mut recent.tail, &batch, MAX_TERMINAL_TAIL_BYTES);
                let _ = terminal_tx.send(EventEnvelope {
                    session_id: sid_out.clone(),
                    seq: 0,
                    event: ServerEvent::TerminalOutput {
                        session_id: sid_out.clone(),
                        terminal_id: session_out.id,
                        output_seq: recent.seq,
                        data: batch,
                    },
                });
                drop(recent);
                if drain_until.is_some_and(|until| until <= tokio::time::Instant::now()) {
                    break;
                }
            }

            if drain_until.is_none() {
                exit_code = exit_rx.await.ok().flatten();
            }
            let _ = terminal_tx.send(EventEnvelope {
                session_id: sid_out.clone(),
                seq: 0,
                event: ServerEvent::TerminalExited {
                    session_id: sid_out,
                    terminal_id: session_out.id,
                    exit_code,
                },
            });
        });

        Ok(session.snapshot())
    }

    /// Queues interactive input bytes to `session_id`'s running terminal without blocking.
    pub fn write_input(&self, session_id: &str, data: &str) -> Result<(), String> {
        validate_input_size(data)?;
        let session = {
            let map = self
                .sessions
                .lock()
                .map_err(|_| "terminal manager lock poisoned".to_string())?;
            map.get(session_id).cloned()
        };
        let Some(session) = session else {
            return Err("no active terminal for this session".to_string());
        };
        if data.is_empty() {
            return Ok(());
        }
        session.write_bytes(data.as_bytes().to_vec())
    }

    /// Resizes `session_id`'s running terminal.
    pub fn resize(&self, session_id: &str, cols: u16, rows: u16) -> Result<(), String> {
        validate_dimensions(cols, rows)?;
        let session = {
            let map = self
                .sessions
                .lock()
                .map_err(|_| "terminal manager lock poisoned".to_string())?;
            map.get(session_id).cloned()
        };
        let Some(session) = session else {
            return Err("no active terminal for this session".to_string());
        };
        session.resize(cols, rows)
    }

    /// Terminals that are open.
    #[must_use]
    pub fn running_count(&self) -> usize {
        self.sessions.lock().map_or(0, |map| {
            map.values()
                .filter(|session| !session.closed.load(Ordering::SeqCst))
                .count()
        })
    }

    /// Closes `session_id`'s terminal and terminates its process tree.
    pub fn close(&self, session_id: &str) {
        let removed = self
            .sessions
            .lock()
            .ok()
            .and_then(|mut map| map.remove(session_id));
        if let Some(session) = removed {
            session.terminate();
        }
    }

    /// Terminates all active terminals (called on engine shutdown and drop).
    pub fn close_all(&self) {
        let all: Vec<Arc<TerminalSession>> = self
            .sessions
            .lock()
            .ok()
            .map(|mut map| map.drain().map(|(_, s)| s).collect())
            .unwrap_or_default();
        for session in all {
            session.terminate();
        }
    }
}

impl Drop for TerminalManager {
    fn drop(&mut self) {
        self.close_all();
    }
}

/// Returns a human-readable label for the platform default shell without executing any binary.
#[must_use]
pub fn default_shell_label() -> String {
    #[cfg(windows)]
    {
        let comspec = std::env::var("COMSPEC")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "cmd.exe".to_string());
        let name = Path::new(&comspec)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("cmd.exe");
        if name.eq_ignore_ascii_case("cmd.exe") {
            "Command Prompt (cmd.exe)".to_string()
        } else {
            name.to_string()
        }
    }
    #[cfg(not(windows))]
    {
        let shell = std::env::var("SHELL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "/bin/sh".to_string());
        Path::new(&shell)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("sh")
            .to_string()
    }
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn find_in_absolute_path(binary_name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        if !dir.is_absolute() {
            continue;
        }
        let candidate = dir.join(binary_name);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

/// Detects trusted interactive shells installed on this machine using only filesystem
/// checks and absolute `PATH` entries. Never spawns a shell or runs untrusted binaries.
#[must_use]
pub fn detect_shells() -> Vec<DetectedShell> {
    let mut found = Vec::new();
    let mut push_first = |id: &str, label: &str, candidates: Vec<PathBuf>| {
        if let Some(path) = candidates
            .into_iter()
            .find(|p| p.is_absolute() && is_executable_file(p))
        {
            found.push(DetectedShell {
                id: id.to_string(),
                label: label.to_string(),
                path: path.to_string_lossy().into_owned(),
            });
        }
    };

    #[cfg(windows)]
    {
        let sys_root = std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        let pf = std::env::var_os("ProgramFiles")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute());
        let pf86 = std::env::var_os("ProgramFiles(x86)")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute());

        let mut pwsh_candidates = Vec::new();
        if let Some(dir) = pf.as_ref() {
            pwsh_candidates.push(dir.join("PowerShell").join("7").join("pwsh.exe"));
        }
        if let Some(path) = find_in_absolute_path("pwsh.exe") {
            pwsh_candidates.push(path);
        }
        push_first("pwsh", "PowerShell 7", pwsh_candidates);

        let mut winps_candidates = vec![
            sys_root
                .join("System32")
                .join("WindowsPowerShell")
                .join("v1.0")
                .join("powershell.exe"),
        ];
        if let Some(path) = find_in_absolute_path("powershell.exe") {
            winps_candidates.push(path);
        }
        push_first("powershell", "Windows PowerShell", winps_candidates);

        let mut cmd_candidates = Vec::new();
        if let Some(comspec) = std::env::var_os("COMSPEC").map(PathBuf::from)
            && comspec.is_absolute()
        {
            cmd_candidates.push(comspec);
        }
        cmd_candidates.push(sys_root.join("System32").join("cmd.exe"));
        push_first("cmd", "Command Prompt", cmd_candidates);

        let mut git_bash_candidates = Vec::new();
        if let Some(dir) = pf.as_ref() {
            git_bash_candidates.push(dir.join("Git").join("bin").join("bash.exe"));
        }
        if let Some(dir) = pf86.as_ref() {
            git_bash_candidates.push(dir.join("Git").join("bin").join("bash.exe"));
        }
        push_first("git_bash", "Git Bash", git_bash_candidates);
    }

    #[cfg(not(windows))]
    {
        let mut candidates = |bin: &str, static_paths: &[&str]| -> Vec<PathBuf> {
            let mut list: Vec<PathBuf> = static_paths.iter().map(PathBuf::from).collect();
            if let Some(p) = find_in_absolute_path(bin) {
                list.push(p);
            }
            list
        };
        push_first(
            "zsh",
            "Zsh",
            candidates("zsh", &["/bin/zsh", "/usr/bin/zsh"]),
        );
        push_first(
            "bash",
            "Bash",
            candidates("bash", &["/bin/bash", "/usr/bin/bash"]),
        );
        push_first(
            "fish",
            "Fish",
            candidates(
                "fish",
                &[
                    "/usr/bin/fish",
                    "/usr/local/bin/fish",
                    "/opt/homebrew/bin/fish",
                ],
            ),
        );
        push_first(
            "sh",
            "POSIX sh",
            candidates("sh", &["/bin/sh", "/usr/bin/sh"]),
        );
    }

    found
}

/// Resolves the executable path for a new interactive terminal session against
/// trusted detected shells (or preserves the platform default when `configured` is `None`).
pub fn resolve_shell_program(configured: Option<&str>) -> Result<PathBuf, String> {
    resolve_shell_program_with(configured, &detect_shells())
}

pub(crate) fn resolve_shell_program_with(
    configured: Option<&str>,
    detected: &[DetectedShell],
) -> Result<PathBuf, String> {
    let Some(requested) = configured.map(str::trim).filter(|s| !s.is_empty()) else {
        #[cfg(windows)]
        {
            let shell = std::env::var("COMSPEC")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "cmd.exe".to_string());
            return Ok(PathBuf::from(shell));
        }
        #[cfg(not(windows))]
        {
            let shell = std::env::var("SHELL")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "/bin/sh".to_string());
            return Ok(PathBuf::from(shell));
        }
    };

    if let Some(matched) = detected.iter().find(|shell| {
        shell.id.eq_ignore_ascii_case(requested)
            || if cfg!(windows) {
                shell.path.eq_ignore_ascii_case(requested)
            } else {
                shell.path == requested
            }
    }) {
        return Ok(PathBuf::from(&matched.path));
    }

    Err(format!(
        "configured terminal shell '{requested}' is not available on this system; choose a \
         detected shell or System default in Settings -> Terminal"
    ))
}

fn build_interactive_shell_command(
    cwd: &Path,
    policy: &SandboxPolicy,
    vars: Vec<(OsString, OsString)>,
    shell_program: &Path,
) -> CommandBuilder {
    #[cfg(windows)]
    let mut cmd = CommandBuilder::new(shell_program);
    #[cfg(not(windows))]
    let mut cmd = {
        let shell_str = shell_program.to_string_lossy().into_owned();
        let (prog, argv) = SandboxRunner::wrap_command_argv(policy, &shell_str, &[])
            .unwrap_or_else(|| (shell_str, Vec::new()));
        let mut c = CommandBuilder::new(prog);
        for arg in argv {
            c.arg(arg);
        }
        c
    };

    cmd.cwd(cwd);
    cmd.env_clear();
    for (k, v) in SandboxRunner::build_env(policy, vars) {
        cmd.env(k, v);
    }
    #[cfg(windows)]
    {
        cmd.env("NoDefaultCurrentDirectoryInExePath", "1");
    }
    // The daemon has none, or that of the terminal it was started from.
    #[cfg(not(windows))]
    cmd.env("TERM", "xterm-256color");
    cmd
}

/// Incremental PTY byte decoder that:
/// 1. Strips Windows ConPTY DSR (`ESC [ 6 n`) queries (even split across reads)
///    and counts how many CPR (`ESC [ 1 ; 1 R`) replies are needed.
/// 2. Joins multi-byte UTF-8 sequences split across reads.
/// 3. Replaces invalid UTF-8 byte sequences with `\u{FFFD}`.
#[derive(Default)]
struct PtyChunkDecoder {
    pending: Vec<u8>,
    /// Whether step 1 applies.
    answers_cursor_queries: bool,
}

impl PtyChunkDecoder {
    const DSR: &'static [u8] = b"\x1b[6n";

    fn push(&mut self, bytes: &[u8]) -> (String, usize) {
        self.pending.extend_from_slice(bytes);

        let mut dsr_count = 0usize;
        while self.answers_cursor_queries
            && let Some(pos) = self
                .pending
                .windows(Self::DSR.len())
                .position(|w| w == Self::DSR)
        {
            self.pending.drain(pos..pos + Self::DSR.len());
            dsr_count += 1;
        }

        // Hold back any trailing partial prefix of DSR (`\x1b`, `\x1b[`, `\x1b[6`).
        let dsr_holdback = (1..Self::DSR.len())
            .rev()
            .find(|&k| {
                self.answers_cursor_queries
                    && self.pending.len() >= k
                    && self.pending[self.pending.len() - k..] == Self::DSR[..k]
            })
            .unwrap_or(0);
        let emit_limit = self.pending.len() - dsr_holdback;
        if emit_limit == 0 {
            return (String::new(), dsr_count);
        }

        let mut out = String::new();
        let mut consumed = 0usize;
        while consumed < emit_limit {
            let slice = &self.pending[consumed..emit_limit];
            match std::str::from_utf8(slice) {
                Ok(valid) => {
                    out.push_str(valid);
                    consumed = emit_limit;
                }
                Err(err) => {
                    let valid_up_to = err.valid_up_to();
                    if valid_up_to > 0 {
                        if let Ok(valid) = std::str::from_utf8(&slice[..valid_up_to]) {
                            out.push_str(valid);
                        }
                        consumed += valid_up_to;
                    }
                    if let Some(err_len) = err.error_len() {
                        out.push('\u{FFFD}');
                        consumed += err_len;
                    } else {
                        // Incomplete multi-byte UTF-8 sequence at the end of `emit_limit`.
                        break;
                    }
                }
            }
        }

        if consumed > 0 {
            self.pending.drain(..consumed);
        }
        (out, dsr_count)
    }

    fn finish(&mut self) -> String {
        if self.pending.is_empty() {
            return String::new();
        }
        let remaining = std::mem::take(&mut self.pending);
        String::from_utf8_lossy(&remaining).into_owned()
    }
}

/// Appends `chunk` to `tail`, trimming from the front at a valid UTF-8
/// character boundary whenever `tail.len()` exceeds `max_bytes`.
pub(crate) fn append_tail_bounded(tail: &mut String, chunk: &str, max_bytes: usize) {
    if max_bytes == 0 {
        tail.clear();
        return;
    }
    if chunk.len() >= max_bytes {
        let mut start = chunk.len() - max_bytes;
        while start < chunk.len() && !chunk.is_char_boundary(start) {
            start += 1;
        }
        tail.clear();
        tail.push_str(&chunk[start..]);
        return;
    }
    tail.push_str(chunk);
    if tail.len() > max_bytes {
        let mut start = tail.len() - max_bytes;
        while start < tail.len() && !tail.is_char_boundary(start) {
            start += 1;
        }
        tail.drain(..start);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoder_joins_split_utf8_replaces_invalid_and_strips_split_dsr() {
        let mut dec = PtyChunkDecoder {
            answers_cursor_queries: true,
            ..PtyChunkDecoder::default()
        };
        // Split 4-byte emoji (😀 = F0 9F 98 80) + split DSR (\x1b[ + 6n) + invalid byte 0xFF.
        let (out1, dsr1) = dec.push(&[b'A', 0xF0, 0x9F]);
        assert_eq!(out1, "A");
        assert_eq!(dsr1, 0);

        let (out2, dsr2) = dec.push(&[0x98, 0x80, 0xFF, b'B', 0x1b, b'[']);
        assert_eq!(out2, "😀\u{FFFD}B");
        assert_eq!(dsr2, 0);

        let (out3, dsr3) = dec.push(b"6nC");
        assert_eq!(out3, "C");
        assert_eq!(dsr3, 1);

        assert_eq!(dec.finish(), "");
    }

    #[tokio::test]
    async fn a_terminal_with_app_container_starts_nothing() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let mut policy = SandboxPolicy::for_workspace(
            SandboxMode::WorkspaceWrite,
            dir.path().to_path_buf(),
            dir.path().join("tmp"),
        );
        policy.app_container = true;
        let manager = TerminalManager::new(broadcast::channel(4).0);
        let started = Arc::new(AtomicBool::new(false));
        let on_spawn: TerminalPidCallback = {
            let started = Arc::clone(&started);
            Arc::new(move |_| started.store(true, Ordering::SeqCst))
        };
        let err = manager
            .start(
                "s",
                dir.path(),
                80,
                24,
                None,
                &policy,
                on_spawn,
                Arc::new(|_| {}),
                tokio::runtime::Handle::current(),
            )
            .expect_err("no terminal in a container");
        assert!(err.contains("app_container"), "{err}");
        assert!(!started.load(Ordering::SeqCst));
        assert_eq!(manager.running_count(), 0);
        // The refusal comes before the temporary directory of the shell is made.
        assert!(!dir.path().join("tmp").exists());
    }

    #[test]
    fn decoder_passes_cursor_queries_on_when_it_does_not_answer_them() {
        let mut dec = PtyChunkDecoder::default();
        assert_eq!(
            dec.push(b"a\x1b[6nb\x1b["),
            ("a\x1b[6nb\x1b[".to_string(), 0)
        );
    }

    #[test]
    fn a_client_that_missed_events_learns_which_terminals_still_run() {
        let output = |session: &str| ServerEvent::TerminalOutput {
            session_id: session.to_string(),
            terminal_id: 7,
            output_seq: 1,
            data: "x".to_string(),
        };
        let mut follower = TerminalFollower::default();
        for session in ["running", "ended", "known-to-have-ended"] {
            follower.note(&output(session));
        }
        follower.note(&ServerEvent::TerminalExited {
            session_id: "known-to-have-ended".to_string(),
            terminal_id: 7,
            exit_code: Some(0),
        });

        let mut events = follower.catch_up(|session| {
            (session == "running").then(|| TerminalSnapshot {
                terminal_id: 7,
                output_seq: 9,
                tail: "recent".to_string(),
            })
        });
        events.sort_by(|a, b| a.session_id.cmp(&b.session_id));
        assert_eq!(events.len(), 2);
        assert!(matches!(
            &events[0].event,
            ServerEvent::TerminalExited { session_id, terminal_id: 7, exit_code: None }
                if session_id == "ended"
        ));
        assert!(matches!(
            &events[1].event,
            ServerEvent::TerminalStarted { session_id, output_seq: 9, tail, .. }
                if session_id == "running" && tail == "recent"
        ));
    }

    #[test]
    fn the_shell_gets_no_control_variables() {
        let vars = vec![
            ("ZEAL_CONTROL_TOKEN".into(), "secret".into()),
            ("ANTHROPIC_API_KEY".into(), "synth-ant".into()),
            ("openai_api_key".into(), "synth-oai".into()),
            ("GEMINI_API_KEY".into(), "synth-gem".into()),
            ("KEPT".into(), "yes".into()),
            ("TERM".into(), "dumb".into()),
        ];
        let shell = resolve_shell_program(None).expect("default shell");
        let cmd =
            build_interactive_shell_command(Path::new("."), &SandboxPolicy::off(), vars, &shell);
        assert!(cmd.get_env("ZEAL_CONTROL_TOKEN").is_none());
        assert!(cmd.get_env("ANTHROPIC_API_KEY").is_none());
        assert!(cmd.get_env("openai_api_key").is_none());
        assert!(cmd.get_env("GEMINI_API_KEY").is_none());
        assert_eq!(cmd.get_env("KEPT").and_then(|v| v.to_str()), Some("yes"));
        #[cfg(not(windows))]
        assert_eq!(
            cmd.get_env("TERM").and_then(|v| v.to_str()),
            Some("xterm-256color")
        );
    }

    #[test]
    fn tail_buffer_trims_at_utf8_char_boundary() {
        let mut tail = String::new();
        // Each '€' is 3 bytes.
        append_tail_bounded(&mut tail, "€€€€", 10); // 12 bytes -> must drop first '€' -> 9 bytes
        assert_eq!(tail, "€€€");
        assert!(tail.len() <= 10);

        append_tail_bounded(&mut tail, "abcd", 10); // 9 + 4 = 13 -> drop >= 3 bytes -> "€€abcd" (10 bytes)
        assert_eq!(tail, "€€abcd");
        assert!(tail.len() <= 10);
    }
}
