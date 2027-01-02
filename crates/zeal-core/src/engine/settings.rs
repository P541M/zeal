//! Commands for the settings file, API keys, skills, and local storage.

use super::{
    BackendRegistry, BrowserService, CommandOutcome, CoreEngine, SignInService, blocking,
    lsp_idle_stop, now_unix_secs,
};
use crate::CoreError;
use crate::config::{LiveConfig, ZealConfig};
use crate::extensions::{
    Extensions, check_server_prerequisites, connections_revision, load_plugins, plugin_skill_dirs,
    project_connections_with_statuses,
};
use crate::health::{evaluate_provider_health, find_cli};
use crate::instructions::{
    DisabledSkills, SkillSources, find_skill, save_global_skill, toggle_skill,
};
use crate::permissions::PermissionBroker;
use crate::queue::TaskQueueScheduler;
use crate::routing::RateLimitTracker;
use crate::sandbox::SandboxNetwork;
use crate::settings;
use crate::storage::{clean_up_worktrees, disk_usage};
use crate::store::EventStore;
use crate::trust::WorkspaceTrust;
use crate::worktree_location::WorktreeLocations;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::broadcast;
use tracing::{info, warn};
use zeal_agents::builtin_acp_presets;
use zeal_llm::{SecretStore, SecretString};
use zeal_protocol::{
    ApiKeySource, BackendAvailability, BackendKind, ConnectionKey, ConnectionMutation,
    ConnectionRequirementStatus, ConnectionSourceKind, EventEnvelope, LlmProviderKind,
    ProviderHealthEntry, ProviderKeyStatus, SandboxSupport, SecretText, ServerEvent, SetupStatus,
    SkillState, WorkspaceTrustState, redact_secrets,
};
use zeal_sandbox::SandboxRunner;
use zeal_tools::lsp::LspManager;
use zeal_tools::sha256_hex;

const PROVIDERS: [LlmProviderKind; 3] = [
    LlmProviderKind::Anthropic,
    LlmProviderKind::OpenAi,
    LlmProviderKind::Gemini,
];

/// Longest accepted API key.
const MAX_API_KEY_BYTES: usize = 4096;

/// How long another program gets to write a settings file that it emptied.
const REWRITE_WAIT: Duration = Duration::from_millis(300);

/// What the engine keeps to read and change its settings.
#[derive(Clone)]
pub(super) struct SettingsSource {
    config_dir: PathBuf,
    secrets: Arc<dyn SecretStore>,
    /// The settings that were read when the engine started.
    started: Arc<ZealConfig>,
    /// Hash of the settings text that is in effect. Held by the one change of settings or
    /// skills that is made at a time.
    applied: Arc<Mutex<String>>,
    changed: Arc<AtomicBool>,
    /// The last probes of keys and programs. An appearance change reuses them.
    probes: Arc<Mutex<Option<Probes>>>,
}

/// What of the settings state is slow to find out: it searches `PATH` and reads the keychain.
#[derive(Clone)]
struct Probes {
    provider_keys: Vec<ProviderKeyStatus>,
    available_backends: Vec<BackendAvailability>,
    provider_health: Vec<ProviderHealthEntry>,
}

impl SettingsSource {
    pub fn new(
        config_dir: PathBuf,
        secrets: Arc<dyn SecretStore>,
        started: Arc<ZealConfig>,
    ) -> Self {
        let applied = settings::read(&config_dir.join("config.toml"))
            .map(|(_, sha256)| sha256)
            .unwrap_or_default();
        Self {
            config_dir,
            secrets,
            started,
            applied: Arc::new(Mutex::new(applied)),
            changed: Arc::default(),
            probes: Arc::default(),
        }
    }

    pub(super) fn secrets(&self) -> Arc<dyn SecretStore> {
        Arc::clone(&self.secrets)
    }

