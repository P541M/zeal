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
    return resolve_cli_in(binary, workspace_root, std::env::var_os("PATH").as_deref());
    #[cfg(not(windows))]
    return resolve_cli_unix(binary, workspace_root, std::env::var_os("PATH").as_deref());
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

#[cfg(windows)]
fn resolve_cli_in(
    binary: &Path,
    workspace_root: &Path,
    path_var: Option<&std::ffi::OsStr>,
) -> io::Result<PathBuf> {
    if binary.components().count() != 1 {
        return Ok(binary.to_path_buf());
    }
    let names: Vec<PathBuf> = if binary.extension().is_some() {
        vec![binary.to_path_buf()]
    } else {
        ["exe", "cmd", "bat"]
            .map(|ext| binary.with_extension(ext))
            .to_vec()
    };
    let workspace = std::fs::canonicalize(workspace_root).ok();
    std::env::split_paths(path_var.unwrap_or_default())
        .filter(|dir| dir.is_absolute())
        .filter(|dir| match (&workspace, std::fs::canonicalize(dir)) {
            (Some(workspace), Ok(real)) => !real.starts_with(workspace),
            (None, Ok(_)) => true,
            (_, Err(_)) => false,
        })
        .flat_map(|dir| names.iter().map(move |name| dir.join(name)))
        .find(|candidate| candidate.is_file())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "program not found on PATH outside the workspace",
            )
        })
}

/// RAII wrapper around a spawned [`Child`] backed by [`zeal_sandbox::SandboxedChild`]
/// guaranteeing the entire child process tree is terminated when dropped.
pub struct ManagedChild {
    inner: zeal_sandbox::SandboxedChild,
}

impl ManagedChild {
    /// Spawns `cmd` inside a dedicated Windows Job Object (with
    /// `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`) on Windows or a dedicated process
    /// group on Unix, using [`zeal_sandbox::SandboxPolicy::off`].
    pub fn spawn(cmd: &mut Command) -> io::Result<Self> {
        Self::spawn_sandboxed(cmd, &zeal_sandbox::SandboxPolicy::off())
            .map_err(|err| io::Error::other(err.to_string()))
    }

    /// Spawns `cmd` under `policy` via [`zeal_sandbox::SandboxRunner`], failing
    /// closed on invalid policy or sandbox setup failure.
    pub fn spawn_sandboxed(
        cmd: &mut Command,
        policy: &zeal_sandbox::SandboxPolicy,
    ) -> Result<Self, zeal_sandbox::SandboxError> {
        let inner = zeal_sandbox::SandboxRunner::spawn(cmd, policy)?;
        Ok(Self { inner })
    }

    /// Returns the OS process ID of the root child process, if still available.
    #[must_use]
    pub fn id(&self) -> Option<u32> {
        self.inner.id()
    }

    /// Returns a mutable reference to the inner [`Child`] (e.g., to take stdio pipes).
    pub fn child_mut(&mut self) -> &mut Child {
        self.inner.child_mut()
    }

    /// Terminates the entire child process tree immediately.
    pub fn kill_tree(&mut self) {
        self.inner.kill_tree();
    }

    /// Waits for the root child process to exit.
    pub async fn wait(&mut self) -> io::Result<std::process::ExitStatus> {
        self.inner.wait().await
    }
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
        let vars = std::env::vars()
            .filter(|(name, _)| !name.eq_ignore_ascii_case("NoDefaultCurrentDirectoryInExePath"))
            .collect();
        super::apply_env(&mut cmd, vars);
        let output = cmd.output().await.expect("run the shim");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(!stdout.contains("hijacked"), "{stdout}");
        assert!(!output.status.success());
    }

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

    #[test]
    fn explicit_paths_are_left_alone_and_extensions_are_respected() {
        let dirs = Dirs::new("explicit");
        let shim = dirs.file("npm/fakecli.cmd", "");
        let path = r"C:\tools\fakecli";
        assert_eq!(dirs.resolve(path, &["npm"]), Some(PathBuf::from(path)));
        assert_eq!(dirs.resolve("fakecli.cmd", &["npm"]), Some(shim));
        assert_eq!(dirs.resolve("fakecli.exe", &["npm"]), None);
    }
}
