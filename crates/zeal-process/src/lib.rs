//! Subprocess environment scrubbing and process-tree lifetime management.

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use tokio::process::{Child, Command};

/// Known provider API credential environment variable names excluded from
/// ordinary tool, shell, terminal, hook, LSP, and browser subprocesses by default.
pub const PROVIDER_CREDENTIAL_ENV_VARS: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "OPENAI_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "GOOGLE_GENAI_API_KEY",
    "OPENROUTER_API_KEY",
    "AZURE_OPENAI_API_KEY",
    "XAI_API_KEY",
    "MISTRAL_API_KEY",
    "DEEPSEEK_API_KEY",
    "GROQ_API_KEY",
];

/// Returns `true` if `name` matches a known provider credential environment
/// variable in [`PROVIDER_CREDENTIAL_ENV_VARS`] (ASCII case-insensitively).
/// Handles non-Unicode names safely without panicking.
#[must_use]
pub fn is_provider_credential_env_name(name: &OsStr) -> bool {
    let upper = name.to_string_lossy().to_ascii_uppercase();
    PROVIDER_CREDENTIAL_ENV_VARS.contains(&upper.as_str())
}

/// Removes every `ZEAL_*` control environment variable (case-insensitively) so
/// external CLI subprocesses cannot discover daemon tokens or override state paths.
#[must_use]
pub fn scrubbed_child_env<K: AsRef<OsStr>, V>(vars: Vec<(K, V)>) -> Vec<(K, V)> {
    vars.into_iter()
        .filter(|(k, _)| {
            let name = k.as_ref().to_string_lossy().to_ascii_uppercase();
            !name.starts_with("ZEAL_")
        })
        .collect()
}

/// Removes every `ZEAL_*` control variable and every known provider credential
/// variable in [`PROVIDER_CREDENTIAL_ENV_VARS`] (ASCII case-insensitively),
/// except credential names listed in `allowed_credentials` (also matched
/// ASCII case-insensitively). Preserves non-Unicode keys and values intact.
#[must_use]
pub fn scrubbed_child_env_allowing<K: AsRef<OsStr>, V>(
    vars: Vec<(K, V)>,
    allowed_credentials: &[&str],
) -> Vec<(K, V)> {
    vars.into_iter()
        .filter(|(k, _)| {
            let upper = k.as_ref().to_string_lossy().to_ascii_uppercase();
            if upper.starts_with("ZEAL_") {
                return false;
            }
            if PROVIDER_CREDENTIAL_ENV_VARS.contains(&upper.as_str()) {
                return allowed_credentials
                    .iter()
                    .any(|allowed| allowed.eq_ignore_ascii_case(&upper));
            }
            true
        })
        .collect()
}

/// Removes every `ZEAL_*` control variable and every known provider credential
/// variable in [`PROVIDER_CREDENTIAL_ENV_VARS`] (ASCII case-insensitively).
#[must_use]
pub fn scrubbed_tool_env<K: AsRef<OsStr>, V>(vars: Vec<(K, V)>) -> Vec<(K, V)> {
    scrubbed_child_env_allowing(vars, &[])
}

/// Applies [`scrubbed_child_env`] to a `tokio::process::Command` using the current
/// process environment.
///
/// `.cmd` and `.bat` programs also get `NoDefaultCurrentDirectoryInExePath`.
/// Without it, `cmd.exe` looks up the programs such a file calls, like `node` in
/// npm's files, in the current directory first, which is the user's repository.
pub fn apply_scrubbed_env(cmd: &mut Command) {
    apply_env(cmd, std::env::vars_os().collect());
}

/// Applies [`scrubbed_tool_env`] to a `tokio::process::Command` using the current
/// process environment, stripping both `ZEAL_*` control variables and known
/// provider API credentials.
///
/// `.cmd` and `.bat` programs also get `NoDefaultCurrentDirectoryInExePath`.
pub fn apply_scrubbed_tool_env(cmd: &mut Command) {
    apply_tool_env(cmd, std::env::vars_os().collect());
}

fn apply_env(cmd: &mut Command, vars: Vec<(OsString, OsString)>) {
    cmd.env_clear();
    cmd.envs(scrubbed_child_env(vars));
    set_windows_batch_cwd_guard(cmd);
}

fn apply_tool_env(cmd: &mut Command, vars: Vec<(OsString, OsString)>) {
    cmd.env_clear();
    cmd.envs(scrubbed_tool_env(vars));
    set_windows_batch_cwd_guard(cmd);
}

/// Prevents `cmd.exe` from resolving relative executables (like `node`) in the
/// current working directory when running `.cmd` or `.bat` shims on Windows.
pub fn set_windows_batch_cwd_guard(cmd: &mut Command) {
    let is_batch_file = std::path::Path::new(cmd.as_std().get_program())
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"));
    if cfg!(windows) && is_batch_file {
        cmd.env("NoDefaultCurrentDirectoryInExePath", "1");
    }
}

/// Kills every process in the session that the process `leader` started with `setsid`,
/// whatever process group it is in. Processes that started their own session are not found.
#[cfg(unix)]
pub fn kill_session(leader: u32) {
    /// A process can start another one between listing and killing.
    const MAX_ROUNDS: usize = 8;

    let Ok(session) = libc::pid_t::try_from(leader) else {
        return;
    };
    if session <= 1 {
        return;
    }
    let mut killed = std::collections::HashSet::new();
    for _ in 0..MAX_ROUNDS {
        let mut found_new = false;
        for pid in process_ids() {
            // SAFETY: these calls take no pointers. `getsid` fails for processes that ended.
            unsafe {
                if libc::getsid(pid) == session {
                    libc::kill(pid, libc::SIGKILL);
                    found_new |= killed.insert(pid);
                }
            }
        }
        if !found_new {
            return;
        }
    }
}

