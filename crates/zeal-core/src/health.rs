//! Provider, CLI, and Git checkpoint readiness evaluation (issue #102).
//!
//! All checks are local and non-billable: this module only inspects credential
//! sources via [`SecretStore::api_key_source`] (never calling
//! [`SecretStore::get_api_key`]), resolves CLI executables on `PATH`, and
//! checks Git availability via [`zeal_workspace::find_git`].

use crate::config::ZealConfig;
use crate::permissions::redact_secrets;
use crate::routing::RateLimitTracker;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use zeal_agents::builtin_acp_presets;
use zeal_agents::login::terminal_command;
use zeal_agents::process::{resolve_cli, resolve_outside_workspaces};
use zeal_agents::setup::{Os, Places, install_state, plan};
use zeal_llm::{SecretStore, parse_provider_and_model, provider_env_var};
use zeal_protocol::{
    ApiKeySource, BackendKind, CliAccount, CliInstallState, CliSetup, CliSignIn, LlmProviderKind,
    ProviderHealthEntry, ProviderHealthStatus, ProviderLoginMethod,
};
use zeal_workspace::find_git;

/// Direct LLM providers supported by the native agent backend.
pub const NATIVE_PROVIDERS: &[LlmProviderKind] = &[
    LlmProviderKind::Anthropic,
    LlmProviderKind::OpenAi,
    LlmProviderKind::Gemini,
];

const CLI_AUTH_UNVERIFIED_DETAIL: &str = "CLI executable found";

/// Readiness of Git-backed workspace checkpoints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitCheckpointHealth {
    pub checkpoints_enabled: bool,
    pub git_ready: bool,
    pub git_path: Option<String>,
    pub reason: Option<String>,
}

/// Selected default backend and native model readiness summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DefaultReadiness {
    pub default_backend: BackendKind,
    pub default_model: String,
    pub default_model_provider: LlmProviderKind,
    pub default_model_ready: bool,
}

/// Non-secret credential status for one native LLM provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeProviderStatus {
    pub provider: LlmProviderKind,
    pub configured: bool,
    pub source: Option<String>,
    pub selected_for_default_model: bool,
}

/// Full local readiness report shared by `zeal health` (human & JSON) and core diagnostics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthReport {
    pub defaults: DefaultReadiness,
    pub native_providers: Vec<NativeProviderStatus>,
    pub providers: Vec<ProviderHealthEntry>,
    pub git: GitCheckpointHealth,
    pub warnings: Vec<String>,
    pub recommendations: Vec<String>,
}

struct ProbedNativeProviders {
    statuses: Vec<NativeProviderStatus>,
    entries: Vec<ProviderHealthEntry>,
    warnings: Vec<String>,
    default_model_provider: LlmProviderKind,
    default_model_ready: bool,
}

