//! ConPTY / PTY shell execution tool with `ZEAL_*` env scrubbing, live output
//! streaming, timeout, cancellation, and process-tree cleanup.

use crate::ToolError;
use crate::fs_tools::resolve_path;
use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// Default shell timeout when the caller omits `timeout_secs`.
pub const DEFAULT_SHELL_TIMEOUT_SECS: u64 = 120;

/// Maximum bytes retained in [`ShellOutput::output`].
pub const MAX_SHELL_OUTPUT_BYTES: usize = 256 * 1024;

/// Arguments for [`run_shell`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunShellArgs {
    pub command: String,
    pub cwd: Option<String>,
    pub timeout_secs: Option<u64>,
}

/// Output returned by [`run_shell`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShellOutput {
    pub exit_code: Option<i32>,
    pub output: String,
    pub timed_out: bool,
}

/// Live output chunk callback invoked as bytes arrive from the PTY.
pub type OutputChunkCallback = Arc<dyn Fn(String) + Send + Sync>;

/// Hook invoked immediately after spawning the shell process with its OS PID.
pub type SpawnPidHook = Arc<dyn Fn(u32) + Send + Sync>;

/// Executes a shell command inside a ConPTY (Windows) or PTY (Unix) with all
/// `ZEAL_*` control environment variables scrubbed.
pub async fn run_shell(
    workspace_root: &Path,
    args: &RunShellArgs,
    on_output: Option<OutputChunkCallback>,
    on_spawn: Option<SpawnPidHook>,
    cancel: CancellationToken,
) -> Result<ShellOutput, ToolError> {
    if args.command.trim().is_empty() {
        return Err(ToolError::InvalidArgs(
            "shell command must not be empty".to_string(),
        ));
    }

    let cwd = args
        .cwd
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(|p| resolve_path(workspace_root, p))
        .unwrap_or_else(|| workspace_root.to_path_buf());
    let timeout = Duration::from_secs(args.timeout_secs.unwrap_or(DEFAULT_SHELL_TIMEOUT_SECS));

    let pty_system = native_pty_system();
    let pair = pty_system
        .openpty(PtySize {
            rows: 40,
            cols: 120,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|err| ToolError::Shell(format!("failed to open PTY: {err}")))?;

    let (cmd, _script_guard) = build_shell_command(&args.command, &cwd)?;
    let mut child = pair
        .slave
        .spawn_command(cmd)
        .map_err(|err| ToolError::Shell(format!("failed to spawn shell: {err}")))?;
    drop(pair.slave);

    let pid = child.process_id();
    if let (Some(hook), Some(p)) = (&on_spawn, pid) {
        hook(p);
    }

    #[cfg(windows)]
    let job_guard = pid.and_then(attach_pid_to_kill_job);

    let mut reader = pair
        .master
        .try_clone_reader()
        .map_err(|err| ToolError::Shell(format!("failed to clone PTY reader: {err}")))?;
    let mut writer = pair
        .master
        .take_writer()
        .map_err(|err| ToolError::Shell(format!("failed to take PTY writer: {err}")))?;

    let (chunk_tx, mut chunk_rx) = mpsc::channel::<String>(128);
    let reader_handle = std::thread::spawn(move || {
        const DSR: &[u8] = b"\x1b[6n";
        let mut buf = [0u8; 4096];
        let mut pending: Vec<u8> = Vec::new();
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => {
                    if !pending.is_empty() {
                        let tail = String::from_utf8_lossy(&pending).into_owned();
                        let _ = chunk_tx.blocking_send(tail);
                    }
                    break;
                }
                Ok(n) => {
                    pending.extend_from_slice(&buf[..n]);
                    // Answer Windows ConPTY DSR (`ESC [ 6 n`) with CPR (`ESC [ 1 ; 1 R`)
                    // and strip complete DSR sequences across read boundaries.
                    while let Some(pos) = pending.windows(DSR.len()).position(|w| w == DSR) {
                        let _ = writer.write_all(b"\x1b[1;1R");
                        let _ = writer.flush();
                        pending.drain(pos..pos + DSR.len());
                    }

                    // Keep any trailing partial prefix of DSR (`\x1b`, `\x1b[`, `\x1b[6`).
                    let dsr_holdback = (1..DSR.len())
                        .rev()
                        .find(|&k| pending.len() >= k && pending[pending.len() - k..] == DSR[..k])
                        .unwrap_or(0);
                    let emit_limit = pending.len() - dsr_holdback;
                    if emit_limit == 0 {
                        continue;
                    }

                    // Emit only complete UTF-8 sequences, carrying over trailing partial bytes.
                    let slice = &pending[..emit_limit];
                    let valid_bytes = match std::str::from_utf8(slice) {
                        Ok(s) => s.len(),
                        Err(e) => {
                            if e.error_len().is_some() {
                                // Invalid UTF-8 byte sequence: emit lossily up to emit_limit.
                                emit_limit
                            } else {
                                // Incomplete multi-byte UTF-8 sequence at end of buffer.
                                e.valid_up_to()
                            }
                        }
                    };
                    if valid_bytes > 0 {
                        let chunk = String::from_utf8_lossy(&pending[..valid_bytes]).into_owned();
                        pending.drain(..valid_bytes);
                        if !chunk.is_empty() && chunk_tx.blocking_send(chunk).is_err() {
                            return;
                        }
                    }
                }
            }
        }
    });

    let mut killer = child.clone_killer();
    let (exit_tx, mut exit_rx) = tokio::sync::oneshot::channel::<Option<i32>>();
    std::thread::spawn(move || {
        let code = child.wait().ok().map(|status| status.exit_code() as i32);
        let _ = exit_tx.send(code);
    });

    let mut output = String::new();
    let mut timed_out = false;
    let mut cancelled = false;
    let mut reader_open = true;
    let mut exit_code: Option<i32> = None;
    let sleep = tokio::time::sleep(timeout);
    tokio::pin!(sleep);

    loop {
        tokio::select! {
            () = cancel.cancelled() => {
                cancelled = true;
                break;
            }
            () = &mut sleep => {
                timed_out = true;
                break;
            }
            res = &mut exit_rx => {
                exit_code = res.ok().flatten();
                break;
            }
            maybe_chunk = chunk_rx.recv(), if reader_open => {
                match maybe_chunk {
                    Some(chunk) => {
                        if let Some(ref cb) = on_output {
                            cb(chunk.clone());
                        }
                        append_bounded(&mut output, &chunk, MAX_SHELL_OUTPUT_BYTES);
                    }
                    None => {
                        reader_open = false;
                    }
                }
            }
        }
    }

    if cancelled || timed_out {
        #[cfg(windows)]
        {
            drop(job_guard);
        }
        #[cfg(unix)]
        if let Some(p) = pid
            && let Ok(pgid) = i32::try_from(p)
            && pgid > 0
        {
            // SAFETY: send SIGKILL to the child process group created by PTY spawn.
            unsafe {
                libc::kill(-pgid, libc::SIGKILL);
            }
        }
        let _ = killer.kill();
        drop(pair.master);
        // Drop receiver BEFORE joining reader thread so a full bounded channel never deadlocks.
        drop(chunk_rx);
        let _ = reader_handle.join();
        if cancelled {
            return Err(ToolError::Cancelled);
        }
    } else {
        // Drain any remaining buffered chunks emitted right before process exit.
        drop(pair.master);
        while let Some(chunk) = chunk_rx.recv().await {
            if let Some(ref cb) = on_output {
                cb(chunk.clone());
            }
            append_bounded(&mut output, &chunk, MAX_SHELL_OUTPUT_BYTES);
        }
        let _ = reader_handle.join();
    }

    Ok(ShellOutput {
        exit_code,
        output,
        timed_out,
    })
}