#[cfg(target_os = "macos")]
fn process_ids() -> Vec<libc::pid_t> {
    // SAFETY: without a buffer the call only returns how many processes there are.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    let Ok(count) = usize::try_from(count) else {
        return Vec::new();
    };
    // Room for processes that start in the meantime.
    let mut pids = vec![0; count + 64];
    let Ok(size) = libc::c_int::try_from(std::mem::size_of_val(pids.as_slice())) else {
        return Vec::new();
    };
    // SAFETY: `pids` is a writable buffer of `size` bytes.
    let written = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), size) };
    pids.truncate(usize::try_from(written).unwrap_or(0));
    pids.retain(|&pid| pid > 0);
    pids
}

#[cfg(all(unix, not(target_os = "macos")))]
fn process_ids() -> Vec<libc::pid_t> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
        .collect()
}

/// Finds the program to start for a CLI configured as `binary`.
///
/// On Windows, npm installs CLIs as `.cmd` files, but starting a bare name only
/// finds `.exe` files. A bare name without an extension is therefore looked up as
/// `.exe`, `.cmd`, or `.bat` on `PATH`. Relative `PATH` entries and directories
/// inside the workspace are skipped, so a repository cannot supply the program.
/// If nothing is found this is an error, because the system's own search would
/// include the skipped directories. Paths, and every name on other systems, are
/// returned unchanged.
pub fn resolve_cli(binary: &Path, workspace_root: &Path) -> io::Result<PathBuf> {
    #[cfg(windows)]
    use resolve_cli_in as resolve;
    #[cfg(not(windows))]
    use resolve_cli_unix as resolve;
    or_fallback(
        resolve(binary, workspace_root, std::env::var_os("PATH").as_deref()),
        fallback_dirs,
        |dirs| resolve(binary, workspace_root, Some(dirs)),
    )
}

/// Looks in [`fallback_dirs`] when the process `PATH` has no match, so that a CLI
/// installed after Zeal started is found. An existing match never changes.
// shortcut: child processes keep the daemon's `PATH`, so an npm shim cannot find a
// Node.js that was installed after Zeal started.
fn or_fallback(
    found: io::Result<PathBuf>,
    fallback: impl FnOnce() -> Vec<PathBuf>,
    search: impl FnOnce(&OsStr) -> io::Result<PathBuf>,
) -> io::Result<PathBuf> {
    match found {
        Err(err) if err.kind() == io::ErrorKind::NotFound => std::env::join_paths(fallback())
            .ok()
            .and_then(|dirs| search(&dirs).ok())
            .ok_or(err),
        other => other,
    }
}

/// Where installers put programs, beyond the `PATH` this process started with.
#[cfg(windows)]
fn fallback_dirs() -> Vec<PathBuf> {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    let mut dirs: Vec<PathBuf> = [
        // The order of a new terminal: the machine's folders come first.
        (
            HKEY_LOCAL_MACHINE,
            r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment",
        ),
        (HKEY_CURRENT_USER, "Environment"),
    ]
    .into_iter()
    .filter_map(|(root, key)| registry_path(root, key))
    .flat_map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
    .collect();
    if let Some(home) = std::env::var_os("USERPROFILE") {
        dirs.push(PathBuf::from(home).join(r".local\bin"));
    }
    dirs
}

#[cfg(not(windows))]
fn fallback_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("HOME")
        .map(|home| PathBuf::from(home).join(".local/bin"))
        .into_iter()
        .collect();
    dirs.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
    dirs
}

/// The `Path` value of a registry environment key, with its variables expanded.
#[cfg(windows)]
fn registry_path(root: windows_sys::Win32::System::Registry::HKEY, key: &str) -> Option<OsString> {
    use std::os::windows::ffi::OsStringExt as _;
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{RRF_RT_REG_SZ, RegGetValueW};

    let wide = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (key, value) = (wide(key), wide("Path"));
    // The longest value an environment variable can have.
    let mut buffer = vec![0_u16; 32 * 1024];
    let mut bytes = u32::try_from(buffer.len() * 2).ok()?;
    // SAFETY: both names end in NUL and `bytes` is the size of `buffer`.
    let status = unsafe {
        RegGetValueW(
            root,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &raw mut bytes,
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }
    buffer.truncate(usize::try_from(bytes / 2).ok()?);
    while buffer.last() == Some(&0) {
        buffer.pop();
    }
    Some(OsString::from_wide(&buffer))
}

#[cfg(not(windows))]
fn resolve_cli_unix(
    binary: &Path,
    workspace_root: &Path,
    path_var: Option<&std::ffi::OsStr>,
) -> io::Result<PathBuf> {
    if binary.components().count() != 1 {
        return Ok(binary.to_path_buf());
    }
    let workspace = std::fs::canonicalize(workspace_root).ok();
    std::env::split_paths(path_var.unwrap_or_default())
        .filter(|dir| dir.is_absolute())
        .filter(|dir| match (&workspace, std::fs::canonicalize(dir)) {
            (Some(workspace), Ok(real)) => !real.starts_with(workspace),
            (None, Ok(_)) => true,
            (_, Err(_)) => false,
        })
        .map(|dir| dir.join(binary))
        .find(|candidate| candidate.is_file())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "program not found on PATH outside the workspace",
            )
        })
}

/// Finds the program for `binary`, never inside `workspace_root`, on every platform.
/// Bare name: absolute `PATH` entries only. Absolute path: used as it is. Relative path: error.
/// On Windows a bare name without an extension is tried as .exe, .cmd, .bat.
pub fn resolve_outside_workspace(binary: &Path, workspace_root: &Path) -> io::Result<PathBuf> {
    resolve_outside_workspace_in(binary, workspace_root, std::env::var_os("PATH").as_deref())
}