fn probe_native_providers(
    config: &ZealConfig,
    secrets: Option<&dyn SecretStore>,
    rate_limits: &RateLimitTracker,
    now_unix: i64,
) -> ProbedNativeProviders {
    let (default_model_provider, _) = parse_provider_and_model(&config.llm.default_model);
    let native_cooldown = rate_limits.status(BackendKind::Native, now_unix);
    let mut statuses = Vec::with_capacity(NATIVE_PROVIDERS.len());
    let mut per_provider_entries = Vec::with_capacity(NATIVE_PROVIDERS.len());
    let mut warnings = Vec::new();
    let mut default_model_source: Option<String> = None;

    for &provider in NATIVE_PROVIDERS {
        let (configured, source) = match secrets {
            Some(store) => match store.api_key_source(provider) {
                Ok(ApiKeySource::Environment) => {
                    (true, Some(format!("env:{}", provider_env_var(provider))))
                }
                Ok(ApiKeySource::Keychain) => (true, Some("OS Keychain".to_string())),
                Ok(ApiKeySource::None) => (false, None),
                Err(err) => {
                    warnings.push(format!(
                        "could not check {} API key source: {}",
                        provider.as_str(),
                        redact_secrets(&err.to_string())
                    ));
                    (false, None)
                }
            },
            None => (false, None),
        };
        let selected_for_default_model = provider == default_model_provider;
        if selected_for_default_model && configured {
            default_model_source.clone_from(&source);
        }
        let local_status = if configured {
            ProviderHealthStatus::Ready
        } else {
            ProviderHealthStatus::Unavailable {
                reason: "API key not configured".to_string(),
            }
        };
        let status = overlay_cooldown(&native_cooldown, local_status);
        statuses.push(NativeProviderStatus {
            provider,
            configured,
            source: source.clone(),
            selected_for_default_model,
        });
        per_provider_entries.push(ProviderHealthEntry {
            backend: BackendKind::Native,
            acp_agent: None,
            llm_provider: Some(provider),
            detail: source,
            status,
            sign_in: None,
            cli_version: None,
            sign_in_checking: false,
            setup: None,
            accounts: Vec::new(),
            named_accounts: Vec::new(),
            last_checked_at: now_unix,
        });
    }

    let default_model_ready = default_model_source.is_some();
    let aggregate_local = if default_model_ready {
        ProviderHealthStatus::Ready
    } else {
        ProviderHealthStatus::Unavailable {
            reason: format!(
                "selected model '{}' requires {} API key (not configured)",
                config.llm.default_model,
                default_model_provider.as_str()
            ),
        }
    };
    let aggregate_detail = match &default_model_source {
        Some(src) => Some(format!(
            "default model '{}' ({src})",
            config.llm.default_model
        )),
        None => Some(format!(
            "default model '{}' ({})",
            config.llm.default_model,
            default_model_provider.as_str()
        )),
    };

    let mut entries = Vec::with_capacity(1 + per_provider_entries.len());
    entries.push(ProviderHealthEntry {
        backend: BackendKind::Native,
        acp_agent: None,
        llm_provider: None,
        detail: aggregate_detail,
        status: overlay_cooldown(&native_cooldown, aggregate_local),
        sign_in: None,
        cli_version: None,
        sign_in_checking: false,
        setup: None,
        accounts: Vec::new(),
        named_accounts: Vec::new(),
        last_checked_at: now_unix,
    });
    entries.extend(per_provider_entries);

    ProbedNativeProviders {
        statuses,
        entries,
        warnings,
        default_model_provider,
        default_model_ready,
    }
}

/// [`resolve_cli`] returns a path unchanged, so an absolute path that is not a
/// file, such as a deleted custom binary, is rejected here.
pub(crate) fn find_cli(command: &Path, workspace_root: &Path) -> io::Result<PathBuf> {
    let resolved = resolve_cli(command, workspace_root)?;
    let runs = !resolved.is_absolute()
        || resolved.is_file()
        || (cfg!(windows)
            && resolved.extension().is_none()
            && resolved.with_extension("exe").is_file());
    if runs {
        Ok(resolved)
    } else {
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            "program path is not a file",
        ))
    }
}

/// A state without an action. The caller adds the command and links.
pub(crate) fn cli_setup_entry(
    installed: bool,
    incompatible: bool,
    version: Option<&str>,
    latest: Option<&str>,
) -> CliSetup {
    CliSetup {
        state: install_state(installed, incompatible, version, latest),
        latest_version: latest.map(str::to_string),
        command: None,
        runnable: false,
        docs_url: String::new(),
        check_failed: false,
    }
}

/// Official instructions for the built-in ACP agents, which Zeal does not install.
fn acp_docs_url(agent: &str) -> Option<&'static str> {
    match agent {
        "agy" => Some("https://antigravity.google/docs/cli-overview"),
        "gemini" => Some("https://github.com/google-gemini/gemini-cli"),
        "opencode" => Some("https://opencode.ai/docs/"),
        _ => None,
    }
}

/// The install state the file system alone shows, before any probe.
fn local_setup(
    backend: BackendKind,
    acp_agent: Option<&str>,
    command: &Path,
    resolved: Option<&Path>,
    workspace_root: &Path,
) -> Option<CliSetup> {
    let mut entry = cli_setup_entry(resolved.is_some(), false, None, None);
    match backend {
        BackendKind::Claude | BackendKind::Codex => {
            let roots = [workspace_root.to_path_buf()];
            let plan = plan(
                backend,
                command,
                resolved,
                None,
                Os::current(),
                &Places::from_env(),
                &|name| resolve_outside_workspaces(Path::new(name), &roots).ok(),
            );
            entry.runnable = plan.runnable();
            entry.command = plan.command;
            entry.docs_url = plan.docs_url.to_string();
        }
        _ => {
            entry.docs_url = acp_docs_url(acp_agent?)?.to_string();
            if entry.state != CliInstallState::Missing {
                return None;
            }
        }
    }
    Some(entry)
}

