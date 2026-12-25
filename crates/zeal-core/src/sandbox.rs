//! Shared OS sandbox policy construction and temp-directory management (D20).

use crate::config::SandboxSettings;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tracing::warn;
use zeal_protocol::{BackendKind, SandboxMode};
use zeal_sandbox::{SandboxPolicy, SandboxRunner};

/// Where common toolchains keep their downloads, below the home directory.
pub(crate) const TOOLCHAIN_CACHE_PATHS: &[&str] =
    &[".cache", ".npm", ".cargo/registry", ".cargo/git"];

/// Secret folders below the home directory that sandboxed processes cannot read.
const SECRET_HOME_PATHS: &[&str] = &[".ssh", ".aws", ".gnupg"];

/// How long the temporary files of a session are kept after their last change.
pub(crate) const SANDBOX_TEMP_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// Where an external agent keeps its own state, below the home directory. Without write
/// access to it the agent does not start. It also holds settings that run commands, so no
/// other agent gets access.
#[must_use]
pub(crate) fn agent_state_paths(backend: BackendKind) -> &'static [&'static str] {
    match backend {
        BackendKind::Claude => &[".claude", ".claude.json"],
        BackendKind::Codex => &[".codex"],
        BackendKind::Acp => &[".gemini", ".config/opencode", ".local/share/opencode"],
        _ => &[],
    }
}

/// Outside the state directory, which sandboxed processes cannot read.
#[must_use]
pub(crate) fn sandbox_temp_root(state_dir: &Path) -> PathBuf {
    state_dir
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map_or_else(std::env::temp_dir, Path::to_path_buf)
        .join("zeal-sandbox-tmp")
}

/// Deletes the temporary directories of sessions that were not used for `max_age`.
pub(crate) fn remove_old_sandbox_temp_dirs(root: &Path, max_age: Duration) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let is_dir = entry.file_type().is_ok_and(|kind| kind.is_dir());
        let is_old = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .is_ok_and(|changed| changed.elapsed().is_ok_and(|age| age >= max_age));
        if is_dir
            && is_old
            && let Err(err) = std::fs::remove_dir_all(entry.path())
        {
            warn!(error = %err, "failed to delete old temporary files of a session");
        }
    }
}

/// Caller role determining how `[sandbox].mode` is resolved into a concrete [`SandboxMode`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SandboxRole {
    /// Interactive session turn; respects `settings.mode` directly.
    Turn,
    /// Delegated subagent; never `Off`, and `ReadOnly` when `read_only` and supported.
    Child { read_only: bool },
    /// Unattended background queue task; never `Off` (D20).
    Queue,
    /// Cross-agent reviewer; `ReadOnly` where supported, otherwise `WorkspaceWrite`.
    Review,
    /// `stdio` MCP server; respects `settings.mode` for interactive turns, and
    /// upgrades `Off` to `WorkspaceWrite` for unattended work (D20).
    Mcp { unattended: bool },
}

fn resolve_mode(
    settings_mode: SandboxMode,
    role: SandboxRole,
    fs_write_isolation: bool,
) -> SandboxMode {
    match role {
        SandboxRole::Turn => settings_mode,
        SandboxRole::Child { read_only } => {
            if read_only && fs_write_isolation {
                SandboxMode::ReadOnly
            } else if settings_mode == SandboxMode::Off {
                SandboxMode::WorkspaceWrite
            } else {
                settings_mode
            }
        }
        SandboxRole::Queue => {
            // D20: Unattended background tasks ALWAYS run with a non-Off SandboxPolicy.
            if settings_mode == SandboxMode::Off
                || (settings_mode == SandboxMode::ReadOnly && !fs_write_isolation)
            {
                SandboxMode::WorkspaceWrite
            } else {
                settings_mode
            }
        }
        SandboxRole::Review => {
            if fs_write_isolation {
                SandboxMode::ReadOnly
            } else {
                SandboxMode::WorkspaceWrite
            }
        }
        SandboxRole::Mcp { unattended } => {
            if !unattended {
                settings_mode
            } else if settings_mode == SandboxMode::Off
                || (settings_mode == SandboxMode::ReadOnly && !fs_write_isolation)
            {
                SandboxMode::WorkspaceWrite
            } else {
                settings_mode
            }
        }
    }
}

fn sanitize_temp_label(label: &str, fallback: &str) -> String {
    let safe: String = label
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    if safe.is_empty() {
        fallback.to_string()
    } else {
        safe
    }
}

