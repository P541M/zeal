//! Windows baseline sandbox: Job Object kill-on-close and memory/process quotas
//! (D20).

use crate::appcontainer::{OwnedProfile, launch_argv};
use crate::policy::{SandboxCapabilities, SandboxPolicy};
use crate::{SandboxError, SandboxedChild};
use std::ffi::{OsStr, OsString};
use std::io;
use std::mem::size_of;
use std::process::Stdio;
use std::ptr::null;
use tokio::process::{Child, Command};
use windows_sys::Win32::Foundation::{
    CloseHandle, FILETIME, HANDLE, INVALID_HANDLE_VALUE, WAIT_TIMEOUT,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
    JOB_OBJECT_LIMIT_JOB_MEMORY, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_SUSPENDED, GetProcessTimes, OpenProcess, OpenThread,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    ResumeThread, THREAD_SUSPEND_RESUME, WaitForSingleObject,
};
use zeal_protocol::SandboxMode;

/// RAII wrapper around a Windows Job Object handle. Dropping closes the handle,
/// terminating all processes in the job via `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`.
pub struct JobObjectGuard(HANDLE);

// SAFETY: Windows Job Object handles are kernel handles safe to close from any thread.
unsafe impl Send for JobObjectGuard {}
// SAFETY: the kernel allows any thread to use a job object handle at any time.
unsafe impl Sync for JobObjectGuard {}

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

