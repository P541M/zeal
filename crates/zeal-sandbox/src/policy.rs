//! Sandbox policy definition, validation, environment scrubbing, and Unix
//! profile/argv generators.

use crate::SandboxError;
use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use zeal_protocol::SandboxMode;

/// Honest report of which OS sandbox enforcement layers are active on the
/// current platform.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxCapabilities {
    pub process_tree_kill: bool,
    pub resource_quotas: bool,
    pub restricted_token: bool,
    pub fs_write_isolation: bool,
}

/// Cross-platform sandbox policy applied to a spawned child process tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxPolicy {
    pub mode: SandboxMode,
    pub workspace_root: PathBuf,
    pub temp_dir: PathBuf,
    pub extra_writable_roots: Vec<PathBuf>,
    /// Paths that stay writable in every mode (including `ReadOnly`), except
    /// where masked by `denied_read_paths`. Used for the active external
    /// agent's own state directory.
    pub always_writable_roots: Vec<PathBuf>,
    pub denied_read_paths: Vec<PathBuf>,
    pub allow_network: bool,
    pub max_memory_bytes: Option<u64>,
    pub max_processes: Option<u32>,
}

impl SandboxPolicy {
    /// Policy with sandboxing disabled (still performs `ZEAL_*` env scrubbing
    /// and process-tree kill-on-drop).
    #[must_use]
    pub fn off() -> Self {
        Self {
            mode: SandboxMode::Off,
            workspace_root: PathBuf::new(),
            temp_dir: PathBuf::new(),
            extra_writable_roots: Vec::new(),
            always_writable_roots: Vec::new(),
            denied_read_paths: Vec::new(),
            allow_network: true,
            max_memory_bytes: None,
            max_processes: None,
        }
    }

    /// Convenience constructor scoping a sandbox to `workspace_root` and an
    /// isolated `temp_dir` with network allowed and no default hard quotas.
    #[must_use]
    pub fn for_workspace(mode: SandboxMode, workspace_root: PathBuf, temp_dir: PathBuf) -> Self {
        Self {
            mode,
            workspace_root,
            temp_dir,
            extra_writable_roots: Vec::new(),
            always_writable_roots: Vec::new(),
            denied_read_paths: Vec::new(),
            allow_network: true,
            max_memory_bytes: None,
            max_processes: None,
        }
    }
}

/// Validates `policy`. Fails closed whenever `mode != SandboxMode::Off` and any
/// required path or quota is invalid.
pub fn validate_policy(policy: &SandboxPolicy) -> Result<(), SandboxError> {
    if policy.mode == SandboxMode::Off {
        return Ok(());
    }

    if policy.workspace_root.as_os_str().is_empty() {
        return Err(SandboxError::InvalidPolicy(
            "workspace_root must not be empty when sandbox mode is enabled".to_string(),
        ));
    }
    validate_path_chars("workspace_root", &policy.workspace_root)?;
    if !policy.workspace_root.is_dir() {
        return Err(SandboxError::InvalidPolicy(format!(
            "workspace_root '{}' does not exist or is not a directory",
            policy.workspace_root.display()
        )));
    }

    if policy.temp_dir.as_os_str().is_empty() {
        return Err(SandboxError::InvalidPolicy(
            "temp_dir must not be empty when sandbox mode is enabled".to_string(),
        ));
    }
    validate_path_chars("temp_dir", &policy.temp_dir)?;

    for path in &policy.extra_writable_roots {
        validate_path_chars("extra_writable_roots", path)?;
    }
    for path in &policy.always_writable_roots {
        validate_path_chars("always_writable_roots", path)?;
    }
    for path in &policy.denied_read_paths {
        validate_path_chars("denied_read_paths", path)?;
    }

    if policy.max_memory_bytes == Some(0) {
        return Err(SandboxError::InvalidPolicy(
            "max_memory_bytes must be greater than zero".to_string(),
        ));
    }
    if policy.max_processes == Some(0) {
        return Err(SandboxError::InvalidPolicy(
            "max_processes must be greater than zero".to_string(),
        ));
    }

    Ok(())
}