/// Builds a [`SandboxPolicy`] with shared defaults:
/// - `temp_dir` lives under `sandbox_temp_root(state_dir)` (outside `denied_read_paths`)
/// - `denied_read_paths` blocks `state_dir`, `~/.ssh`, `~/.aws`, and `~/.gnupg`
/// - `extra_writable_roots` gets user-configured roots + toolchain caches
/// - `always_writable_roots` gets ONLY the active external agent's own state paths
#[must_use]
pub(crate) fn build_sandbox_policy_with_mode(
    settings: &SandboxSettings,
    mode: SandboxMode,
    backend: Option<BackendKind>,
    workspace_root: &Path,
    state_dir: &Path,
    temp_label: &str,
) -> SandboxPolicy {
    let mut denied_read_paths = vec![state_dir.to_path_buf()];
    let mut extra_writable_roots = settings.extra_writable_roots.clone();
    let mut always_writable_roots = Vec::new();

    if let Some(home) = dirs::home_dir() {
        for rel in SECRET_HOME_PATHS {
            denied_read_paths.push(home.join(rel));
        }
        extra_writable_roots.extend(TOOLCHAIN_CACHE_PATHS.iter().map(|rel| home.join(rel)));
        if let Some(kind) = backend {
            always_writable_roots.extend(agent_state_paths(kind).iter().map(|rel| home.join(rel)));
        }
    }

    let temp_dir = sandbox_temp_root(state_dir).join(sanitize_temp_label(temp_label, "session"));

    SandboxPolicy {
        mode,
        workspace_root: workspace_root.to_path_buf(),
        temp_dir,
        extra_writable_roots,
        always_writable_roots,
        denied_read_paths,
        allow_network: settings.allow_network,
        max_memory_bytes: settings
            .max_memory_mb
            .map(|mb| mb.saturating_mul(1024 * 1024)),
        max_processes: settings.max_processes,
    }
}

/// Builds a [`SandboxPolicy`] for an interactive session turn.
#[must_use]
pub(crate) fn build_turn_sandbox_policy(
    settings: &SandboxSettings,
    backend: BackendKind,
    workspace_root: &Path,
    state_dir: &Path,
    session_id: &str,
) -> SandboxPolicy {
    let mode = resolve_mode(
        settings.mode,
        SandboxRole::Turn,
        SandboxRunner::capabilities().fs_write_isolation,
    );
    build_sandbox_policy_with_mode(
        settings,
        mode,
        Some(backend),
        workspace_root,
        state_dir,
        session_id,
    )
}

/// Builds a [`SandboxPolicy`] for a delegated subagent.
#[must_use]
pub(crate) fn build_child_sandbox_policy(
    settings: &SandboxSettings,
    backend: BackendKind,
    work_dir: &Path,
    state_dir: &Path,
    child_agent_id: &str,
    read_only: bool,
) -> SandboxPolicy {
    let mode = resolve_mode(
        settings.mode,
        SandboxRole::Child { read_only },
        SandboxRunner::capabilities().fs_write_isolation,
    );
    build_sandbox_policy_with_mode(
        settings,
        mode,
        Some(backend),
        work_dir,
        state_dir,
        child_agent_id,
    )
}

/// Builds a [`SandboxPolicy`] for an unattended background queue task.
#[must_use]
pub(crate) fn build_queue_sandbox_policy(
    settings: &SandboxSettings,
    backend: BackendKind,
    work_dir: &Path,
    state_dir: &Path,
    task_id: &str,
) -> SandboxPolicy {
    let mode = resolve_mode(
        settings.mode,
        SandboxRole::Queue,
        SandboxRunner::capabilities().fs_write_isolation,
    );
    build_sandbox_policy_with_mode(settings, mode, Some(backend), work_dir, state_dir, task_id)
}

/// Builds a [`SandboxPolicy`] for a cross-agent reviewer.
#[must_use]
pub(crate) fn build_review_sandbox_policy(
    settings: &SandboxSettings,
    backend: BackendKind,
    worktree_path: &Path,
    state_dir: &Path,
    reviewer_agent_id: &str,
) -> SandboxPolicy {
    let mode = resolve_mode(
        settings.mode,
        SandboxRole::Review,
        SandboxRunner::capabilities().fs_write_isolation,
    );
    build_sandbox_policy_with_mode(
        settings,
        mode,
        Some(backend),
        worktree_path,
        state_dir,
        reviewer_agent_id,
    )
}