    pub(super) fn lock(&self) -> MutexGuard<'_, String> {
        self.applied.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A change of the settings, with everything that has to follow it. All of its work blocks.
#[derive(Clone)]
pub(super) struct SettingsChange {
    pub(super) source: SettingsSource,
    live: LiveConfig,
    store: Arc<EventStore>,
    rate_limits: Arc<RateLimitTracker>,
    default_backend: BackendKind,
    tx: broadcast::Sender<EventEnvelope>,
    broker: Arc<PermissionBroker>,
    queue: Arc<TaskQueueScheduler>,
    backends: Arc<BackendRegistry>,
    lsp: Option<Arc<LspManager>>,
    extensions: Option<Arc<Extensions>>,
    browser: Option<Arc<BrowserService>>,
    sign_in: Option<Arc<SignInService>>,
    sandbox_network: Arc<SandboxNetwork>,
    worktree_locations: Arc<WorktreeLocations>,
}

pub(super) struct SettingsState {
    raw_toml: SecretText,
    sha256: String,
    provider_keys: Vec<ProviderKeyStatus>,
    available_backends: Vec<BackendAvailability>,
    restart_required: Vec<String>,
    problem: Option<String>,
    sandbox_support: SandboxSupport,
    setup_status: Option<SetupStatus>,
    has_prior_sessions: bool,
    provider_health: Vec<ProviderHealthEntry>,
}

impl SettingsState {
    fn reloaded(self) -> EventEnvelope {
        EventEnvelope {
            session_id: String::new(),
            seq: 0,
            event: ServerEvent::SettingsReloaded {
                raw_toml: self.raw_toml,
                sha256: self.sha256,
                provider_keys: self.provider_keys,
                available_backends: self.available_backends,
                restart_required: self.restart_required,
                problem: self.problem,
                sandbox_support: Some(self.sandbox_support),
                setup_status: self.setup_status,
                has_prior_sessions: self.has_prior_sessions,
                provider_health: self.provider_health,
            },
        }
    }
}

fn probe_available_backends(config: &ZealConfig, probe_dir: &Path) -> Vec<BackendAvailability> {
    let mut out = Vec::new();
    let claude_bin = config.cli_binary(BackendKind::Claude).unwrap_or("claude");
    out.push(BackendAvailability {
        backend: BackendKind::Claude,
        acp_agent: None,
        available: find_cli(Path::new(claude_bin), probe_dir).is_ok(),
    });
    let codex_bin = config.cli_binary(BackendKind::Codex).unwrap_or("codex");
    out.push(BackendAvailability {
        backend: BackendKind::Codex,
        acp_agent: None,
        available: find_cli(Path::new(codex_bin), probe_dir).is_ok(),
    });

    let mut seen_acp = std::collections::BTreeSet::new();
    for preset in builtin_acp_presets() {
        seen_acp.insert(preset.name.clone());
        let cmd = config
            .acp
            .agents
            .get(&preset.name)
            .map(|entry| Path::new(entry.command.as_str()))
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(preset.command.as_path());
        out.push(BackendAvailability {
            backend: BackendKind::Acp,
            acp_agent: Some(preset.name),
            available: find_cli(cmd, probe_dir).is_ok(),
        });
    }
    let mut custom_names: Vec<&String> = config.acp.agents.keys().collect();
    custom_names.sort();
    for name in custom_names {
        if seen_acp.contains(name) {
            continue;
        }
        if let Some(entry) = config.acp.agents.get(name) {
            let available = !entry.command.trim().is_empty()
                && find_cli(Path::new(&entry.command), probe_dir).is_ok();
            out.push(BackendAvailability {
                backend: BackendKind::Acp,
                acp_agent: Some(name.clone()),
                available,
            });
        }
    }
    out
}

impl SettingsChange {
    fn path(&self) -> PathBuf {
        self.source.config_dir.join("config.toml")
    }

    /// The text of the file, and what else a settings page shows.
    ///
    /// The user can also edit the file directly. Such a change takes effect here, and every
    /// client hears of it.
    pub(super) fn sync(&self, applied: &mut String) -> Result<SettingsState, CoreError> {
        let (mut raw, mut sha256) = settings::read(&self.path())?;
        if raw.is_empty() && sha256 != *applied {
            // Some editors empty or remove the file before they write it. Without its
            // text the defaults would apply, such as an empty denylist.
            std::thread::sleep(REWRITE_WAIT);
            (raw, sha256) = settings::read(&self.path())?;
        }
        let mut problem = None;
        if sha256 != *applied {
            match ZealConfig::parse(&self.path(), &raw) {
                Ok(config) => {
                    info!("the settings file was edited; its settings are now in effect");
                    self.apply(config);
                    applied.clone_from(&sha256);
                    self.announce(self.state(raw.clone(), sha256.clone(), None));
                }
                Err(err) => {
                    problem = Some(format!(
                        "this file is not in effect, the last valid settings are: {err}"
                    ));
                }
            }
        }
        Ok(self.state(raw, sha256, problem))
    }