/// Refuses limits that would silently not apply. The default mode is let through
/// without write isolation, because no system but Unix has it yet.
pub fn check_enforceable(
    policy: &SandboxPolicy,
    capabilities: SandboxCapabilities,
) -> Result<(), SandboxError> {
    // The wrapper that isolates writes is also the one that cuts the network.
    if policy.mode == SandboxMode::Off || capabilities.fs_write_isolation {
        return Ok(());
    }
    if policy.mode == SandboxMode::ReadOnly {
        return Err(SandboxError::SetupFailed(
            "sandbox mode 'read_only' cannot be enforced on this system".to_string(),
        ));
    }
    if !policy.allow_network {
        return Err(SandboxError::SetupFailed(
            "sandbox setting 'allow_network = false' cannot be enforced on this system".to_string(),
        ));
    }
    Ok(())
}

fn validate_path_chars(field: &str, path: &Path) -> Result<(), SandboxError> {
    let text = path.to_string_lossy();
    if text.contains('\0') || text.contains('\n') || text.contains('\r') {
        return Err(SandboxError::InvalidPolicy(format!(
            "{field} path contains forbidden control characters"
        )));
    }
    Ok(())
}

/// Strips Windows verbatim (`\\?\` / `\\?\UNC\`) prefixes so tools like
/// `cmd.exe` accept `TEMP`/`TMP` values cleanly.
#[must_use]
pub fn clean_temp_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    if cfg!(windows) {
        if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
            return format!(r"\\{unc}");
        }
        if let Some(stripped) = raw.strip_prefix(r"\\?\") {
            return stripped.to_string();
        }
    }
    raw.into_owned()
}

/// Scrubs all `ZEAL_*` control environment variables (case-insensitively) and
/// redirects `TEMP`/`TMP`/`TMPDIR` to `policy.temp_dir` when non-empty.
#[must_use]
pub fn build_env(policy: &SandboxPolicy, base_env: Vec<(String, String)>) -> Vec<(String, String)> {
    let isolate_tmp = !policy.temp_dir.as_os_str().is_empty();
    let mut env: Vec<(String, String)> = base_env
        .into_iter()
        .filter(|(k, _)| {
            let upper = k.to_ascii_uppercase();
            if upper.starts_with("ZEAL_") {
                return false;
            }
            if isolate_tmp && matches!(upper.as_str(), "TEMP" | "TMP" | "TMPDIR") {
                return false;
            }
            true
        })
        .collect();

    if isolate_tmp {
        let tmp = clean_temp_path(&policy.temp_dir);
        env.push(("TEMP".to_string(), tmp.clone()));
        env.push(("TMP".to_string(), tmp.clone()));
        env.push(("TMPDIR".to_string(), tmp));
    }

    env
}

/// Scrubs all `ZEAL_*` control environment variables (case-insensitively) from
/// `OsString` pairs without losing non-UTF-8 values, and redirects
/// `TEMP`/`TMP`/`TMPDIR` to `policy.temp_dir` when sandboxing is enabled.
#[must_use]
pub fn build_env_os(
    policy: &SandboxPolicy,
    base_env: Vec<(OsString, OsString)>,
) -> Vec<(OsString, OsString)> {
    let isolate_tmp = policy.mode != SandboxMode::Off && !policy.temp_dir.as_os_str().is_empty();
    let mut env: Vec<(OsString, OsString)> = base_env
        .into_iter()
        .filter(|(k, _)| {
            let upper = k.to_string_lossy().to_ascii_uppercase();
            if upper.starts_with("ZEAL_") {
                return false;
            }
            if isolate_tmp && matches!(upper.as_str(), "TEMP" | "TMP" | "TMPDIR") {
                return false;
            }
            true
        })
        .collect();

    if isolate_tmp {
        let tmp = OsString::from(clean_temp_path(&policy.temp_dir));
        env.push((OsString::from("TEMP"), tmp.clone()));
        env.push((OsString::from("TMP"), tmp.clone()));
        env.push((OsString::from("TMPDIR"), tmp));
    }

    env
}

/// Splits the denied paths into those that contain the workspace and the others. The first
/// kind is hidden before the workspace is made visible again, the second kind after it.
fn split_denied_paths(policy: &SandboxPolicy) -> (Vec<&Path>, Vec<&Path>) {
    policy
        .denied_read_paths
        .iter()
        .map(PathBuf::as_path)
        .filter(|path| !path.as_os_str().is_empty())
        .partition(|path| policy.workspace_root.starts_with(path))
}

