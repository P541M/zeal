//! Shared OS sandbox policy construction and temp-directory management (D20).

use crate::config::{AccountsConfig, SandboxSettings};
use crate::permissions::canonicalize_with_ancestors;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tracing::{info, warn};
use zeal_mcp::Origin;
use zeal_protocol::{BackendKind, SandboxMode};
use zeal_sandbox::{NetDefault, NetPolicy, NetProxy, ProxyEndpoint, SandboxPolicy, SandboxRunner};

/// Where common toolchains keep their downloads, below the home directory.
pub(crate) const TOOLCHAIN_CACHE_PATHS: &[&str] =
    &[".cache", ".npm", ".cargo/registry", ".cargo/git"];

/// Variables that move such a cache to another directory.
const TOOLCHAIN_CACHE_VARS: &[&str] = &[
    "XDG_CACHE_HOME",
    "npm_config_cache",
    "NPM_CONFIG_CACHE",
    "UV_CACHE_DIR",
];

/// Secret folders below the home directory that sandboxed processes cannot read.
pub(crate) const SECRET_HOME_PATHS: &[&str] = &[".ssh", ".aws", ".gnupg"];

/// How long the temporary files of a session are kept after their last change.
pub(crate) const SANDBOX_TEMP_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// The only agent state that is a file and not a directory.
const CLAUDE_STATE_FILE: &str = ".claude.json";

/// Where an external agent keeps its own state, below the home directory. Without write
/// access to it the agent does not start. It also holds settings that run commands, so no
/// other agent gets access. ACP agents are one backend, so they share theirs.
#[must_use]
pub(crate) fn agent_state_paths(backend: BackendKind) -> &'static [&'static str] {
    match backend {
        BackendKind::Claude => &[".claude", CLAUDE_STATE_FILE],
        BackendKind::Codex => &[".codex"],
        BackendKind::Acp => &[".gemini", ".config/opencode", ".local/share/opencode"],
        _ => &[],
    }
}

/// Variable that moves the state of an external agent to another directory.
fn agent_state_var(backend: BackendKind) -> Option<&'static str> {
    match backend {
        BackendKind::Claude => Some("CLAUDE_CONFIG_DIR"),
        BackendKind::Codex => Some("CODEX_HOME"),
        _ => None,
    }
}

/// The directory that a variable names, without links in its path. A relative path would mean
/// something else to every process. A path through a link is ignored if a sandboxed process
/// could have made that link, in this or any other workspace: the policy of the next session
/// would open whatever the link leads to.
fn directory_from(value: Option<std::ffi::OsString>) -> Option<PathBuf> {
    // Drops `.` and separators at the end, which would lead through a link when it is checked.
    let dir: PathBuf = value
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())?
        .components()
        .collect();
    if dir.components().any(|part| part == Component::ParentDir)
        || dir.ancestors().any(is_untrusted_link)
    {
        warn!(
            path = %dir.display(),
            "ignored a directory from an environment variable: its path contains a link or `..`"
        );
        return None;
    }
    Some(canonicalize_with_ancestors(&dir))
}

/// Whether `path` is a link that did not come with the system, such as `/tmp` on macOS.
fn is_untrusted_link(path: &Path) -> bool {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) => return err.kind() != std::io::ErrorKind::NotFound,
    };
    let in_root = path.parent().is_some_and(|dir| dir.parent().is_none());
    meta.is_symlink() && !in_root && !is_made_by_administrator(&meta)
}

/// Sandboxed processes run as the user, so they cannot make links that belong to `root`,
/// unless the user is `root`.
#[cfg(unix)]
fn is_made_by_administrator(link: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    let user_is_root = dirs::home_dir()
        .and_then(|home| std::fs::metadata(home).ok())
        .is_none_or(|home| home.uid() == 0);
    link.uid() == 0 && !user_is_root
}

#[cfg(not(unix))]
fn is_made_by_administrator(_link: &std::fs::Metadata) -> bool {
    false
}

/// Whether `dir`, a path without links, is not already writable through the workspace or
/// `roots`.
fn needs_own_root(dir: &Path, workspace_root: &Path, roots: &[PathBuf]) -> bool {
    !std::iter::once(workspace_root)
        .chain(roots.iter().map(PathBuf::as_path))
        .any(|root| dir.starts_with(canonicalize_with_ancestors(root)))
}