/// Builds a [`SandboxPolicy`] for a `stdio` MCP server (D20).
///
/// Grants the workspace, a private temp directory, and toolchain caches (`npx`,
/// `uvx`), without granting any external agent's state directory.
#[must_use]
pub(crate) fn build_mcp_sandbox_policy(
    settings: &SandboxSettings,
    workspace_root: &Path,
    state_dir: &Path,
    server_name: &str,
    unattended: bool,
) -> SandboxPolicy {
    let mode = resolve_mode(
        settings.mode,
        SandboxRole::Mcp { unattended },
        SandboxRunner::capabilities().fs_write_isolation,
    );
    let label = format!("mcp-{}", sanitize_temp_label(server_name, "server"));
    build_sandbox_policy_with_mode(settings, mode, None, workspace_root, state_dir, &label)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_common_invariants(policy: &SandboxPolicy, backend: BackendKind, state_dir: &Path) {
        let home = dirs::home_dir().expect("home");

        // 1. temp_dir is NOT inside any denied_read_path.
        assert!(
            !policy
                .denied_read_paths
                .iter()
                .any(|denied| policy.temp_dir.starts_with(denied)),
            "temp_dir '{}' must not be inside denied_read_paths {:?}",
            policy.temp_dir.display(),
            policy.denied_read_paths
        );

        // 2. state_dir and secret folders are denied.
        assert!(policy.denied_read_paths.contains(&state_dir.to_path_buf()));
        for rel in SECRET_HOME_PATHS {
            assert!(
                policy.denied_read_paths.contains(&home.join(rel)),
                "missing denied secret path {rel}"
            );
        }

        // 3. Only the active agent's own state is in always_writable_roots (and NOT in extra_writable_roots).
        let all_states = [
            (BackendKind::Claude, home.join(".claude")),
            (BackendKind::Codex, home.join(".codex")),
            (BackendKind::Acp, home.join(".gemini")),
        ];
        for (kind, path) in &all_states {
            let expected = *kind == backend;
            assert_eq!(
                policy.always_writable_roots.contains(path),
                expected,
                "backend={backend:?} path={} always_writable_roots={:?}",
                path.display(),
                policy.always_writable_roots
            );
            assert!(
                !policy.extra_writable_roots.contains(path),
                "agent state {} must be in always_writable_roots, not extra_writable_roots",
                path.display()
            );
        }

        // 4. Toolchain caches are in extra_writable_roots, NOT in always_writable_roots.
        for rel in TOOLCHAIN_CACHE_PATHS {
            let cache = home.join(rel);
            assert!(policy.extra_writable_roots.contains(&cache));
            assert!(!policy.always_writable_roots.contains(&cache));
        }
    }

    #[test]
    fn all_four_callers_enforce_temp_dir_secret_denial_and_agent_state_isolation() {
        let mut settings = SandboxSettings::default();
        let custom_root = PathBuf::from("/custom/extra");
        settings.extra_writable_roots.push(custom_root.clone());

        let state_dir = Path::new("state/zeal");
        let ws = Path::new("ws");

        for backend in [
            BackendKind::Native,
            BackendKind::Claude,
            BackendKind::Codex,
            BackendKind::Acp,
        ] {
            let turn = build_turn_sandbox_policy(&settings, backend, ws, state_dir, "sess-1");
            let child_ro =
                build_child_sandbox_policy(&settings, backend, ws, state_dir, "child-1", true);
            let child_rw =
                build_child_sandbox_policy(&settings, backend, ws, state_dir, "child-2", false);
            let queue = build_queue_sandbox_policy(&settings, backend, ws, state_dir, "task-1");
            let review = build_review_sandbox_policy(&settings, backend, ws, state_dir, "rev-1");

            for policy in [&turn, &child_ro, &child_rw, &queue, &review] {
                assert_common_invariants(policy, backend, state_dir);
                assert!(policy.extra_writable_roots.contains(&custom_root));
                assert!(!policy.always_writable_roots.contains(&custom_root));
            }
        }
    }

    #[test]
    fn caller_mode_rules_hold_with_and_without_fs_write_isolation() {
        // Turn respects configured mode directly.
        assert_eq!(
            resolve_mode(SandboxMode::Off, SandboxRole::Turn, false),
            SandboxMode::Off
        );
        assert_eq!(
            resolve_mode(SandboxMode::ReadOnly, SandboxRole::Turn, true),
            SandboxMode::ReadOnly
        );

        // Queue is NEVER Off.
        assert_eq!(
            resolve_mode(SandboxMode::Off, SandboxRole::Queue, false),
            SandboxMode::WorkspaceWrite
        );
        assert_eq!(
            resolve_mode(SandboxMode::Off, SandboxRole::Queue, true),
            SandboxMode::WorkspaceWrite
        );
        assert_eq!(
            resolve_mode(SandboxMode::ReadOnly, SandboxRole::Queue, false),
            SandboxMode::WorkspaceWrite
        );
        assert_eq!(
            resolve_mode(SandboxMode::ReadOnly, SandboxRole::Queue, true),
            SandboxMode::ReadOnly
        );

        // Read-only children use ReadOnly ONLY when fs_write_isolation is true.
        assert_eq!(
            resolve_mode(
                SandboxMode::WorkspaceWrite,
                SandboxRole::Child { read_only: true },
                true
            ),
            SandboxMode::ReadOnly
        );
        assert_eq!(
            resolve_mode(
                SandboxMode::WorkspaceWrite,
                SandboxRole::Child { read_only: true },
                false
            ),
            SandboxMode::WorkspaceWrite
        );
        assert_eq!(
            resolve_mode(
                SandboxMode::Off,
                SandboxRole::Child { read_only: false },
                false
            ),
            SandboxMode::WorkspaceWrite
        );

        // Reviewers use ReadOnly ONLY when fs_write_isolation is true.
        assert_eq!(
            resolve_mode(SandboxMode::Off, SandboxRole::Review, true),
            SandboxMode::ReadOnly
        );
        assert_eq!(
            resolve_mode(SandboxMode::Off, SandboxRole::Review, false),
            SandboxMode::WorkspaceWrite
        );

        // Live wrapper mode checks on current platform.
        let off_settings = SandboxSettings {
            mode: SandboxMode::Off,
            ..SandboxSettings::default()
        };
        let state_dir = Path::new("state/zeal");
        let ws = Path::new("ws");
        let has_iso = SandboxRunner::capabilities().fs_write_isolation;

        assert_eq!(
            build_turn_sandbox_policy(&off_settings, BackendKind::Claude, ws, state_dir, "s").mode,
            SandboxMode::Off
        );
        assert_eq!(
            build_queue_sandbox_policy(&off_settings, BackendKind::Claude, ws, state_dir, "q").mode,
            SandboxMode::WorkspaceWrite
        );
        assert_eq!(
            build_child_sandbox_policy(
                &off_settings,
                BackendKind::Claude,
                ws,
                state_dir,
                "c",
                true
            )
            .mode,
            if has_iso {
                SandboxMode::ReadOnly
            } else {
                SandboxMode::WorkspaceWrite
            }
        );
        assert_eq!(
            build_review_sandbox_policy(&off_settings, BackendKind::Claude, ws, state_dir, "r")
                .mode,
            if has_iso {
                SandboxMode::ReadOnly
            } else {
                SandboxMode::WorkspaceWrite
            }
        );
    }

    #[test]
    fn only_old_sandbox_temp_dirs_are_removed() {
        let root = tempfile::TempDir::new().expect("tempdir");
        let session = root.path().join("session-1");
        std::fs::create_dir(&session).expect("create");
        std::fs::write(session.join("notes.txt"), "x").expect("write");

        remove_old_sandbox_temp_dirs(root.path(), Duration::from_secs(3600));
        assert!(session.join("notes.txt").is_file());
        remove_old_sandbox_temp_dirs(root.path(), Duration::ZERO);
        assert!(!session.exists());
    }

    #[test]
    fn mcp_policy_grants_toolchain_caches_without_agent_state_and_upgrades_unattended() {
        let home = dirs::home_dir().expect("home");
        let off_settings = SandboxSettings {
            mode: SandboxMode::Off,
            ..SandboxSettings::default()
        };
        let state_dir = Path::new("state/zeal");
        let ws = Path::new("ws");

        let interactive = build_mcp_sandbox_policy(&off_settings, ws, state_dir, "docs", false);
        assert_eq!(interactive.mode, SandboxMode::Off);
        assert!(interactive.always_writable_roots.is_empty());
        assert!(
            !interactive
                .denied_read_paths
                .iter()
                .any(|d| interactive.temp_dir.starts_with(d))
        );
        for rel in TOOLCHAIN_CACHE_PATHS {
            assert!(interactive.extra_writable_roots.contains(&home.join(rel)));
        }
        for rel in [".claude", ".codex", ".gemini"] {
            let p = home.join(rel);
            assert!(!interactive.extra_writable_roots.contains(&p));
            assert!(!interactive.always_writable_roots.contains(&p));
        }

        let unattended = build_mcp_sandbox_policy(&off_settings, ws, state_dir, "docs", true);
        assert_eq!(unattended.mode, SandboxMode::WorkspaceWrite);
        assert!(unattended.always_writable_roots.is_empty());
    }
}
