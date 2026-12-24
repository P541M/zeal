//! Isolated invocations of the system `git` executable.

use crate::WorkspaceError;
use std::ffi::{OsStr, OsString};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

/// Oldest supported git: 2.32 introduced `GIT_CONFIG_GLOBAL`, which isolation relies on.
pub const MIN_GIT_VERSION: (u32, u32) = (2, 32);

const GIT_TIMEOUT: Duration = Duration::from_secs(120);

/// A verified `git` executable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitBinary {
    path: PathBuf,
}

impl GitBinary {
    /// Returns the absolute path of the executable.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Locates `git`, either at the absolute path `configured` or on `PATH`.
///
/// Relative `PATH` entries and executables inside `workspace_root` are ignored so
/// that a repository can never supply the binary Zeal runs.
pub fn find_git(
    configured: Option<&Path>,
    workspace_root: &Path,
) -> Result<GitBinary, WorkspaceError> {
    find_git_with_timeout(configured, workspace_root, GIT_TIMEOUT)
}

fn find_git_with_timeout(
    configured: Option<&Path>,
    workspace_root: &Path,
    timeout: Duration,
) -> Result<GitBinary, WorkspaceError> {
    let exe = if cfg!(windows) { "git.exe" } else { "git" };
    let candidates: Vec<PathBuf> = match configured {
        Some(path) if path.is_absolute() => vec![path.to_path_buf()],
        Some(path) => {
            return Err(WorkspaceError::GitUnavailable(format!(
                "configured git_binary '{}' is not an absolute path",
                path.display()
            )));
        }
        None => std::env::var_os("PATH")
            .map(|paths| {
                std::env::split_paths(&paths)
                    .filter(|dir| dir.is_absolute())
                    .map(|dir| dir.join(exe))
                    .collect()
            })
            .unwrap_or_default(),
    };

    let canonical_root = std::fs::canonicalize(workspace_root)
        .map_err(|err| WorkspaceError::io(workspace_root, err))?;
    let found = candidates.into_iter().find(|path| {
        path.is_file()
            && std::fs::canonicalize(path).is_ok_and(|real| !real.starts_with(&canonical_root))
    });
    let Some(path) = found else {
        return Err(WorkspaceError::GitUnavailable(
            "no git executable found outside the workspace".to_string(),
        ));
    };

    let mut cmd = Command::new(&path);
    cmd.arg("--version")
        .env_clear()
        .envs(isolated_base_env())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let output =
        run_with_timeout(&mut cmd, None, timeout).map_err(WorkspaceError::GitUnavailable)?;
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    match parse_version(&text) {
        Some(version) if version >= MIN_GIT_VERSION => Ok(GitBinary { path }),
        Some((major, minor)) => Err(WorkspaceError::GitUnavailable(format!(
            "git {major}.{minor} is too old; {}.{} or newer is required",
            MIN_GIT_VERSION.0, MIN_GIT_VERSION.1
        ))),
        None => Err(WorkspaceError::GitUnavailable(format!(
            "unexpected `git --version` output: {}",
            text.trim()
        ))),
    }
}

struct CmdOutput {
    status: std::process::ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

fn run_with_timeout(
    cmd: &mut Command,
    stdin: Option<Vec<u8>>,
    timeout: Duration,
) -> Result<CmdOutput, String> {
    let mut child = cmd.spawn().map_err(|err| err.to_string())?;
    let (Some(mut child_in), Some(mut child_out), Some(mut child_err)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        return Err("missing standard streams".to_string());
    };

    // The pipes are served by threads so a full pipe can never deadlock, and the
    // channel gives a timeout without polling.
    std::thread::spawn(move || {
        let _ = child_in.write_all(&stdin.unwrap_or_default());
    });
    let (err_tx, err_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = child_err.read_to_end(&mut buf);
        let _ = err_tx.send(buf);
    });
    let (out_tx, out_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let result = child_out.read_to_end(&mut buf).map(|_| buf);
        let _ = out_tx.send(result);
    });