fn probe_cli_entry(
    backend: BackendKind,
    acp_agent: Option<String>,
    command: &Path,
    workspace_root: &Path,
    rate_limits: &RateLimitTracker,
    now_unix: i64,
) -> ProviderHealthEntry {
    let cooldown = rate_limits.status(backend, now_unix);
    let found = find_cli(command, workspace_root);
    let setup = local_setup(
        backend,
        acp_agent.as_deref(),
        command,
        found.as_deref().ok(),
        workspace_root,
    );
    let (local_status, detail) = match found {
        Ok(resolved) => (
            ProviderHealthStatus::ExecutableFound {
                detail: CLI_AUTH_UNVERIFIED_DETAIL.to_string(),
            },
            Some(resolved.display().to_string()),
        ),
        Err(err) => (
            ProviderHealthStatus::Unavailable {
                reason: redact_secrets(&err.to_string()),
            },
            None,
        ),
    };
    ProviderHealthEntry {
        backend,
        acp_agent,
        llm_provider: None,
        detail,
        status: overlay_cooldown(&cooldown, local_status),
        sign_in: None,
        cli_version: None,
        sign_in_checking: false,
        setup,
        accounts: Vec::new(),
        named_accounts: Vec::new(),
        last_checked_at: now_unix,
    }
}

fn overlay_cooldown(
    cooldown: &ProviderHealthStatus,
    local: ProviderHealthStatus,
) -> ProviderHealthStatus {
    if matches!(cooldown, ProviderHealthStatus::RateLimited { .. }) {
        cooldown.clone()
    } else {
        local
    }
}

fn configured_cli_accounts(config: &ZealConfig, backend: BackendKind) -> Vec<CliAccount> {
    config
        .accounts
        .for_backend(backend)
        .map(|accounts| {
            accounts
                .iter()
                .map(|(name, dir)| CliAccount {
                    name: name.clone(),
                    dir: dir.to_string_lossy().into_owned(),
                    sign_in: None,
                    sign_in_checking: false,
                    rate_limited_until: None,
                })
                .collect()
        })
        .unwrap_or_default()
}

fn probe_cli_providers(
    config: &ZealConfig,
    workspace_root: &Path,
    rate_limits: &RateLimitTracker,
    now_unix: i64,
) -> Vec<ProviderHealthEntry> {
    let mut entries = Vec::new();

    // Claude Code CLI.
    let claude_bin = config.cli_binary(BackendKind::Claude).unwrap_or("claude");
    let mut claude_entry = probe_cli_entry(
        BackendKind::Claude,
        None,
        Path::new(claude_bin),
        workspace_root,
        rate_limits,
        now_unix,
    );
    claude_entry.named_accounts = configured_cli_accounts(config, BackendKind::Claude);
    entries.push(claude_entry);

    // Codex CLI.
    let codex_bin = config.cli_binary(BackendKind::Codex).unwrap_or("codex");
    let mut codex_entry = probe_cli_entry(
        BackendKind::Codex,
        None,
        Path::new(codex_bin),
        workspace_root,
        rate_limits,
        now_unix,
    );
    codex_entry.named_accounts = configured_cli_accounts(config, BackendKind::Codex);
    entries.push(codex_entry);

    // Built-in ACP presets (allowing user command overrides).
    let mut acp_names_seen = HashSet::new();
    for preset in builtin_acp_presets() {
        acp_names_seen.insert(preset.name.clone());
        let cmd = config
            .acp
            .agents
            .get(&preset.name)
            .map(|entry| Path::new(entry.command.as_str()))
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(preset.command.as_path());
        entries.push(probe_cli_entry(
            BackendKind::Acp,
            Some(preset.name),
            cmd,
            workspace_root,
            rate_limits,
            now_unix,
        ));
    }

    // Custom configured ACP agents.
    let mut custom_names: Vec<String> = config
        .acp
        .agents
        .keys()
        .filter(|k| !acp_names_seen.contains(*k))
        .cloned()
        .collect();
    custom_names.sort();
    for name in custom_names {
        if let Some(entry) = config.acp.agents.get(&name) {
            if entry.command.trim().is_empty() {
                let cooldown = rate_limits.status(BackendKind::Acp, now_unix);
                entries.push(ProviderHealthEntry {
                    backend: BackendKind::Acp,
                    acp_agent: Some(name),
                    llm_provider: None,
                    detail: None,
                    status: overlay_cooldown(
                        &cooldown,
                        ProviderHealthStatus::Unavailable {
                            reason: "empty command configured".to_string(),
                        },
                    ),
                    sign_in: None,
                    cli_version: None,
                    sign_in_checking: false,
                    setup: None,
                    accounts: Vec::new(),
                    named_accounts: Vec::new(),
                    last_checked_at: now_unix,
                });
            } else {
                entries.push(probe_cli_entry(
                    BackendKind::Acp,
                    Some(name),
                    Path::new(&entry.command),
                    workspace_root,
                    rate_limits,
                    now_unix,
                ));
            }
        }
    }

    entries
}

