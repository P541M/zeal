//! Unix baseline sandbox: process group kill-on-drop, macOS Seatbelt
//! (`sandbox-exec`), Linux `bubblewrap` (`bwrap`), and `RLIMIT_AS` memory caps.

use crate::policy::{SandboxCapabilities, SandboxPolicy, build_bwrap_args, build_seatbelt_profile};
use crate::{SandboxError, SandboxedChild};
use std::path::Path;
use tokio::process::Command;
use zeal_protocol::SandboxMode;

#[must_use]
pub fn capabilities() -> SandboxCapabilities {
    #[cfg(target_os = "macos")]
    {
        SandboxCapabilities {
            process_tree_kill: true,
            resource_quotas: true,
            restricted_token: false,
            fs_write_isolation: Path::new("/usr/bin/sandbox-exec").is_file(),
        }
    }
    #[cfg(target_os = "linux")]
    {
        SandboxCapabilities {
            process_tree_kill: true,
            resource_quotas: true,
            restricted_token: false,
            fs_write_isolation: find_in_path("bwrap").is_some(),
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        SandboxCapabilities {
            process_tree_kill: true,
            resource_quotas: false,
            restricted_token: false,
            fs_write_isolation: false,
        }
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

    #[cfg(target_os = "macos")]
    let wrapper = if Path::new("/usr/bin/sandbox-exec").is_file() {
        let profile = build_seatbelt_profile(policy);
        let mut wrapped = Command::new("/usr/bin/sandbox-exec");
        wrapped.arg("-p").arg(profile).arg(&program).args(&args);
        Some(wrapped)
    } else {
        let _ = (build_bwrap_args, &program, &args);
        None
    };

    #[cfg(target_os = "linux")]
    let wrapper = if let Some(bwrap) = find_in_path("bwrap") {
        let bwrap_args = build_bwrap_args(policy, &program, &args);
        let mut wrapped = Command::new(bwrap);
        wrapped.args(&bwrap_args);
        Some(wrapped)
    } else {
        let _ = (build_seatbelt_profile, &program, &args);
        None
    };

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let wrapper: Option<Command> = {
        let _ = (build_bwrap_args, build_seatbelt_profile, &program, &args);
        None
    };

    if let Some(mut wrapped) = wrapper {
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
        return Some(wrapped);
    }
    let _ = Path::new("");
    None
}

pub(crate) fn spawn_platform(
    cmd: &mut Command,
    policy: &SandboxPolicy,
) -> Result<SandboxedChild, SandboxError> {
    let mut wrapped = wrap_unix_command(cmd, policy);
    let target = wrapped.as_mut().unwrap_or(cmd);
    target.process_group(0);

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if policy.mode != SandboxMode::Off
        && let Some(max_mem) = policy.max_memory_bytes
    {
        // SAFETY: `pre_exec` only calls async-signal-safe `setrlimit(2)`.
        unsafe {
            target.pre_exec(move || {
                let lim = libc::rlimit {
                    rlim_cur: max_mem as libc::rlim_t,
                    rlim_max: max_mem as libc::rlim_t,
                };
                if libc::setrlimit(libc::RLIMIT_AS, &lim) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }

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
