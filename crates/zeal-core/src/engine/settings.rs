//! Commands for the settings file, API keys, skills, and local storage.

use super::{BackendRegistry, CommandOutcome, CoreEngine, blocking, lsp_idle_stop};
use crate::CoreError;
use crate::config::{LiveConfig, ZealConfig};
use crate::extensions::{Extensions, load_plugins, plugin_skill_dirs};
use crate::instructions::{
    DisabledSkills, SkillSources, find_skill, save_global_skill, toggle_skill,
};
use crate::permissions::PermissionBroker;
use crate::queue::TaskQueueScheduler;
use crate::settings;
use crate::storage::{clean_up_worktrees, disk_usage};
use crate::store::EventStore;
use crate::trust::WorkspaceTrust;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use tokio::sync::broadcast;
use tracing::warn;
use zeal_llm::{SecretStore, SecretString};
use zeal_protocol::{
    ApiKeySource, EventEnvelope, LlmProviderKind, ProviderKeyStatus, SecretText, ServerEvent,
    SkillState,
};
use zeal_tools::lsp::LspManager;

const PROVIDERS: [LlmProviderKind; 3] = [
    LlmProviderKind::Anthropic,
    LlmProviderKind::OpenAi,
    LlmProviderKind::Gemini,
];

/// Longest accepted API key.
const MAX_API_KEY_BYTES: usize = 4096;

/// What the engine keeps to read and change its settings.
#[derive(Clone)]
pub(super) struct SettingsSource {
    config_dir: PathBuf,
    secrets: Arc<dyn SecretStore>,
    /// The settings that were read when the engine started.
    started: Arc<ZealConfig>,
    /// Held by the one change that is made at a time.
    lock: Arc<Mutex<()>>,
    changed: Arc<AtomicBool>,
}

impl SettingsSource {
    pub fn new(
        config_dir: PathBuf,
        secrets: Arc<dyn SecretStore>,
        started: Arc<ZealConfig>,
    ) -> Self {
        Self {
            config_dir,
            secrets,
            started,
            lock: Arc::default(),
            changed: Arc::default(),
        }
    }
}

/// A change of the settings, with everything that has to follow it. All of its work blocks.
struct SettingsChange {
    source: SettingsSource,
    live: LiveConfig,
    tx: broadcast::Sender<EventEnvelope>,
    broker: Arc<PermissionBroker>,
    queue: Arc<TaskQueueScheduler>,
    backends: Arc<BackendRegistry>,
    lsp: Option<Arc<LspManager>>,
    extensions: Option<Arc<Extensions>>,
}

struct SettingsState {
    raw_toml: SecretText,
    sha256: String,
    provider_keys: Vec<ProviderKeyStatus>,
    restart_required: Vec<String>,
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
                restart_required: self.restart_required,
            },
        }
    }
}

impl SettingsChange {
    fn path(&self) -> PathBuf {
        self.source.config_dir.join("config.toml")
    }

    /// The text of the file as it is, and what else a settings page shows.
    fn state(&self) -> Result<SettingsState, CoreError> {
        let (raw, sha256) = settings::read(&self.path())?;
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
        Ok(SettingsState {
            raw_toml: SecretText::new(raw),
            sha256,
            provider_keys,
            restart_required: settings::restart_required(
                &self.source.started,
                &self.live.current(),
            ),
        })
    }

    /// Tells every client. The change itself is already made, so failing here only warns.
    fn announce(&self) {
        self.source.changed.store(true, Ordering::Release);
        match self.state() {
            Ok(state) => {
                let _ = self.tx.send(state.reloaded());
            }
            Err(err) => warn!(error = %err, "could not announce the changed settings"),
        }
    }

    fn update(&self, raw: &str, expected: Option<&str>) -> Result<(), String> {
        let _one = self.lock();
        let config = settings::save(&self.path(), raw, expected)?;
        self.apply(config);
        self.announce();
        Ok(())
    }

    /// Everything that starts from now on uses `config`.
    fn apply(&self, config: ZealConfig) {
        let catalog = load_plugins(&config, &self.source.config_dir);
        self.backends.set_plugin_skills(plugin_skill_dirs(&catalog));
        self.live.replace(config.clone());
        if let Some(extensions) = &self.extensions {
            for server in extensions.reload(&config, catalog) {
                // The user approved tools of a server that is now another one.
                self.broker.revoke_tool_grants(&format!("mcp__{server}__"));
            }
        }
        if let Some(lsp) = &self.lsp {
            lsp.set_idle_stop(lsp_idle_stop(&config));
        }
        self.queue.settings_changed();
    }

    /// Stores `key`, or deletes the stored one.
    fn set_api_key(&self, provider: LlmProviderKind, key: Option<&str>) -> Result<(), String> {
        let _one = self.lock();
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
        self.announce();
        Ok(())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ()> {
        self.source
            .lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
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
    fn settings_change(&self) -> Option<SettingsChange> {
        Some(SettingsChange {
            source: self.settings.clone()?,
            live: self.config.clone(),
            tx: self.tx.clone(),
            broker: Arc::clone(&self.broker),
            queue: Arc::clone(&self.queue),
            backends: Arc::clone(&self.backends),
            lsp: self.lsp.clone(),
            extensions: self.extensions.clone(),
        })
    }

    /// The current settings for a client that can have missed a change, or `None` if there
    /// was none. Only clients that may send privileged commands may get it.
    pub async fn missed_settings(&self) -> Option<EventEnvelope> {
        let change = self.settings_change()?;
        if !change.source.changed.load(Ordering::Acquire) {
            return None;
        }
        blocking(move || change.state())
            .await
            .map(SettingsState::reloaded)
            .inspect_err(|err| warn!(error = %err, "could not read the settings"))
            .ok()
    }

    pub(super) async fn get_settings(&self) -> Result<CommandOutcome, CoreError> {
        let Some(change) = self.settings_change() else {
            return Ok(unavailable());
        };
        let state = blocking(move || change.state()).await?;
        Ok(CommandOutcome::Direct(ServerEvent::SettingsSnapshot {
            raw_toml: state.raw_toml,
            sha256: state.sha256,
            provider_keys: state.provider_keys,
            restart_required: state.restart_required,
        }))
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
    ) -> Result<CommandOutcome, CoreError> {
        let Some(config_dir) = self.config_dir.clone() else {
            return Ok(unavailable());
        };
        blocking(move || {
            Ok(
                match save_global_skill(&config_dir, &name, content.expose()) {
                    Ok(path) => CommandOutcome::Direct(ServerEvent::SkillSaved {
                        name,
                        path: path.display().to_string(),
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
            )?;
            Ok(CommandOutcome::Direct(
                ServerEvent::OrphanWorktreesCleaned { removed, kept },
            ))
        })
        .await
    }
}