/// Checks whether Git >= 2.32 is available for shadow Git checkpoints.
#[must_use]
pub fn evaluate_git_checkpoint_health(
    config: &ZealConfig,
    workspace_root: &Path,
) -> GitCheckpointHealth {
    let checkpoints_enabled = config.checkpoints.enabled;
    match find_git(config.checkpoints.git_binary.as_deref(), workspace_root) {
        Ok(git) => GitCheckpointHealth {
            checkpoints_enabled,
            git_ready: true,
            git_path: Some(git.path().display().to_string()),
            reason: None,
        },
        Err(err) => GitCheckpointHealth {
            checkpoints_enabled,
            git_ready: false,
            git_path: None,
            reason: Some(redact_secrets(&err.to_string())),
        },
    }
}

/// Evaluates provider health entries for `ServerEvent::ProviderHealthUpdated`.
///
/// Does not invoke `git --version` so interactive UI refreshes stay fast.
#[must_use]
pub fn evaluate_provider_health(
    config: &ZealConfig,
    _default_backend: BackendKind,
    secrets: Option<&dyn SecretStore>,
    rate_limits: &RateLimitTracker,
    workspace_root: &Path,
    now_unix: i64,
) -> Vec<ProviderHealthEntry> {
    let mut providers = probe_native_providers(config, secrets, rate_limits, now_unix).entries;
    providers.extend(probe_cli_providers(
        config,
        workspace_root,
        rate_limits,
        now_unix,
    ));
    providers
}