    fn probe(&self, current_cfg: &ZealConfig) -> Probes {
        let provider_keys = PROVIDERS
            .iter()
            .map(|provider| ProviderKeyStatus {
                provider: *provider,
                source: self
                    .source
                    .secrets
                    .api_key_source(*provider)
                    .unwrap_or_else(|err| {
                        warn!(provider = provider.as_str(), error = %err, "could not look up an API key");
                        ApiKeySource::None
                    }),
            })
            .collect();
        let available_backends = probe_available_backends(current_cfg, &self.source.config_dir);
        let default_backend = current_cfg
            .routing
            .default_backend
            .unwrap_or(self.default_backend);
        let mut provider_health = evaluate_provider_health(
            current_cfg,
            default_backend,
            Some(self.source.secrets.as_ref()),
            &self.rate_limits,
            &self.source.config_dir,
            now_unix_secs(),
        );
        if let Some(sign_in) = &self.sign_in {
            sign_in.apply_cached_sign_in(&mut provider_health);
        }
        Probes {
            provider_keys,
            available_backends,
            provider_health,
        }
    }

    fn state(&self, raw: String, sha256: String, problem: Option<String>) -> SettingsState {
        self.state_with(raw, sha256, problem, None)
    }

    /// `reuse` are earlier probes that are still good. Without them, this probes.
    fn state_with(
        &self,
        raw: String,
        sha256: String,
        problem: Option<String>,
        reuse: Option<Probes>,
    ) -> SettingsState {
        let current_cfg = self.live.current();
        let probes = reuse.unwrap_or_else(|| self.probe(&current_cfg));
        *self
            .source
            .probes
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(probes.clone());
        let Probes {
            provider_keys,
            available_backends,
            provider_health,
        } = probes;
        let has_prior_sessions = self.store.has_any_sessions().unwrap_or_else(|err| {
            warn!(error = %err, "could not check for existing sessions");
            false
        });
        let setup_status = current_cfg.desktop.setup_status;
        // Finding out whether there are containers runs one. Callers are on a blocking thread.
        let capabilities = if current_cfg.sandbox.app_container {
            SandboxRunner::capabilities()
        } else {
            SandboxRunner::capabilities_without_container()
        };
        SettingsState {
            sandbox_support: SandboxSupport {
                process_tree_kill: capabilities.process_tree_kill,
                resource_quotas: capabilities.resource_quotas,
                fs_write_isolation: capabilities.fs_write_isolation,
                network_block: capabilities.network_block,
                network_allowlist: capabilities.network_allowlist,
                syscall_filter: capabilities.syscall_filter,
                app_container: capabilities.app_container,
            },
            raw_toml: SecretText::new(raw),
            sha256,
            provider_keys,
            available_backends,
            restart_required: settings::restart_required(&self.source.started, &current_cfg),
            problem,
            setup_status,
            has_prior_sessions,
            provider_health,
        }
    }

    /// Tells every client.
    pub(super) fn announce(&self, state: SettingsState) {
        self.source.changed.store(true, Ordering::Release);
        let _ = self.tx.send(state.reloaded());
    }

    fn update(&self, raw: &str, expected: Option<&str>) -> Result<(), String> {
        let mut applied = self.source.lock();
        // Only changed folders are checked. An unplugged drive must not block other settings.
        if let Ok(new) = ZealConfig::parse(&self.path(), raw) {
            let current = self.live.current();
            if new.worktrees.root != current.worktrees.root
                && let Some(root) = &new.worktrees.root
            {
                self.worktree_locations.check_writable_root(root)?;
            }
            if new.accounts != current.accounts {
                let workspaces: Vec<PathBuf> = self
                    .store
                    .workspace_and_worktree_paths()
                    .map_err(|err| format!("could not list known workspaces: {err}"))?
                    .into_iter()
                    .map(PathBuf::from)
                    .collect();
                let home_dir = dirs::home_dir();
                settings::validate_changed_accounts(
                    &current.accounts,
                    &new.accounts,
                    self.worktree_locations.state_dir(),
                    &self.source.config_dir,
                    &workspaces,
                    home_dir.as_deref(),
                )?;
            }
        }
        let config = settings::save(&self.path(), raw, expected)?;
        let mut only_appearance = self.live.current().as_ref().clone();
        only_appearance.appearance = config.appearance.clone();
        // Looks change nothing that is probed, and the user waits to see them.
        let reuse = (only_appearance == config)
            .then(|| {
                let probes = self.source.probes.lock();
                probes.unwrap_or_else(PoisonError::into_inner).clone()
            })
            .flatten();
        self.apply(config);
        *applied = sha256_hex(raw.as_bytes());
        // Not read again: the change is made, and clients wait for this.
        self.announce(self.state_with(raw.to_string(), applied.clone(), None, reuse));
        Ok(())
    }