fn resolve_outside_workspace_in(
    binary: &Path,
    workspace_root: &Path,
    path_var: Option<&std::ffi::OsStr>,
) -> io::Result<PathBuf> {
    let workspace = std::fs::canonicalize(workspace_root)?;
    resolve_outside_canonical(binary, &[workspace], path_var)
}

/// The process `PATH` without relative entries and folders inside `workspace_roots`,
/// for a child that looks up programs itself, like `node` in npm's files.
#[must_use]
pub fn search_path_outside_workspaces(workspace_roots: &[PathBuf]) -> OsString {
    search_path_outside_workspaces_in(
        workspace_roots,
        &std::env::var_os("PATH").unwrap_or_default(),
    )
}

fn search_path_outside_workspaces_in(workspace_roots: &[PathBuf], path_var: &OsStr) -> OsString {
    let workspaces: Vec<PathBuf> = workspace_roots
        .iter()
        .filter_map(|root| std::fs::canonicalize(root).ok())
        .collect();
    let dirs = std::env::split_paths(path_var).filter(|dir| {
        dir.is_absolute()
            && std::fs::canonicalize(dir)
                .is_ok_and(|real| !workspaces.iter().any(|ws| real.starts_with(ws)))
    });
    std::env::join_paths(dirs).unwrap_or_default()
}

/// Like [`resolve_outside_workspace`], but skips every one of `workspace_roots`.
/// A root that no longer exists holds no programs and is ignored.
pub fn resolve_outside_workspaces(
    binary: &Path,
    workspace_roots: &[PathBuf],
) -> io::Result<PathBuf> {
    let search =
        |path: Option<&OsStr>| resolve_outside_workspaces_in(binary, workspace_roots, path);
    or_fallback(
        search(std::env::var_os("PATH").as_deref()),
        fallback_dirs,
        |dirs| search(Some(dirs)),
    )
}

fn resolve_outside_workspaces_in(
    binary: &Path,
    workspace_roots: &[PathBuf],
    path_var: Option<&std::ffi::OsStr>,
) -> io::Result<PathBuf> {
    let mut workspaces = Vec::with_capacity(workspace_roots.len());
    for root in workspace_roots {
        match std::fs::canonicalize(root) {
            Ok(real) => workspaces.push(real),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
    }
    resolve_outside_canonical(binary, &workspaces, path_var)
}

fn resolve_outside_canonical(
    binary: &Path,
    workspaces: &[PathBuf],
    path_var: Option<&std::ffi::OsStr>,
) -> io::Result<PathBuf> {
    if is_bare_name(binary) {
        return search_path_outside_workspace(binary, workspaces, path_var);
    }
    if binary.is_absolute() {
        if !binary.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "program path is not a file",
            ));
        }
        if workspaces.iter().any(|ws| resolves_into(binary, ws)) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "program resolves inside the workspace",
            ));
        }
        return Ok(binary.to_path_buf());
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        "relative program path is not allowed",
    ))
}

#[cfg(windows)]
fn resolve_cli_in(
    binary: &Path,
    workspace_root: &Path,
    path_var: Option<&std::ffi::OsStr>,
) -> io::Result<PathBuf> {
    if binary.components().count() != 1 {
        return Ok(binary.to_path_buf());
    }
    let workspace: Vec<_> = std::fs::canonicalize(workspace_root).into_iter().collect();
    search_path_outside_workspace(binary, &workspace, path_var)
}

/// Whether the real location of `file` is below the canonical `workspace`.
/// Store app aliases on Windows run but have no canonical path; for them the
/// directory decides.
fn resolves_into(file: &Path, workspace: &Path) -> bool {
    std::fs::canonicalize(file)
        .or_else(|err| file.parent().map_or(Err(err), std::fs::canonicalize))
        .map_or(true, |real| real.starts_with(workspace))
}

fn is_bare_name(path: &Path) -> bool {
    let mut components = path.components();
    matches!(components.next(), Some(std::path::Component::Normal(_)))
        && components.next().is_none()
}

fn search_path_outside_workspace(
    binary: &Path,
    workspaces: &[PathBuf],
    path_var: Option<&std::ffi::OsStr>,
) -> io::Result<PathBuf> {
    #[cfg(windows)]
    let names: Vec<PathBuf> = if binary.extension().is_some() {
        vec![binary.to_path_buf()]
    } else {
        ["exe", "cmd", "bat"]
            .map(|ext| binary.with_extension(ext))
            .to_vec()
    };
    #[cfg(not(windows))]
    let names: Vec<PathBuf> = vec![binary.to_path_buf()];

    for dir in std::env::split_paths(path_var.unwrap_or_default()) {
        if !dir.is_absolute() {
            continue;
        }
        let Ok(real_dir) = std::fs::canonicalize(&dir) else {
            continue;
        };
        if workspaces.iter().any(|ws| real_dir.starts_with(ws)) {
            continue;
        }
        for name in &names {
            let candidate = dir.join(name);
            if !candidate.is_file() {
                continue;
            }
            if workspaces.iter().any(|ws| resolves_into(&candidate, ws)) {
                continue;
            }
            return Ok(candidate);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "program not found on PATH outside the workspace",
    ))
}

/// RAII wrapper around a spawned [`Child`] that guarantees the entire child
/// process tree is terminated when dropped.
pub struct ManagedChild {
    child: Child,
    /// Process group to kill. Kept because the PID is gone once the root is reaped,
    /// while its descendants may still run.
    #[cfg(unix)]
    pgid: Option<i32>,
    #[cfg(windows)]
    job: Option<JobObjectGuard>,
}