#[cfg(windows)]
struct TempScriptGuard(PathBuf);

#[cfg(windows)]
impl Drop for TempScriptGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[cfg(not(windows))]
struct TempScriptGuard;

fn build_shell_command(
    command: &str,
    cwd: &Path,
) -> Result<(CommandBuilder, TempScriptGuard), ToolError> {
    #[cfg(windows)]
    let (mut cmd, guard) = {
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::time::{SystemTime, UNIX_EPOCH};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let script_path = std::env::temp_dir().join(format!(
            "zeal-shell-{}-{nanos}-{id}.cmd",
            std::process::id()
        ));
        let script_body = format!("@echo off\r\n{command}\r\n");
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&script_path)
            .map_err(|err| {
                ToolError::Shell(format!("failed to create temp shell script: {err}"))
            })?;
        file.write_all(script_body.as_bytes()).map_err(|err| {
            let _ = std::fs::remove_file(&script_path);
            ToolError::Shell(format!("failed to write temp shell script: {err}"))
        })?;
        drop(file);

        let mut c = CommandBuilder::new("cmd.exe");
        c.arg("/D");
        c.arg("/Q");
        c.arg("/C");
        c.arg(&script_path);
        (c, TempScriptGuard(script_path))
    };
    #[cfg(not(windows))]
    let (mut cmd, guard) = {
        let mut c = CommandBuilder::new("sh");
        c.arg("-c");
        c.arg(command);
        (c, TempScriptGuard)
    };

    cmd.cwd(cwd);
    cmd.env_clear();
    for (k, v) in std::env::vars() {
        if !k.to_ascii_uppercase().starts_with("ZEAL_") {
            cmd.env(k, v);
        }
    }
    Ok((cmd, guard))
}

