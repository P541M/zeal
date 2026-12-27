//! Windows baseline sandbox: Job Object kill-on-close + memory/process quotas
//! and a verified Restricted Token helper (D20).

use crate::policy::{SandboxCapabilities, SandboxPolicy};
use crate::{SandboxError, SandboxedChild};
use std::mem::size_of;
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
/// `restricted_token` and `fs_write_isolation` are reported as `false` until
/// `CreateProcessAsUserW` / AppContainer integration lands in Phase 5.
#[must_use]
pub fn capabilities() -> SandboxCapabilities {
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
    attach_handle_to_sandbox_job(proc_handle, policy)
}

fn attach_handle_to_sandbox_job(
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
            flags |= JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
            info.BasicLimitInformation.ActiveProcessLimit = max_procs;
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
    let mut child: Child = cmd.spawn()?;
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
    })
}

#[cfg(test)]
mod tests {
    use super::create_restricted_token;

    #[test]
    fn restricted_token_creation_succeeds_on_windows() {
        create_restricted_token().expect("CreateRestrictedToken should succeed");
    }
}