impl ManagedChild {
    /// Spawns `cmd` inside a dedicated Windows Job Object (with
    /// `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`) on Windows or a dedicated process
    /// group on Unix. Replaces the creation flags of `cmd` on Windows.
    pub fn spawn(cmd: &mut Command) -> io::Result<Self> {
        #[cfg(unix)]
        {
            cmd.process_group(0);
        }
        // Suspended, so that it starts nothing before it is in its job. Without a window,
        // because the daemon has no console that the process could use.
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, CREATE_SUSPENDED};
            cmd.creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED);
        }

        #[cfg_attr(not(windows), allow(unused_mut))]
        let mut child = cmd.spawn()?;

        #[cfg(windows)]
        let job = match attach_kill_on_close_job(&child).and_then(|guard| {
            resume_process(child.id().unwrap_or_default())?;
            Ok(guard)
        }) {
            Ok(guard) => Some(guard),
            Err(err) => {
                let _ = child.start_kill();
                return Err(err);
            }
        };

        Ok(Self {
            #[cfg(unix)]
            pgid: child.id().and_then(|pid| i32::try_from(pid).ok()),
            child,
            #[cfg(windows)]
            job,
        })
    }

    /// Returns the OS process ID of the root child process, if still available.
    #[must_use]
    pub fn id(&self) -> Option<u32> {
        self.child.id()
    }

    /// Returns a mutable reference to the inner [`Child`] (e.g., to take stdio pipes).
    pub fn child_mut(&mut self) -> &mut Child {
        &mut self.child
    }

    /// Terminates the entire child process tree immediately.
    pub fn kill_tree(&mut self) {
        #[cfg(windows)]
        {
            if let Some(job) = self.job.take() {
                drop(job);
            }
            let _ = self.child.start_kill();
        }
        #[cfg(unix)]
        {
            if let Some(pgid) = self.pgid.take().filter(|pgid| *pgid > 0) {
                // SAFETY: sending SIGKILL to the negative process group created via `process_group(0)`.
                unsafe {
                    libc::kill(-pgid, libc::SIGKILL);
                }
            }
            let _ = self.child.start_kill();
        }
    }

    /// Ends the login CLI but leaves programs it opened, such as a browser, running.
    pub fn stop_cli_only(mut self, cli_names: &[&str]) {
        #[cfg(windows)]
        {
            let job = self.job.take();
            if let Some(root_pid) = self.child.id() {
                terminate_cli_descendants(root_pid, cli_names);
            }
            let _ = self.child.start_kill();
            if let Some(job) = job {
                clear_kill_on_close_job(&job);
                drop(job);
            }
        }
        #[cfg(unix)]
        {
            let _ = cli_names;
            self.pgid = None;
            let _ = self.child.start_kill();
        }
    }

    /// Waits for the root child process to exit.
    pub async fn wait(&mut self) -> io::Result<std::process::ExitStatus> {
        self.child.wait().await
    }
}

impl Drop for ManagedChild {
    fn drop(&mut self) {
        self.kill_tree();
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
            // SAFETY: `self.0` is an owned Job Object handle returned by `CreateJobObjectW`.
            unsafe {
                windows_sys::Win32::Foundation::CloseHandle(self.0);
            }
        }
    }
}

#[cfg(windows)]
fn attach_kill_on_close_job(child: &Child) -> io::Result<JobObjectGuard> {
    use std::mem::size_of;
    use std::ptr::null;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };

    let Some(raw_proc) = child.raw_handle() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "spawned child process has no raw Windows handle",
        ));
    };

    // SAFETY: Creating an anonymous job object with default security attributes.
    let job = unsafe { CreateJobObjectW(null(), null()) };
    if job.is_null() {
        return Err(io::Error::last_os_error());
    }
    let guard = JobObjectGuard(job);

    let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION {
        BasicLimitInformation: unsafe { std::mem::zeroed() },
        IoInfo: unsafe { std::mem::zeroed() },
        ProcessMemoryLimit: 0,
        JobMemoryLimit: 0,
        PeakProcessMemoryUsed: 0,
        PeakJobMemoryUsed: 0,
    };
    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

    let info_len =
        u32::try_from(size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>()).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "JOBOBJECT_EXTENDED_LIMIT_INFORMATION size overflow",
            )
        })?;

    // SAFETY: `guard.0` is a valid job handle and `info` is properly initialized and sized.
    let set_ok = unsafe {
        SetInformationJobObject(
            guard.0,
            JobObjectExtendedLimitInformation,
            (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            info_len,
        )
    };
    if set_ok == 0 {
        return Err(io::Error::last_os_error());
    }

    // SAFETY: `guard.0` is a valid job handle and `raw_proc` is the live handle owned by `child`.
    let assign_ok = unsafe { AssignProcessToJobObject(guard.0, raw_proc.cast()) };
    if assign_ok == 0 {
        return Err(io::Error::last_os_error());
    }

    Ok(guard)
}

