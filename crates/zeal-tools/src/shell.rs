//! ConPTY / PTY shell execution tool with `ZEAL_*` env scrubbing, live output
//! streaming, timeout, cancellation, and process-tree cleanup.

use crate::ToolError;
use crate::fs_tools::resolve_path;
use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::path::Path;
#[cfg(windows)]
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use zeal_protocol::SandboxMode;
use zeal_sandbox::{SandboxPolicy, SandboxRunner};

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
    run_shell_sandboxed(workspace_root, args, None, on_output, on_spawn, cancel).await
}

/// Executes a shell command inside a ConPTY (Windows) or PTY (Unix), applying
/// `sandbox_policy` when provided (isolated temp dir, `ZEAL_*` env scrubbing,
/// and Windows Job Object quotas with fail-closed setup when `mode != Off`).
pub async fn run_shell_sandboxed(
    workspace_root: &Path,
    args: &RunShellArgs,
    sandbox_policy: Option<&SandboxPolicy>,
    on_output: Option<OutputChunkCallback>,
    on_spawn: Option<SpawnPidHook>,
    cancel: CancellationToken,
) -> Result<ShellOutput, ToolError> {
    if args.command.trim().is_empty() {
        return Err(ToolError::InvalidArgs(
            "shell command must not be empty".to_string(),
        ));
    }

    let off_policy = SandboxPolicy::off();
    let effective_policy = sandbox_policy.unwrap_or(&off_policy);
    SandboxRunner::validate_policy(effective_policy)
        .map_err(|err| ToolError::Shell(err.to_string()))?;

    let sandbox_enabled = effective_policy.mode != SandboxMode::Off;
    // The shell gets it as its temporary directory in every mode.
    if !effective_policy.temp_dir.as_os_str().is_empty() {
        SandboxRunner::create_private_temp_dir(&effective_policy.temp_dir)
            .map_err(|err| ToolError::Shell(err.to_string()))?;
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

    // Preparing a container changes file permissions, which can take a while.
    let (cmd, _script_guard) = if effective_policy.app_container && sandbox_enabled {
        let (command, cwd, policy) = (args.command.clone(), cwd.clone(), effective_policy.clone());
        tokio::task::spawn_blocking(move || build_shell_command(&command, &cwd, &policy))
            .await
            .map_err(|err| ToolError::Shell(format!("failed to prepare the shell: {err}")))??
    } else {
        build_shell_command(&args.command, &cwd, effective_policy)?
    };
    let mut child = pair
        .slave
        .spawn_command(cmd)
        .map_err(|err| ToolError::Shell(format!("failed to spawn shell: {err}")))?;
    drop(pair.slave);

    let pid = child.process_id();

    #[cfg(windows)]
    let job_guard = match pid {
        Some(p) => match zeal_sandbox::attach_pid_to_sandbox_job(p, effective_policy) {
            Ok(guard) => Some(guard),
            Err(err) => {
                if sandbox_enabled {
                    let mut killer = child.clone_killer();
                    let _ = killer.kill();
                    drop(pair.master);
                    return Err(ToolError::Shell(err.to_string()));
                }
                tracing::warn!(pid = p, error = %err, "failed to attach unsandboxed shell to kill job");
                None
            }
        },
        None if sandbox_enabled => {
            let mut killer = child.clone_killer();
            let _ = killer.kill();
            drop(pair.master);
            return Err(ToolError::Shell(
                "spawned sandboxed shell has no process ID".to_string(),
            ));
        }
        None => None,
    };

    if let (Some(hook), Some(p)) = (&on_spawn, pid) {
        hook(p);
    }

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

    let mut output = ShellCapture::default();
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
                        output.push(&chunk);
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
            output.push(&chunk);
        }
        let _ = reader_handle.join();
    }

    Ok(ShellOutput {
        exit_code,
        output: output.finish(),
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

#[cfg(windows)]
fn cmd_safe_path(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    let stripped = if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        return path.to_path_buf();
    };
    if stripped.encode_utf16().count() < 248 {
        PathBuf::from(stripped)
    } else {
        path.to_path_buf()
    }
}

fn build_shell_command(
    command: &str,
    cwd: &Path,
    policy: &SandboxPolicy,
) -> Result<(CommandBuilder, TempScriptGuard), ToolError> {
    build_shell_command_with_env(command, cwd, policy, std::env::vars_os().collect())
}

fn build_shell_command_with_env(
    command: &str,
    cwd: &Path,
    policy: &SandboxPolicy,
    base_env: Vec<(std::ffi::OsString, std::ffi::OsString)>,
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
        let script_dir = if !policy.temp_dir.as_os_str().is_empty() {
            policy.temp_dir.clone()
        } else {
            std::env::temp_dir()
        };
        // A space forces Windows argv quoting even when the temp directory contains &.
        let script_path = script_dir.join(format!(
            "zeal shell-{}-{nanos}-{id}.txt",
            std::process::id()
        ));
        // Redirect command lines into cmd so batch programs return and % uses prompt syntax.
        let lines = command.lines().collect::<Vec<_>>().join("\r\n");
        let script_body = format!("{lines}\r\nexit %errorlevel%\r\n");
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

        let guard = TempScriptGuard(script_path.clone());
        let mut args = vec!["/D", "/Q", "/C", "chcp", "65001"];
        // Some Windows AppContainers deny access to NUL before chcp can run.
        if !policy.app_container {
            args.push(">nul");
        }
        args.extend(["&&", "cmd.exe", "/D", "/Q", "/K", "echo", "off", "<"]);
        let mut args: Vec<String> = args.into_iter().map(str::to_owned).collect();
        args.push(cmd_safe_path(&script_path).to_string_lossy().into_owned());
        // The process is attached to its job only after it started. A container has to be
        // there from the start, so what starts is its launcher.
        let wrapped = SandboxRunner::try_wrap_command_argv(policy, "cmd.exe", &args)
            .map_err(|err| ToolError::Shell(err.to_string()))?;
        let c = if let Some((launcher, argv)) = wrapped {
            let mut c = CommandBuilder::new(launcher);
            c.args(argv);
            c
        } else {
            let mut c = CommandBuilder::new("cmd.exe");
            c.args(args);
            c
        };
        (c, guard)
    };
    #[cfg(not(windows))]
    let (mut cmd, guard) = {
        let base_args = vec!["-c".to_string(), command.to_string()];
        let (prog, argv) = SandboxRunner::wrap_command_argv(policy, "sh", &base_args)
            .unwrap_or_else(|| ("sh".to_string(), base_args));
        let mut c = CommandBuilder::new(prog);
        for arg in argv {
            c.arg(arg);
        }
        (c, TempScriptGuard)
    };

    #[cfg(windows)]
    cmd.cwd(cmd_safe_path(cwd));
    #[cfg(not(windows))]
    cmd.cwd(cwd);
    cmd.env_clear();
    for (k, v) in SandboxRunner::build_env(policy, base_env) {
        cmd.env(k, v);
    }
    #[cfg(windows)]
    {
        // Prevent cmd.exe from searching the repository cwd for bare executables.
        cmd.env("NoDefaultCurrentDirectoryInExePath", "1");
    }
    Ok((cmd, guard))
}