fn append_bounded(buf: &mut String, chunk: &str, max_bytes: usize) {
    if buf.len() >= max_bytes {
        return;
    }
    let remaining = max_bytes - buf.len();
    if chunk.len() <= remaining {
        buf.push_str(chunk);
    } else {
        let mut end = remaining;
        while end > 0 && !chunk.is_char_boundary(end) {
            end -= 1;
        }
        buf.push_str(&chunk[..end]);
    }
}

#[cfg(windows)]
struct JobObjectGuard(windows_sys::Win32::Foundation::HANDLE);

#[cfg(windows)]
// SAFETY: Windows Job Object handles are kernel handles safe to close from any thread.
unsafe impl Send for JobObjectGuard {}

#[cfg(windows)]
impl Drop for JobObjectGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: owned handle returned by CreateJobObjectW.
            unsafe {
                windows_sys::Win32::Foundation::CloseHandle(self.0);
            }
        }
    }
}

#[cfg(windows)]
fn attach_pid_to_kill_job(pid: u32) -> Option<JobObjectGuard> {
    use std::mem::size_of;
    use std::ptr::null;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
    };

    // SAFETY: creating an anonymous job object and opening the spawned child PID.
    unsafe {
        let job = CreateJobObjectW(null(), null());
        if job.is_null() {
            return None;
        }
        let guard = JobObjectGuard(job);

        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION {
            BasicLimitInformation: std::mem::zeroed(),
            IoInfo: std::mem::zeroed(),
            ProcessMemoryLimit: 0,
            JobMemoryLimit: 0,
            PeakProcessMemoryUsed: 0,
            PeakJobMemoryUsed: 0,
        };
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

        let info_len = u32::try_from(size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>()).ok()?;
        let set_ok = SetInformationJobObject(
            guard.0,
            JobObjectExtendedLimitInformation,
            (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            info_len,
        );
        if set_ok == 0 {
            return None;
        }

        let proc_handle = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid);
        if proc_handle.is_null() {
            return None;
        }
        let assign_ok = AssignProcessToJobObject(guard.0, proc_handle);
        CloseHandle(proc_handle);
        if assign_ok == 0 {
            return None;
        }
        Some(guard)
    }
}