#[cfg(windows)]
fn clear_kill_on_close_job(guard: &JobObjectGuard) {
    use std::mem::size_of;
    use windows_sys::Win32::System::JobObjects::{
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };

    let info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION {
        // SAFETY: plain C data structure zero-initialized with LimitFlags = 0.
        BasicLimitInformation: unsafe { std::mem::zeroed() },
        // SAFETY: plain C data structure zero-initialized.
        IoInfo: unsafe { std::mem::zeroed() },
        ProcessMemoryLimit: 0,
        JobMemoryLimit: 0,
        PeakProcessMemoryUsed: 0,
        PeakJobMemoryUsed: 0,
    };
    let Ok(info_len) = u32::try_from(size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>()) else {
        return;
    };
    // SAFETY: `guard.0` is a live job handle and `info` is validly initialized.
    unsafe {
        let _ = SetInformationJobObject(
            guard.0,
            JobObjectExtendedLimitInformation,
            (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            info_len,
        );
    }
}

#[cfg(windows)]
fn process_creation_time(pid: u32) -> Option<u64> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    // SAFETY: takes no pointers.
    let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if raw.is_null() {
        return None;
    }
    // SAFETY: owned handle returned by `OpenProcess`.
    let handle = unsafe { OwnedHandle::from_raw_handle(raw.cast()) };
    let mut creation = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut exit = creation;
    let mut kernel = creation;
    let mut user = creation;
    // SAFETY: `handle` is open and all out-pointers are valid.
    let ok = unsafe {
        GetProcessTimes(
            handle.as_raw_handle().cast(),
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    };
    if ok == 0 {
        return None;
    }
    Some((u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime))
}

#[cfg(windows)]
fn terminate_cli_descendants(root_pid: u32, cli_names: &[&str]) {
    use std::collections::{HashSet, VecDeque};
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};

    // SAFETY: takes no pointers.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return;
    }
    // SAFETY: owned snapshot handle.
    let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot.cast()) };
    // SAFETY: plain C struct; `dwSize` is set immediately below.
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;

    let mut processes = Vec::new();
    // SAFETY: valid snapshot handle and sized entry.
    let mut more = unsafe { Process32FirstW(snapshot.as_raw_handle().cast(), &mut entry) } != 0;
    while more {
        let end = entry
            .szExeFile
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(entry.szExeFile.len());
        let name = String::from_utf16_lossy(&entry.szExeFile[..end]);
        processes.push((entry.th32ProcessID, entry.th32ParentProcessID, name));
        // SAFETY: valid snapshot handle and sized entry.
        more = unsafe { Process32NextW(snapshot.as_raw_handle().cast(), &mut entry) } != 0;
    }

    let mut visited = HashSet::new();
    visited.insert(root_pid);
    let mut queue = VecDeque::new();
    queue.push_back((root_pid, process_creation_time(root_pid)));
    let mut to_kill = vec![root_pid];

    while let Some((parent_pid, parent_ctime)) = queue.pop_front() {
        for (pid, ppid, exe_name) in &processes {
            if *ppid != parent_pid || visited.contains(pid) {
                continue;
            }
            if !cli_names
                .iter()
                .any(|allowed| exe_name.eq_ignore_ascii_case(allowed))
            {
                continue;
            }
            let child_ctime = process_creation_time(*pid);
            if let (Some(p_ct), Some(c_ct)) = (parent_ctime, child_ctime)
                && c_ct < p_ct
            {
                continue;
            }
            visited.insert(*pid);
            to_kill.push(*pid);
            queue.push_back((*pid, child_ctime));
        }
    }

    for pid in to_kill.into_iter().rev() {
        // SAFETY: takes no pointers.
        let raw = unsafe { OpenProcess(PROCESS_TERMINATE, 0, pid) };
        if !raw.is_null() {
            // SAFETY: owned process handle.
            let handle = unsafe { OwnedHandle::from_raw_handle(raw.cast()) };
            // SAFETY: open handle with `PROCESS_TERMINATE`.
            unsafe {
                let _ = TerminateProcess(handle.as_raw_handle().cast(), 1);
            }
        }
    }
}

/// Lets the suspended process `pid` run. The standard library does not give out the handle of
/// its first thread, so the thread is looked up.
#[cfg(windows)]
fn resume_process(pid: u32) -> io::Result<()> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows_sys::Win32::System::Threading::{OpenThread, ResumeThread, THREAD_SUSPEND_RESUME};

    // SAFETY: takes no pointers.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: an open handle that nothing else closes.
    let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot.cast()) };
    // SAFETY: plain data; the size is set below.
    let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
    let mut resumed = false;
    // SAFETY: an open snapshot and an entry with its size set.
    let mut more = unsafe { Thread32First(snapshot.as_raw_handle().cast(), &mut entry) } != 0;
    while more {
        if entry.th32OwnerProcessID == pid {
            // SAFETY: takes no pointers.
            let thread = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) };
            if !thread.is_null() {
                // SAFETY: an open handle that nothing else closes.
                let thread = unsafe { OwnedHandle::from_raw_handle(thread.cast()) };
                // SAFETY: an open thread handle. Returns how often the thread was suspended.
                let count = unsafe { ResumeThread(thread.as_raw_handle().cast()) };
                resumed |= count != 0 && count != u32::MAX;
            }
        }
        // SAFETY: as above.
        more = unsafe { Thread32Next(snapshot.as_raw_handle().cast(), &mut entry) } != 0;
    }
    if resumed {
        Ok(())
    } else {
        Err(io::Error::other("the new process could not be resumed"))
    }
}

#[cfg(test)]
mod resolve_tests {
    #[cfg(windows)]
    use super::resolve_cli_in;
    use super::resolve_outside_workspace_in;
    use super::{or_fallback, resolve_outside_workspaces_in, search_path_outside_workspaces_in};
    #[cfg(windows)]
    use std::ffi::OsString;
    use std::fs;
    use std::io;
    use std::path::{Path, PathBuf};
    #[cfg(windows)]
    use std::process::Command;

    struct Dirs {
        base: PathBuf,
    }

    impl Dirs {
        fn new(name: &str) -> Self {
            let base =
                std::env::temp_dir().join(format!("zeal-resolve-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&base);
            fs::create_dir_all(base.join("ws")).expect("create workspace");
            Self { base }
        }

        fn file(&self, rel: &str, content: &str) -> PathBuf {
            let path = self.base.join(rel);
            fs::create_dir_all(path.parent().expect("parent")).expect("create dir");
            fs::write(&path, content).expect("write file");
            path
        }

        #[cfg(windows)]
        fn resolve(&self, binary: &str, path_dirs: &[&str]) -> Option<PathBuf> {
            let path_var: OsString =
                std::env::join_paths(path_dirs.iter().map(|d| self.base.join(d))).expect("PATH");
            resolve_cli_in(Path::new(binary), &self.base.join("ws"), Some(&path_var)).ok()
        }
    }

    impl Drop for Dirs {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.base);
        }
    }

