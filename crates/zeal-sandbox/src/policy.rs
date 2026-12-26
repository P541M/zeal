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
    /// Writable roots that had no link in their path when the policy was built. They are
    /// left out as soon as one leads somewhere else, because a sandboxed process can have
    /// replaced a directory with a link.
    pub fixed_roots: Vec<PathBuf>,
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
            fixed_roots: Vec::new(),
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
            fixed_roots: Vec::new(),
            denied_read_paths: Vec::new(),
            allow_network: true,
            max_memory_bytes: None,
            max_processes: None,
        }
    }

    /// The policy with the real path of everything it names, for the process that is about
    /// to start. Leaves out writable roots that do not exist, on which `bwrap` fails.
    #[cfg_attr(windows, allow(dead_code))]
    pub(crate) fn resolved(&self) -> Self {
        let canon =
            |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let non_empty = |path: &Path| {
            if path.as_os_str().is_empty() {
                PathBuf::new()
            } else {
                canon(path)
            }
        };
        let writable = |roots: &[PathBuf]| {
            roots
                .iter()
                .filter_map(|root| {
                    let real = std::fs::canonicalize(root).ok()?;
                    (real == *root || !self.fixed_roots.contains(root)).then_some(real)
                })
                .collect()
        };
        Self {
            workspace_root: non_empty(&self.workspace_root),
            temp_dir: non_empty(&self.temp_dir),
            extra_writable_roots: writable(&self.extra_writable_roots),
            always_writable_roots: writable(&self.always_writable_roots),
            denied_read_paths: self.denied_read_paths.iter().map(|p| canon(p)).collect(),
            ..self.clone()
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
    if is_replaced_worktree(&policy.workspace_root) {
        return Err(SandboxError::InvalidPolicy(format!(
            "worktree '{}' leads through a link",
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

/// Whether `root` is a worktree that Zeal made, but a link by now. An agent that works in the
/// repository can write there, and could choose what the agent in the worktree may change.
fn is_replaced_worktree(root: &Path) -> bool {
    let is_link = |path: &Path| {
        // Without the separator at the end, which would follow the link.
        std::fs::symlink_metadata(path.components().collect::<PathBuf>())
            .is_ok_and(|meta| meta.is_symlink())
    };
    root.parent()
        .filter(|dir| dir.ends_with(Path::new(".zeal").join("worktrees")))
        .is_some_and(|dir| is_link(root) || is_link(dir) || dir.parent().is_some_and(is_link))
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

/// What a sandboxed process may do below a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Access {
    Denied,
    ReadOnly,
    Writable,
}

struct PathRule<'a> {
    path: &'a Path,
    access: Access,
}

/// Rules for the paths of `policy`, in the order in which they must be applied: a deeper
/// path comes later and wins, so a path can be opened again inside a denied one, and hidden
/// inside a writable one. For the same path, the workspace and the temporary directory win
/// over a denied path.
///
/// Other writable roots never open a denied path again: they come from the user's settings
/// or are shared between sessions.
fn path_rules(policy: &SandboxPolicy) -> Vec<PathRule<'_>> {
    fn present(paths: &[PathBuf]) -> impl Iterator<Item = &Path> {
        paths
            .iter()
            .map(PathBuf::as_path)
            .filter(|path| !path.as_os_str().is_empty())
    }
    let rule = |path, access| PathRule { path, access };
    let extra: &[PathBuf] = if policy.mode == SandboxMode::WorkspaceWrite {
        &policy.extra_writable_roots
    } else {
        &[]
    };
    let workspace = if policy.mode == SandboxMode::WorkspaceWrite {
        Access::Writable
    } else {
        Access::ReadOnly
    };

    let mut rules: Vec<PathRule<'_>> = present(&policy.denied_read_paths)
        .map(|path| rule(path, Access::Denied))
        .collect();
    rules.extend(
        present(&policy.always_writable_roots)
            .chain(present(extra))
            .filter(|root| !present(&policy.denied_read_paths).any(|path| root.starts_with(path)))
            .map(|path| rule(path, Access::Writable)),
    );
    rules.extend(
        present(std::slice::from_ref(&policy.workspace_root)).map(|path| rule(path, workspace)),
    );
    rules.extend(
        present(std::slice::from_ref(&policy.temp_dir)).map(|path| rule(path, Access::Writable)),
    );
    // Stable, so the order above decides between rules for equally deep paths.
    rules.sort_by_key(|rule| rule.path.components().count());
    rules
}

/// Generates a macOS Seatbelt (`sandbox-exec -p`) profile scoping writes to the
/// workspace (in `WorkspaceWrite` mode) plus temp/extra roots, denying configured
/// secret read paths, and optionally denying network access.
#[must_use]
pub fn build_seatbelt_profile(policy: &SandboxPolicy) -> String {
    let subpath = |verb: &str, operation: &str, path: &Path| {
        format!(
            "({verb} {operation} (subpath \"{}\"))",
            escape_seatbelt_path(path)
        )
    };
    let literal = |verb: &str, operation: &str, path: &Path| {
        format!(
            "({verb} {operation} (literal \"{}\"))",
            escape_seatbelt_path(path)
        )
    };

    // The last matching rule applies.
    let mut lines = vec![
        "(version 1)".to_string(),
        "(allow default)".to_string(),
        "(deny file-write*)".to_string(),
        "(allow file-write* (literal \"/dev/null\") (literal \"/dev/tty\") (literal \"/dev/ptmx\"))"
            .to_string(),
    ];

    let rules = path_rules(policy);
    for (index, rule) in rules.iter().enumerate() {
        let around = |access| {
            rules[..index]
                .iter()
                .any(|outer| outer.access == access && rule.path.starts_with(outer.path))
        };
        if rule.access == Access::Denied {
            lines.push(subpath("deny", "file-read*", rule.path));
            lines.push(subpath("deny", "file-write*", rule.path));
            continue;
        }
        if around(Access::Denied) {
            lines.push(subpath("allow", "file-read*", rule.path));
            // Finding the path needs the attributes of the folders above it, not their content.
            for parent in rule.path.ancestors().skip(1) {
                if rules[..index]
                    .iter()
                    .any(|outer| outer.access == Access::Denied && parent.starts_with(outer.path))
                {
                    lines.push(literal("allow", "file-read-metadata", parent));
                }
            }
        }
        if rule.access == Access::Writable {
            lines.push(subpath("allow", "file-write*", rule.path));
        } else if around(Access::Writable) {
            lines.push(subpath("deny", "file-write*", rule.path));
        }
    }

    // These rules name paths, so a folder must not be moved away or replaced by a link while
    // rules depend on its place. A file may be replaced, because programs save files that way,
    // but not by a link: the policy of the next process would open what the link leads to.
    let mut pinned: Vec<&Path> = Vec::new();
    for rule in &rules {
        if rule.access == Access::Writable {
            if rule.path.is_file() {
                lines.push(format!(
                    "(deny file-write-create (require-all (literal \"{}\") (vnode-type SYMLINK)))",
                    escape_seatbelt_path(rule.path)
                ));
            } else {
                pinned.push(rule.path);
            }
        }
        let inside_writable = |path: &Path| {
            rules
                .iter()
                .any(|outer| outer.access == Access::Writable && path.starts_with(outer.path))
        };
        pinned.extend(rule.path.ancestors().skip(1).filter(|p| inside_writable(p)));
    }
    pinned.sort_unstable();
    pinned.dedup();
    lines.extend(
        pinned
            .into_iter()
            .map(|path| literal("deny", "file-write-unlink", path)),
    );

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
    let mut out: Vec<String> = [
        "--die-with-parent",
        "--ro-bind",
        "/",
        "/",
        "--dev",
        "/dev",
        "--proc",
        "/proc",
    ]
    .map(str::to_string)
    .into();

    // Later mounts cover earlier ones.
    for rule in path_rules(policy) {
        let path = rule.path.to_string_lossy().into_owned();
        match rule.access {
            Access::Denied => out.extend(["--tmpfs".to_string(), path]),
            Access::ReadOnly => out.extend(["--ro-bind".to_string(), path.clone(), path]),
            Access::Writable => out.extend(["--bind".to_string(), path.clone(), path]),
        }
    }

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

    fn link_dir(target: &Path, link: &Path) {
        #[cfg(windows)]
        let linked = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(clean_temp_path(link))
            .arg(clean_temp_path(target))
            .output()
            .is_ok_and(|out| out.status.success());
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(target, link).is_ok();
        assert!(linked, "failed to create a link");
    }

    #[test]
    fn a_worktree_that_became_a_link_is_refused() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let base = std::fs::canonicalize(dir.path()).expect("base");
        let policy = |root: &Path| {
            SandboxPolicy::for_workspace(
                SandboxMode::WorkspaceWrite,
                root.to_path_buf(),
                base.join("tmp"),
            )
        };
        let outside = base.join("outside");
        std::fs::create_dir_all(outside.join("worktrees").join("w1")).expect("outside");
        let worktrees = base.join("repo").join(".zeal").join("worktrees");
        std::fs::create_dir_all(worktrees.join("real")).expect("worktree");
        assert!(validate_policy(&policy(&worktrees.join("real"))).is_ok());

        link_dir(&outside, &worktrees.join("linked"));
        assert!(validate_policy(&policy(&worktrees.join("linked"))).is_err());
        assert!(validate_policy(&policy(&worktrees.join("linked").join(""))).is_err());

        let other = base.join("other");
        std::fs::create_dir(&other).expect("other");
        link_dir(&outside, &other.join(".zeal"));
        let below = other.join(".zeal").join("worktrees").join("w1");
        assert!(validate_policy(&policy(&below)).is_err());

        // A workspace that the user opened through a link is their choice.
        link_dir(&outside, &base.join("workspace"));
        assert!(validate_policy(&policy(&base.join("workspace"))).is_ok());
    }

    #[test]
    fn a_fixed_root_is_left_out_once_it_became_a_link() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let base = std::fs::canonicalize(dir.path()).expect("base");
        let (state, outside) = (base.join("state"), base.join("outside"));
        std::fs::create_dir(&state).expect("state");
        std::fs::create_dir(&outside).expect("outside");
        let mut policy = SandboxPolicy::for_workspace(
            SandboxMode::WorkspaceWrite,
            base.clone(),
            base.join("missing"),
        );
        policy.always_writable_roots = vec![state.clone(), base.join("gone")];
        policy.fixed_roots = vec![state.clone()];
        assert_eq!(
            policy.resolved().always_writable_roots,
            std::slice::from_ref(&state)
        );

        std::fs::remove_dir(&state).expect("remove");
        link_dir(&outside, &state);
        assert!(policy.resolved().always_writable_roots.is_empty());
        // The user can still name a link in the settings.
        policy.fixed_roots.clear();
        assert_eq!(policy.resolved().always_writable_roots, [outside]);
    }
}