/// Next to the state directory, which sandboxed processes cannot read.
fn beside_state_dir(state_dir: &Path, name: &str) -> PathBuf {
    state_dir
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map_or_else(std::env::temp_dir, Path::to_path_buf)
        .join(name)
}

#[must_use]
pub(crate) fn sandbox_temp_root(state_dir: &Path) -> PathBuf {
    beside_state_dir(state_dir, "zeal-sandbox-tmp")
}

/// Working directory of the user's own and plugin MCP servers. Some keep files in it.
#[must_use]
pub(crate) fn mcp_server_dir(state_dir: &Path) -> PathBuf {
    beside_state_dir(state_dir, "zeal-mcp")
}

/// Creates [`mcp_server_dir`]. Takes over the directory of earlier versions, which was inside
/// the state directory, so servers keep their files.
pub(crate) fn prepare_mcp_server_dir(state_dir: &Path) -> PathBuf {
    let dir = mcp_server_dir(state_dir);
    let old = state_dir.join("mcp");
    if !dir.exists()
        && old.is_dir()
        && let Err(err) = std::fs::rename(&old, &dir)
    {
        warn!(error = %err, "failed to move the working directory of MCP servers");
    }
    if let Err(err) = SandboxRunner::create_private_temp_dir(&dir) {
        warn!(error = %err, "failed to create the working directory of MCP servers");
    }
    dir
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
    /// Interactive session turn, and the MCP servers of such turns; respects `settings.mode` directly.
    Turn,
    /// Delegated subagent; never `Off`, and `ReadOnly` when `read_only` and supported.
    Child { read_only: bool },
    /// Unattended background queue task; never `Off` (D20).
    Queue,
    /// Cross-agent reviewer; `ReadOnly` where supported, otherwise `WorkspaceWrite`.
    Review,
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

/// A cache that does not exist yet could not be made writable, and the first download of a
/// package manager would fail.
fn create_missing_caches(caches: &[PathBuf]) {
    for dir in caches {
        // Caches of a toolchain that is not installed are not needed.
        if dir.parent().is_some_and(Path::is_dir)
            && !dir.exists()
            && let Err(err) = std::fs::create_dir(dir)
        {
            warn!(error = %err, "failed to create a package cache");
        }
    }
}

/// Builds a [`SandboxPolicy`] with shared defaults:
/// - `temp_dir` lives under `sandbox_temp_root(state_dir)`, and is the only part of it that
///   the process can reach
/// - `denied_read_paths` blocks `state_dir`, `~/.ssh`, `~/.aws`, `~/.gnupg`, and the
///   temporary directories of all other sessions, which can hold access tokens, and the
///   files of the user's MCP servers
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
    let temp_root = sandbox_temp_root(state_dir);
    let mut denied_read_paths = vec![
        state_dir.to_path_buf(),
        temp_root.clone(),
        mcp_server_dir(state_dir),
    ];
    let mut extra_writable_roots = settings.extra_writable_roots.clone();
    let mut always_writable_roots = Vec::new();
    let mut fixed_roots = Vec::new();

    if let Some(home) = dirs::home_dir() {
        for rel in SECRET_HOME_PATHS {
            denied_read_paths.push(home.join(rel));
        }
        extra_writable_roots.extend(TOOLCHAIN_CACHE_PATHS.iter().map(|rel| home.join(rel)));
        if let Some(kind) = backend {
            for rel in agent_state_paths(kind) {
                let mut path = home.join(rel);
                // Seatbelt lets a process replace a writable file, but not a directory. The
                // next session must not follow a link that was put there.
                if cfg!(target_os = "macos") && *rel == CLAUDE_STATE_FILE {
                    path = canonicalize_with_ancestors(&home).join(rel);
                    if path.is_symlink() {
                        warn!(path = %path.display(), "a link is not writable in the sandbox");
                    }
                    fixed_roots.push(path.clone());
                }
                always_writable_roots.push(path);
            }
        }
    }

    for name in TOOLCHAIN_CACHE_VARS {
        if let Some(dir) = directory_from(std::env::var_os(name))
            && needs_own_root(&dir, workspace_root, &extra_writable_roots)
        {
            fixed_roots.push(dir.clone());
            extra_writable_roots.push(dir);
        }
    }
    if let Some(dir) = backend
        .and_then(agent_state_var)
        .and_then(|name| directory_from(std::env::var_os(name)))
    {
        fixed_roots.push(dir.clone());
        always_writable_roots.push(dir);
    }
    if mode == SandboxMode::WorkspaceWrite
        && SandboxRunner::capabilities_without_container().fs_write_isolation
    {
        create_missing_caches(&extra_writable_roots[settings.extra_writable_roots.len()..]);
    }

    let temp_dir = temp_root.join(sanitize_temp_label(temp_label, "session"));

    SandboxPolicy {
        mode,
        workspace_root: workspace_root.to_path_buf(),
        temp_dir,
        extra_writable_roots,
        always_writable_roots,
        fixed_roots,
        denied_read_paths,
        allow_network: settings.allow_network,
        max_memory_bytes: settings
            .max_memory_mb
            .map(|mb| mb.saturating_mul(1024 * 1024)),
        max_processes: settings.max_processes,
        // Set by `SandboxNetwork`, which every caller passes the policy to.
        proxy: None,
        syscall_filter: settings.syscall_filter,
        app_container: settings.app_container,
        app_container_read_roots: settings.app_container_read_roots.clone(),
        state_dir: Some(state_dir.to_path_buf()),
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
        SandboxRunner::capabilities_without_container().fs_write_isolation,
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

/// Builds a [`SandboxPolicy`] for the user's interactive terminal in a session.
///
/// Follows `settings.mode` like a turn, but no external agent runs in it, so it gets no
/// agent's state paths.
#[must_use]
pub(crate) fn build_terminal_sandbox_policy(
    settings: &SandboxSettings,
    cwd: &Path,
    state_dir: &Path,
    session_id: &str,
) -> SandboxPolicy {
    build_sandbox_policy_with_mode(settings, settings.mode, None, cwd, state_dir, session_id)
}

/// Narrows the policy of an agent run to its CLI account (D20). With a named account, only
/// that folder is agent state, not `~/.claude` or `~/.codex`. The folders of all other named
/// accounts cannot be read.
pub(crate) fn apply_account(
    policy: &mut SandboxPolicy,
    accounts: &AccountsConfig,
    account: Option<&str>,
) {
    for (_, _, dir) in accounts.all_entries() {
        if account.is_none_or(|own| dir.to_string_lossy() != own) {
            policy.denied_read_paths.push(dir.to_path_buf());
        }
    }
    if let Some(dir) = account.map(PathBuf::from) {
        let state = std::mem::take(&mut policy.always_writable_roots);
        policy.fixed_roots.retain(|root| !state.contains(root));
        policy.fixed_roots.push(dir.clone());
        policy.always_writable_roots.push(dir);
    }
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
        SandboxRunner::capabilities_without_container().fs_write_isolation,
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
        SandboxRunner::capabilities_without_container().fs_write_isolation,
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
        SandboxRunner::capabilities_without_container().fs_write_isolation,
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

/// Builds a [`SandboxPolicy`] for a `stdio` MCP server (D20) of interactive turns. Queued
/// tasks have no MCP servers; if they get them, `Off` must not apply there.
///
/// Grants the workspace, a private temporary directory, and toolchain caches (`npx`, `uvx`),
/// but no external agent's state. The user's own and plugin servers also get
/// `mcp_server_dir`. Servers of a repository do not, because they could leave programs there
/// that the user's servers run. The shared caches still allow that, and the user's servers can
/// do it to each other.
#[must_use]
pub(crate) fn build_mcp_sandbox_policy(
    settings: &SandboxSettings,
    workspace_root: &Path,
    state_dir: &Path,
    server_name: &str,
    origin: Origin,
) -> SandboxPolicy {
    // Two servers must not get the same directory: the readable part drops characters, and
    // servers of the same name can run for several workspaces.
    let mut hash = Sha256::new();
    hash.update(workspace_root.as_os_str().as_encoded_bytes());
    hash.update([0]);
    hash.update(server_name.as_bytes());
    let id: String = hash
        .finalize()
        .iter()
        .take(8)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let label = format!("mcp-{}-{id}", sanitize_temp_label(server_name, "server"));
    let mut policy = build_sandbox_policy_with_mode(
        settings,
        settings.mode,
        None,
        workspace_root,
        state_dir,
        &label,
    );
    match origin {
        Origin::Global | Origin::Plugin => {
            let dir = mcp_server_dir(state_dir);
            policy.denied_read_paths.retain(|denied| *denied != dir);
            policy.always_writable_roots.push(dir);
        }
        Origin::Project => {}
    }
    policy
}

/// Policy for the `verification_gate` of a queued task: that of the task, without access to
/// the state of the agent, which the gate does not start.
#[must_use]
pub(crate) fn gate_sandbox_policy(task: &SandboxPolicy) -> SandboxPolicy {
    SandboxPolicy {
        always_writable_roots: Vec::new(),
        ..task.clone()
    }
}

/// Most hosts whose refusals are counted one by one.
const MAX_COUNTED_HOSTS: usize = 256;

/// Logs refused connections by host and port. A program that retries without end must not
/// fill the log, so only the first refusal of a host is logged, then every tenfold count.
#[derive(Default)]
struct RefusalLog {
    counts: HashMap<(String, u16), u64>,
    /// Refusals of hosts beyond the first [`MAX_COUNTED_HOSTS`].
    further: u64,
}

impl RefusalLog {
    fn note(&mut self, host: &str, port: u16) {
        // The name comes from the sandboxed program.
        let host: String = host
            .chars()
            .filter(char::is_ascii_graphic)
            .take(253)
            .collect();
        let is_full = self.counts.len() >= MAX_COUNTED_HOSTS;
        let key = (host, port);
        if is_full && !self.counts.contains_key(&key) {
            self.further += 1;
            if is_power_of_ten(self.further) {
                info!(
                    count = self.further,
                    "network policy refused connections to further hosts"
                );
            }
            return;
        }
        let host = key.0.clone();
        let count = self.counts.entry(key).or_insert(0);
        *count += 1;
        if is_power_of_ten(*count) {
            info!(host = %host, port, count = *count, "network policy refused a connection");
        }
    }
}

fn is_power_of_ten(count: u64) -> bool {
    count
        .checked_ilog10()
        .is_some_and(|log| 10u64.pow(log) == count)
}

/// What the proxy of the sandboxes allows under `settings`.
fn network_rules(settings: &SandboxSettings, bridge_port: Option<u16>) -> NetPolicy {
    let mut rules = NetPolicy {
        default: NetDefault::Deny,
        allow: Vec::new(),
        block: Vec::new(),
        internal_allow: Vec::new(),
        internal_deny: Vec::new(),
    };
    // Processes that still run lose their way out with the network.
    if !settings.allow_network {
        return rules;
    }
    // A list that cannot be read allows nothing.
    let Ok(allow) = settings.allowlist() else {
        return rules;
    };
    // No list, no limit: for processes that started while there was one.
    if settings.network_allowlist.is_empty() {
        rules.default = NetDefault::Public;
    }
    rules.allow = allow;
    rules.internal_allow = bridge_port.into_iter().collect();
    rules
}

struct RunningProxy {
    proxy: NetProxy,
    /// The socket or pipe for sandboxes with a loopback of their own.
    local: Option<PathBuf>,
}

#[derive(Default)]
struct NetworkState {
    /// The settings of the latest change. A turn can hold older ones.
    latest: Option<SandboxSettings>,
    bridge_port: Option<u16>,
    running: Option<RunningProxy>,
}

/// The network part of every sandbox policy of one engine, and the proxy that all their
/// processes share.
pub(crate) struct SandboxNetwork {
    state_dir: PathBuf,
    state: Mutex<NetworkState>,
}

impl SandboxNetwork {
    #[must_use]
    pub(crate) fn new(state_dir: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            state_dir,
            state: Mutex::default(),
        })
    }

    /// Puts the network plan of `settings` into `policy`. `bridge_port` is the loopback port
    /// of Zeal that the process of the policy may reach.
    ///
    /// With a list, the process gets out through the proxy only. If there is no proxy, it
    /// does not get out at all. A Windows container has no other way out, so it gets the
    /// proxy without a list too, which then allows every public host.
    pub(crate) fn apply(
        &self,
        settings: &SandboxSettings,
        bridge_port: Option<u16>,
        policy: &mut SandboxPolicy,
    ) {
        if policy.mode == SandboxMode::Off
            || !policy.allow_network
            || (settings.network_allowlist.is_empty() && !is_contained(policy))
        {
            return;
        }
        match self.endpoint(settings, bridge_port) {
            Ok(endpoint) => policy.proxy = Some(endpoint),
            Err(err) => {
                warn!(
                    error = %err,
                    "there is no network proxy, so sandboxed processes get no network"
                );
                policy.allow_network = false;
            }
        }
    }

    /// [`Self::apply`] for the process of an agent. Returns the address of the Internal MCP
    /// Bridge as that process reaches it.
    pub(crate) fn apply_for_agent(
        &self,
        settings: &SandboxSettings,
        bridge_url: Option<String>,
        policy: &mut SandboxPolicy,
    ) -> Option<String> {
        let port = bridge_url.as_deref().and_then(url_port);
        self.apply(settings, port, policy);
        // A Windows container shares loopback ports with the host, so what is passed
        // through to the host is on IPv6 inside it.
        let contained = is_contained(policy);
        bridge_url.map(|url| {
            if contained {
                url.replacen("//127.0.0.1:", "//[::1]:", 1)
            } else {
                url
            }
        })
    }

    /// Applies a changed list to the connections that are made from now on.
    pub(crate) fn settings_changed(&self, settings: &SandboxSettings) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.latest = Some(settings.clone());
        if let Some(running) = &state.running {
            running
                .proxy
                .set_policy(network_rules(settings, state.bridge_port));
        }
        drop(state);
        Self::warm_up(settings);
    }

    /// Finding out whether there are containers runs one, which takes a while. Done ahead,
    /// so that no async thread waits for it.
    pub(crate) fn warm_up(settings: &SandboxSettings) {
        if cfg!(windows) && settings.app_container {
            std::thread::spawn(SandboxRunner::capabilities);
        }
    }

    /// The way to the proxy, which is started if it does not run yet.
    fn endpoint(
        &self,
        settings: &SandboxSettings,
        bridge_port: Option<u16>,
    ) -> io::Result<ProxyEndpoint> {
        settings.allowlist().map_err(io::Error::other)?;
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let new_port = bridge_port.is_some() && state.bridge_port != bridge_port;
        if new_port {
            state.bridge_port = bridge_port;
        }
        let rules = network_rules(state.latest.as_ref().unwrap_or(settings), state.bridge_port);
        let running = match state.running.take() {
            Some(running) => {
                if new_port {
                    running.proxy.set_policy(rules);
                }
                running
            }
            None => self.start_proxy(rules)?,
        };
        let endpoint = ProxyEndpoint {
            port: running.proxy.port(),
            local: running.local.clone(),
            passthrough: bridge_port.into_iter().collect(),
        };
        state.running = Some(running);
        Ok(endpoint)
    }

    fn start_proxy(&self, rules: NetPolicy) -> io::Result<RunningProxy> {
        let proxy = NetProxy::start(rules)?;
        let log = Mutex::new(RefusalLog::default());
        proxy.on_refusal(move |host, port| {
            log.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .note(host, port);
        });
        let local = listen_local(&proxy, &self.state_dir)?;
        Ok(RunningProxy { proxy, local })
    }
}

