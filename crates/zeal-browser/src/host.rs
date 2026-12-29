//! Browser launch helper (`zeal browser-host`) and managed process spawning.
//!
//! The daemon never holds an inheritable CDP pipe handle. Instead, it spawns
//! `zeal browser-host <executable> <browser-args...>` via [`ManagedChild`] with
//! piped stdin/stdout. The helper passes only the two CDP pipe handles (plus
//! `NUL` / `/dev/null` for standard streams) to Chromium, closes its own copies,
//! waits for Chromium to exit, and returns Chromium's exit code.

use crate::BrowserError;
use crate::launch::{LaunchSpec, browser_args};
use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use tokio::process::{ChildStdin, ChildStdout, Command};
use zeal_process::{ManagedChild, apply_scrubbed_tool_env};

/// Hidden CLI subcommand name for the browser launch helper.
pub const HOST_SUBCOMMAND: &str = "browser-host";

/// Lifecycle callbacks for registering the helper process PID with the daemon's
/// child-process ancestry registry (D18).
pub struct ProcessCallbacks {
    pub on_spawn: Arc<dyn Fn(u32) + Send + Sync>,
    pub on_exit: Arc<dyn Fn(u32) + Send + Sync>,
}

/// Handle to a running browser helper process tree.
pub struct BrowserProcess {
    managed: ManagedChild,
    pid: Option<u32>,
    on_exit: Arc<dyn Fn(u32) + Send + Sync>,
}

impl BrowserProcess {
    fn notify_exit(&mut self) {
        if let Some(pid) = self.pid.take() {
            (self.on_exit)(pid);
        }
    }

    /// Waits for the helper (and thus the browser) to exit.
    pub async fn wait(&mut self) {
        let _ = self.managed.wait().await;
        self.notify_exit();
    }

    /// Immediately terminates the helper and all descendant browser processes.
    pub fn kill_tree(&mut self) {
        self.managed.kill_tree();
        self.notify_exit();
    }
}

impl Drop for BrowserProcess {
    fn drop(&mut self) {
        self.managed.kill_tree();
        self.notify_exit();
    }
}

/// Spawns `host_exe browser-host <spec.executable> <browser_args(spec)...>` inside
/// a [`ManagedChild`] with scrubbed environment variables and piped stdio.
pub fn spawn_browser(
    host_exe: &Path,
    spec: &LaunchSpec,
    callbacks: &ProcessCallbacks,
) -> Result<(BrowserProcess, ChildStdin, ChildStdout), BrowserError> {
    let mut cmd = Command::new(host_exe);
    cmd.arg(HOST_SUBCOMMAND)
        .arg(&spec.executable)
        .args(browser_args(spec))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    apply_scrubbed_tool_env(&mut cmd);

    let mut managed =
        ManagedChild::spawn(&mut cmd).map_err(|err| BrowserError::Launch(err.to_string()))?;
    let pid = managed.id();
    if let Some(pid) = pid {
        (callbacks.on_spawn)(pid);
    }

    let stdin = managed
        .child_mut()
        .stdin
        .take()
        .ok_or_else(|| BrowserError::Launch("helper stdin pipe unavailable".to_string()))?;
    let stdout = managed
        .child_mut()
        .stdout
        .take()
        .ok_or_else(|| BrowserError::Launch("helper stdout pipe unavailable".to_string()))?;

    let process = BrowserProcess {
        managed,
        pid,
        on_exit: Arc::clone(&callbacks.on_exit),
    };
    Ok((process, stdin, stdout))
}

/// Entrypoint for `zeal browser-host <executable> <browser-args...>`.
///
/// Runs before configuration loading and tracing initialization. Writes nothing
/// to stdout (stdout is the CDP pipe from the browser).
pub fn run_host(args: impl Iterator<Item = OsString>) -> i32 {
    let mut iter = args;
    let Some(executable) = iter.next() else {
        return 2;
    };
    if executable.is_empty() {
        return 2;
    }
    let browser_args: Vec<OsString> = iter.collect();

    #[cfg(windows)]
    {
        run_host_windows(&executable, &browser_args)
    }
    #[cfg(unix)]
    {
        run_host_unix(&executable, &browser_args)
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = (executable, browser_args);
        1
    }
}

/// Quotes a single argument according to Windows `CommandLineToArgvW` rules.
fn quote_windows_arg(arg: &OsStr) -> String {
    let s = arg.to_string_lossy();
    let needs_quotes = s.is_empty() || s.chars().any(|c| c == ' ' || c == '\t' || c == '"');
    if !needs_quotes {
        return s.into_owned();
    }
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in s.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                for _ in 0..(backslashes * 2 + 1) {
                    out.push('\\');
                }
                out.push('"');
                backslashes = 0;
            }
            _ => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push(ch);
            }
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

/// Builds a NUL-terminated UTF-16 Windows command line for `CreateProcessW`.
#[cfg_attr(not(windows), allow(dead_code))]
fn build_windows_command_line(executable: &OsStr, args: &[OsString]) -> Vec<u16> {
    let mut parts = Vec::with_capacity(args.len() + 1);
    parts.push(quote_windows_arg(executable));
    for arg in args {
        parts.push(quote_windows_arg(arg));
    }
    let joined = parts.join(" ");
    let mut wide: Vec<u16> = joined.encode_utf16().collect();
    wide.push(0);
    wide
}

