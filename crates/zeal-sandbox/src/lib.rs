//! Cross-platform baseline OS process-tree sandboxing for Zeal (D20).
//!
//! Wraps both native PTY shells (`zeal-tools`) and external CLI backends
//! (`zeal-agents`) with scrubbed `ZEAL_*` env vars, isolated temp directories,
//! process-tree kill-on-drop, and platform resource quotas.

mod appcontainer;
mod chunked;
mod exec;
pub mod net_policy;
mod policy;
pub mod proxy;
mod relay;
pub mod seccomp;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

pub use appcontainer::{
    ContainerCheck, ContainerSpec, GrantRight, NET_CAPABILITY, capability_name, check_container,
    plan_grants,
};
#[cfg(windows)]
pub use appcontainer::{GrantLedger, remove_stale_profiles};
pub use exec::{
    EXEC_SUBCOMMAND, ExecSpec, exec_argv, launcher, proxy_env, register_launcher, run_exec,
};
pub use net_policy::{
    AddressRule, HostPattern, HostVerdict, NetDefault, NetPolicy, PatternError, check_address,
};
pub use policy::{
    PROVIDER_CREDENTIAL_ENV_VARS, ProxyEndpoint, SandboxCapabilities, SandboxPolicy,
    build_bwrap_args, build_bwrap_launch_args, build_env, build_env_os, build_seatbelt_args,
    build_seatbelt_profile, clean_temp_path, is_provider_credential_env_name, validate_policy,
};
pub use proxy::{
    Dialer, NetProxy, ProxyShared, ProxyStream, RefusalObserver, SystemDialer, serve_connection,
};
pub use relay::{relay, serve_relay};
#[cfg(target_os = "linux")]
pub use seccomp::apply_to_current_thread;
pub use seccomp::{BpfInstruction, FilterArch, FilterRules, filter_program, native_arch};
#[cfg(windows)]
pub use windows::{JobObjectGuard, attach_pid_to_sandbox_job, windows_version_label};

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io;
use std::process::ExitStatus;
use thiserror::Error;
use tokio::process::{Child, Command};
use zeal_protocol::SandboxMode;

/// Errors returned by [`SandboxRunner`] setup and policy validation.
#[derive(Debug, Error)]
pub enum SandboxError {
    /// The supplied [`SandboxPolicy`] is invalid or incomplete.
    #[error("invalid sandbox policy: {0}")]
    InvalidPolicy(String),

    /// An OS sandbox primitive failed to initialize (fail closed).
    #[error("sandbox setup failed: {0}")]
    SetupFailed(String),

    /// Underlying process spawn or filesystem I/O error.
    #[error("sandbox I/O error: {0}")]
    Io(#[from] io::Error),
}

/// RAII wrapper around a spawned [`Child`] guaranteeing that the entire child
/// process tree is terminated when dropped.
pub struct SandboxedChild {
    pub(crate) child: Child,
    #[cfg(windows)]
    pub(crate) job: Option<windows::JobObjectGuard>,
    /// The profile of the container, deleted after its processes ended.
    #[cfg(windows)]
    pub(crate) container: Option<appcontainer::OwnedProfile>,
    #[cfg(unix)]
    pub(crate) pgid: Option<i32>,
}

impl SandboxedChild {
    /// Returns the OS process ID of the root child process, if still available.
    #[must_use]
    pub fn id(&self) -> Option<u32> {
        self.child.id()
    }

    /// The name of the container that the process runs in.
    #[cfg(windows)]
    #[must_use]
    pub fn container_name(&self) -> Option<&str> {
        self.container
            .as_ref()
            .map(appcontainer::OwnedProfile::name)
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
            drop(self.container.take());
        }
        #[cfg(unix)]
        {
            if let Some(pgid) = self.pgid.take() {
                unix::kill_process_group(pgid);
            }
            let _ = self.child.start_kill();
        }
    }

    /// Like [`Self::kill_tree`], but on Windows first waits until the processes of the tree
    /// have ended. Closing a job only starts to end them.
    pub async fn kill_tree_and_wait(&mut self) {
        #[cfg(windows)]
        if let Some(job) = &self.job {
            windows::end_job(job).await;
        }
        self.kill_tree();
    }

    /// Waits for the root child process to exit.
    pub async fn wait(&mut self) -> io::Result<ExitStatus> {
        self.child.wait().await
    }
}

impl Drop for SandboxedChild {
    fn drop(&mut self) {
        self.kill_tree();
    }
}

/// Entrypoint for validating sandbox policies, scrubbing environments, and
/// spawning sandboxed child process trees.
pub struct SandboxRunner;