/// Evaluates the full local readiness report including defaults, native
/// providers, external CLI backends, Git checkpoints, warnings, and setup
/// recommendations.
#[must_use]
pub fn evaluate_health_report(
    config: &ZealConfig,
    default_backend: BackendKind,
    secrets: Option<&dyn SecretStore>,
    rate_limits: &RateLimitTracker,
    workspace_root: &Path,
    now_unix: i64,
) -> HealthReport {
    let native = probe_native_providers(config, secrets, rate_limits, now_unix);
    let mut providers = native.entries;
    providers.extend(probe_cli_providers(
        config,
        workspace_root,
        rate_limits,
        now_unix,
    ));
    let git = evaluate_git_checkpoint_health(config, workspace_root);

    let mut warnings = native.warnings;
    let mut recommendations = Vec::new();

    if !native.default_model_ready {
        let other_configured: Vec<&str> = native
            .statuses
            .iter()
            .filter(|s| s.configured && s.provider != native.default_model_provider)
            .map(|s| s.provider.as_str())
            .collect();
        let req = native.default_model_provider;
        if !other_configured.is_empty() {
            warnings.push(format!(
                "selected default model '{}' requires {} API key, which is not configured (configured: {})",
                config.llm.default_model,
                req.as_str(),
                other_configured.join(", ")
            ));
            recommendations.push(format!(
                "run `zeal auth set-key {}` (or set {}), or set `[llm] default_model` in config.toml to a model for {}",
                req.as_str(),
                provider_env_var(req),
                other_configured.join(" or ")
            ));
        } else {
            warnings.push(format!(
                "selected default model '{}' requires {} API key, which is not configured",
                config.llm.default_model,
                req.as_str()
            ));
            recommendations.push(format!(
                "run `zeal auth set-key {}` (or set {}) to enable native model turns",
                req.as_str(),
                provider_env_var(req)
            ));
        }
    }

    if let Some(off) = config.off_provider(default_backend, None, None) {
        warnings.push(format!(
            "default provider {} is turned off for new chats",
            off.label()
        ));
        recommendations.push("turn it on in Settings or choose another default".to_string());
    }

    let default_entry = providers.iter().find(|entry| match default_backend {
        BackendKind::Acp => {
            entry.backend == BackendKind::Acp
                && entry.acp_agent.as_deref() == Some(config.acp.default_agent.as_str())
        }
        other => {
            entry.backend == other && entry.acp_agent.is_none() && entry.llm_provider.is_none()
        }
    });
    if let Some(entry) = default_entry {
        match &entry.status {
            ProviderHealthStatus::Unavailable { reason }
                if default_backend != BackendKind::Native =>
            {
                warnings.push(format!(
                    "default backend '{}' is unavailable: {reason}",
                    default_backend.as_str()
                ));
                recommendations.push(format!(
                    "install or configure the '{}' CLI, or switch to `--backend native` with a configured API key",
                    default_backend.as_str()
                ));
            }
            // Claude and Codex are advised from their sign-in state, which only
            // the daemon knows; see `overlay_runtime_health`.
            ProviderHealthStatus::ExecutableFound { .. } if default_backend == BackendKind::Acp => {
                recommendations.push(format!(
                    "'{}' executable was found, but authentication is not verified without a live request; sign in with the CLI before running turns",
                    default_backend.as_str()
                ));
            }
            ProviderHealthStatus::RateLimited { reset_at_unix } => {
                push_rate_limit_warning(&mut warnings, default_backend, *reset_at_unix);
            }
            _ => {}
        }
    }

    if git.checkpoints_enabled && !git.git_ready {
        let reason = git.reason.as_deref().unwrap_or("Git not found");
        warnings.push(format!(
            "checkpoints are enabled but Git is not ready: {reason}"
        ));
        recommendations.push(
            "install Git >= 2.32 or set `[checkpoints] git_binary` in config.toml to an absolute path"
                .to_string(),
        );
    }

    HealthReport {
        defaults: DefaultReadiness {
            default_backend,
            default_model: config.llm.default_model.clone(),
            default_model_provider: native.default_model_provider,
            default_model_ready: native.default_model_ready,
        },
        native_providers: native.statuses,
        providers,
        git,
        warnings,
        recommendations,
    }
}

/// Overlays what only the daemon knows from a `ProviderHealthUpdated` snapshot
/// onto `report`: CLI sign-in states and versions, and rate-limit cooldowns with
/// their exact `reset_at_unix` values (including `None`). Then advises on the
/// default backend's sign-in; `custom_binary` is `[claude] binary` or `[codex] binary`
/// for that default backend.
pub fn overlay_runtime_health(
    report: &mut HealthReport,
    runtime_health: &[ProviderHealthEntry],
    custom_binary: Option<&str>,
) {
    for entry in &mut report.providers {
        let runtime = runtime_health.iter().find(|runtime| {
            runtime.backend == entry.backend
                && runtime.acp_agent == entry.acp_agent
                && runtime.llm_provider == entry.llm_provider
        });
        if let Some(runtime) = runtime {
            entry.sign_in = runtime.sign_in;
            entry.cli_version = runtime.cli_version.clone();
            if runtime.setup.is_some() {
                entry.setup.clone_from(&runtime.setup);
            }
            entry.sign_in_checking = runtime.sign_in_checking;
            entry.accounts.clone_from(&runtime.accounts);
            if !runtime.named_accounts.is_empty() {
                entry.named_accounts.clone_from(&runtime.named_accounts);
            }
        }
        // An installed CLI always reports a state, also when the daemon has none.
        if matches!(entry.backend, BackendKind::Claude | BackendKind::Codex)
            && !matches!(entry.status, ProviderHealthStatus::Unavailable { .. })
        {
            entry.sign_in.get_or_insert(CliSignIn::Unknown);
            for account in &mut entry.named_accounts {
                account.sign_in.get_or_insert(CliSignIn::Unknown);
            }
        }
    }
    advise_sign_in(report, custom_binary);
    let mut cooldowns: HashMap<BackendKind, Option<i64>> = HashMap::new();
    for entry in runtime_health {
        if let ProviderHealthStatus::RateLimited { reset_at_unix } = entry.status {
            cooldowns.entry(entry.backend).or_insert(reset_at_unix);
        }
    }
    for entry in &mut report.providers {
        if let Some(&reset_at_unix) = cooldowns.get(&entry.backend) {
            entry.status = ProviderHealthStatus::RateLimited { reset_at_unix };
        }
    }
    if let Some(&reset_at_unix) = cooldowns.get(&report.defaults.default_backend) {
        push_rate_limit_warning(
            &mut report.warnings,
            report.defaults.default_backend,
            reset_at_unix,
        );
    }
}