#[cfg(windows)]
fn run_host_windows(executable: &OsStr, args: &[OsString]) -> i32 {
    use std::mem::size_of;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::{
        CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, GENERIC_READ, GENERIC_WRITE, HANDLE,
        INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::Console::{GetStdHandle, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};
    use windows_sys::Win32::System::Threading::{
        CREATE_NO_WINDOW, CreateProcessW, DeleteProcThreadAttributeList,
        EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess, GetExitCodeProcess, INFINITE,
        InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
        PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROCESS_INFORMATION, STARTF_USESTDHANDLES,
        STARTUPINFOEXW, UpdateProcThreadAttribute, WaitForSingleObject,
    };

    struct OwnedHandle(HANDLE);
    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                // SAFETY: `self.0` is an owned Win32 kernel handle.
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    // SAFETY: `GetCurrentProcess` returns a pseudo-handle that does not need closing.
    let current_proc = unsafe { GetCurrentProcess() };
    // SAFETY: `GetStdHandle` queries standard handles for this process.
    let orig_stdin = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
    // SAFETY: `GetStdHandle` queries standard handles for this process.
    let orig_stdout = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
    if orig_stdin.is_null()
        || orig_stdin == INVALID_HANDLE_VALUE
        || orig_stdout.is_null()
        || orig_stdout == INVALID_HANDLE_VALUE
    {
        return 1;
    }

    let dup_inheritable = |src: HANDLE| -> Option<OwnedHandle> {
        let mut dst: HANDLE = null_mut();
        // SAFETY: Duplicating a valid handle within the current process with `bInheritHandle = 1`.
        let ok = unsafe {
            DuplicateHandle(
                current_proc,
                src,
                current_proc,
                &mut dst,
                0,
                1,
                DUPLICATE_SAME_ACCESS,
            )
        };
        if ok == 0 || dst.is_null() || dst == INVALID_HANDLE_VALUE {
            None
        } else {
            Some(OwnedHandle(dst))
        }
    };

    let Some(read_pipe) = dup_inheritable(orig_stdin) else {
        return 1;
    };
    let Some(write_pipe) = dup_inheritable(orig_stdout) else {
        return 1;
    };

    let nul_path: Vec<u16> = OsStr::new(r"\\.\NUL")
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let sa = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: null_mut(),
        bInheritHandle: 1,
    };
    // SAFETY: Opening the `NUL` device with valid UTF-16 path and `SECURITY_ATTRIBUTES`.
    let nul_raw = unsafe {
        CreateFileW(
            nul_path.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            &sa,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            null_mut(),
        )
    };
    if nul_raw.is_null() || nul_raw == INVALID_HANDLE_VALUE {
        return 1;
    }
    let nul_handle = OwnedHandle(nul_raw);

    let mut full_args = Vec::with_capacity(args.len() + 1);
    full_args.extend(args.iter().cloned());
    full_args.push(OsString::from(format!(
        "--remote-debugging-io-pipes={},{}",
        read_pipe.0 as usize, write_pipe.0 as usize
    )));

    let app_name: Vec<u16> = executable.encode_wide().chain(std::iter::once(0)).collect();
    let mut cmd_line = build_windows_command_line(executable, &full_args);

    let mut attr_size: usize = 0;
    // SAFETY: Querying required buffer size for a 1-entry attribute list.
    unsafe {
        InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut attr_size);
    }
    if attr_size == 0 {
        return 1;
    }
    let mut attr_buf = vec![0u64; attr_size.div_ceil(size_of::<u64>())];
    let attr_list: LPPROC_THREAD_ATTRIBUTE_LIST = attr_buf.as_mut_ptr().cast();
    // SAFETY: `attr_buf` is properly aligned and sized to `attr_size` bytes.
    if unsafe { InitializeProcThreadAttributeList(attr_list, 1, 0, &mut attr_size) } == 0 {
        return 1;
    }

    struct AttrListGuard(LPPROC_THREAD_ATTRIBUTE_LIST);
    impl Drop for AttrListGuard {
        fn drop(&mut self) {
            // SAFETY: `self.0` was initialized by `InitializeProcThreadAttributeList`.
            unsafe {
                DeleteProcThreadAttributeList(self.0);
            }
        }
    }
    let _attr_guard = AttrListGuard(attr_list);

    let mut handle_list: [HANDLE; 3] = [read_pipe.0, write_pipe.0, nul_handle.0];
    // SAFETY: `handle_list` stays alive until `CreateProcessW` returns, and all handles are inheritable.
    let updated = unsafe {
        UpdateProcThreadAttribute(
            attr_list,
            0,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
            handle_list.as_mut_ptr().cast(),
            size_of::<[HANDLE; 3]>(),
            null_mut(),
            null_mut(),
        )
    };
    if updated == 0 {
        return 1;
    }

    // SAFETY: `STARTUPINFOEXW` is a plain C struct safe to zero-initialize.
    let mut startup: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
    startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    startup.StartupInfo.hStdInput = nul_handle.0;
    startup.StartupInfo.hStdOutput = nul_handle.0;
    startup.StartupInfo.hStdError = nul_handle.0;
    startup.lpAttributeList = attr_list;

    // SAFETY: `PROCESS_INFORMATION` is a plain C struct safe to zero-initialize.
    let mut proc_info: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: All pointers are valid NUL-terminated UTF-16 or initialized Win32 structs;
    // `handle_list` and `attr_list` remain live for the duration of the call.
    let created = unsafe {
        CreateProcessW(
            app_name.as_ptr(),
            cmd_line.as_mut_ptr(),
            null(),
            null(),
            1,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_NO_WINDOW,
            null(),
            null(),
            &startup.StartupInfo,
            &mut proc_info,
        )
    };
    if created == 0 {
        return 1;
    }

    // Close our copies of the inherited handles and original pipe ends immediately so
    // the browser is the sole holder of the child-side pipes.
    drop(read_pipe);
    drop(write_pipe);
    drop(nul_handle);
    // SAFETY: `orig_stdin` and `orig_stdout` are our process's pipe handles; we no longer use them.
    unsafe {
        CloseHandle(orig_stdin);
        CloseHandle(orig_stdout);
    }

    let child_proc = OwnedHandle(proc_info.hProcess);
    let _child_thread = OwnedHandle(proc_info.hThread);

    // SAFETY: `child_proc.0` is a valid process handle from `CreateProcessW`.
    unsafe {
        WaitForSingleObject(child_proc.0, INFINITE);
    }
    let mut exit_code: u32 = 1;
    // SAFETY: `child_proc.0` is a valid process handle from `CreateProcessW`.
    unsafe {
        GetExitCodeProcess(child_proc.0, &mut exit_code);
    }
    i32::try_from(exit_code).unwrap_or(1)
}

