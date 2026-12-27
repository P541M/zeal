//! Unix baseline sandbox: process group kill-on-drop, macOS Seatbelt
//! (`sandbox-exec`), and Linux `bubblewrap` (`bwrap`).

use crate::policy::{SandboxCapabilities, SandboxPolicy};
use crate::{SandboxError, SandboxedChild};
use tokio::process::Command;
use zeal_protocol::SandboxMode;

#[must_use]
pub fn capabilities() -> SandboxCapabilities {
    // Whether the wrapper is there, which isolates writes; whether the network can be
    // limited; and whether the filter can be put on a process.
    #[cfg(target_os = "macos")]
    let (wrapper, network, filter) = {
        let wrapper = std::path::Path::new("/usr/bin/sandbox-exec").is_file();
        (wrapper, wrapper, false)
    };
    // On Linux, the launcher sets the filter and relays to the proxy. `bwrap` alone does not
    // limit the network: Unix sockets with a path lead out of its network namespace.
    #[cfg(target_os = "linux")]
    let (wrapper, network, filter) = {
        let wrapper = find_in_path("bwrap").is_some();
        let filter =
            wrapper && crate::exec::launcher().is_some() && crate::seccomp::native_arch().is_some();
        (wrapper, filter, filter)
    };
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let (wrapper, network, filter) = (false, false, false);

    SandboxCapabilities {
        process_tree_kill: true,
        resource_quotas: false,
        restricted_token: false,
        fs_write_isolation: wrapper,
        network_block: network,
        network_allowlist: network,
        syscall_filter: filter,
        app_container: false,
    }
}

#[cfg(target_os = "linux")]
fn find_in_path(name: &str) -> Option<std::path::PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    std::env::split_paths(&path_var)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|p| p.is_file())
}

/// Wraps `(program, args)` with `sandbox-exec` (macOS) or `bwrap` (Linux) when
/// `policy.mode != SandboxMode::Off` and the platform wrapper binary is installed. On Linux,
/// the launcher is inside the wrapper when the network is limited or the system call filter
/// is active. [`capabilities`] tells whether that is possible, and callers check it first.
#[must_use]
pub fn wrap_command_argv(
    policy: &SandboxPolicy,
    program: &str,
    args: &[String],
) -> Option<(String, Vec<String>)> {
    if policy.mode == SandboxMode::Off {
        return None;
    }

    #[cfg(target_os = "macos")]
    {
        if std::path::Path::new("/usr/bin/sandbox-exec").is_file() {
            let argv = crate::policy::build_seatbelt_args(&policy.resolved(), program, args);
            return Some(("/usr/bin/sandbox-exec".to_string(), argv));
        }
        None
    }

    #[cfg(target_os = "linux")]
    {
        if let Some(bwrap) = find_in_path("bwrap") {
            let mut resolved = policy.resolved();
            // Only mount --tmpfs for existing directories; mask existing files with
            // --ro-bind /dev/null and skip non-existent paths so --ro-bind / / never
            // fails with EROFS/ENOTDIR.
            let mut denied_dirs = Vec::new();
            let mut denied_files = Vec::new();
            for p in std::mem::take(&mut resolved.denied_read_paths) {
                if p.is_dir() {
                    denied_dirs.push(p);
                } else if p.is_file() {
                    denied_files.push(p);
                }
            }
            resolved.denied_read_paths = denied_dirs;
            let filter = resolved.syscall_filter != Some(false) && capabilities().syscall_filter;
            let mut argv = match crate::exec::launcher() {
                Some(launcher) => {
                    let launcher =
                        std::fs::canonicalize(launcher).unwrap_or_else(|_| launcher.to_path_buf());
                    crate::policy::build_bwrap_launch_args(
                        &resolved, &launcher, filter, program, args,
                    )
                }
                // A policy that limits the network was refused before.
                None => crate::policy::build_bwrap_args(&resolved, program, args),
            };
            if !denied_files.is_empty()
                && let Some(sep_idx) = argv.iter().position(|a| a == "--")
            {
                let mut inserts = Vec::new();
                for file in denied_files {
                    inserts.push("--ro-bind".to_string());
                    inserts.push("/dev/null".to_string());
                    inserts.push(file.to_string_lossy().into_owned());
                }
                argv.splice(sep_idx..sep_idx, inserts);
            }
            return Some((bwrap.to_string_lossy().into_owned(), argv));
        }
        None
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (program, args);
        None
    }
}

fn wrap_unix_command(cmd: &mut Command, policy: &SandboxPolicy) -> Option<Command> {
    if policy.mode == SandboxMode::Off {
        return None;
    }

    let std_cmd = cmd.as_std();
    let program = std_cmd.get_program().to_string_lossy().into_owned();
    let args: Vec<String> = std_cmd
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();

    let (wrap_prog, wrap_args) = wrap_command_argv(policy, &program, &args)?;
    let mut wrapped = Command::new(wrap_prog);
    wrapped.args(&wrap_args);
    if let Some(cwd) = std_cmd.get_current_dir() {
        wrapped.current_dir(cwd);
    }
    wrapped
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    wrapped.env_clear();
    for (k, v) in std_cmd.get_envs() {
        if let Some(val) = v {
            wrapped.env(k, val);
        }
    }
    Some(wrapped)
}

pub(crate) fn spawn_platform(
    cmd: &mut Command,
    policy: &SandboxPolicy,
) -> Result<SandboxedChild, SandboxError> {
    let mut wrapped = wrap_unix_command(cmd, policy);
    let target = wrapped.as_mut().unwrap_or(cmd);
    target.process_group(0);

    let child = target.spawn()?;
    let pgid = child.id().and_then(|pid| i32::try_from(pid).ok());
    Ok(SandboxedChild { child, pgid })
}

pub(crate) fn kill_process_group(pgid: i32) {
    if pgid > 0 {
        // SAFETY: sending SIGKILL to the negative process group created via `process_group(0)`.
        unsafe {
            libc::kill(-pgid, libc::SIGKILL);
        }
    }
}