/// Generates a macOS Seatbelt (`sandbox-exec -p`) profile scoping writes to the
/// workspace (in `WorkspaceWrite` mode) plus temp/extra roots, denying configured
/// secret read paths, and optionally denying network access.
#[must_use]
pub fn build_seatbelt_profile(policy: &SandboxPolicy) -> String {
    let mut lines = vec![
        "(version 1)".to_string(),
        "(allow default)".to_string(),
        "(deny file-write*)".to_string(),
    ];

    let mut write_rules = Vec::new();
    if policy.mode == SandboxMode::WorkspaceWrite && !policy.workspace_root.as_os_str().is_empty() {
        write_rules.push(format!(
            "(subpath \"{}\")",
            escape_seatbelt_path(&policy.workspace_root)
        ));
    }
    if !policy.temp_dir.as_os_str().is_empty() {
        write_rules.push(format!(
            "(subpath \"{}\")",
            escape_seatbelt_path(&policy.temp_dir)
        ));
    }
    for root in &policy.always_writable_roots {
        if !root.as_os_str().is_empty() {
            write_rules.push(format!("(subpath \"{}\")", escape_seatbelt_path(root)));
        }
    }
    if policy.mode == SandboxMode::WorkspaceWrite {
        for extra in &policy.extra_writable_roots {
            if !extra.as_os_str().is_empty() {
                write_rules.push(format!("(subpath \"{}\")", escape_seatbelt_path(extra)));
            }
        }
    }
    write_rules.push("(literal \"/dev/null\")".to_string());
    write_rules.push("(literal \"/dev/tty\")".to_string());
    write_rules.push("(literal \"/dev/ptmx\")".to_string());
    lines.push(format!("(allow file-write* {})", write_rules.join(" ")));

    // The last matching rule applies.
    let deny_read = |path: &Path| {
        format!(
            "(deny file-read* (subpath \"{}\"))",
            escape_seatbelt_path(path)
        )
    };
    let deny_write = |path: &Path| {
        format!(
            "(deny file-write* (subpath \"{}\"))",
            escape_seatbelt_path(path)
        )
    };
    let (around_workspace, others) = split_denied_paths(policy);
    if !around_workspace.is_empty() {
        lines.extend(around_workspace.iter().map(|path| deny_read(path)));
        lines.push(format!(
            "(allow file-read* (subpath \"{}\"))",
            escape_seatbelt_path(&policy.workspace_root)
        ));
        // Finding the workspace needs the attributes of the folders above it, not their content.
        for parent in policy.workspace_root.ancestors().skip(1) {
            if around_workspace.iter().any(|path| parent.starts_with(path)) {
                lines.push(format!(
                    "(allow file-read-metadata (literal \"{}\"))",
                    escape_seatbelt_path(parent)
                ));
            }
        }
    }
    for path in others {
        lines.push(deny_read(path));
        lines.push(deny_write(path));
    }

    if !policy.allow_network {
        lines.push("(deny network*)".to_string());
    }

    lines.join("\n")
}

fn escape_seatbelt_path(path: &Path) -> String {
    path.to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
}