#[cfg(unix)]
fn run_host_unix(executable: &OsStr, args: &[OsString]) -> i32 {
    use std::os::unix::process::{CommandExt, ExitStatusExt};

    struct OwnedFd(libc::c_int);
    impl Drop for OwnedFd {
        fn drop(&mut self) {
            if self.0 >= 0 {
                // SAFETY: `self.0` is an owned file descriptor.
                unsafe {
                    libc::close(self.0);
                }
            }
        }
    }

    // Duplicate stdin (0) and stdout (1) to fds >= 5 with CLOEXEC so they survive
    // `Stdio::null()` redirection of 0/1/2 before `pre_exec`.
    // SAFETY: `fcntl(F_DUPFD_CLOEXEC)` duplicates valid standard fds without pointers.
    let saved_in = unsafe { libc::fcntl(0, libc::F_DUPFD_CLOEXEC, 5) };
    if saved_in < 0 {
        return 1;
    }
    let saved_in = OwnedFd(saved_in);
    // SAFETY: `fcntl(F_DUPFD_CLOEXEC)` duplicates valid standard fds without pointers.
    let saved_out = unsafe { libc::fcntl(1, libc::F_DUPFD_CLOEXEC, 5) };
    if saved_out < 0 {
        return 1;
    }
    let saved_out = OwnedFd(saved_out);

    let in_fd = saved_in.0;
    let out_fd = saved_out.0;

    let mut cmd = std::process::Command::new(executable);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    // SAFETY: Only async-signal-safe `dup2` is called in `pre_exec`; `dup2` clears
    // `FD_CLOEXEC` on fds 3 and 4, while `saved_in` and `saved_out` retain `FD_CLOEXEC`.
    unsafe {
        cmd.pre_exec(move || {
            if libc::dup2(in_fd, 3) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::dup2(out_fd, 4) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }

    let Ok(mut child) = cmd.spawn() else {
        return 1;
    };

    // Close our own pipe ends so the browser is the sole holder.
    drop(saved_in);
    drop(saved_out);
    // SAFETY: Closing our original stdin/stdout pipe fds; we write nothing further to them.
    unsafe {
        libc::close(0);
        libc::close(1);
    }

    match child.wait() {
        Ok(status) => status
            .code()
            .or_else(|| status.signal().map(|s| 128 + s))
            .unwrap_or(1),
        Err(_) => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_command_line_quoting_handles_spaces_and_quotes() {
        let wide = build_windows_command_line(
            OsStr::new(r"C:\Program Files\Chrome\chrome.exe"),
            &[
                OsString::from("--remote-debugging-pipe"),
                OsString::from(r"--user-data-dir=C:\My Profile\dir\"),
                OsString::from(r#"a"b"#),
            ],
        );
        assert_eq!(wide.last(), Some(&0));
        let rendered = String::from_utf16_lossy(&wide[..wide.len() - 1]);
        assert_eq!(
            rendered,
            r#""C:\Program Files\Chrome\chrome.exe" --remote-debugging-pipe "--user-data-dir=C:\My Profile\dir\\" "a\"b""#
        );
    }
}