fn advise_sign_in(report: &mut HealthReport, custom_binary: Option<&str>) {
    let backend = report.defaults.default_backend;
    if !matches!(backend, BackendKind::Claude | BackendKind::Codex) {
        return;
    }
    let Some(entry) = report
        .providers
        .iter()
        .find(|entry| entry.backend == backend)
    else {
        return;
    };
    if matches!(entry.status, ProviderHealthStatus::Unavailable { .. }) {
        return;
    }
    let name = backend.as_str();
    let sign_in = entry.sign_in.unwrap_or(CliSignIn::Unknown);
    let command = terminal_command(backend, ProviderLoginMethod::Browser, custom_binary, None);
    match sign_in {
        CliSignIn::SignedIn { .. } => {}
        CliSignIn::SignedOut => {
            report
                .warnings
                .push(format!("default backend '{name}' is signed out"));
            report.recommendations.push(format!("run `{command}`"));
        }
        CliSignIn::Expired => {
            report
                .warnings
                .push(format!("default backend '{name}' needs sign-in again"));
            report
                .recommendations
                .push(format!("sign in again with `{command}`"));
        }
        CliSignIn::Unknown => report.recommendations.push(format!(
            "'{name}' executable was found, but sign-in is not verified; if turns fail, run `{command}`"
        )),
    }
}