/// Whether the process of `policy` runs in a Windows container.
fn is_contained(policy: &SandboxPolicy) -> bool {
    cfg!(windows) && policy.mode != SandboxMode::Off && policy.app_container
}

/// A Windows container reaches the proxy through a named pipe.
#[cfg(windows)]
fn listen_local(proxy: &NetProxy, _state_dir: &Path) -> io::Result<Option<PathBuf>> {
    let name = format!(r"\\.\pipe\zeal-net-{}", uuid::Uuid::new_v4().simple());
    proxy.listen_pipe(&name)?;
    Ok(Some(PathBuf::from(name)))
}

/// A Linux sandbox has no network at all, so it reaches the proxy through a Unix socket,
/// which only the sandbox is given.
#[cfg(target_os = "linux")]
fn listen_local(proxy: &NetProxy, state_dir: &Path) -> io::Result<Option<PathBuf>> {
    let dir = state_dir.join("sandbox");
    SandboxRunner::create_private_temp_dir(&dir).map_err(io::Error::other)?;
    let mut socket = dir.join("net.sock");
    if std::os::unix::net::UnixStream::connect(&socket).is_ok() {
        // Another engine on this state directory has it.
        socket = dir.join(format!("net-{}.sock", std::process::id()));
    }
    match std::fs::remove_file(&socket) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
        _ => {}
    }
    proxy.listen_unix(&socket)?;
    Ok(Some(socket))
}