    let stdout = match out_rx.recv_timeout(timeout) {
        Ok(result) => result.map_err(|err| err.to_string())?,
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("timed out after {}s", timeout.as_secs()));
        }
    };
    let status = child.wait().map_err(|err| err.to_string())?;
    let stderr = err_rx
        .recv_timeout(Duration::from_secs(5))
        .unwrap_or_default();
    Ok(CmdOutput {
        status,
        stdout,
        stderr,
    })
}

fn parse_version(text: &str) -> Option<(u32, u32)> {
    let mut parts = text.split_whitespace().nth(2)?.split('.');
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

/// The current environment without `GIT_*` and `ZEAL_*` variables.
fn isolated_base_env() -> Vec<(OsString, OsString)> {
    without_git_and_zeal_vars(std::env::vars_os())
}

fn without_git_and_zeal_vars(
    vars: impl Iterator<Item = (OsString, OsString)>,
) -> Vec<(OsString, OsString)> {
    vars.filter(|(key, _)| {
        let upper = key.to_string_lossy().to_ascii_uppercase();
        !upper.starts_with("GIT_") && !upper.starts_with("ZEAL_")
    })
    .collect()
}

/// Runs git against one shadow repository with all user configuration disabled.
#[derive(Debug)]
pub(crate) struct ShadowGit {
    pub git: GitBinary,
    pub git_dir: PathBuf,
    pub work_tree: PathBuf,
    /// Empty file standing in for every user-level config, ignore, and attributes file.
    pub empty_file: PathBuf,
}

impl ShadowGit {
    /// Runs one command with `index` as `GIT_INDEX_FILE` and returns its stdout.
    pub fn run<I, S>(
        &self,
        index: &Path,
        args: I,
        stdin: Option<Vec<u8>>,
    ) -> Result<Vec<u8>, WorkspaceError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.run_configured(index, args, stdin, false)
    }

    /// Runs a command with `core.ignorecase=true` on Windows (for listing and
    /// ignore checks).
    pub fn run_ignore_case<I, S>(
        &self,
        index: &Path,
        args: I,
        stdin: Option<Vec<u8>>,
    ) -> Result<Vec<u8>, WorkspaceError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.run_configured(index, args, stdin, cfg!(windows))
    }

    /// Runs `git check-ignore --no-index -z --stdin` inside `work_tree` with
    /// `excludes_file` as `core.excludesFile`. Returns ignored paths (empty when
    /// exit status is 1).
    pub fn check_ignore(
        &self,
        index: &Path,
        work_tree: &Path,
        excludes_file: &Path,
        stdin: Vec<u8>,
    ) -> Result<Vec<u8>, WorkspaceError> {
        let mut cmd = self.base_command(index, work_tree, work_tree, excludes_file, cfg!(windows));
        cmd.args(["check-ignore", "--no-index", "-z", "--stdin"]);
        let output = run_with_timeout(&mut cmd, Some(stdin), GIT_TIMEOUT).map_err(|detail| {
            WorkspaceError::Git {
                command: "check-ignore".to_string(),
                detail,
            }
        })?;
        // Exit code 0 = at least one ignored; 1 = none ignored; anything else = error.
        if output.status.success() || output.status.code() == Some(1) {
            return Ok(output.stdout);
        }
        let text: String = String::from_utf8_lossy(&output.stderr)
            .chars()
            .take(500)
            .collect();
        Err(WorkspaceError::Git {
            command: "check-ignore".to_string(),
            detail: format!("{}: {}", output.status, text.trim()),
        })
    }

    fn run_configured<I, S>(
        &self,
        index: &Path,
        args: I,
        stdin: Option<Vec<u8>>,
        ignore_case: bool,
    ) -> Result<Vec<u8>, WorkspaceError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let args: Vec<OsString> = args.into_iter().map(|a| a.as_ref().into()).collect();
        let name = args
            .first()
            .map(|a| a.to_string_lossy().into_owned())
            .unwrap_or_default();
        let fail = |detail: String| WorkspaceError::Git {
            command: name.clone(),
            detail,
        };

        let mut cmd = self.base_command(
            index,
            &self.work_tree,
            &self.git_dir,
            &self.empty_file,
            ignore_case,
        );
        cmd.args(&args);

        let output = run_with_timeout(&mut cmd, stdin, GIT_TIMEOUT).map_err(&fail)?;
        if !output.status.success() {
            let text: String = String::from_utf8_lossy(&output.stderr)
                .chars()
                .take(500)
                .collect();
            return Err(fail(format!("{}: {}", output.status, text.trim())));
        }
        Ok(output.stdout)
    }

    fn base_command(
        &self,
        index: &Path,
        work_tree: &Path,
        current_dir: &Path,
        excludes_file: &Path,
        ignore_case: bool,
    ) -> Command {
        let mut cmd = Command::new(self.git.path());
        cmd.env_clear().envs(isolated_base_env());
        cmd.env("GIT_DIR", &self.git_dir)
            .env("GIT_WORK_TREE", work_tree)
            .env("GIT_INDEX_FILE", index)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", &self.empty_file)
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("LC_ALL", "C");
        for role in ["AUTHOR", "COMMITTER"] {
            cmd.env(format!("GIT_{role}_NAME"), "zeal")
                .env(format!("GIT_{role}_EMAIL"), "zeal@localhost");
        }
        for (key, value) in [
            ("core.hooksPath", self.git_dir.join("no-hooks")),
            ("core.excludesFile", excludes_file.to_path_buf()),
            ("core.attributesFile", self.empty_file.clone()),
        ] {
            let mut setting = OsString::from(format!("{key}="));
            setting.push(value);
            cmd.arg("-c").arg(setting);
        }
        let ignore_case_cfg = if ignore_case {
            "core.ignorecase=true"
        } else {
            "core.ignorecase=false"
        };
        for setting in [
            "core.autocrlf=false",
            "core.safecrlf=false",
            "core.longpaths=true",
            ignore_case_cfg,
            "core.fsmonitor=false",
            "core.untrackedCache=false",
            "gc.auto=0",
        ] {
            cmd.arg("-c").arg(setting);
        }
        cmd.current_dir(current_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        cmd
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_platform_version_strings() {
        assert_eq!(parse_version("git version 2.45.0.windows.1"), Some((2, 45)));
        assert_eq!(
            parse_version("git version 2.39.5 (Apple Git-154)"),
            Some((2, 39))
        );
        assert_eq!(parse_version("nonsense"), None);
    }

    #[test]
    fn inherited_git_and_zeal_variables_are_dropped() {
        let vars = ["GIT_DIR", "git_config_parameters", "ZEAL_STATE_DIR", "PATH"]
            .map(|key| (OsString::from(key), OsString::from("v")));
        let kept = without_git_and_zeal_vars(vars.into_iter());
        assert_eq!(kept, [(OsString::from("PATH"), OsString::from("v"))]);
    }

    #[test]
    fn git_inside_the_workspace_is_never_used() {
        let ws = tempfile::TempDir::new().expect("tempdir");
        let planted = ws
            .path()
            .join(if cfg!(windows) { "git.exe" } else { "git" });
        std::fs::write(&planted, b"planted").expect("write");
        assert!(matches!(
            find_git(Some(&planted), ws.path()),
            Err(WorkspaceError::GitUnavailable(_))
        ));
        assert!(matches!(
            find_git(Some(Path::new("git")), ws.path()),
            Err(WorkspaceError::GitUnavailable(_))
        ));
    }

    #[test]
    fn git_version_check_times_out_if_binary_hangs() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(&ws).expect("ws");
        let fake_git = if cfg!(windows) {
            let p = dir.path().join("hang-git.cmd");
            std::fs::write(&p, "@echo off\r\nping -n 30 127.0.0.1 >nul\r\n").expect("write");
            p
        } else {
            let p = dir.path().join("hang-git.sh");
            std::fs::write(&p, "#!/bin/sh\nsleep 30\n").expect("write");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755))
                    .expect("chmod");
            }
            p
        };
        let err = find_git_with_timeout(Some(&fake_git), &ws, Duration::from_millis(300))
            .expect_err("must time out");
        assert!(
            matches!(&err, WorkspaceError::GitUnavailable(msg) if msg.contains("timed out")),
            "expected timeout error, got {err:?}"
        );
    }
}
