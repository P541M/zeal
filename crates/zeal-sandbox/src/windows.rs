//! Windows baseline sandbox: Job Object kill-on-close + memory/process quotas
//! and a verified Restricted Token helper (D20).

use crate::appcontainer::{OwnedProfile, launch_argv};
use crate::policy::{SandboxCapabilities, SandboxPolicy};
use crate::{SandboxError, SandboxedChild};
use std::ffi::{OsStr, OsString};
use std::mem::size_of;
use std::process::Stdio;
use std::ptr::{null, null_mut};
use tokio::process::{Child, Command};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::Security::{
    CreateRestrictedToken, DISABLE_MAX_PRIVILEGE, TOKEN_DUPLICATE, TOKEN_QUERY,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
    JOB_OBJECT_LIMIT_JOB_MEMORY, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
};
use zeal_protocol::SandboxMode;

/// RAII wrapper around a Windows Job Object handle. Dropping closes the handle,
/// terminating all processes in the job via `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`.
pub struct JobObjectGuard(HANDLE);

// SAFETY: Windows Job Object handles are kernel handles safe to close from any thread.
unsafe impl Send for JobObjectGuard {}

impl Drop for JobObjectGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: owned handle returned by `CreateJobObjectW`.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: owned kernel handle closed exactly once on drop.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

/// Honest Windows capabilities for the baseline runner.
///
/// A container limits writes and the network of the policies that ask for one, so
/// `network_block` and `fs_write_isolation` stay `false`.
#[must_use]
pub fn capabilities() -> SandboxCapabilities {
    SandboxCapabilities {
        app_container: crate::exec::launcher().is_some()
            && crate::appcontainer::check_container().available,
        ..capabilities_without_container()
    }
}

/// The capabilities that are known without running a container.
#[must_use]
pub fn capabilities_without_container() -> SandboxCapabilities {
    SandboxCapabilities {
        process_tree_kill: true,
        resource_quotas: true,
        restricted_token: false,
        fs_write_isolation: false,
        network_block: false,
        network_allowlist: false,
        syscall_filter: false,
        app_container: false,
    }
}

/// Verifies creation of a least-privilege Windows Restricted Token using
/// `OpenProcessToken` + `CreateRestrictedToken(DISABLE_MAX_PRIVILEGE)`.
pub fn create_restricted_token() -> Result<(), SandboxError> {
    let mut process_token: HANDLE = null_mut();
    // SAFETY: `GetCurrentProcess()` returns a pseudo-handle; `process_token` is a valid out-pointer.
    let open_ok = unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_DUPLICATE | TOKEN_QUERY,
            &mut process_token,
        )
    };
    if open_ok == 0 || process_token.is_null() {
        return Err(SandboxError::SetupFailed(format!(
            "OpenProcessToken failed: {}",
            std::io::Error::last_os_error()
        )));
    }
    let _process_token_guard = OwnedHandle(process_token);

    let mut restricted_token: HANDLE = null_mut();
    // SAFETY: `process_token` is an open valid token handle; all optional arrays are null with zero lengths.
    let restrict_ok = unsafe {
        CreateRestrictedToken(
            process_token,
            DISABLE_MAX_PRIVILEGE,
            0,
            null(),
            0,
            null(),
            0,
            null(),
            &mut restricted_token,
        )
    };
    if restrict_ok == 0 || restricted_token.is_null() {
        return Err(SandboxError::SetupFailed(format!(
            "CreateRestrictedToken failed: {}",
            std::io::Error::last_os_error()
        )));
    }
    let _restricted_guard = OwnedHandle(restricted_token);
    Ok(())
}

/// Creates a Job Object configured with `policy` limits and assigns `pid` to it.
///
/// Fails closed with [`SandboxError::SetupFailed`] on any Win32 error.
pub fn attach_pid_to_sandbox_job(
    pid: u32,
    policy: &SandboxPolicy,
) -> Result<JobObjectGuard, SandboxError> {
    // SAFETY: `OpenProcess` with minimal rights required for job assignment and kill-on-close.
    let proc_handle = unsafe { OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid) };
    if proc_handle.is_null() {
        return Err(SandboxError::SetupFailed(format!(
            "OpenProcess({pid}) failed: {}",
            std::io::Error::last_os_error()
        )));
    }
    let _proc_guard = OwnedHandle(proc_handle);
    // A caller that starts its process itself must have started the launcher of the
    // container. Anything else would run without one.
    if contained(policy) && !crate::appcontainer::is_launcher_process(pid) {
        return Err(SandboxError::SetupFailed(
            "sandbox setting 'app_container' cannot be enforced on this system for this process"
                .to_string(),
        ));
    }
    attach_handle_to_sandbox_job(proc_handle, policy)
}

fn contained(policy: &SandboxPolicy) -> bool {
    policy.mode != SandboxMode::Off && policy.app_container
}

