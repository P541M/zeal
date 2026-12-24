//! Subprocess environment scrubbing and process-tree lifetime management.

use std::io;
use std::path::{Path, PathBuf};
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
pub fn apply_scrubbed_env(cmd: &mut Command) {
    let cleaned = scrubbed_child_env(std::env::vars().collect());
    cmd.env_clear();
    cmd.envs(cleaned);
}

/// Finds the program to start for a CLI configured as `binary`.
///
/// On Windows, npm installs CLIs as `.cmd` files, but starting a bare name only
/// finds `.exe` files. A bare name without an extension is therefore looked up as
/// `.exe`, `.cmd`, or `.bat` on `PATH`. Relative `PATH` entries and directories
/// inside the workspace are skipped, so a repository cannot supply the program.
/// Anything else, and every name on other systems, is returned unchanged.
#[must_use]
pub fn resolve_cli(binary: &Path, workspace_root: &Path) -> PathBuf {
    #[cfg(windows)]
    return resolve_cli_in(binary, workspace_root, std::env::var_os("PATH").as_deref());
    #[cfg(not(windows))]
    {
        let _ = workspace_root;
        binary.to_path_buf()
    }
}

#[cfg(windows)]
fn resolve_cli_in(
    binary: &Path,
    workspace_root: &Path,
    path_var: Option<&std::ffi::OsStr>,
) -> PathBuf {
    let is_bare_name = binary.components().count() == 1 && binary.extension().is_none();
    let Some(path_var) = path_var.filter(|_| is_bare_name) else {
        return binary.to_path_buf();
    };
    let workspace = std::fs::canonicalize(workspace_root).ok();
    std::env::split_paths(path_var)
        .filter(|dir| dir.is_absolute())
        .filter(|dir| match (&workspace, std::fs::canonicalize(dir)) {
            (Some(workspace), Ok(real)) => !real.starts_with(workspace),
            (None, Ok(_)) => true,
            (_, Err(_)) => false,
        })
        .flat_map(|dir| ["exe", "cmd", "bat"].map(|ext| dir.join(binary).with_extension(ext)))
        .find(|candidate| candidate.is_file())
        .unwrap_or_else(|| binary.to_path_buf())
}

/// RAII wrapper around a spawned [`Child`] that guarantees the entire child
/// process tree is terminated when dropped.
pub struct ManagedChild {
    child: Child,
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
            if let Some(pid) = self.child.id()
                && let Ok(pgid) = i32::try_from(pid)
                && pgid > 0
            {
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

#[cfg(all(test, windows))]
mod resolve_tests {
    use super::resolve_cli_in;
    use std::ffi::OsString;
    use std::fs;
    use std::path::{Path, PathBuf};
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

        fn resolve(&self, binary: &str, path_dirs: &[&str]) -> PathBuf {
            let path_var: OsString =
                std::env::join_paths(path_dirs.iter().map(|d| self.base.join(d))).expect("PATH");
            resolve_cli_in(Path::new(binary), &self.base.join("ws"), Some(&path_var))
        }
    }

    impl Drop for Dirs {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.base);
        }
    }

    #[test]
    fn npm_cmd_shim_is_found_and_receives_its_arguments() {
        let dirs = Dirs::new("shim");
        // npm also installs a POSIX shell script without an extension.
        dirs.file("npm/fakecli", "#!/bin/sh\n");
        let shim = dirs.file("npm/fakecli.cmd", "@echo off\r\necho got:%*\r\n");
        let resolved = dirs.resolve("fakecli", &["npm"]);
        assert_eq!(resolved, shim);

        let output = Command::new(&resolved)
            .args(["app-server", "a b"])
            .output()
            .expect("run the shim");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("app-server"), "{stdout}");
        assert!(stdout.contains("a b"), "{stdout}");
    }

    #[test]
    fn path_order_wins_and_exe_precedes_cmd_in_one_directory() {
        let dirs = Dirs::new("order");
        let first = dirs.file("a/fakecli.cmd", "");
        dirs.file("b/fakecli.exe", "");
        dirs.file("b/fakecli.cmd", "");
        assert_eq!(dirs.resolve("fakecli", &["a", "b"]), first);
        assert_eq!(
            dirs.resolve("fakecli", &["b", "a"]),
            dirs.base.join("b/fakecli.exe")
        );
    }

    #[test]
    fn programs_in_the_workspace_or_relative_path_entries_are_never_used() {
        let dirs = Dirs::new("workspace");
        dirs.file("ws/bin/fakecli.cmd", "");
        assert_eq!(
            dirs.resolve("fakecli", &["ws", "ws/bin"]),
            Path::new("fakecli")
        );
        let relative = OsString::from(r".;bin");
        assert_eq!(
            resolve_cli_in(Path::new("fakecli"), &dirs.base.join("ws"), Some(&relative)),
            Path::new("fakecli")
        );
    }

    #[test]
    fn explicit_paths_and_extensions_are_left_alone() {
        let dirs = Dirs::new("explicit");
        dirs.file("npm/fakecli.cmd", "");
        for binary in [r"C:\tools\fakecli", "fakecli.exe"] {
            assert_eq!(dirs.resolve(binary, &["npm"]), Path::new(binary));
        }
    }
}