    /// Everything that starts from now on uses `config`. Returns the MCP server names
    /// that were removed or changed and had their tool grants revoked.
    fn apply(&self, config: ZealConfig) -> Vec<String> {
        let catalog = load_plugins(&config, &self.source.config_dir);
        self.backends.set_plugin_skills(plugin_skill_dirs(&catalog));
        let previous = self.live.current();
        let claude_changed = previous.claude != config.claude;
        let codex_changed = previous.codex != config.codex;
        let old_accounts = previous.accounts.clone();
        self.live.replace(config.clone());
        // Compares connections, so this finds a changed base URL or an on/off switch.
        if let Some(sign_in) = &self.sign_in {
            sign_in.refresh_api_models(self, false);
        }
        if claude_changed && let Some(sign_in) = &self.sign_in {
            sign_in.cli_settings_changed(BackendKind::Claude, Some(self.clone()));
        }
        if codex_changed && let Some(sign_in) = &self.sign_in {
            sign_in.cli_settings_changed(BackendKind::Codex, Some(self.clone()));
        }
        if old_accounts != config.accounts
            && let Some(sign_in) = &self.sign_in
        {
            sign_in.accounts_changed(&old_accounts, &config.accounts, Some(self.clone()));
        }
        self.sandbox_network.settings_changed(&config.sandbox);
        if let Some(browser) = &self.browser {
            browser.refresh();
        }
        let mut changed_servers = Vec::new();
        if let Some(extensions) = &self.extensions {
            changed_servers = extensions.reload(&config, catalog);
            for server in &changed_servers {
                // The user approved tools of a server that is now another one.
                self.broker.revoke_tool_grants(&format!("mcp__{server}__"));
            }
        }
        if let Some(lsp) = &self.lsp {
            lsp.set_idle_stop(lsp_idle_stop(&config));
        }
        self.queue.settings_changed();
        changed_servers
    }

    /// Stores `key`, or deletes the stored one.
    fn set_api_key(&self, provider: LlmProviderKind, key: Option<&str>) -> Result<(), String> {
        let mut applied = self.source.lock();
        let secrets = &self.source.secrets;
        match key {
            Some(key) => {
                let key = key.trim();
                let is_key = !key.is_empty()
                    && key.len() <= MAX_API_KEY_BYTES
                    && key.bytes().all(|b| b.is_ascii_graphic());
                if !is_key {
                    return Err(
                        "an API key must be one line of printable characters without spaces"
                            .to_string(),
                    );
                }
                secrets.set_api_key(provider, &SecretString::new(key.to_string()))
            }
            None => secrets.delete_api_key(provider),
        }
        .map_err(|err| err.to_string())?;
        if let Some(sign_in) = &self.sign_in {
            sign_in.refresh_api_models(self, false);
        }
        let state = self.sync(&mut applied).map_err(|err| {
            format!("the API key was changed, but the settings cannot be shown: {err}")
        })?;
        self.announce(state);
        Ok(())
    }
}

fn accepted(result: Result<(), String>) -> CommandOutcome {
    match result {
        Ok(()) => CommandOutcome::Accepted { session_id: None },
        Err(reason) => CommandOutcome::Rejected { reason },
    }
}

fn unavailable() -> CommandOutcome {
    CommandOutcome::Rejected {
        reason: "this engine has no configuration directory".to_string(),
    }
}

impl CoreEngine {
    pub(super) fn settings_change(&self) -> Option<SettingsChange> {
        Some(SettingsChange {
            source: self.settings.clone()?,
            live: self.config.clone(),
            store: Arc::clone(&self.store),
            rate_limits: Arc::clone(&self.rate_limits),
            default_backend: self.default_backend,
            tx: self.tx.clone(),
            broker: Arc::clone(&self.broker),
            queue: Arc::clone(&self.queue),
            backends: Arc::clone(&self.backends),
            lsp: self.lsp.clone(),
            extensions: self.extensions.clone(),
            browser: self.browser.clone(),
            sign_in: self.sign_in.clone(),
            sandbox_network: Arc::clone(&self.sandbox_network),
            worktree_locations: Arc::clone(&self.worktree_locations),
        })
    }

    /// The current settings for a client that can have missed a change, or `None` if there
    /// was none. Only clients that may send privileged commands may get it.
    pub async fn missed_settings(&self) -> Option<EventEnvelope> {
        let change = self.settings_change()?;
        if !change.source.changed.load(Ordering::Acquire) {
            return None;
        }
        blocking(move || change.sync(&mut change.source.lock()))
            .await
            .map(SettingsState::reloaded)
            .inspect_err(|err| warn!(error = %err, "could not read the settings"))
            .ok()
    }