pub(crate) fn attach_handle_to_sandbox_job(
    proc_handle: HANDLE,
    policy: &SandboxPolicy,
) -> Result<JobObjectGuard, SandboxError> {
    // SAFETY: Creating an anonymous Job Object with default security attributes.
    let job = unsafe { CreateJobObjectW(null(), null()) };
    if job.is_null() {
        return Err(SandboxError::SetupFailed(format!(
            "CreateJobObjectW failed: {}",
            std::io::Error::last_os_error()
        )));
    }
    let guard = JobObjectGuard(job);

    // SAFETY: `JOBOBJECT_EXTENDED_LIMIT_INFORMATION` is plain-old-data; zero-init is valid.
    let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
    let mut flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

    if policy.mode != SandboxMode::Off {
        if let Some(max_mem) = policy.max_memory_bytes {
            let limit = usize::try_from(max_mem).unwrap_or(usize::MAX);
            flags |= JOB_OBJECT_LIMIT_JOB_MEMORY;
            info.JobMemoryLimit = limit;
        }
        if let Some(max_procs) = policy.max_processes {
            // The two launchers of a container are not the processes that the limit is for.
            let launchers = if policy.app_container { 2 } else { 0 };
            flags |= JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
            info.BasicLimitInformation.ActiveProcessLimit = max_procs.saturating_add(launchers);
        }
    }
    info.BasicLimitInformation.LimitFlags = flags;

    let info_len =
        u32::try_from(size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>()).map_err(|_| {
            SandboxError::SetupFailed("JOBOBJECT_EXTENDED_LIMIT_INFORMATION size overflow".into())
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
        return Err(SandboxError::SetupFailed(format!(
            "SetInformationJobObject failed: {}",
            std::io::Error::last_os_error()
        )));
    }

    // SAFETY: `guard.0` is a valid job handle and `proc_handle` is a valid open process handle.
    let assign_ok = unsafe { AssignProcessToJobObject(guard.0, proc_handle) };
    if assign_ok == 0 {
        return Err(SandboxError::SetupFailed(format!(
            "AssignProcessToJobObject failed: {}",
            std::io::Error::last_os_error()
        )));
    }

    Ok(guard)
}

pub(crate) fn spawn_platform(
    cmd: &mut Command,
    policy: &SandboxPolicy,
) -> Result<SandboxedChild, SandboxError> {
    let (mut wrapped, profile) = match contained(policy).then(|| contain(cmd, policy)) {
        Some(Err(err)) => return Err(err),
        Some(Ok((wrapped, profile))) => (Some(wrapped), Some(profile)),
        None => (None, None),
    };
    let mut child: Child = wrapped.as_mut().unwrap_or(cmd).spawn()?;
    let Some(raw_proc) = child.raw_handle() else {
        let _ = child.start_kill();
        return Err(SandboxError::SetupFailed(
            "spawned child process has no raw Windows handle".to_string(),
        ));
    };

    let job = match attach_handle_to_sandbox_job(raw_proc.cast(), policy) {
        Ok(guard) => guard,
        Err(err) => {
            // Fail closed: never leave a spawned process running without its Job Object.
            let _ = child.start_kill();
            return Err(err);
        }
    };

    Ok(SandboxedChild {
        child,
        job: Some(job),
        container: profile,
    })
}

/// The launcher command that runs `program` in the container of `policy`, for a caller that
/// starts it itself. The profile is deleted by the launcher.
pub(crate) fn wrap_command_argv(
    policy: &SandboxPolicy,
    program: &str,
    args: &[String],
) -> Option<(String, Vec<String>)> {
    match try_wrap_command_argv(policy, program, args) {
        Ok(wrapped) => wrapped,
        // Never the program itself: what cannot be contained does not run.
        Err(err) => Some((
            crate::exec::launcher()
                .map_or_else(|| "zeal".into(), |path| path.to_string_lossy().into_owned()),
            [crate::EXEC_SUBCOMMAND, "--refuse", &err.to_string()]
                .map(str::to_string)
                .into(),
        )),
    }
}

/// Like [`wrap_command_argv`], with the reason if the container cannot be prepared.
pub(crate) fn try_wrap_command_argv(
    policy: &SandboxPolicy,
    program: &str,
    args: &[String],
) -> Result<Option<(String, Vec<String>)>, SandboxError> {
    if !contained(policy) {
        return Ok(None);
    }
    let args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
    crate::SandboxRunner::validate_policy(policy)?;
    crate::SandboxRunner::create_private_temp_dir(&policy.temp_dir)?;
    let launch = launch_argv(policy, OsStr::new(program), &args)?;
    let text = |arg: OsString| arg.to_string_lossy().into_owned();
    Ok(Some((
        launch.launcher.to_string_lossy().into_owned(),
        launch.args.into_iter().map(text).collect(),
    )))
}

/// The command that runs `cmd` in a container. Its standard streams are pipes.
fn contain(cmd: &Command, policy: &SandboxPolicy) -> Result<(Command, OwnedProfile), SandboxError> {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let original = cmd.as_std();
    let args: Vec<&OsStr> = original.get_args().collect();
    let launch = launch_argv(policy, original.get_program(), &args)?;
    let mut wrapped = Command::new(&launch.launcher);
    wrapped
        .args(&launch.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .env_clear();
    for (name, value) in original.get_envs() {
        if let Some(value) = value {
            wrapped.env(name, value);
        }
    }
    if let Some(cwd) = original.get_current_dir() {
        wrapped.current_dir(cwd);
    }
    Ok((wrapped, launch.profile))
}

#[cfg(test)]
mod tests {
    use super::create_restricted_token;

    #[test]
    fn restricted_token_creation_succeeds_on_windows() {
        create_restricted_token().expect("CreateRestrictedToken should succeed");
    }
}