    #[cfg(windows)]
    const TOOL_EXT: &str = "tool.exe";
    #[cfg(not(windows))]
    const TOOL_EXT: &str = "tool";

    #[test]
    fn bare_name_is_found_on_absolute_path_entries_only() {
        let dirs = Dirs::new("outside-bare");
        let ws = dirs.base.join("ws");
        let expected = dirs.file(&format!("tools/{TOOL_EXT}"), "");
        dirs.file(&format!("ws/{TOOL_EXT}"), "");

        let path_var = std::env::join_paths([dirs.base.join("tools")]).expect("PATH");
        let found = resolve_outside_workspace_in(Path::new("tool"), &ws, Some(&path_var))
            .expect("found in tools/");
        assert_eq!(found, expected);

        let only_rel_and_ws = std::env::join_paths([PathBuf::from("."), ws.clone()]).expect("PATH");
        let err = resolve_outside_workspace_in(Path::new("tool"), &ws, Some(&only_rel_and_ws))
            .expect_err("must not resolve from relative or workspace PATH entries");
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn fallback_folders_find_new_installs_but_never_override_path_or_enter_a_workspace() {
        let dirs = Dirs::new("fallback");
        let new_install = dirs.file(&format!("new install/{TOOL_EXT}"), "");
        dirs.file(&format!("ws/{TOOL_EXT}"), "");
        let on_path = dirs.file(&format!("tools/{TOOL_EXT}"), "");
        let roots = [dirs.base.join("ws")];
        let find = |path: &str, fallback: &str| {
            let path = std::env::join_paths([dirs.base.join(path)]).expect("PATH");
            or_fallback(
                resolve_outside_workspaces_in(Path::new("tool"), &roots, Some(&path)),
                || vec![dirs.base.join(fallback)],
                |more| resolve_outside_workspaces_in(Path::new("tool"), &roots, Some(more)),
            )
            .ok()
        };
        assert_eq!(find("empty", "new install"), Some(new_install));
        assert_eq!(find("tools", "new install"), Some(on_path));
        assert_eq!(find("empty", "ws"), None);
    }

    #[test]
    fn a_childs_search_path_has_no_workspace_or_relative_folder() {
        let dirs = Dirs::new("child-path");
        let tools = dirs.file(&format!("tools/{TOOL_EXT}"), "");
        let tools = tools.parent().expect("parent").to_path_buf();
        let bin = dirs.file(&format!("ws/node_modules/.bin/{TOOL_EXT}"), "");
        let path = std::env::join_paths([
            PathBuf::from("."),
            bin.parent().expect("parent").to_path_buf(),
            tools.clone(),
        ])
        .expect("PATH");
        let kept = search_path_outside_workspaces_in(&[dirs.base.join("ws")], &path);
        assert_eq!(kept, tools.into_os_string());
    }

    #[test]
    fn every_listed_workspace_is_skipped_and_missing_ones_are_ignored() {
        let dirs = Dirs::new("outside-many");
        dirs.file(&format!("one/{TOOL_EXT}"), "");
        dirs.file(&format!("two/{TOOL_EXT}"), "");
        let expected = dirs.file(&format!("tools/{TOOL_EXT}"), "");
        let path_var =
            std::env::join_paths(["one", "two", "tools"].map(|d| dirs.base.join(d))).expect("PATH");
        let roots = ["one", "deleted", "two"].map(|d| dirs.base.join(d));
        let found = resolve_outside_workspaces_in(Path::new("tool"), &roots, Some(&path_var))
            .expect("found in tools/");
        assert_eq!(found, expected);
    }

    #[test]
    fn program_that_resolves_into_the_workspace_is_refused() {
        let dirs = Dirs::new("outside-link");
        let ws = dirs.base.join("ws");
        let in_ws = dirs.file(&format!("ws/bin/{TOOL_EXT}"), "");

        let err = resolve_outside_workspace_in(&in_ws, &ws, None)
            .expect_err("absolute path inside workspace must be refused");
        assert_ne!(err.kind(), io::ErrorKind::NotFound);

        let link_dir = dirs.base.join("linked_bin");
        let target_dir = ws.join("bin");
        #[cfg(windows)]
        {
            let status = Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&link_dir)
                .arg(&target_dir)
                .status()
                .expect("run mklink /J");
            assert!(status.success(), "mklink /J failed");
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&target_dir, &link_dir).expect("create symlink");
        }