impl SandboxRunner {
    /// Returns honest sandbox enforcement capabilities for the current OS.
    #[must_use]
    pub fn capabilities() -> SandboxCapabilities {
        #[cfg(windows)]
        {
            windows::capabilities()
        }
        #[cfg(unix)]
        {
            unix::capabilities()
        }
        #[cfg(not(any(windows, unix)))]
        {
            SandboxCapabilities {
                process_tree_kill: false,
                resource_quotas: false,
                restricted_token: false,
                fs_write_isolation: false,
                network_block: false,
                network_allowlist: false,
                syscall_filter: false,
                app_container: false,
            }
        }
    }

    /// Like [`Self::capabilities`], with `app_container` false. On Windows, finding out
    /// whether there are containers runs one, so this is for callers that need none.
    #[must_use]
    pub fn capabilities_without_container() -> SandboxCapabilities {
        #[cfg(windows)]
        {
            windows::capabilities_without_container()
        }
        #[cfg(not(windows))]
        {
            Self::capabilities()
        }
    }

    /// Validates `policy`, failing closed on empty/nonexistent workspace roots
    /// or invalid quotas when `mode != SandboxMode::Off`, and on limits that this
    /// system cannot enforce.
    pub fn validate_policy(policy: &SandboxPolicy) -> Result<(), SandboxError> {
        policy::validate_policy(policy)?;
        let capabilities = if policy.app_container && policy.mode != SandboxMode::Off {
            Self::capabilities()
        } else {
            Self::capabilities_without_container()
        };
        policy::check_enforceable(policy, capabilities)
    }

    /// Scrubs `ZEAL_*` control variables and known provider API credentials, and
    /// redirects `TEMP`/`TMP`/`TMPDIR` to `policy.temp_dir` when set.
    #[must_use]
    pub fn build_env(
        policy: &SandboxPolicy,
        base_env: Vec<(OsString, OsString)>,
    ) -> Vec<(OsString, OsString)> {
        policy::build_env(policy, base_env)
    }

    /// Scrubs `ZEAL_*` control variables from `OsString` pairs without losing
    /// non-UTF-8 values, preserves caller-selected provider credentials, and
    /// redirects `TEMP`/`TMP`/`TMPDIR` when sandboxing is enabled.
    #[must_use]
    pub fn build_env_os(
        policy: &SandboxPolicy,
        base_env: Vec<(OsString, OsString)>,
    ) -> Vec<(OsString, OsString)> {
        policy::build_env_os(policy, base_env)
    }

    /// Generates a macOS Seatbelt profile for `policy` (testable on every OS).
    #[must_use]
    pub fn build_seatbelt_profile(policy: &SandboxPolicy) -> String {
        policy::build_seatbelt_profile(policy)
    }

    /// Generates Linux `bubblewrap` arguments for `policy` (testable on every OS).
    #[must_use]
    pub fn build_bwrap_args(policy: &SandboxPolicy, program: &str, args: &[String]) -> Vec<String> {
        policy::build_bwrap_args(policy, program, args)
    }

    /// Returns a wrapped `(program, args)` invocation using `sandbox-exec` (macOS)
    /// or `bwrap` (Linux) when `policy.mode != SandboxMode::Off` and the platform
    /// sandbox binary is available. Returns `None` when no Unix sandbox wrapper binary is
    /// installed, and on Windows unless the policy asks for a container. There the command
    /// is the launcher, or one that only fails if the container cannot be prepared.
    #[must_use]
    pub fn wrap_command_argv(
        policy: &SandboxPolicy,
        program: &str,
        args: &[String],
    ) -> Option<(String, Vec<String>)> {
        #[cfg(unix)]
        {
            unix::wrap_command_argv(policy, program, args)
        }
        #[cfg(windows)]
        {
            windows::wrap_command_argv(policy, program, args)
        }
        #[cfg(not(any(windows, unix)))]
        {
            let _ = (policy, program, args);
            None
        }
    }

    /// Like [`Self::wrap_command_argv`], for a caller that can report why a command cannot
    /// be prepared, and then starts nothing.
    pub fn try_wrap_command_argv(
        policy: &SandboxPolicy,
        program: &str,
        args: &[String],
    ) -> Result<Option<(String, Vec<String>)>, SandboxError> {
        #[cfg(windows)]
        {
            windows::try_wrap_command_argv(policy, program, args)
        }
        #[cfg(not(windows))]
        {
            Ok(Self::wrap_command_argv(policy, program, args))
        }
    }

