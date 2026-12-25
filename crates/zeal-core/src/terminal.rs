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
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc as std_mpsc};
use std::time::Duration;
use tokio::sync::{broadcast, mpsc, oneshot};
use tracing::warn;
use zeal_protocol::{EventEnvelope, SandboxMode, ServerEvent};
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

/// Outcome of [`TerminalManager::start`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartTerminalOutcome {
    /// A new interactive shell was spawned for this session.
    Started,
    /// A terminal was already running; returns the bounded recent output tail.
    AlreadyRunning { tail: String },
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

struct TerminalSession {
    #[cfg(unix)]
    pid: Option<u32>,
    state: Mutex<TerminalHandleState>,
    tail: Mutex<String>,
    closed: AtomicBool,
}

impl TerminalSession {
    fn terminate(&self) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        if let Ok(mut guard) = self.state.lock() {
            // Drop writer channel first so the writer thread exits promptly.
            guard.writer_tx.take();

            #[cfg(windows)]
            {
                // Dropping the JobObjectGuard terminates the entire process tree.
                guard.job_guard.take();
            }
            #[cfg(unix)]
            if let Some(p) = self.pid
                && let Ok(pgid) = i32::try_from(p)
                && pgid > 0
            {
                // SAFETY: send SIGKILL to the process group created by PTY spawn.
                unsafe {
                    libc::kill(-pgid, libc::SIGKILL);
                }
            }

            if let Some(mut killer) = guard.killer.take() {
                let _ = killer.kill();
            }
            // Drop master PTY handle so the blocking reader thread unblocks and exits.
            guard.master.take();
        }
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

    fn recent_tail(&self) -> String {
        self.tail
            .lock()
            .map(|t| t.clone())
            .unwrap_or_else(|_| String::new())
    }
}

/// Manages daemon-owned interactive PTY terminals, at most one per session.
pub struct TerminalManager {
    sessions: Arc<Mutex<HashMap<String, Arc<TerminalSession>>>>,
    terminal_tx: broadcast::Sender<EventEnvelope>,
}

impl TerminalManager {
    /// Creates a new [`TerminalManager`] publishing ephemeral live events to `terminal_tx`.
    #[must_use]
    pub fn new(terminal_tx: broadcast::Sender<EventEnvelope>) -> Self {
        Self {
            sessions: Arc::new(Mutex::new(HashMap::new())),
            terminal_tx,
        }
    }

    /// Starts an interactive terminal for `session_id` in `cwd`, or returns the
    /// bounded recent output tail if one is already running.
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
        policy: &SandboxPolicy,
        on_spawn: TerminalPidCallback,
        on_pid_exit: TerminalPidCallback,
        runtime: tokio::runtime::Handle,
    ) -> Result<StartTerminalOutcome, String> {
        validate_dimensions(cols, rows)?;

        // If a live terminal already exists for this session, do not spawn a second shell.
        if let Ok(map) = self.sessions.lock()
            && let Some(existing) = map.get(session_id)
            && !existing.closed.load(Ordering::SeqCst)
        {
            return Ok(StartTerminalOutcome::AlreadyRunning {
                tail: existing.recent_tail(),
            });
        }

        if !cwd.is_dir() {
            return Err(format!(
                "terminal working directory '{}' does not exist or is not a directory",
                cwd.display()
            ));
        }

        SandboxRunner::validate_policy(policy).map_err(|err| err.to_string())?;
        let sandbox_enabled = policy.mode != SandboxMode::Off;
        if sandbox_enabled {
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

        let cmd = build_interactive_shell_command(cwd, policy);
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
            #[cfg(unix)]
            pid,
            state: Mutex::new(TerminalHandleState {
                master: Some(pair.master),
                killer: Some(killer),
                writer_tx: Some(writer_tx),
                #[cfg(windows)]
                job_guard,
            }),
            tail: Mutex::new(String::new()),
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
                let tail = existing.recent_tail();
                drop(map);
                session.terminate();
                if let Some(p) = pid {
                    on_pid_exit(p);
                }
                return Ok(StartTerminalOutcome::AlreadyRunning { tail });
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
                let mut decoder = PtyChunkDecoder::default();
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

        // Wait thread: unregisters PID on exit, terminates any leftover tree, removes session.
        let (exit_tx, exit_rx) = oneshot::channel::<Option<i32>>();
        let sessions_ref = Arc::clone(&self.sessions);
        let session_ref = Arc::clone(&session);
        let sid_wait = session_id.to_string();
        let _ = std::thread::Builder::new()
            .name("zeal-pty-wait".to_string())
            .spawn(move || {
                let code = child.wait().ok().map(|s| s.exit_code() as i32);
                if let Some(p) = pid {
                    on_pid_exit(p);
                }
                session_ref.terminate();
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
            while let Some(mut batch) = raw_rx.recv().await {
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

                if let Ok(mut tail) = session_out.tail.lock() {
                    append_tail_bounded(&mut tail, &batch, MAX_TERMINAL_TAIL_BYTES);
                }
                let _ = terminal_tx.send(EventEnvelope {
                    session_id: sid_out.clone(),
                    seq: 0,
                    event: ServerEvent::TerminalOutput {
                        session_id: sid_out.clone(),
                        data: batch,
                    },
                });
            }

            let exit_code = exit_rx.await.ok().flatten();
            let _ = terminal_tx.send(EventEnvelope {
                session_id: sid_out.clone(),
                seq: 0,
                event: ServerEvent::TerminalExited {
                    session_id: sid_out,
                    exit_code,
                },
            });
        });

        Ok(StartTerminalOutcome::Started)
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

fn build_interactive_shell_command(cwd: &Path, policy: &SandboxPolicy) -> CommandBuilder {
    #[cfg(windows)]
    let mut cmd = {
        let shell = std::env::var("COMSPEC")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "cmd.exe".to_string());
        CommandBuilder::new(shell)
    };
    #[cfg(not(windows))]
    let mut cmd = {
        let shell = std::env::var("SHELL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "/bin/sh".to_string());
        let (prog, argv) = SandboxRunner::wrap_command_argv(policy, &shell, &[])
            .unwrap_or_else(|| (shell, Vec::new()));
        let mut c = CommandBuilder::new(prog);
        for arg in argv {
            c.arg(arg);
        }
        c
    };

    cmd.cwd(cwd);
    cmd.env_clear();
    for (k, v) in SandboxRunner::build_env(policy, std::env::vars().collect()) {
        cmd.env(k, v);
    }
    #[cfg(windows)]
    {
        cmd.env("NoDefaultCurrentDirectoryInExePath", "1");
    }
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
}

impl PtyChunkDecoder {
    const DSR: &'static [u8] = b"\x1b[6n";

    fn push(&mut self, bytes: &[u8]) -> (String, usize) {
        self.pending.extend_from_slice(bytes);

        let mut dsr_count = 0usize;
        while let Some(pos) = self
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
                self.pending.len() >= k && self.pending[self.pending.len() - k..] == Self::DSR[..k]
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
        let mut dec = PtyChunkDecoder::default();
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