    pub(super) async fn get_settings(&self) -> Result<CommandOutcome, CoreError> {
        let Some(change) = self.settings_change() else {
            return Ok(unavailable());
        };
        let state = blocking(move || change.sync(&mut change.source.lock())).await?;
        Ok(CommandOutcome::Direct(ServerEvent::SettingsSnapshot {
            raw_toml: state.raw_toml,
            sha256: state.sha256,
            provider_keys: state.provider_keys,
            available_backends: state.available_backends,
            restart_required: state.restart_required,
            problem: state.problem,
            sandbox_support: Some(state.sandbox_support),
            setup_status: state.setup_status,
            has_prior_sessions: state.has_prior_sessions,
            provider_health: state.provider_health,
        }))
    }

    /// Read-only scoped projection of built-in presets, installed plugins, and MCP servers.
    ///
    /// Never starts servers, reads secrets, mutates engine state, writes SQLite rows,
    /// or broadcasts events.
    pub(super) async fn get_connections(
        &self,
        request_id: u64,
        session_id: Option<String>,
    ) -> Result<CommandOutcome, CoreError> {
        let Some(config_dir) = self.config_dir.clone() else {
            return Ok(unavailable());
        };
        let store = Arc::clone(&self.store);
        let extensions = self.extensions.clone();
        let live_config = self.config.clone();
        blocking(move || {
            let trust = match &session_id {
                Some(sid) => {
                    let session = store.get_session(sid)?;
                    Some(WorkspaceTrust::evaluate(&store, &session.workspace_root))
                }
                None => None,
            };
            let workspace_trusted = trust
                .as_ref()
                .map(|t| t.state == WorkspaceTrustState::Trusted);

            let config_path = config_dir.join("config.toml");
            let (raw, config_sha256) = settings::read(&config_path)?;
            let config = if raw.is_empty() {
                live_config.current()
            } else {
                match ZealConfig::parse(&config_path, &raw) {
                    Ok(parsed) => Arc::new(parsed),
                    Err(_) => live_config.current(),
                }
            };

            let catalog = load_plugins(&config, &config_dir);
            let revision = connections_revision(&config_sha256, &config_dir, &catalog);
            let entries = match extensions {
                Some(ext) => ext.project_connections(&catalog, &config.mcp.servers, trust.as_ref()),
                None => project_connections_with_statuses(
                    &catalog,
                    &config.mcp.servers,
                    trust.as_ref(),
                    &HashMap::new(),
                ),
            };
            let plugins_dir_hint =
                redact_secrets(&config_dir.join("plugins").display().to_string());

            Ok(CommandOutcome::Direct(ServerEvent::ConnectionsSnapshot {
                request_id,
                session_id,
                revision,
                workspace_trusted,
                plugins_dir_hint,
                entries,
            }))
        })
        .await
    }