    /// Creates `dir` with owner-only permissions (`0700` on Unix).
    pub fn create_private_temp_dir(dir: &std::path::Path) -> Result<(), SandboxError> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            let mut builder = std::fs::DirBuilder::new();
            builder.recursive(true).mode(0o700);
            builder.create(dir).map_err(|err| {
                SandboxError::SetupFailed(format!(
                    "failed to create sandbox temp_dir '{}': {err}",
                    dir.display()
                ))
            })?;
        }
        #[cfg(not(unix))]
        {
            std::fs::create_dir_all(dir).map_err(|err| {
                SandboxError::SetupFailed(format!(
                    "failed to create sandbox temp_dir '{}': {err}",
                    dir.display()
                ))
            })?;
        }
        Ok(())
    }

    /// Validates `policy`, prepares the isolated temp directory, scrubs `ZEAL_*`
    /// and known provider API credential env vars, and spawns `cmd` inside the
    /// platform process-tree sandbox.
    ///
    /// Note: Because `std::process::Command::get_envs()` does not reveal whether
    /// `cmd.env_clear()` was called, this method merges `std::env::vars_os()` with
    /// explicit `cmd.env(...)` / `cmd.env_remove(...)` overrides. Callers that
    /// must withhold specific ambient variables should use `cmd.env_remove(...)`.
    /// On Windows it also replaces the creation flags of `cmd`.
    ///
    /// Fails closed (returns `Err`) whenever `policy.mode != SandboxMode::Off`
    /// and validation or OS sandbox setup fails.
    pub fn spawn(
        cmd: &mut Command,
        policy: &SandboxPolicy,
    ) -> Result<SandboxedChild, SandboxError> {
        Self::validate_policy(policy)?;

        // `build_env` points the process there in every mode.
        if !policy.temp_dir.as_os_str().is_empty() {
            Self::create_private_temp_dir(&policy.temp_dir)?;
        }

        let effective_env = Self::build_env(policy, merge_command_env(cmd));
        let is_batch_file = std::path::Path::new(cmd.as_std().get_program())
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"));

        cmd.env_clear();
        cmd.envs(effective_env);
        if cfg!(windows) && is_batch_file {
            cmd.env("NoDefaultCurrentDirectoryInExePath", "1");
        }

        #[cfg(windows)]
        {
            windows::spawn_platform(cmd, policy)
        }
        #[cfg(unix)]
        {
            unix::spawn_platform(cmd, policy)
        }
        #[cfg(not(any(windows, unix)))]
        {
            Err(SandboxError::SetupFailed(
                "unsupported operating system for SandboxRunner".to_string(),
            ))
        }
    }

    /// Like [`Self::spawn`], but uses the caller's exact `OsString` environment
    /// instead of inheriting ambient `std::env::vars_os()`. Preserves non-UTF-8
    /// values and caller-selected credentials while still stripping `ZEAL_*`
    /// and isolating `TEMP`/`TMP`/`TMPDIR` when `policy.mode != SandboxMode::Off`.
    pub fn spawn_with_env_os(
        cmd: &mut Command,
        env: Vec<(OsString, OsString)>,
        policy: &SandboxPolicy,
    ) -> Result<SandboxedChild, SandboxError> {
        Self::validate_policy(policy)?;

        if policy.mode != SandboxMode::Off {
            Self::create_private_temp_dir(&policy.temp_dir)?;
        }

        let effective_env = Self::build_env_os(policy, env);
        let is_batch_file = std::path::Path::new(cmd.as_std().get_program())
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"));

        cmd.env_clear();
        cmd.envs(effective_env);
        if cfg!(windows) && is_batch_file {
            cmd.env("NoDefaultCurrentDirectoryInExePath", "1");
        }

        #[cfg(windows)]
        {
            windows::spawn_platform(cmd, policy)
        }
        #[cfg(unix)]
        {
            unix::spawn_platform(cmd, policy)
        }
        #[cfg(not(any(windows, unix)))]
        {
            Err(SandboxError::SetupFailed(
                "unsupported operating system for SandboxRunner".to_string(),
            ))
        }
    }
}

fn merge_command_env(cmd: &Command) -> Vec<(OsString, OsString)> {
    // Key by uppercase on Windows so explicit cmd.env overrides replace inherited vars cleanly.
    let mut map: BTreeMap<OsString, (OsString, OsString)> = BTreeMap::new();
    let key_of = |k: &OsStr| {
        if cfg!(windows) {
            k.to_ascii_uppercase()
        } else {
            k.to_os_string()
        }
    };

    for (k, v) in std::env::vars_os() {
        map.insert(key_of(&k), (k, v));
    }
    for (k, v) in cmd.as_std().get_envs() {
        match v {
            Some(val) => {
                map.insert(key_of(k), (k.to_os_string(), val.to_os_string()));
            }
            None => {
                map.remove(&key_of(k));
            }
        }
    }
    map.into_values().collect()
}
