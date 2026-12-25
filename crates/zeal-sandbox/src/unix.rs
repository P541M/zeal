//! Unix baseline sandbox: process group kill-on-drop, macOS Seatbelt
//! (`sandbox-exec`), and Linux `bubblewrap` (`bwrap`).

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
            resource_quotas: false,
            restricted_token: false,
            fs_write_isolation: Path::new("/usr/bin/sandbox-exec").is_file(),
        }
    }
    #[cfg(target_os = "linux")]
    {
        SandboxCapabilities {
            process_tree_kill: true,
            resource_quotas: false,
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

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn canonicalize_policy_for_runtime(policy: &SandboxPolicy) -> SandboxPolicy {
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let mut resolved = policy.clone();
    if !resolved.workspace_root.as_os_str().is_empty() {
        resolved.workspace_root = canon(&resolved.workspace_root);
    }
    if !resolved.temp_dir.as_os_str().is_empty() {
        resolved.temp_dir = canon(&resolved.temp_dir);
    }
    resolved.extra_writable_roots = resolved
        .extra_writable_roots
        .iter()
        // `bwrap` fails on a path that does not exist.
        .filter(|p| p.exists())
        .map(|p| canon(p))
        .collect();
    // A path that contains the workspace cannot be hidden without hiding the workspace.
    let workspace = resolved.workspace_root.clone();
    resolved.denied_read_paths = resolved
        .denied_read_paths
        .iter()
        .map(|p| canon(p))
        .filter(|p| !workspace.starts_with(p))
        .collect();
    resolved
}

/// Wraps `(program, args)` with `sandbox-exec` (macOS) or `bwrap` (Linux) when
/// `policy.mode != SandboxMode::Off` and the platform wrapper binary is installed.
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
        if Path::new("/usr/bin/sandbox-exec").is_file() {
            let resolved = canonicalize_policy_for_runtime(policy);
            let profile = build_seatbelt_profile(&resolved);
            let mut argv = vec!["-p".to_string(), profile, program.to_string()];
            argv.extend(args.iter().cloned());
            let _ = build_bwrap_args;
            return Some(("/usr/bin/sandbox-exec".to_string(), argv));
        }
        let _ = (build_bwrap_args, build_seatbelt_profile, program, args);
        None
    }

    #[cfg(target_os = "linux")]
    {
        if let Some(bwrap) = find_in_path("bwrap") {
            let mut resolved = canonicalize_policy_for_runtime(policy);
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
            let mut argv = build_bwrap_args(&resolved, program, args);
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
            let _ = build_seatbelt_profile;
            return Some((bwrap.to_string_lossy().into_owned(), argv));
        }
        let _ = (build_seatbelt_profile, build_bwrap_args, program, args);
        None
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (build_bwrap_args, build_seatbelt_profile, program, args);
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