    /// Checks declared setup prerequisites for a validated global plugin or standalone
    /// MCP server without starting any server or sending credentials over the network.
    pub(super) async fn check_connection_setup(
        &self,
        request_id: u64,
        key: ConnectionKey,
        expected_revision: String,
    ) -> Result<CommandOutcome, CoreError> {
        let Some(source) = self.settings.clone() else {
            return Ok(CommandOutcome::Direct(
                ServerEvent::ConnectionActionFailed {
                    request_id,
                    reason: "this engine has no configuration directory".to_string(),
                },
            ));
        };
        blocking(move || {
            let _guard = source.lock();
            let config_path = source.config_dir.join("config.toml");
            let (raw, config_sha256) = match settings::read(&config_path) {
                Ok(pair) => pair,
                Err(err) => {
                    return Ok(CommandOutcome::Direct(
                        ServerEvent::ConnectionActionFailed {
                            request_id,
                            reason: redact_secrets(&err.to_string()),
                        },
                    ));
                }
            };
            let config = if raw.is_empty() {
                ZealConfig::default()
            } else {
                match ZealConfig::parse(&config_path, &raw) {
                    Ok(parsed) => parsed,
                    Err(err) => {
                        return Ok(CommandOutcome::Direct(
                            ServerEvent::ConnectionActionFailed {
                                request_id,
                                reason: redact_secrets(&err.to_string()),
                            },
                        ));
                    }
                }
            };
            let catalog = load_plugins(&config, &source.config_dir);
            let revision = connections_revision(&config_sha256, &source.config_dir, &catalog);
            if revision != expected_revision {
                return Ok(CommandOutcome::Direct(
                    ServerEvent::ConnectionActionFailed {
                        request_id,
                        reason: "Connections changed; refresh and try again.".to_string(),
                    },
                ));
            }

            let server_config = match key.source {
                ConnectionSourceKind::BuiltinPreset => catalog
                    .plugins
                    .iter()
                    .find(|p| p.builtin && p.id == key.id)
                    .map(|p| &p.server),
                ConnectionSourceKind::InstalledPlugin => catalog
                    .plugins
                    .iter()
                    .find(|p| !p.builtin && p.id == key.id)
                    .map(|p| &p.server),
                ConnectionSourceKind::GlobalMcp => config.mcp.servers.get(&key.id),
                ConnectionSourceKind::ProjectMcp | ConnectionSourceKind::InvalidPlugin => {
                    return Ok(CommandOutcome::Direct(
                        ServerEvent::ConnectionActionFailed {
                            request_id,
                            reason: "Setup checks are only available for valid global connections."
                                .to_string(),
                        },
                    ));
                }
            };
            let Some(server_config) = server_config else {
                return Ok(CommandOutcome::Direct(
                    ServerEvent::ConnectionActionFailed {
                        request_id,
                        reason: format!("Connection '{}' was not found.", key.id),
                    },
                ));
            };

            let prerequisites = check_server_prerequisites(server_config, source.secrets.as_ref());
            let has_unavailable = prerequisites
                .iter()
                .any(|p| p.status == ConnectionRequirementStatus::Unavailable);
            let has_missing = prerequisites
                .iter()
                .any(|p| p.status == ConnectionRequirementStatus::Missing);
            let ready_to_connect = !has_unavailable && !has_missing;
            let detail = if has_unavailable {
                Some(
                    "Unable to verify one or more required credentials or environment variables."
                        .to_string(),
                )
            } else if has_missing {
                Some(
                    "One or more required credentials or environment variables are missing."
                        .to_string(),
                )
            } else {
                None
            };

            Ok(CommandOutcome::Direct(
                ServerEvent::ConnectionSetupChecked {
                    request_id,
                    key,
                    revision,
                    prerequisites,
                    ready_to_connect,
                    detail,
                },
            ))
        })
        .await
    }