/// Ends the processes of the job and waits until none is left, for 2 seconds at most.
pub(crate) async fn end_job(job: &JobObjectGuard) {
    use windows_sys::Win32::System::JobObjects::{
        JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JobObjectBasicAccountingInformation,
        QueryInformationJobObject, TerminateJobObject,
    };

    // SAFETY: `job.0` is a live job handle.
    if unsafe { TerminateJobObject(job.0, 1) } == 0 {
        return;
    }
    for _ in 0..200 {
        // SAFETY: plain C data structure.
        let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: `job.0` is a live job handle and `info` has the size that is passed.
        let ok = unsafe {
            QueryInformationJobObject(
                job.0,
                JobObjectBasicAccountingInformation,
                (&raw mut info).cast(),
                size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 || info.ActiveProcesses == 0 {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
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

/// Returns a concise Windows version/build label (e.g. `"Windows 11 (10.0.26100)"` or
/// `"Windows 10 (10.0.19045)"`) using `RtlGetVersion` so manifest shimming does not mask it.
#[must_use]
pub fn windows_version_label() -> Option<String> {
    #[repr(C)]
    struct RtlOsVersionInfoW {
        dw_os_version_info_size: u32,
        dw_major_version: u32,
        dw_minor_version: u32,
        dw_build_number: u32,
        dw_platform_id: u32,
        sz_csd_version: [u16; 128],
    }

    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn RtlGetVersion(version_info: *mut RtlOsVersionInfoW) -> i32;
    }

    let mut info = RtlOsVersionInfoW {
        dw_os_version_info_size: u32::try_from(size_of::<RtlOsVersionInfoW>()).ok()?,
        dw_major_version: 0,
        dw_minor_version: 0,
        dw_build_number: 0,
        dw_platform_id: 0,
        sz_csd_version: [0; 128],
    };
    // SAFETY: `info` is initialized with its exact byte size and valid for writes.
    let status = unsafe { RtlGetVersion(&mut info) };
    if status != 0 {
        return None;
    }
    let family = if info.dw_major_version == 10 && info.dw_build_number >= 22_000 {
        "Windows 11"
    } else if info.dw_major_version == 10 {
        "Windows 10"
    } else {
        "Windows"
    };
    Some(format!(
        "{family} ({}.{}.{})",
        info.dw_major_version, info.dw_minor_version, info.dw_build_number
    ))
}

/// Creates a Job Object configured with `policy` limits and assigns `pid` to it, with the
/// processes that it has already started. One whose own parent has already ended is not found.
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
    let job = attach_handle_to_sandbox_job(proc_handle, policy)?;
    // The launcher of a container has its own job for what it starts.
    if !contained(policy) {
        adopt_descendants(&job, pid)?;
    }
    Ok(job)
}

/// Assigns the processes to `job` that `root` started before it was in the job itself.
/// What a process in the job starts is in the job without this.
fn adopt_descendants(job: &JobObjectGuard, root: u32) -> Result<(), SandboxError> {
    // The open handles keep Windows from giving the process IDs to other processes.
    let mut tree: Vec<(u32, OwnedHandle, u64)> = Vec::new();
    if let Some((handle, started)) = open_member(root) {
        tree.push((root, handle, started));
    }
    loop {
        let mut found = false;
        for (pid, parent) in processes()? {
            if tree.iter().any(|(member, ..)| *member == pid) {
                continue;
            }
            let Some(&(.., parent_started)) = tree.iter().find(|(member, ..)| *member == parent)
            else {
                continue;
            };
            let Some((handle, started)) = open_member(pid) else {
                continue;
            };
            // An older process had a parent whose ID was used again.
            if started < parent_started {
                continue;
            }
            let mut inside = 0;
            // SAFETY: open process and job handles and a valid out-pointer.
            if unsafe { IsProcessInJob(handle.0, job.0, &mut inside) } != 0 && inside != 0 {
                continue;
            }
            // SAFETY: open job and process handles.
            if unsafe { AssignProcessToJobObject(job.0, handle.0) } == 0 {
                let err = io::Error::last_os_error();
                // SAFETY: an open process handle.
                if unsafe { WaitForSingleObject(handle.0, 0) } == WAIT_TIMEOUT {
                    return Err(SandboxError::SetupFailed(format!(
                        "AssignProcessToJobObject({pid}) failed: {err}"
                    )));
                }
                continue;
            }
            tree.push((pid, handle, started));
            found = true;
        }
        if !found {
            return Ok(());
        }
    }
}

/// The handle and the start time of a process, or `None` if it has ended.
fn open_member(pid: u32) -> Option<(OwnedHandle, u64)> {
    let rights = PROCESS_SET_QUOTA
        | PROCESS_TERMINATE
        | PROCESS_QUERY_LIMITED_INFORMATION
        | PROCESS_SYNCHRONIZE;
    // SAFETY: takes no pointers.
    let handle = unsafe { OpenProcess(rights, 0, pid) };
    if handle.is_null() {
        return None;
    }
    let handle = OwnedHandle(handle);
    let mut times = [FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    }; 4];
    let [created, exited, kernel, user] = &mut times;
    // SAFETY: an open process handle and four valid out-pointers.
    if unsafe { GetProcessTimes(handle.0, created, exited, kernel, user) } == 0 {
        return None;
    }
    let started = u64::from(created.dwHighDateTime) << 32 | u64::from(created.dwLowDateTime);
    Some((handle, started))
}

/// The ID of every process with the ID of the process that started it.
fn processes() -> io::Result<Vec<(u32, u32)>> {
    let snapshot = snapshot(TH32CS_SNAPPROCESS)?;
    // SAFETY: plain data; the size is set below.
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
    let mut found = Vec::new();
    // SAFETY: an open snapshot and an entry with its size set.
    let mut more = unsafe { Process32FirstW(snapshot.0, &mut entry) } != 0;
    while more {
        found.push((entry.th32ProcessID, entry.th32ParentProcessID));
        // SAFETY: as above.
        more = unsafe { Process32NextW(snapshot.0, &mut entry) } != 0;
    }
    Ok(found)
}

fn snapshot(what: u32) -> io::Result<OwnedHandle> {
    // SAFETY: takes no pointers.
    let snapshot = unsafe { CreateToolhelp32Snapshot(what, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    Ok(OwnedHandle(snapshot))
}

/// Lets the suspended process `pid` run. The standard library does not give out the handle of
/// its first thread, so the thread is looked up.
fn resume_process(pid: u32) -> io::Result<()> {
    let snapshot = snapshot(TH32CS_SNAPTHREAD)?;
    // SAFETY: plain data; the size is set below.
    let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
    entry.dwSize = size_of::<THREADENTRY32>() as u32;
    let mut resumed = false;
    // SAFETY: an open snapshot and an entry with its size set.
    let mut more = unsafe { Thread32First(snapshot.0, &mut entry) } != 0;
    while more {
        if entry.th32OwnerProcessID == pid {
            // SAFETY: takes no pointers.
            let thread = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) };
            if !thread.is_null() {
                let thread = OwnedHandle(thread);
                // SAFETY: an open thread handle. Returns how often the thread was suspended.
                let count = unsafe { ResumeThread(thread.0) };
                resumed |= count != 0 && count != u32::MAX;
            }
        }
        // SAFETY: as above.
        more = unsafe { Thread32Next(snapshot.0, &mut entry) } != 0;
    }
    if resumed {
        Ok(())
    } else {
        Err(io::Error::other("the new process could not be resumed"))
    }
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
    // Suspended, so that it starts nothing before it is in its job. Without a window, because
    // the daemon has no console that the process could use.
    let mut child: Child = wrapped
        .as_mut()
        .unwrap_or(cmd)
        .creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED)
        .spawn()?;
    let Some(raw_proc) = child.raw_handle() else {
        let _ = child.start_kill();
        return Err(SandboxError::SetupFailed(
            "spawned child process has no raw Windows handle".to_string(),
        ));
    };

    let started = attach_handle_to_sandbox_job(raw_proc.cast(), policy).and_then(|guard| {
        resume_process(child.id().unwrap_or_default())?;
        Ok(guard)
    });
    let job = match started {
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
    let original = cmd.as_std();
    let args: Vec<&OsStr> = original.get_args().collect();
    let launch = launch_argv(policy, original.get_program(), &args)?;
    let mut wrapped = Command::new(&launch.launcher);
    wrapped
        .args(&launch.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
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
    use super::*;
    use std::time::{Duration, Instant};

    /// What a terminal does: the shell already runs when it is put in its job.
    #[test]
    fn a_process_started_before_the_job_ends_with_it() {
        let mut shell = std::process::Command::new("cmd.exe")
            .args(["/D", "/C", "ping -n 60 127.0.0.1"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
            .expect("cmd");
        let deadline = Instant::now() + Duration::from_secs(10);
        let child = loop {
            let all = processes().expect("processes");
            if let Some((pid, _)) = all.iter().find(|(_, parent)| *parent == shell.id()) {
                break open_member(*pid).expect("child").0;
            }
            assert!(Instant::now() < deadline, "cmd started no program");
            std::thread::yield_now();
        };

        drop(attach_pid_to_sandbox_job(shell.id(), &SandboxPolicy::off()).expect("job"));
        // SAFETY: an open process handle.
        let ended = unsafe { WaitForSingleObject(child.0, 10_000) } != WAIT_TIMEOUT;
        let _ = shell.kill();
        let _ = shell.wait();
        assert!(ended, "the program outlived the job");
    }
}