fn push_rate_limit_warning(
    warnings: &mut Vec<String>,
    backend: BackendKind,
    reset_at_unix: Option<i64>,
) {
    let message = match reset_at_unix {
        Some(ts) => format!(
            "default backend '{}' is currently rate-limited (reset_at={ts})",
            backend.as_str()
        ),
        None => format!(
            "default backend '{}' is currently rate-limited",
            backend.as_str()
        ),
    };
    if !warnings.contains(&message) {
        warnings.push(message);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use tempfile::TempDir;
    use zeal_llm::{LlmError, SecretString};

    struct FakeSecretStore {
        sources: HashMap<LlmProviderKind, ApiKeySource>,
        raw_secret: String,
    }

    impl SecretStore for FakeSecretStore {
        fn get_api_key(
            &self,
            _provider: LlmProviderKind,
        ) -> Result<Option<SecretString>, LlmError> {
            panic!(
                "health checks must never call get_api_key ({})",
                self.raw_secret
            );
        }

        fn set_api_key(
            &self,
            _provider: LlmProviderKind,
            _key: &SecretString,
        ) -> Result<(), LlmError> {
            Err(LlmError::Keyring("read-only".to_string()))
        }

        fn delete_api_key(&self, _provider: LlmProviderKind) -> Result<(), LlmError> {
            Err(LlmError::Keyring("read-only".to_string()))
        }

        fn api_key_source(&self, provider: LlmProviderKind) -> Result<ApiKeySource, LlmError> {
            Ok(self
                .sources
                .get(&provider)
                .copied()
                .unwrap_or(ApiKeySource::None))
        }

        fn get_named(&self, _name: &str) -> Result<Option<SecretString>, LlmError> {
            panic!("health checks must never call get_named");
        }

        fn set_named(&self, _name: &str, _value: &SecretString) -> Result<(), LlmError> {
            Err(LlmError::Keyring("read-only".to_string()))
        }

        fn delete_named(&self, _name: &str) -> Result<(), LlmError> {
            Err(LlmError::Keyring("read-only".to_string()))
        }
    }

    #[test]
    fn openai_key_does_not_make_anthropic_default_model_ready_and_never_leaks_secret() {
        let dir = TempDir::new().expect("tempdir");
        let mut config = ZealConfig::default();
        config.llm.default_model = "claude-sonnet-4-6".to_string();
        let fake_secret = "sk-proj-super-secret-value-987654321";
        let mut sources = HashMap::new();
        sources.insert(LlmProviderKind::OpenAi, ApiKeySource::Environment);
        let secrets = FakeSecretStore {
            sources,
            raw_secret: fake_secret.to_string(),
        };
        let tracker = RateLimitTracker::new(config.routing.clone());

        let report = evaluate_health_report(
            &config,
            BackendKind::Native,
            Some(&secrets),
            &tracker,
            dir.path(),
            1_760_000_000,
        );

        assert_eq!(report.defaults.default_backend, BackendKind::Native);
        assert_eq!(
            report.defaults.default_model_provider,
            LlmProviderKind::Anthropic
        );
        assert!(!report.defaults.default_model_ready);

        let aggregate = report
            .providers
            .iter()
            .find(|p| p.backend == BackendKind::Native && p.llm_provider.is_none())
            .expect("aggregate native entry");
        assert!(matches!(
            &aggregate.status,
            ProviderHealthStatus::Unavailable { reason } if reason.contains("anthropic")
        ));

        let openai = report
            .providers
            .iter()
            .find(|p| {
                p.backend == BackendKind::Native && p.llm_provider == Some(LlmProviderKind::OpenAi)
            })
            .expect("openai native entry");
        assert_eq!(openai.status, ProviderHealthStatus::Ready);
        assert_eq!(openai.detail.as_deref(), Some("env:OPENAI_API_KEY"));

        let anthropic = report
            .providers
            .iter()
            .find(|p| {
                p.backend == BackendKind::Native
                    && p.llm_provider == Some(LlmProviderKind::Anthropic)
            })
            .expect("anthropic native entry");
        assert!(matches!(
            anthropic.status,
            ProviderHealthStatus::Unavailable { .. }
        ));

        assert!(
            report
                .warnings
                .iter()
                .any(|w| w.contains("anthropic") && w.contains("openai")),
            "expected warning mentioning missing anthropic key and configured openai key: {:?}",
            report.warnings
        );
        assert!(
            report
                .recommendations
                .iter()
                .any(|r| r.contains("zeal auth set-key anthropic")),
            "expected setup recommendation: {:?}",
            report.recommendations
        );

        let serialized = serde_json::to_string(&report).expect("serialize report");
        assert!(!serialized.contains(fake_secret), "secret leaked in JSON");
    }

    #[test]
    fn cli_discovery_reports_executable_found_and_git_missing_warns() {
        let dir = TempDir::new().expect("tempdir");
        let missing_git = dir.path().join("definitely-missing-git");
        let fake_cli = dir.path().join(if cfg!(windows) {
            "custom-acp.cmd"
        } else {
            "custom-acp"
        });
        std::fs::write(
            &fake_cli,
            if cfg!(windows) {
                "@echo off\r\n"
            } else {
                "#!/bin/sh\n"
            },
        )
        .expect("write fake cli");

        let mut config = ZealConfig::default();
        config.checkpoints.enabled = true;
        config.checkpoints.git_binary = Some(missing_git);
        config.acp.default_agent = "my-acp".to_string();
        config.acp.agents.insert(
            "my-acp".to_string(),
            crate::config::AcpAgentEntry {
                command: fake_cli.display().to_string(),
                args: Vec::new(),
                env: std::collections::HashMap::new(),
            },
        );
        let tracker = RateLimitTracker::new(config.routing.clone());

        let report = evaluate_health_report(
            &config,
            BackendKind::Acp,
            None,
            &tracker,
            dir.path(),
            1_760_000_000,
        );

        let acp_entry = report
            .providers
            .iter()
            .find(|p| p.backend == BackendKind::Acp && p.acp_agent.as_deref() == Some("my-acp"))
            .expect("custom acp entry");
        assert!(
            matches!(
                acp_entry.status,
                ProviderHealthStatus::ExecutableFound { .. }
            ),
            "expected ExecutableFound, got {:?}",
            acp_entry.status
        );

        assert!(report.git.checkpoints_enabled);
        assert!(!report.git.git_ready);
        assert!(report.git.git_path.is_none());
        assert!(
            report.warnings.iter().any(|w| w.contains("Git")),
            "expected missing Git warning: {:?}",
            report.warnings
        );
        assert!(
            report
                .recommendations
                .iter()
                .any(|r| r.contains("git_binary")),
            "expected git_binary recommendation: {:?}",
            report.recommendations
        );
    }

    #[test]
    fn overlay_copies_sign_in_and_advises_the_default_backend() {
        let dir = TempDir::new().expect("tempdir");
        let config = ZealConfig::default();
        let tracker = RateLimitTracker::new(config.routing.clone());
        // Stands in for the CLI, so the test does not depend on what is installed.
        let exe = std::env::current_exe().expect("exe");
        let installed = probe_cli_entry(BackendKind::Claude, None, &exe, dir.path(), &tracker, 1);
        let subscription = CliSignIn::SignedIn {
            method: zeal_protocol::CliAuthMethod::Subscription,
        };
        for (sign_in, warning, advice) in [
            (Some(subscription), None, None),
            (
                Some(CliSignIn::SignedOut),
                Some("signed out"),
                Some("auth login"),
            ),
            (
                Some(CliSignIn::Expired),
                Some("sign-in again"),
                Some("sign in again"),
            ),
            (Some(CliSignIn::Unknown), None, Some("not verified")),
            (None, None, Some("not verified")),
        ] {
            let mut report =
                evaluate_health_report(&config, BackendKind::Claude, None, &tracker, dir.path(), 1);
            report.providers = vec![installed.clone()];
            report.warnings.clear();
            report.recommendations.clear();
            let mut runtime = installed.clone();
            runtime.sign_in = sign_in;
            runtime.cli_version = Some("2.1.358".to_string());
            runtime.status = ProviderHealthStatus::RateLimited {
                reset_at_unix: Some(9),
            };
            overlay_runtime_health(&mut report, &[runtime], None);

            let entry = &report.providers[0];
            assert_eq!(entry.sign_in, Some(sign_in.unwrap_or(CliSignIn::Unknown)));
            assert_eq!(entry.cli_version.as_deref(), Some("2.1.358"));
            let warnings = report.warnings.join("\n");
            assert!(warnings.contains("rate-limited"), "{warnings}");
            assert!(warnings.contains(warning.unwrap_or("")), "{warnings}");
            let advised = report.recommendations.join("\n");
            match advice {
                Some(advice) => assert!(advised.contains(advice), "{sign_in:?}: {advised}"),
                None => assert!(!advised.contains("auth login"), "{advised}"),
            }
        }
    }

    #[test]
    fn a_missing_absolute_cli_is_unavailable() {
        let dir = TempDir::new().expect("tempdir");
        let tracker = RateLimitTracker::new(ZealConfig::default().routing);
        let gone = dir.path().join("codex-gone");
        let entry = probe_cli_entry(BackendKind::Codex, None, &gone, dir.path(), &tracker, 1);
        assert!(matches!(
            entry.status,
            ProviderHealthStatus::Unavailable { .. }
        ));
    }

    #[test]
    fn overlay_rate_limits_preserves_none_reset_and_warns_for_default_backend() {
        let dir = TempDir::new().expect("tempdir");
        let config = ZealConfig::default();
        let tracker = RateLimitTracker::new(config.routing.clone());
        let mut report = evaluate_health_report(
            &config,
            BackendKind::Claude,
            None,
            &tracker,
            dir.path(),
            1_760_000_000,
        );

        let runtime = vec![ProviderHealthEntry {
            backend: BackendKind::Claude,
            acp_agent: None,
            llm_provider: None,
            detail: None,
            status: ProviderHealthStatus::RateLimited {
                reset_at_unix: None,
            },
            sign_in: None,
            cli_version: None,
            sign_in_checking: false,
            setup: None,
            accounts: Vec::new(),
            named_accounts: Vec::new(),
            last_checked_at: 1_760_000_000,
        }];
        overlay_runtime_health(&mut report, &runtime, None);

        let claude = report
            .providers
            .iter()
            .find(|p| p.backend == BackendKind::Claude)
            .expect("claude entry");
        assert_eq!(
            claude.status,
            ProviderHealthStatus::RateLimited {
                reset_at_unix: None
            }
        );
        assert!(
            report.warnings.iter().any(|w| w.contains("rate-limited")),
            "expected rate-limit warning: {:?}",
            report.warnings
        );
    }
}