/// Seatbelt leaves the loopback port of the proxy open.
#[cfg(not(any(windows, target_os = "linux")))]
fn listen_local(_proxy: &NetProxy, _state_dir: &Path) -> io::Result<Option<PathBuf>> {
    Ok(None)
}

/// The port of the address of the Internal MCP Bridge.
fn url_port(url: &str) -> Option<u16> {
    let (_, rest) = url.rsplit_once(':')?;
    rest.split('/').next()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listed_settings(entry: &str) -> SandboxSettings {
        SandboxSettings {
            network_allowlist: vec![entry.to_string()],
            ..SandboxSettings::default()
        }
    }

    fn turn_policy(settings: &SandboxSettings) -> SandboxPolicy {
        build_turn_sandbox_policy(
            settings,
            BackendKind::Claude,
            Path::new("ws"),
            Path::new("state/zeal"),
            "s",
        )
    }

    #[test]
    fn a_proxy_that_cannot_start_closes_the_network() {
        // Without a runtime there is no proxy.
        for settings in [listed_settings("a.test"), listed_settings("not a host")] {
            let mut policy = turn_policy(&settings);
            SandboxNetwork::new(PathBuf::from("state/zeal")).apply(&settings, None, &mut policy);
            assert_eq!(policy.proxy, None);
            assert!(!policy.allow_network);
        }
    }

    #[test]
    fn default_settings_leave_a_policy_as_it_was() {
        let settings = SandboxSettings::default();
        let built = turn_policy(&settings);
        let mut applied = built.clone();
        let network = SandboxNetwork::new(PathBuf::from("state/zeal"));
        let url = Some("http://127.0.0.1:5000/mcp".to_string());
        assert_eq!(
            network.apply_for_agent(&settings, url.clone(), &mut applied),
            url
        );
        assert_eq!(applied, built);
        assert_eq!(built.proxy, None);
        assert!(built.allow_network && !built.app_container);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn a_container_without_a_list_still_has_a_network() {
        let settings = SandboxSettings {
            app_container: true,
            ..SandboxSettings::default()
        };
        let network = SandboxNetwork::new(PathBuf::from("state/zeal"));
        let mut policy = turn_policy(&settings);
        let url = Some("http://127.0.0.1:5000/mcp".to_string());
        let url = network.apply_for_agent(&settings, url, &mut policy);
        // The bridge is only reachable if its port is passed through.
        assert_eq!(url.as_deref(), Some("http://[::1]:5000/mcp"));
        assert!(policy.allow_network);
        let endpoint = policy.proxy.expect("the only way out of a container");
        assert!(endpoint.local.is_some());
        assert_eq!(endpoint.passthrough, [5000]);
        // Without a list there is no limit on hosts.
        let rules = network_rules(&settings, Some(5000));
        assert_eq!(rules.default, NetDefault::Public);

        // Without network access it stays closed.
        let closed = SandboxSettings {
            allow_network: false,
            ..settings
        };
        let mut policy = turn_policy(&closed);
        network.apply(&closed, None, &mut policy);
        assert_eq!(policy.proxy, None);
        assert!(!policy.allow_network);
    }

    #[test]
    fn rules_allow_nothing_that_the_settings_do_not() {
        let closed = |settings: &SandboxSettings| {
            let rules = network_rules(settings, Some(5000));
            rules.default == NetDefault::Deny
                && rules.allow.is_empty()
                && rules.internal_allow.is_empty()
        };
        assert!(closed(&listed_settings("not a host")));
        assert!(closed(&SandboxSettings {
            allow_network: false,
            ..listed_settings("a.test")
        }));
        let rules = network_rules(&listed_settings("a.test"), Some(5000));
        assert_eq!(rules.default, NetDefault::Deny);
        assert_eq!(rules.internal_allow, [5000]);
    }

    #[test]
    fn refusals_of_many_hosts_are_counted_within_a_limit() {
        let mut log = RefusalLog::default();
        for index in 0..MAX_COUNTED_HOSTS + 5 {
            log.note(&format!("h{index}.test"), 80);
        }
        assert_eq!(log.counts.len(), MAX_COUNTED_HOSTS);
        assert_eq!(log.further, 5);
        let ten: Vec<u64> = (0..=1000).filter(|&n| is_power_of_ten(n)).collect();
        assert_eq!(ten, [1, 10, 100, 1000]);
    }

    fn assert_common_invariants(policy: &SandboxPolicy, backend: BackendKind, state_dir: &Path) {
        let home = dirs::home_dir().expect("home");

        // 1. The directories of other sessions are denied, and temp_dir is not itself denied.
        let temp_root = sandbox_temp_root(state_dir);
        assert!(!temp_root.starts_with(state_dir));
        assert!(policy.denied_read_paths.contains(&temp_root));
        assert_eq!(policy.temp_dir.parent(), Some(temp_root.as_path()));
        assert!(!policy.denied_read_paths.contains(&policy.temp_dir));
        assert!(
            policy
                .denied_read_paths
                .contains(&mcp_server_dir(state_dir))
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
    fn a_terminal_follows_the_mode_and_gets_no_agent_state() {
        let state_dir = Path::new("state/zeal");
        for mode in [
            SandboxMode::Off,
            SandboxMode::ReadOnly,
            SandboxMode::WorkspaceWrite,
        ] {
            let settings = SandboxSettings {
                mode,
                ..SandboxSettings::default()
            };
            let policy =
                build_terminal_sandbox_policy(&settings, Path::new("ws"), state_dir, "sess-1");
            assert_eq!(policy.mode, mode);
            assert!(policy.always_writable_roots.is_empty());
            assert!(policy.denied_read_paths.contains(&state_dir.to_path_buf()));
        }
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
    fn mcp_servers_can_use_their_directory_and_caches_but_no_agent_state() {
        let home = dirs::home_dir().expect("home");
        let settings = SandboxSettings::default();
        let state_dir = Path::new("state/zeal");
        let ws = Path::new("ws");
        let policy = build_mcp_sandbox_policy(&settings, ws, state_dir, "docs", Origin::Global);

        assert_eq!(policy.mode, settings.mode);
        let server_dir = mcp_server_dir(state_dir);
        assert_eq!(
            policy.always_writable_roots,
            std::slice::from_ref(&server_dir)
        );
        assert!(
            !policy
                .denied_read_paths
                .iter()
                .any(|p| server_dir.starts_with(p))
        );
        let project =
            build_mcp_sandbox_policy(&settings, ws, state_dir, "project-docs", Origin::Project);
        assert!(project.always_writable_roots.is_empty());
        assert!(project.denied_read_paths.contains(&server_dir));

        for rel in TOOLCHAIN_CACHE_PATHS {
            assert!(policy.extra_writable_roots.contains(&home.join(rel)));
        }
        for backend in [BackendKind::Claude, BackendKind::Codex, BackendKind::Acp] {
            for rel in agent_state_paths(backend) {
                assert!(!policy.extra_writable_roots.contains(&home.join(rel)));
            }
        }
    }

    #[test]
    fn every_mcp_server_has_its_own_temporary_directory() {
        let settings = SandboxSettings::default();
        let temp_dir = |ws: &str, name: &str| {
            let state = Path::new("state/zeal");
            build_mcp_sandbox_policy(&settings, Path::new(ws), state, name, Origin::Global).temp_dir
        };
        let docs = temp_dir("ws", "docs");
        assert_eq!(docs, temp_dir("ws", "docs"));
        assert_ne!(docs, temp_dir("other", "docs"));
        assert_ne!(docs, temp_dir("ws", "do.cs"));
    }

    #[test]
    fn mcp_servers_keep_the_files_of_earlier_versions() {
        let root = tempfile::TempDir::new().expect("tempdir");
        let state = root.path().join("state");
        std::fs::create_dir_all(state.join("mcp")).expect("old directory");
        std::fs::write(state.join("mcp/notes.db"), "x").expect("file");

        let dir = prepare_mcp_server_dir(&state);
        assert_eq!(dir, root.path().join("zeal-mcp"));
        assert!(dir.join("notes.db").is_file());
        assert!(!state.join("mcp").exists());
        // Nothing to take over the next time.
        assert_eq!(prepare_mcp_server_dir(&state), dir);
    }

    #[test]
    fn only_caches_of_installed_toolchains_are_created() {
        let home = tempfile::TempDir::new().expect("tempdir");
        let npm = home.path().join(".npm");
        let cargo = home.path().join(".cargo/git");
        create_missing_caches(&[npm.clone(), cargo.clone()]);
        assert!(npm.is_dir());
        assert!(!home.path().join(".cargo").exists());
    }

    fn link_dir(link: &Path, target: &Path) {
        #[cfg(windows)]
        let linked = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .args([link, target])
            .output()
            .is_ok_and(|out| out.status.success());
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(target, link).is_ok();
        assert!(linked, "failed to create a link");
    }

    #[test]
    fn directories_from_variables_cannot_be_redirected_by_a_link() {
        let root = tempfile::TempDir::new().expect("tempdir");
        let base = canonicalize_with_ancestors(root.path());
        let outside = base.join("outside");
        std::fs::create_dir_all(outside.join("state")).expect("outside");
        let ws = base.join("ws");
        std::fs::create_dir_all(ws.join("state")).expect("workspace");
        let link = ws.join("link");
        link_dir(&link, &outside);

        let from = |dir: PathBuf| directory_from(Some(dir.into()));
        assert_eq!(from(link.clone()), None);
        assert_eq!(from(link.join("state")), None);
        assert_eq!(from(link.join("")), None);
        assert_eq!(from(link.join(".")), None);
        assert_eq!(from(link.join("missing")), None);
        assert_eq!(from(ws.join("..").join("outside")), None);
        assert_eq!(from(ws.join("state")), Some(ws.join("state")));
        assert_eq!(from(outside.join("missing")), Some(outside.join("missing")));
        // The target may be gone, and come back later.
        std::fs::remove_dir_all(&outside).expect("remove target");
        assert_eq!(from(link.clone()), None);
        assert_eq!(from(link.join("")), None);
    }

    #[test]
    fn writable_directories_are_recognized_under_another_name() {
        let root = tempfile::TempDir::new().expect("tempdir");
        let base = canonicalize_with_ancestors(root.path());
        let ws = base.join("ws");
        let cache = base.join("cache");
        std::fs::create_dir_all(&ws).expect("workspace");
        std::fs::create_dir_all(&cache).expect("cache");
        let (ws_alias, cache_alias) = (base.join("ws-alias"), base.join("cache-alias"));
        link_dir(&ws_alias, &ws);
        link_dir(&cache_alias, &cache);

        for (ws_name, cache_name) in [(&ws, &cache), (&ws_alias, &cache_alias)] {
            let roots = std::slice::from_ref(cache_name);
            assert!(!needs_own_root(&ws.join("uv"), ws_name, roots));
            assert!(!needs_own_root(&cache.join("uv"), ws_name, roots));
            assert!(needs_own_root(&base.join("other"), ws_name, roots));
        }
    }

    #[test]
    fn only_absolute_paths_are_taken_from_variables() {
        let here = canonicalize_with_ancestors(&std::env::temp_dir());
        assert_eq!(directory_from(Some(here.clone().into())), Some(here));
        assert_eq!(directory_from(Some("cache".into())), None);
        assert_eq!(directory_from(Some("".into())), None);
        assert_eq!(directory_from(None), None);
    }

    #[test]
    fn a_verification_gate_cannot_change_the_state_of_the_agent() {
        let settings = SandboxSettings::default();
        let task = build_queue_sandbox_policy(
            &settings,
            BackendKind::Claude,
            Path::new("ws"),
            Path::new("state/zeal"),
            "task-1",
        );
        assert!(!task.always_writable_roots.is_empty());
        let gate = gate_sandbox_policy(&task);
        assert!(gate.always_writable_roots.is_empty());
        assert_eq!((gate.mode, gate.temp_dir), (task.mode, task.temp_dir));
    }
}