#[derive(Default)]
struct ShellCapture {
    text: String,
    omitted: u64,
    head_len: usize,
}

impl ShellCapture {
    fn push(&mut self, chunk: &str) {
        self.text.push_str(chunk);
        if self.omitted == 0 {
            if self.text.len() <= MAX_SHELL_OUTPUT_BYTES {
                return;
            }
            self.head_len = MAX_SHELL_OUTPUT_BYTES / 2;
            while !self.text.is_char_boundary(self.head_len) {
                self.head_len -= 1;
            }
        }
        // Reserve space for the marker including a 20-digit byte count.
        let mut end = self.text.len() - MAX_SHELL_OUTPUT_BYTES / 2 + 48;
        if end <= self.head_len {
            return;
        }
        while !self.text.is_char_boundary(end) {
            end += 1;
        }
        self.text.drain(self.head_len..end);
        self.omitted += (end - self.head_len) as u64;
    }

    fn finish(mut self) -> String {
        if self.omitted > 0 {
            self.text.insert_str(
                self.head_len,
                &format!("\n[{} bytes omitted]\n", self.omitted),
            );
        }
        self.text
    }
}

#[test]
fn long_output_keeps_both_ends_and_counts_missing_bytes() {
    let mut output = ShellCapture::default();
    for chunk in ["START", &"界".repeat(150_000), "error: THE_END"] {
        output.push(chunk);
    }
    let output = output.finish();
    assert!(output.starts_with("START"));
    assert!(output.ends_with("error: THE_END"));
    assert!(output.len() <= MAX_SHELL_OUTPUT_BYTES);
    let omitted = 450_000 - output.matches('界').count() * 3;
    assert!(output.contains(&format!("[{omitted} bytes omitted]")));
}

#[test]
fn shell_env_strips_provider_credentials_and_matches_process_list() {
    assert_eq!(
        zeal_process::PROVIDER_CREDENTIAL_ENV_VARS,
        zeal_sandbox::PROVIDER_CREDENTIAL_ENV_VARS
    );
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let mut base_env: Vec<(std::ffi::OsString, std::ffi::OsString)> =
        zeal_process::PROVIDER_CREDENTIAL_ENV_VARS
            .iter()
            .map(|name| ((*name).into(), "synth-secret".into()))
            .collect();
    base_env.push(("ZEAL_CONTROL_TOKEN".into(), "synth-tok".into()));
    base_env.push(("SAFE_SHELL_VAR".into(), "keep".into()));

    let (cmd, _guard) =
        build_shell_command_with_env("echo ok", tmp.path(), &SandboxPolicy::off(), base_env)
            .expect("build shell command");
    for name in zeal_process::PROVIDER_CREDENTIAL_ENV_VARS {
        assert!(cmd.get_env(name).is_none(), "shell leaked {name}");
    }
    assert!(cmd.get_env("ZEAL_CONTROL_TOKEN").is_none());
    assert_eq!(
        cmd.get_env("SAFE_SHELL_VAR").and_then(|v| v.to_str()),
        Some("keep")
    );
}