    /// Applies one revision-checked global connection change (`enable`, `disable`, or
    /// standalone global MCP server removal) without disturbing unrelated config.
    pub(super) async fn update_connection(
        &self,
        request_id: u64,
        action: ConnectionMutation,
        expected_revision: String,
    ) -> Result<CommandOutcome, CoreError> {
        let Some(change) = self.settings_change() else {
            return Ok(CommandOutcome::Direct(
                ServerEvent::ConnectionActionFailed {
                    request_id,
                    reason: "this engine has no configuration directory".to_string(),
                },
            ));
        };
        let extensions = self.extensions.clone();
        let (outcome, to_stop) = blocking(move || {
            let mut applied = change.source.lock();
            let config_path = change.path();
            let (raw, config_sha256) = match settings::read(&config_path) {
                Ok(pair) => pair,
                Err(err) => {
                    return Ok((
                        CommandOutcome::Direct(ServerEvent::ConnectionActionFailed {
                            request_id,
                            reason: redact_secrets(&err.to_string()),
                        }),
                        Vec::new(),
                    ));
                }
            };
            let current_config = if raw.is_empty() {
                ZealConfig::default()
            } else {
                match ZealConfig::parse(&config_path, &raw) {
                    Ok(parsed) => parsed,
                    Err(err) => {
                        return Ok((
                            CommandOutcome::Direct(ServerEvent::ConnectionActionFailed {
                                request_id,
                                reason: redact_secrets(&err.to_string()),
                            }),
                            Vec::new(),
                        ));
                    }
                }
            };
            let catalog = load_plugins(&current_config, &change.source.config_dir);
            let current_revision =
                connections_revision(&config_sha256, &change.source.config_dir, &catalog);
            if current_revision != expected_revision {
                return Ok((
                    CommandOutcome::Direct(ServerEvent::ConnectionActionFailed {
                        request_id,
                        reason: "Connections changed; refresh and try again.".to_string(),
                    }),
                    Vec::new(),
                ));
            }

            let fail = |reason: String| {
                Ok((
                    CommandOutcome::Direct(ServerEvent::ConnectionActionFailed {
                        request_id,
                        reason: redact_secrets(&reason),
                    }),
                    Vec::new(),
                ))
            };

            let (patched, mut explicit_stop, note) = match &action {
                ConnectionMutation::EnablePlugin { id } => {
                    if !catalog.plugins.iter().any(|p| p.id == *id) {
                        return fail(format!("Plugin '{id}' is not available to enable."));
                    }
                    match settings::patch_plugin_enabled(&raw, id, true) {
                        Ok(patched) => (patched, Vec::new(), None),
                        Err(err) => return fail(err),
                    }
                }
                ConnectionMutation::DisablePlugin { id } => {
                    if !catalog.plugins.iter().any(|p| p.id == *id) {
                        return fail(format!("Plugin '{id}' is not available to disable."));
                    }
                    match settings::patch_plugin_enabled(&raw, id, false) {
                        Ok(patched) => (
                            patched,
                            vec![id.clone()],
                            Some(
                                "In-flight turns may finish; subsequent turns will exclude this plugin."
                                    .to_string(),
                            ),
                        ),
                        Err(err) => return fail(err),
                    }
                }
                ConnectionMutation::RemoveGlobalMcp { name } => {
                    if name.starts_with("project-") {
                        return fail(
                            "Project MCP servers cannot be removed from global settings."
                                .to_string(),
                        );
                    }
                    if !current_config.mcp.servers.contains_key(name) {
                        return fail(format!("Global MCP server '{name}' was not found."));
                    }
                    match settings::remove_global_mcp_server(&raw, name) {
                        Ok(patched) => (
                            patched,
                            vec![name.clone()],
                            Some(
                                "In-flight turns may finish; subsequent turns will exclude this server."
                                    .to_string(),
                            ),
                        ),
                        Err(err) => return fail(err),
                    }
                }
            };

            let new_config = match settings::save(&config_path, &patched, Some(&config_sha256)) {
                Ok(cfg) => cfg,
                Err(err) => return fail(err),
            };
            let new_sha256 = sha256_hex(patched.as_bytes());
            let changed_servers = change.apply(new_config.clone());
            for server in changed_servers {
                if !explicit_stop.contains(&server) {
                    explicit_stop.push(server);
                }
            }
            *applied = new_sha256.clone();
            let new_catalog = load_plugins(&new_config, &change.source.config_dir);
            let new_revision =
                connections_revision(&new_sha256, &change.source.config_dir, &new_catalog);
            change.announce(change.state(patched, new_sha256, None));

            Ok((
                CommandOutcome::Direct(ServerEvent::ConnectionUpdated {
                    request_id,
                    action,
                    revision: new_revision,
                    note,
                }),
                explicit_stop,
            ))
        })
        .await?;

        if let Some(ext) = extensions
            && !to_stop.is_empty()
        {
            ext.stop_servers(&to_stop).await;
        }
        Ok(outcome)
    }

    pub(super) async fn update_settings(
        &self,
        raw_toml: SecretText,
        expected_sha256: Option<String>,
    ) -> Result<CommandOutcome, CoreError> {
        let Some(change) = self.settings_change() else {
            return Ok(unavailable());
        };
        blocking(move || {
            Ok(accepted(
                change.update(raw_toml.expose(), expected_sha256.as_deref()),
            ))
        })
        .await
    }

    pub(super) async fn set_provider_api_key(
        &self,
        provider: LlmProviderKind,
        api_key: Option<SecretText>,
    ) -> Result<CommandOutcome, CoreError> {
        let Some(change) = self.settings_change() else {
            return Ok(unavailable());
        };
        blocking(move || {
            let key = api_key.as_ref().map(SecretText::expose);
            Ok(accepted(change.set_api_key(provider, key)))
        })
        .await
    }