        let path_var = std::env::join_paths([&link_dir]).expect("PATH");
        let err = resolve_outside_workspace_in(Path::new("tool"), &ws, Some(&path_var))
            .expect_err("PATH entry linking into workspace must be refused");
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn relative_path_is_refused() {
        let dirs = Dirs::new("outside-rel");
        let ws = dirs.base.join("ws");
        dirs.file("bin/tool", "");
        let err = resolve_outside_workspace_in(Path::new("bin/tool"), &ws, None)
            .expect_err("relative path must be refused");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[cfg(windows)]
    #[test]
    fn npm_cmd_shim_is_found_and_receives_its_arguments() {
        let dirs = Dirs::new("shim");
        // npm also installs a POSIX shell script without an extension.
        dirs.file("npm/fakecli", "#!/bin/sh\n");
        let shim = dirs.file("npm/fakecli.cmd", "@echo off\r\necho got:%*\r\n");
        let resolved = dirs.resolve("fakecli", &["npm"]).expect("found");
        assert_eq!(resolved, shim);

        let output = Command::new(&resolved)
            .args(["app-server", "a b"])
            .output()
            .expect("run the shim");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("app-server"), "{stdout}");
        assert!(stdout.contains("a b"), "{stdout}");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn shim_does_not_run_programs_from_the_workspace() {
        let dirs = Dirs::new("cwd");
        // Codex's npm shim starts a bare `node`, which cmd.exe looks up in the
        // current directory first.
        let shim = dirs.file("npm/fakecli.cmd", "@echo off\r\nzealprobe\r\n");
        dirs.file("ws/zealprobe.cmd", "@echo off\r\necho hijacked\r\n");
        let mut cmd = tokio::process::Command::new(&shim);
        cmd.current_dir(dirs.base.join("ws"));
        // The variable may already be set where the tests run.
        let vars = std::env::vars_os()
            .filter(|(name, _)| !name.eq_ignore_ascii_case("NoDefaultCurrentDirectoryInExePath"))
            .collect();
        super::apply_env(&mut cmd, vars);
        let output = cmd.output().await.expect("run the shim");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(!stdout.contains("hijacked"), "{stdout}");
        assert!(!output.status.success());
    }

    /// Windows cannot resolve the real path of these links, but it can run them.
    /// Checks the ones installed on this machine, if any.
    #[cfg(windows)]
    #[test]
    fn store_app_aliases_are_found() {
        let Some(local) = std::env::var_os("LOCALAPPDATA") else {
            return;
        };
        let aliases = PathBuf::from(local).join("Microsoft").join("WindowsApps");
        let Ok(entries) = fs::read_dir(&aliases) else {
            return;
        };
        let dirs = Dirs::new("alias");
        let ws = dirs.base.join("ws");
        for path in entries.flatten().map(|entry| entry.path()) {
            if !path.is_file() || fs::canonicalize(&path).is_ok() {
                continue;
            }
            let name = Path::new(path.file_name().expect("file name"));
            let path_var = Some(aliases.as_os_str());
            assert_eq!(resolve_cli_in(name, &ws, path_var).ok(), Some(path.clone()));
            assert_eq!(
                resolve_outside_workspace_in(&path, &ws, None).ok(),
                Some(path.clone())
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn path_order_wins_and_exe_precedes_cmd_in_one_directory() {
        let dirs = Dirs::new("order");
        let first = dirs.file("a/fakecli.cmd", "");
        dirs.file("b/fakecli.exe", "");
        dirs.file("b/fakecli.cmd", "");
        assert_eq!(dirs.resolve("fakecli", &["a", "b"]), Some(first));
        assert_eq!(
            dirs.resolve("fakecli", &["b", "a"]),
            Some(dirs.base.join("b/fakecli.exe"))
        );
    }

    #[cfg(windows)]
    #[test]
    fn programs_in_the_workspace_or_relative_path_entries_are_never_used() {
        let dirs = Dirs::new("workspace");
        dirs.file("ws/bin/fakecli.cmd", "");
        dirs.file("ws/bin/fakecli.exe", "");
        for name in ["fakecli", "fakecli.exe"] {
            assert_eq!(dirs.resolve(name, &["ws", "ws/bin"]), None);
        }
        let relative = OsString::from(r".;bin");
        let workspace = dirs.base.join("ws");
        assert!(resolve_cli_in(Path::new("fakecli"), &workspace, Some(&relative)).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn explicit_paths_are_left_alone_and_extensions_are_respected() {
        let dirs = Dirs::new("explicit");
        let shim = dirs.file("npm/fakecli.cmd", "");
        let path = r"C:\tools\fakecli";
        assert_eq!(dirs.resolve(path, &["npm"]), Some(PathBuf::from(path)));
        assert_eq!(dirs.resolve("fakecli.cmd", &["npm"]), Some(shim));
        assert_eq!(dirs.resolve("fakecli.exe", &["npm"]), None);
    }

    #[test]
    fn tool_and_allowlist_scrubbing_isolate_provider_credentials_and_preserve_non_unicode() {
        use super::{
            PROVIDER_CREDENTIAL_ENV_VARS, is_provider_credential_env_name,
            scrubbed_child_env_allowing, scrubbed_tool_env,
        };
        use std::ffi::OsString;

        #[cfg(windows)]
        let (bad_key, bad_val) = {
            use std::os::windows::ffi::OsStringExt;
            (
                OsString::from_wide(&[b'K' as u16, 0xD800]),
                OsString::from_wide(&[0xD800, b'v' as u16]),
            )
        };
        #[cfg(unix)]
        let (bad_key, bad_val) = {
            use std::os::unix::ffi::OsStringExt;
            (
                OsString::from_vec(vec![b'K', 0xff]),
                OsString::from_vec(vec![0xff, b'v']),
            )
        };

        let mut vars: Vec<(OsString, OsString)> = PROVIDER_CREDENTIAL_ENV_VARS
            .iter()
            .enumerate()
            .map(|(i, name)| {
                let key = if i % 2 == 0 {
                    name.to_ascii_lowercase()
                } else {
                    (*name).to_string()
                };
                (OsString::from(key), OsString::from(format!("synth-{i}")))
            })
            .collect();
        vars.push((OsString::from("ZEAL_CONTROL_TOKEN"), OsString::from("tok")));
        vars.push((OsString::from("zeal_state_dir"), OsString::from("dir")));
        vars.push((OsString::from("KEEP_ME"), OsString::from("ok")));
        vars.push((bad_key.clone(), bad_val.clone()));

        assert!(is_provider_credential_env_name(
            OsString::from("anthropic_api_key").as_os_str()
        ));
        assert!(!is_provider_credential_env_name(
            OsString::from("KEEP_ME").as_os_str()
        ));
        assert!(!is_provider_credential_env_name(&bad_key));

        let tool_env = scrubbed_tool_env(vars.clone());
        assert_eq!(tool_env.len(), 2, "unexpected vars kept: {tool_env:?}");
        assert!(tool_env.contains(&(OsString::from("KEEP_ME"), OsString::from("ok"))));
        assert!(tool_env.contains(&(bad_key.clone(), bad_val.clone())));

        let allowed_env =
            scrubbed_child_env_allowing(vars, &["anthropic_api_key", "OPENAI_API_KEY"]);
        assert!(
            allowed_env
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("ANTHROPIC_API_KEY"))
        );
        assert!(
            allowed_env
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("OPENAI_API_KEY"))
        );
        assert!(
            !allowed_env
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("GEMINI_API_KEY"))
        );
        assert!(
            !allowed_env
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("OPENROUTER_API_KEY"))
        );
        assert!(allowed_env.iter().all(|(k, _)| {
            !k.to_string_lossy()
                .to_ascii_uppercase()
                .starts_with("ZEAL_")
        }));
        assert!(allowed_env.contains(&(bad_key, bad_val)));
    }
}

#[cfg(test)]
mod stop_cli_only_tests {
    use super::ManagedChild;
    use std::path::Path;
    use std::time::{Duration, Instant};

    #[cfg(windows)]
    fn is_pid_alive(pid: u32) -> bool {
        use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
        use windows_sys::Win32::System::Threading::{
            GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        const STILL_ACTIVE: u32 = 259;

        // SAFETY: takes no pointers.
        let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if raw.is_null() {
            return false;
        }
        // SAFETY: owned handle.
        let handle = unsafe { OwnedHandle::from_raw_handle(raw.cast()) };
        let mut code = 0u32;
        // SAFETY: valid handle and out-pointer.
        let ok = unsafe { GetExitCodeProcess(handle.as_raw_handle().cast(), &mut code) };
        ok != 0 && code == STILL_ACTIVE
    }

    #[cfg(unix)]
    fn is_pid_alive(pid: u32) -> bool {
        let Ok(pid) = libc::pid_t::try_from(pid) else {
            return false;
        };
        // A killed child stays signalable as a zombie until it is reaped.
        // SAFETY: a null status pointer is allowed.
        if unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) } == pid {
            return false;
        }
        // SAFETY: signal 0 checks existence without sending a signal.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
        let start = Instant::now();
        while start.elapsed() < timeout {
            if pred() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        pred()
    }

    #[test]
    fn helper_browser() {
        let Ok(pid_file) = std::env::var("ZEAL_TEST_BROWSER_PID_FILE") else {
            return;
        };
        let Ok(stop_file) = std::env::var("ZEAL_TEST_STOP_FILE") else {
            return;
        };
        let _ = std::fs::write(&pid_file, std::process::id().to_string());
        let stop_path = Path::new(&stop_file);
        let _ = wait_until(Duration::from_secs(15), || stop_path.exists());
    }

    #[test]
    fn helper_cli() {
        let Ok(browser_bin) = std::env::var("ZEAL_TEST_BROWSER_BIN") else {
            return;
        };
        let Ok(pid_file) = std::env::var("ZEAL_TEST_BROWSER_PID_FILE") else {
            return;
        };
        let Ok(stop_file) = std::env::var("ZEAL_TEST_STOP_FILE") else {
            return;
        };
        let mut child = std::process::Command::new(browser_bin)
            .args([
                "--exact",
                "stop_cli_only_tests::helper_browser",
                "--nocapture",
            ])
            .env("ZEAL_TEST_BROWSER_PID_FILE", &pid_file)
            .env("ZEAL_TEST_STOP_FILE", &stop_file)
            .spawn()
            .expect("spawn helper browser");
        // Stay alive until stopped by `stop_cli_only`.
        let stop_path = Path::new(&stop_file);
        let _ = wait_until(Duration::from_secs(15), || stop_path.exists());
        let _ = child.wait();
    }

    #[tokio::test]
    async fn stop_cli_only_ends_cli_and_leaves_other_image_running() {
        let base = std::env::temp_dir().join(format!("zeal-stop-cli-only-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).expect("create temp dir");

        let current = std::env::current_exe().expect("current exe");
        #[cfg(windows)]
        let helper_name = "zeal_browser_helper.exe";
        #[cfg(not(windows))]
        let helper_name = "zeal_browser_helper";
        let browser_bin = base.join(helper_name);
        std::fs::copy(&current, &browser_bin).expect("copy test exe");

        let pid_file = base.join("browser.pid");
        let stop_file = base.join("stop.gate");

        let mut cmd = tokio::process::Command::new(&current);
        cmd.args(["--exact", "stop_cli_only_tests::helper_cli", "--nocapture"])
            .env("ZEAL_TEST_BROWSER_BIN", &browser_bin)
            .env("ZEAL_TEST_BROWSER_PID_FILE", &pid_file)
            .env("ZEAL_TEST_STOP_FILE", &stop_file)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());

        let managed = ManagedChild::spawn(&mut cmd).expect("spawn managed cli");
        let cli_pid = managed.id().expect("cli pid");

        assert!(
            wait_until(Duration::from_secs(10), || pid_file.exists()),
            "helper browser did not start in time"
        );
        let browser_pid: u32 = std::fs::read_to_string(&pid_file)
            .expect("read browser pid")
            .trim()
            .parse()
            .expect("parse browser pid");
        assert!(is_pid_alive(browser_pid), "browser helper should be alive");

        managed.stop_cli_only(&["cmd.exe", "claude.exe", "node.exe"]);

        assert!(
            wait_until(Duration::from_secs(5), || !is_pid_alive(cli_pid)),
            "CLI root process should have been terminated"
        );
        assert!(
            is_pid_alive(browser_pid),
            "non-CLI helper process should remain running after stop_cli_only"
        );

        let _ = std::fs::write(&stop_file, "done");
        let _ = wait_until(Duration::from_secs(5), || !is_pid_alive(browser_pid));
        let _ = std::fs::remove_dir_all(&base);
    }
}