/// Generates Linux `bubblewrap` (`bwrap`) CLI arguments scoping filesystem
/// writes, masking `denied_read_paths` with `--tmpfs`, and optionally unsharing
/// the network namespace.
#[must_use]
pub fn build_bwrap_args(policy: &SandboxPolicy, program: &str, args: &[String]) -> Vec<String> {
    let mut out = vec![
        "--die-with-parent".to_string(),
        "--ro-bind".to_string(),
        "/".to_string(),
        "/".to_string(),
        "--dev".to_string(),
        "/dev".to_string(),
        "--proc".to_string(),
        "/proc".to_string(),
    ];

    let (around_workspace, others) = split_denied_paths(policy);
    let hide = |path: &Path| ["--tmpfs".to_string(), path.to_string_lossy().into_owned()];
    out.extend(around_workspace.into_iter().flat_map(hide));

    if !policy.workspace_root.as_os_str().is_empty() {
        let ws = policy.workspace_root.to_string_lossy().into_owned();
        let flag = if policy.mode == SandboxMode::WorkspaceWrite {
            "--bind"
        } else {
            "--ro-bind"
        };
        out.push(flag.to_string());
        out.push(ws.clone());
        out.push(ws);
    }

    if !policy.temp_dir.as_os_str().is_empty() {
        let tmp = policy.temp_dir.to_string_lossy().into_owned();
        out.push("--bind".to_string());
        out.push(tmp.clone());
        out.push(tmp);
    }

    for root in &policy.always_writable_roots {
        if !root.as_os_str().is_empty() {
            let p = root.to_string_lossy().into_owned();
            out.push("--bind".to_string());
            out.push(p.clone());
            out.push(p);
        }
    }

    if policy.mode == SandboxMode::WorkspaceWrite {
        for extra in &policy.extra_writable_roots {
            if !extra.as_os_str().is_empty() {
                let p = extra.to_string_lossy().into_owned();
                out.push("--bind".to_string());
                out.push(p.clone());
                out.push(p);
            }
        }
    }

    out.extend(others.into_iter().flat_map(hide));

    if !policy.allow_network {
        out.push("--unshare-net".to_string());
    }

    out.push("--".to_string());
    out.push(program.to_string());
    out.extend(args.iter().cloned());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_that_would_not_apply_are_refused() {
        let policy = |mode, allow_network| SandboxPolicy {
            allow_network,
            ..SandboxPolicy::for_workspace(mode, PathBuf::from("ws"), PathBuf::from("tmp"))
        };
        let system = |fs_write_isolation| SandboxCapabilities {
            process_tree_kill: true,
            resource_quotas: true,
            restricted_token: false,
            fs_write_isolation,
        };
        for (mode, allow_network) in [
            (SandboxMode::ReadOnly, true),
            (SandboxMode::WorkspaceWrite, false),
        ] {
            let policy = policy(mode, allow_network);
            assert!(check_enforceable(&policy, system(true)).is_ok());
            assert!(matches!(
                check_enforceable(&policy, system(false)),
                Err(SandboxError::SetupFailed(_))
            ));
        }
        for mode in [SandboxMode::Off, SandboxMode::WorkspaceWrite] {
            assert!(check_enforceable(&policy(mode, true), system(false)).is_ok());
        }
    }

    #[test]
    fn build_env_os_preserves_non_utf8_and_respects_mode_off() {
        #[cfg(windows)]
        let raw_val = {
            use std::os::windows::ffi::OsStringExt;
            OsString::from_wide(&[0xD800, b'x' as u16])
        };
        #[cfg(unix)]
        let raw_val = {
            use std::os::unix::ffi::OsStringExt;
            OsString::from_vec(vec![0xff, b'x'])
        };

        let base = vec![
            (OsString::from("RAW_NON_UTF8"), raw_val.clone()),
            (OsString::from("ZEAL_TOKEN"), OsString::from("secret")),
            (OsString::from("TEMP"), OsString::from("/orig/tmp")),
        ];

        // Mode Off does not redirect TEMP even if temp_dir is set, but still scrubs ZEAL_*.
        let off = SandboxPolicy::for_workspace(
            SandboxMode::Off,
            PathBuf::from("ws"),
            PathBuf::from("unused-tmp"),
        );
        let off_env = build_env_os(&off, base.clone());
        assert!(off_env.iter().all(|(k, _)| {
            !k.to_string_lossy()
                .to_ascii_uppercase()
                .starts_with("ZEAL_")
        }));
        assert!(
            off_env
                .iter()
                .any(|(k, v)| k == "RAW_NON_UTF8" && *v == raw_val)
        );
        assert!(off_env.iter().any(|(k, v)| k == "TEMP" && v == "/orig/tmp"));

        // Mode WorkspaceWrite preserves non-UTF-8 and redirects TEMP/TMP/TMPDIR.
        let active = SandboxPolicy::for_workspace(
            SandboxMode::WorkspaceWrite,
            PathBuf::from("ws"),
            PathBuf::from("/sbx/tmp"),
        );
        let active_env = build_env_os(&active, base);
        assert!(
            active_env
                .iter()
                .any(|(k, v)| k == "RAW_NON_UTF8" && *v == raw_val)
        );
        for var in ["TEMP", "TMP", "TMPDIR"] {
            assert!(
                active_env.iter().any(|(k, v)| k == var && v == "/sbx/tmp"),
                "expected {var}=/sbx/tmp in {active_env:?}"
            );
        }
    }
}