    /// Runs `op` with the skills of the user, of plugins, and of the workspace, if any.
    async fn with_skills<F>(
        &self,
        workspace_root: Option<String>,
        op: F,
    ) -> Result<CommandOutcome, CoreError>
    where
        F: FnOnce(&EventStore, &SkillSources<'_>) -> Result<CommandOutcome, CoreError>
            + Send
            + 'static,
    {
        let Some(config_dir) = self.config_dir.clone() else {
            return Ok(unavailable());
        };
        let root = workspace_root.unwrap_or_default();
        if !root.is_empty() && !Path::new(&root).is_absolute() {
            return Ok(CommandOutcome::Rejected {
                reason: "the workspace must be an absolute path".to_string(),
            });
        }
        let store = Arc::clone(&self.store);
        let extensions = self.extensions.clone();
        blocking(move || {
            let project_allowed = !root.is_empty()
                && !WorkspaceTrust::evaluate(&store, &root)
                    .state
                    .is_restricted();
            let plugin_dirs = extensions.map(|e| e.skill_dirs()).unwrap_or_default();
            op(
                &store,
                &SkillSources {
                    workspace_root: Path::new(&root),
                    config_dir: &config_dir,
                    plugin_dirs: &plugin_dirs,
                    project_allowed,
                    disabled: &DisabledSkills::load(&store, &root)?,
                },
            )
        })
        .await
    }

    pub(super) async fn toggle_skill(
        &self,
        skill_id: String,
        enabled: bool,
        workspace_root: Option<String>,
    ) -> Result<CommandOutcome, CoreError> {
        self.with_skills(workspace_root, move |store, sources| {
            Ok(accepted(toggle_skill(store, sources, &skill_id, enabled)?))
        })
        .await
    }

    pub(super) async fn save_skill(
        &self,
        name: String,
        content: SecretText,
        expected_sha256: Option<String>,
    ) -> Result<CommandOutcome, CoreError> {
        let Some(source) = self.settings.clone() else {
            return Ok(unavailable());
        };
        blocking(move || {
            let _one = source.lock();
            let content = content.expose();
            let expected = expected_sha256.as_deref();
            Ok(
                match save_global_skill(&source.config_dir, &name, content, expected) {
                    Ok(path) => CommandOutcome::Direct(ServerEvent::SkillSaved {
                        name,
                        path: path.display().to_string(),
                        sha256: sha256_hex(content.as_bytes()),
                    }),
                    Err(reason) => CommandOutcome::Rejected { reason },
                },
            )
        })
        .await
    }

    /// A disabled skill is shown only to clients that could enable it.
    pub(super) async fn get_skill_content(
        &self,
        name: String,
        workspace_root: Option<String>,
        may_see_disabled: bool,
    ) -> Result<CommandOutcome, CoreError> {
        self.with_skills(workspace_root, move |_, sources| {
            Ok(match find_skill(sources, &name) {
                Ok((info, _)) if info.state == SkillState::Disabled && !may_see_disabled => {
                    CommandOutcome::Rejected {
                        reason: format!("the skill '{name}' is turned off"),
                    }
                }
                Ok((info, content)) => CommandOutcome::Direct(ServerEvent::SkillContent {
                    name: info.name,
                    scope: info.scope,
                    path: info.path,
                    sha256: sha256_hex(content.as_bytes()),
                    content: SecretText::new(content),
                }),
                Err(reason) => CommandOutcome::Rejected { reason },
            })
        })
        .await
    }

    pub(super) async fn get_audit_log(
        &self,
        session_id: Option<String>,
        limit: u32,
    ) -> Result<CommandOutcome, CoreError> {
        let store = Arc::clone(&self.store);
        blocking(move || {
            let entries = store.list_audit_log(session_id.as_deref(), limit)?;
            Ok(CommandOutcome::Direct(ServerEvent::AuditLogReport {
                entries,
            }))
        })
        .await
    }

    pub(super) async fn get_disk_usage(
        &self,
        workspace_root: String,
    ) -> Result<CommandOutcome, CoreError> {
        let store = Arc::clone(&self.store);
        let state_dir = self.state_dir.clone();
        blocking(move || {
            let report = disk_usage(&store, &state_dir, &workspace_root)?;
            Ok(CommandOutcome::Direct(ServerEvent::DiskUsageReportEvent {
                report,
            }))
        })
        .await
    }

    pub(super) async fn clean_up_orphan_worktrees(
        &self,
        workspace_root: String,
    ) -> Result<CommandOutcome, CoreError> {
        let store = Arc::clone(&self.store);
        let uses = Arc::clone(&self.worktree_uses);
        let sessions = Arc::clone(&self.session_turns);
        let git_binary = self.config().checkpoints.git_binary.clone();
        let tx = self.tx.clone();
        blocking(move || {
            let session_works = |id: &str| {
                sessions
                    .blocking_lock()
                    .get(id)
                    .is_some_and(|state| Arc::strong_count(&state.busy) > 1)
            };
            let (removed, kept) = clean_up_worktrees(
                &store,
                &uses,
                git_binary.as_deref(),
                &workspace_root,
                session_works,
                |worktree| {
                    let _ = tx.send(EventEnvelope {
                        session_id: worktree.session_id.clone(),
                        seq: 0,
                        event: ServerEvent::WorktreeStatusChanged {
                            worktree: worktree.to_summary(0),
                        },
                    });
                },
            )?;
            Ok(CommandOutcome::Direct(
                ServerEvent::OrphanWorktreesCleaned { removed, kept },
            ))
        })
        .await
    }
}
