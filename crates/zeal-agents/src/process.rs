//! Subprocess environment scrubbing and process-tree lifetime management.

use std::io;
use tokio::process::{Child, Command};

/// Removes every `ZEAL_*` control environment variable (case-insensitively) so
/// external CLI subprocesses cannot discover daemon tokens or override state paths.
#[must_use]
pub fn scrubbed_child_env(vars: Vec<(String, String)>) -> Vec<(String, String)> {
    vars.into_iter()
        .filter(|(k, _)| !k.to_ascii_uppercase().starts_with("ZEAL_"))
        .collect()
}

/// Applies [`scrubbed_child_env`] to a `tokio::process::Command` using the current
/// process environment.
///
/// `.cmd` and `.bat` programs also get `NoDefaultCurrentDirectoryInExePath`.
/// Without it, `cmd.exe` looks up the programs such a file calls, like `node` in
/// npm's files, in the current directory first, which is the user's repository.
pub fn apply_scrubbed_env(cmd: &mut Command) {
    apply_env(cmd, std::env::vars().collect());
}

fn apply_env(cmd: &mut Command, vars: Vec<(String, String)>) {
    cmd.env_clear();
    cmd.envs(scrubbed_child_env(vars));
    let is_batch_file = std::path::Path::new(cmd.as_std().get_program())
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"));
    if cfg!(windows) && is_batch_file {
        cmd.env("NoDefaultCurrentDirectoryInExePath", "1");
    }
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
    /// group on Unix.
    pub fn spawn(cmd: &mut Command) -> io::Result<Self> {
        #[cfg(unix)]
        {
            cmd.process_group(0);
        }

        let mut child = cmd.spawn()?;

        #[cfg(windows)]
        let job = match attach_kill_on_close_job(&child) {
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
