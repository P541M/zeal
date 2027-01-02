//! Provider CLI sign-in, sign-out, and sign-in status cache for `CoreEngine`.

mod api_models;
mod cli_setup;

use self::api_models::ApiModels;
use self::cli_setup::{SetupHooks, SetupState};
use super::CliLocks;
use super::{CallerId, CoreEngine, SettingsChange, blocking, now_unix_secs};
use crate::acl::restrict_path_to_owner;
use crate::config::{AccountsConfig, LiveConfig};
use crate::health::evaluate_provider_health;
use crate::routing::RateLimitTracker;
use crate::settings::validate_account_folder;
use crate::store::EventStore;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};
use uuid::Uuid;
use zeal_agents::ChildPidCallback;
use zeal_agents::codex::check_extra_args;
use zeal_agents::login::{
    CliProbe, CliProgram, LoginContext, LoginOutcome, LoginProgress, LoginPrompt, ModelListError,
    logout_terminal_command, probe_cli, sign_in, sign_out, terminal_command,
};
use zeal_llm::SecretStore;
use zeal_protocol::{
    AdvertisedModel, BackendKind, CliSignIn, EventEnvelope, LlmProviderKind, ModelCatalog,
    ProviderAccountInfo, ProviderHealthEntry, ProviderLoginAction, ProviderLoginFailure,
    ProviderLoginMethod, ProviderLoginPhase, ProviderLoginStatus, ProviderModels,
    ProviderQuotaStatus, ServerEvent, explicit_model, same_model,
};

struct ActiveLogin {
    status: ProviderLoginStatus,
    owner: CallerId,
    prompt: Option<LoginPrompt>,
    cancel: CancellationToken,
    /// Cancelled when the task has ended its CLI process.
    done: CancellationToken,
}

/// The sign-in link, or the status that replaced it because the login is over.
pub(super) enum PromptReply {
    Prompt(LoginPrompt),
    Over(ProviderLoginStatus),
}

/// Key for per-account sign-in, probe, model, and rate-limit state.
/// `None` is the default account; `Some(dir)` is a named account's folder string.
pub(super) type AccountKey = (BackendKind, Option<String>);

#[derive(Default)]
struct SignInState {
    cache: HashMap<AccountKey, CliSignIn>,
    versions: HashMap<BackendKind, String>,
    /// Generation of the probe that has not reported a sign-in state yet.
    checking: HashMap<AccountKey, u64>,
    models: HashMap<AccountKey, (Option<u64>, ModelCatalog)>,
    accounts: HashMap<AccountKey, (Option<u64>, Vec<ProviderAccountInfo>)>,
    active: HashMap<BackendKind, ActiveLogin>,
    setup: SetupState,
    last_final: HashMap<BackendKind, ProviderLoginStatus>,
    in_flight_probes: HashMap<AccountKey, u64>,
    /// Bumped by every change that makes a running probe's answer stale.
    /// Entries are never deleted so late answers stay stale even if a folder is re-added.
    generation: HashMap<AccountKey, u64>,
    /// Rate-limit reset timestamps for named accounts only (keeps default `RateLimitTracker` isolated).
    rate_limits: HashMap<AccountKey, i64>,
    api: HashMap<LlmProviderKind, ApiModels>,
}

impl SignInState {
    fn generation(&self, key: &AccountKey) -> u64 {
        self.generation.get(key).copied().unwrap_or(0)
    }

    fn bump(&mut self, key: AccountKey) {
        *self.generation.entry(key).or_default() += 1;
    }

    /// Frees the slot of `backend` for a new flow. Returns `Err` with the status
    /// of a flow that is still running, or `Ok` with the token to await before
    /// starting when a cancelled flow is still ending.
    fn claim(
        &mut self,
        backend: BackendKind,
    ) -> Result<Option<CancellationToken>, ProviderLoginStatus> {
        let Some(existing) = self.active.get(&backend) else {
            return Ok(None);
        };
        if !existing.cancel.is_cancelled() {
            return Err(existing.status.clone());
        }
        let mut status = existing.status.clone();
        status.phase = ProviderLoginPhase::Cancelled;
        let done = existing.done.clone();
        self.last_final.insert(backend, status);
        self.active.remove(&backend);
        Ok(Some(done))
    }

    fn finished(&self, login_id: &str) -> Option<ProviderLoginStatus> {
        self.last_final
            .values()
            .find(|status| status.login_id == login_id)
            .cloned()
    }

    fn start_probe(&mut self, key: AccountKey) -> Option<u64> {
        // A login changes only its own account. An install or update changes the CLI itself.
        if self
            .active
            .get(&key.0)
            .is_some_and(|active| active.status.action.is_setup() || active.status.account == key.1)
        {
            return None;
        }
        let generation = self.generation(&key);
        if self.in_flight_probes.get(&key) == Some(&generation) {
            return None;
        }
        self.in_flight_probes.insert(key.clone(), generation);
        self.checking.insert(key, generation);
        Some(generation)
    }

    /// Returns `true` if a check ended.
    fn finish_probe(&mut self, key: &AccountKey, generation: u64) -> bool {
        if self.in_flight_probes.get(key) == Some(&generation) {
            self.in_flight_probes.remove(key);
        }
        self.end_check(key, generation)
    }

    /// Returns `true` if the check of this `generation` was still running.
    fn end_check(&mut self, key: &AccountKey, generation: u64) -> bool {
        let running = self.checking.get(key) == Some(&generation);
        if running {
            self.checking.remove(key);
        }
        running
    }

    /// Returns `true` if the version changed.
    fn apply_version(
        &mut self,
        backend: BackendKind,
        generation: u64,
        version: Option<&str>,
    ) -> bool {
        if self.generation(&(backend, None)) != generation {
            return false;
        }
        match version {
            Some(version) => {
                let previous = self.versions.insert(backend, version.to_string());
                previous.as_deref() != Some(version)
            }
            None => self.versions.remove(&backend).is_some(),
        }
    }

    /// Returns `true` if it changed.
    fn apply_incompatible(&mut self, backend: BackendKind, incompatible: bool) -> bool {
        if incompatible {
            self.setup.incompatible.insert(backend)
        } else {
            self.setup.incompatible.remove(&backend)
        }
    }

    fn apply_probe(&mut self, key: AccountKey, generation: u64, probed: CliSignIn) -> bool {
        if self.generation(&key) != generation {
            return false;
        }
        match (self.cache.get(&key), probed) {
            // A `SignedIn` probe must not clear `Expired`, since the CLI may only
            // be reading a cached token that the server already rejected.
            (Some(CliSignIn::Expired), CliSignIn::SignedIn { .. }) => false,
            // `Unknown` says nothing new, but an old `SignedOut` must not keep blocking
            // a user who may have signed in since.
            (Some(CliSignIn::SignedIn { .. } | CliSignIn::Expired), CliSignIn::Unknown) => false,
            _ => self.cache.insert(key, probed) != Some(probed),
        }
    }

    fn apply_models(&mut self, key: AccountKey, generation: u64, probe: &CliProbe) -> bool {
        if self.generation(&key) != generation {
            return false;
        }
        let prev_catalog = self.models.get(&key).map(|(_, c)| c.clone());
        let new_entry = match &probe.models {
            None if probe.sign_in == CliSignIn::SignedOut => {
                return self.models.remove(&key).is_some();
            }
            None => return false,
            Some(Ok(models)) if models.is_empty() => (probe.account, ModelCatalog::Empty),
            Some(Ok(models)) => {
                let catalog = if self.cache.get(&key) == Some(&CliSignIn::Expired) {
                    ModelCatalog::Stale {
                        models: models.clone(),
                    }
                } else {
                    ModelCatalog::Live {
                        models: models.clone(),
                    }
                };
                (probe.account, catalog)
            }
            Some(Err(ModelListError::Unsupported)) => (probe.account, ModelCatalog::Unsupported),
            Some(Err(ModelListError::Failed)) => {
                let preserved = self.models.get(&key).and_then(|(old_account, old_cat)| {
                    let differs =
                        matches!((old_account, probe.account), (Some(a), Some(b)) if *a != b);
                    if differs {
                        return None;
                    }
                    let earlier = match old_cat {
                        ModelCatalog::Live { models } | ModelCatalog::Stale { models } => {
                            Some(models.clone())
                        }
                        _ => None,
                    }?;
                    Some((
                        probe.account.or(*old_account),
                        ModelCatalog::Stale { models: earlier },
                    ))
                });
                preserved.unwrap_or((probe.account, ModelCatalog::Failed))
            }
        };
        let changed = prev_catalog.as_ref() != Some(&new_entry.1);
        self.models.insert(key, new_entry);
        changed
    }

    /// Drops cached state and models for a removed account while keeping its bumped generation.
    fn remove_account(&mut self, key: &AccountKey) -> bool {
        self.bump(key.clone());
        self.cache.remove(key);
        self.checking.remove(key);
        self.in_flight_probes.remove(key);
        self.rate_limits.remove(key);
        self.accounts.remove(key);
        self.models.remove(key).is_some()
    }

    fn apply_accounts(&mut self, key: AccountKey, generation: u64, probe: &CliProbe) -> bool {
        if self.generation(&key) != generation {
            return false;
        }
        if probe.sign_in == CliSignIn::SignedOut {
            return self.accounts.remove(&key).is_some();
        }
        if probe.accounts.is_empty() {
            if probe.sign_in == CliSignIn::Unknown
                && let Some((_, existing)) = self.accounts.get_mut(&key)
            {
                let mut changed = false;
                for acc in existing.iter_mut() {
                    if acc.quota_status == ProviderQuotaStatus::Reported {
                        acc.quota_status = ProviderQuotaStatus::Stale;
                        changed = true;
                    }
                }
                return changed;
            }
            return false;
        }

        let mut next = probe.accounts.clone();
        let expired = self.cache.get(&key) == Some(&CliSignIn::Expired);
        if let Some((old_account, old_list)) = self.accounts.get(&key) {
            let same_account = old_account.is_some() && *old_account == probe.account;
            if same_account {
                for acc in &mut next {
                    if acc.quota_status == ProviderQuotaStatus::Unavailable
                        && acc.quota_windows.is_empty()
                        && let Some(prev) = old_list
                            .iter()
                            .find(|p| p.masked_identity == acc.masked_identity)
                        && !prev.quota_windows.is_empty()
                    {
                        acc.quota_windows.clone_from(&prev.quota_windows);
                        acc.quota_status = ProviderQuotaStatus::Stale;
                        acc.quota_updated_at_unix = prev.quota_updated_at_unix;
                    }
                }
            }
        }
        if expired {
            for acc in &mut next {
                if !acc.quota_windows.is_empty() {
                    acc.quota_status = ProviderQuotaStatus::Stale;
                }
            }
        }

        let prev = self.accounts.get(&key).map(|(_, a)| a.clone());
        let changed = prev.as_ref() != Some(&next);
        self.accounts.insert(key, (probe.account, next));
        changed
    }
}

/// Manages external CLI sign-in flows, sign-out, and cached sign-in status.
pub(super) struct SignInService {
    state: Mutex<SignInState>,
    /// One refresh of the API model lists reads keys at a time.
    api_refresh: Mutex<()>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
    shutdown: CancellationToken,
    config_dir: PathBuf,
    state_dir: PathBuf,
    store: Arc<EventStore>,
    live_config: LiveConfig,
    rate_limits: Arc<RateLimitTracker>,
    default_backend: BackendKind,
    tx: broadcast::Sender<EventEnvelope>,
    on_spawn: ChildPidCallback,
    on_exit: ChildPidCallback,
    override_programs: Option<HashMap<BackendKind, CliProgram>>,
    hooks: Mutex<SetupHooks>,
    locks: Arc<CliLocks>,
}

impl SignInService {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        config_dir: PathBuf,
        state_dir: PathBuf,
        store: Arc<EventStore>,
        live_config: LiveConfig,
        rate_limits: Arc<RateLimitTracker>,
        default_backend: BackendKind,
        tx: broadcast::Sender<EventEnvelope>,
        on_spawn: ChildPidCallback,
        on_exit: ChildPidCallback,
        override_programs: Option<HashMap<BackendKind, CliProgram>>,
        locks: Arc<CliLocks>,
    ) -> Self {
        Self {
            state: Mutex::new(SignInState::default()),
            api_refresh: Mutex::new(()),
            tasks: Mutex::new(Vec::new()),
            shutdown: CancellationToken::new(),
            config_dir,
            state_dir,
            store,
            live_config,
            rate_limits,
            default_backend,
            tx,
            on_spawn,
            on_exit,
            override_programs,
            hooks: Mutex::default(),
            locks,
        }
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, SignInState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn record_task(&self, handle: JoinHandle<()>) {
        let mut tasks = self.tasks.lock().unwrap_or_else(PoisonError::into_inner);
        tasks.retain(|h| !h.is_finished());
        tasks.push(handle);
    }

    /// Cancels all active logins and probes and awaits their tasks.
    pub(super) async fn shutdown(&self) {
        self.shutdown.cancel();
        {
            let guard = self.lock_state();
            for active in guard.active.values() {
                active.cancel.cancel();
            }
        }
        let handles: Vec<JoinHandle<()>> = {
            let mut tasks = self.tasks.lock().unwrap_or_else(PoisonError::into_inner);
            std::mem::take(&mut *tasks)
        };
        for handle in handles {
            let _ = handle.await;
        }
    }

    /// Cancels any active login owned by `caller_id` (called when a client disconnects).
    pub(super) fn cancel_for_caller(&self, caller_id: CallerId) {
        let guard = self.lock_state();
        for active in guard.active.values() {
            // Closing a window must not stop an installer halfway.
            if active.owner == caller_id && !active.status.action.is_setup() {
                active.cancel.cancel();
            }
        }
    }

    /// Overlays cached CLI sign-in states, versions and running checks onto `providers`.
    pub(super) fn apply_cached_sign_in(&self, providers: &mut [ProviderHealthEntry]) {
        apply_sign_in(&self.lock_state(), providers, now_unix_secs());
    }

    /// Drops an effort that the CLI's own model list rules out. Without a list, or for
    /// an unlisted model, the effort passes unchanged.
    pub(super) fn supported_effort(
        &self,
        backend: BackendKind,
        account: Option<&str>,
        model: Option<&str>,
        effort: Option<String>,
    ) -> Option<String> {
        listed_effort(&self.lock_state(), backend, account, model, effort)
    }

    /// Records a limit that a turn of the named account `dir` ran into.
    pub(super) fn record_rate_limit(
        &self,
        backend: BackendKind,
        dir: &str,
        reset_at_unix: Option<i64>,
    ) {
        let cfg = self.live_config.current();
        if !cfg.accounts.contains_dir(backend, dir) {
            return;
        }
        let cooldown = i64::try_from(cfg.routing.default_cooldown_secs).unwrap_or(300);
        let until = reset_at_unix.unwrap_or_else(|| now_unix_secs().saturating_add(cooldown));
        self.lock_state()
            .rate_limits
            .insert((backend, Some(dir.to_string())), until);
    }

    /// Broadcasts the current provider models snapshot.
    pub(super) fn announce_models(&self) {
        self.send_models(&self.lock_state());
    }

    /// Takes the locked state: sending after the lock is released could deliver an
    /// older snapshot last and bring back the models of the previous account.
    fn send_models(&self, state: &SignInState) {
        let _ = self.tx.send(models_event_from(state));
    }

    /// Returns current active and last-final login status envelopes for lag resync.
    pub(super) fn status_envelopes(&self) -> Vec<EventEnvelope> {
        let guard = self.lock_state();
        let mut out = Vec::new();
        for backend in [BackendKind::Claude, BackendKind::Codex] {
            if let Some(active) = guard.active.get(&backend) {
                out.push(global_login_event(active.status.clone()));
            } else if let Some(last) = guard.last_final.get(&backend) {
                out.push(global_login_event(last.clone()));
            }
        }
        out.push(models_event_from(&guard));
        out
    }

    /// Resolves the trusted CLI program for `backend` from overrides or global config.
    fn program_for(&self, backend: BackendKind) -> Option<CliProgram> {
        if let Some(overrides) = &self.override_programs {
            return overrides.get(&backend).cloned();
        }
        match backend {
            BackendKind::Acp => Some(CliProgram {
                binary: PathBuf::from("agy"),
                extra_args: Vec::new(),
            }),
            BackendKind::Claude => {
                let cfg = self.live_config.current();
                let binary = cfg.cli_binary(BackendKind::Claude)?;
                Some(CliProgram {
                    binary: PathBuf::from(binary),
                    extra_args: Vec::new(),
                })
            }
            BackendKind::Codex => {
                let cfg = self.live_config.current();
                let binary = cfg.cli_binary(BackendKind::Codex)?;
                // Turns fail on refused arguments and say why. Sign-in works without them.
                let extra_args = match check_extra_args(&cfg.codex.extra_args) {
                    Ok(()) => cfg.codex.extra_args.clone(),
                    Err(_) => Vec::new(),
                };
                Some(CliProgram {
                    binary: PathBuf::from(binary),
                    extra_args,
                })
            }
            _ => None,
        }
    }

    fn custom_cli_binary(&self, backend: BackendKind) -> Option<String> {
        self.live_config
            .current()
            .custom_cli_binary(backend)
            .map(str::to_string)
    }

    /// Builds the run context. It excludes every known workspace and the
    /// client's, so that no repository can supply the CLI. `None` if the known
    /// workspaces cannot be read, which must stop the run.
    pub(super) async fn context(&self, client_root: Option<PathBuf>) -> Option<LoginContext> {
        self.context_with_dir(client_root, None).await
    }

    async fn context_with_dir(
        &self,
        client_root: Option<PathBuf>,
        config_dir: Option<PathBuf>,
    ) -> Option<LoginContext> {
        let store = Arc::clone(&self.store);
        let known = blocking(move || store.workspace_and_worktree_paths())
            .await
            .inspect_err(|err| warn!(error = %err, "cannot list workspaces for CLI lookup"))
            .ok()?;
        let mut excluded_roots: Vec<PathBuf> = known.into_iter().map(PathBuf::from).collect();
        excluded_roots.extend(client_root);
        Some(LoginContext {
            excluded_roots,
            working_dir: self.config_dir.clone(),
            config_dir,
            on_spawn: Some(Arc::clone(&self.on_spawn)),
            on_exit: Some(Arc::clone(&self.on_exit)),
        })
    }

    fn account_display_name(&self, backend: BackendKind, account: Option<&str>) -> String {
        match account {
            None => "Default".to_string(),
            Some(dir) => self
                .live_config
                .current()
                .accounts
                .name_for_dir(backend, dir)
                .unwrap_or(dir)
                .to_string(),
        }
    }

    /// Validates that `dir` is configured for `backend` and passes all safety checks
    /// (no links, not inside a workspace unless home-exempt, not overlapping default or
    /// state folders or another account).
    fn validate_configured_account(
        &self,
        backend: BackendKind,
        dir: &str,
        workspaces: &[PathBuf],
    ) -> Result<PathBuf, String> {
        let cfg = self.live_config.current();
        if !cfg.accounts.contains_dir(backend, dir) {
            return Err("That account is not configured.".to_string());
        }
        let others: Vec<PathBuf> = cfg
            .accounts
            .all_entries()
            .filter(|(other_backend, _, other_dir)| {
                !(*other_backend == backend && other_dir.to_string_lossy() == dir)
            })
            .map(|(_, _, other_dir)| other_dir.to_path_buf())
            .collect();
        let home_dir = dirs::home_dir();
        validate_account_folder(
            Path::new(dir),
            &others,
            &self.state_dir,
            &self.config_dir,
            workspaces,
            home_dir.as_deref(),
        )
    }

    /// Records a real turn auth failure for `backend`, marking it `Expired`.
    pub(super) fn record_auth_failure(
        self: &Arc<Self>,
        backend: BackendKind,
        account: Option<String>,
        settings_change: Option<SettingsChange>,
    ) {
        if !matches!(backend, BackendKind::Claude | BackendKind::Codex) {
            return;
        }
        // A removed account must not come back through a late turn.
        if let Some(dir) = &account
            && !self
                .live_config
                .current()
                .accounts
                .contains_dir(backend, dir)
        {
            return;
        }
        let key = (backend, account);
        let changed = {
            let mut guard = self.lock_state();
            guard.bump(key.clone());
            let prev = guard.cache.insert(key.clone(), CliSignIn::Expired);
            if let Some((_, catalog)) = guard.models.get_mut(&key)
                && let ModelCatalog::Live { models } = catalog
            {
                let models = std::mem::take(models);
                *catalog = ModelCatalog::Stale { models };
                self.send_models(&guard);
            }
            if let Some((_, accounts)) = guard.accounts.get_mut(&key) {
                for acc in accounts.iter_mut() {
                    if acc.quota_status == ProviderQuotaStatus::Reported {
                        acc.quota_status = ProviderQuotaStatus::Stale;
                    }
                }
            }
            prev != Some(CliSignIn::Expired)
        };
        if changed {
            self.spawn_sign_in_changed(settings_change, true);
        }
    }

    /// Clears `Expired` after a turn completes successfully on `backend`.
    pub(super) fn record_turn_completed(
        self: &Arc<Self>,
        backend: BackendKind,
        account: Option<String>,
        settings_change: Option<SettingsChange>,
    ) {
        if !matches!(backend, BackendKind::Claude | BackendKind::Codex) {
            return;
        }
        // A removed account must not come back through a late turn.
        if let Some(dir) = &account
            && !self
                .live_config
                .current()
                .accounts
                .contains_dir(backend, dir)
        {
            return;
        }
        let key = (backend, account);
        let was_expired = {
            let mut guard = self.lock_state();
            if guard.cache.get(&key) == Some(&CliSignIn::Expired) {
                guard.bump(key.clone());
                guard.cache.remove(&key);
                true
            } else {
                false
            }
        };
        if was_expired {
            self.spawn_sign_in_changed(settings_change, true);
        }
    }

    /// Invalidates cached CLI sign-in and models after `[claude]` or `[codex]`
    /// settings changed, broadcasts the cleared list, and starts fresh probes for
    /// the default and all configured accounts of `backend`.
    pub(super) fn cli_settings_changed(
        self: &Arc<Self>,
        backend: BackendKind,
        settings_change: Option<SettingsChange>,
    ) {
        let configured: Vec<String> = self
            .live_config
            .current()
            .accounts
            .for_backend(backend)
            .map(|accounts| {
                accounts
                    .values()
                    .map(|dir| dir.to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        {
            let mut guard = self.lock_state();
            let mut keys: HashSet<AccountKey> = HashSet::new();
            keys.insert((backend, None));
            for dir in &configured {
                keys.insert((backend, Some(dir.clone())));
            }
            for key in guard.cache.keys().chain(guard.models.keys()) {
                if key.0 == backend {
                    keys.insert(key.clone());
                }
            }
            for key in keys {
                guard.bump(key.clone());
                guard.cache.remove(&key);
                guard.models.remove(&key);
                guard.accounts.remove(&key);
            }
            guard.versions.remove(&backend);
            guard.setup.plans.remove(&backend);
            guard.setup.incompatible.remove(&backend);
            self.send_models(&guard);
        }
        self.spawn_probe(backend, None, settings_change.clone());
        for dir in configured {
            self.spawn_probe(backend, Some(dir), settings_change.clone());
        }
    }

    /// Handles added and removed accounts after a settings reload.
    ///
    /// Removing an account bumps its generation (never deleting the counter) and
    /// drops its cached sign-in and models. Adding an account starts a fresh probe.
    pub(super) fn accounts_changed(
        self: &Arc<Self>,
        old: &AccountsConfig,
        new: &AccountsConfig,
        settings_change: Option<SettingsChange>,
    ) {
        let old_keys: HashSet<(BackendKind, String)> = old
            .all_entries()
            .map(|(backend, _, dir)| (backend, dir.to_string_lossy().into_owned()))
            .collect();
        let new_keys: HashSet<(BackendKind, String)> = new
            .all_entries()
            .map(|(backend, _, dir)| (backend, dir.to_string_lossy().into_owned()))
            .collect();

        let mut models_changed = false;
        let mut any_removed = false;
        {
            let mut guard = self.lock_state();
            for (backend, dir) in old_keys.difference(&new_keys) {
                any_removed = true;
                let key = (*backend, Some(dir.clone()));
                if guard.remove_account(&key) {
                    models_changed = true;
                }
            }
            if models_changed {
                self.send_models(&guard);
            }
        }
        if any_removed {
            self.spawn_sign_in_changed(settings_change.clone(), false);
        }
        for (backend, dir) in new_keys.difference(&old_keys) {
            self.spawn_probe(*backend, Some(dir.clone()), settings_change.clone());
        }
    }

    /// Triggers single-flight background probes for Claude, Codex, and all configured accounts.
    pub(super) fn spawn_probes(self: &Arc<Self>, settings_change: Option<SettingsChange>) {
        if self.shutdown.is_cancelled() {
            return;
        }
        for (backend, account, generation) in self.claim_all_probes() {
            self.run_probe(backend, account, generation, settings_change.clone());
        }
    }

    /// Triggers a single-flight background probe for one `(backend, account)`.
    pub(super) fn spawn_probe(
        self: &Arc<Self>,
        backend: BackendKind,
        account: Option<String>,
        settings_change: Option<SettingsChange>,
    ) {
        if let Some(generation) = self.claim_probe(backend, account.clone()) {
            self.run_probe(backend, account, generation, settings_change);
        }
    }

    /// Claims probes for Claude, Codex, and every configured named account.
    pub(super) fn claim_all_probes(&self) -> Vec<(BackendKind, Option<String>, u64)> {
        if self.shutdown.is_cancelled() {
            return Vec::new();
        }
        let cfg = self.live_config.current();
        let mut targets = Vec::new();
        if !cfg.acp.agents.contains_key("agy")
            && cfg.route_enabled(BackendKind::Acp, None, Some("agy"))
        {
            targets.push((BackendKind::Acp, None));
        }
        for backend in [BackendKind::Claude, BackendKind::Codex] {
            targets.push((backend, None));
            if let Some(accounts) = cfg.accounts.for_backend(backend) {
                for dir in accounts.values() {
                    targets.push((backend, Some(dir.to_string_lossy().into_owned())));
                }
            }
        }
        let mut guard = self.lock_state();
        let mut claimed = Vec::new();
        for (backend, account) in targets {
            if let Some(generation) = guard.start_probe((backend, account.clone())) {
                claimed.push((backend, account, generation));
            }
        }
        claimed
    }

    /// Marks `(backend, account)` as being checked. The caller must pass the result to `run_probe`.
    pub(super) fn claim_probe(&self, backend: BackendKind, account: Option<String>) -> Option<u64> {
        if self.shutdown.is_cancelled() {
            return None;
        }
        self.lock_state().start_probe((backend, account))
    }

    pub(super) fn run_probe(
        self: &Arc<Self>,
        backend: BackendKind,
        account: Option<String>,
        generation: u64,
        settings_change: Option<SettingsChange>,
    ) {
        let key = (backend, account.clone());
        let Some(program) = self.program_for(backend) else {
            let mut guard = self.lock_state();
            guard.finish_probe(&key, generation);
            return;
        };
        let service = Arc::clone(self);
        let handle = tokio::spawn(async move {
            let is_default = account.is_none();
            let ctx = service
                .context_with_dir(None, account.as_ref().map(PathBuf::from))
                .await;

            // For named accounts, verify the folder is still configured and safe, and
            // report missing folders as SignedOut without starting the CLI.
            if let Some(dir) = &account {
                let valid = match &ctx {
                    Some(ctx) => service
                        .validate_configured_account(backend, dir, &ctx.excluded_roots)
                        .is_ok(),
                    None => false,
                };
                if !valid {
                    let ended = {
                        let mut guard = service.lock_state();
                        guard.finish_probe(&key, generation)
                    };
                    if ended {
                        service
                            .broadcast_sign_in_changed(settings_change, false)
                            .await;
                    }
                    return;
                }
                if !Path::new(dir).is_dir() {
                    let missing_probe = CliProbe {
                        sign_in: CliSignIn::SignedOut,
                        account: None,
                        accounts: Vec::new(),
                        version: None,
                        incompatible: false,
                        models: None,
                    };
                    let (sign_in_changed, ended) = {
                        let mut guard = service.lock_state();
                        let ended = guard.finish_probe(&key, generation);
                        let sign_in_changed =
                            guard.apply_probe(key.clone(), generation, CliSignIn::SignedOut);
                        if guard.apply_models(key.clone(), generation, &missing_probe) {
                            service.send_models(&guard);
                        }
                        (sign_in_changed, ended)
                    };
                    if sign_in_changed || ended {
                        service
                            .broadcast_sign_in_changed(settings_change, sign_in_changed)
                            .await;
                    }
                    return;
                }
            }

            // The model list can take much longer than the sign-in state.
            let on_sign_in = |sign_in, version: Option<&str>| {
                let (changed, refresh) = {
                    let mut guard = service.lock_state();
                    let changed = guard.apply_probe(key.clone(), generation, sign_in);
                    let version = if is_default {
                        guard.apply_version(backend, generation, version)
                    } else {
                        false
                    };
                    let ended = guard.end_check(&key, generation);
                    (changed, version || ended)
                };
                if changed || refresh {
                    service.spawn_sign_in_changed(settings_change.clone(), changed);
                }
            };
            let probed = tokio::select! {
                () = service.shutdown.cancelled() => {
                    let mut guard = service.lock_state();
                    guard.finish_probe(&key, generation);
                    return;
                }
                res = async {
                    let _cli = service.locks.acquire(backend, &service.shutdown).await;
                    match &ctx {
                        Some(ctx) => probe_cli(backend, &program, ctx, on_sign_in).await,
                        None => CliProbe {
                            sign_in: CliSignIn::Unknown,
                            account: None,
                            accounts: Vec::new(),
                            version: None,
                            incompatible: false,
                            models: Some(Err(ModelListError::Failed)),
                        },
                    }
                } => res,
            };
            if is_default {
                let mut guard = service.lock_state();
                guard.apply_version(backend, generation, probed.version.as_deref());
            }
            let plan = if is_default && backend != BackendKind::Acp {
                match &ctx {
                    Some(ctx) => service.build_plan(backend, ctx).await,
                    None => None,
                }
            } else {
                None
            };
            let (sign_in_changed, refresh) = {
                let mut guard = service.lock_state();
                let mut planned = false;
                if is_default && guard.generation(&key) == generation {
                    planned = guard.apply_incompatible(backend, probed.incompatible);
                    if let Some(plan) = plan {
                        planned |= guard.setup.plans.get(&backend) != Some(&plan);
                        guard.setup.plans.insert(backend, plan);
                    }
                }
                let ended = guard.finish_probe(&key, generation);
                let sign_in_changed = guard.apply_probe(key.clone(), generation, probed.sign_in);
                let accounts_changed = guard.apply_accounts(key.clone(), generation, &probed);
                if guard.apply_models(key.clone(), generation, &probed) {
                    service.send_models(&guard);
                }
                (sign_in_changed, ended || planned || accounts_changed)
            };
            if sign_in_changed || refresh {
                service
                    .broadcast_sign_in_changed(settings_change, sign_in_changed)
                    .await;
            }
        });
        self.record_task(handle);
    }

    /// Starts a sign-in flow or returns the already-active status for `(backend, account)`.
    pub(super) async fn start_login(
        self: &Arc<Self>,
        backend: BackendKind,
        method: ProviderLoginMethod,
        account: Option<String>,
        lookup_workspace_root: Option<PathBuf>,
        caller_id: CallerId,
        settings_change: Option<SettingsChange>,
    ) -> Result<ProviderLoginStatus, String> {
        if !matches!(backend, BackendKind::Claude | BackendKind::Codex) {
            return Err("Guided sign-in is only supported for Claude Code and Codex.".to_string());
        }
        let Some(program) = self.program_for(backend) else {
            return Err("Provider program is not configured.".to_string());
        };
        if let Some(dir) = &account {
            let store = Arc::clone(&self.store);
            let mut workspaces: Vec<PathBuf> =
                blocking(move || store.workspace_and_worktree_paths())
                    .await
                    .map_err(|err| format!("could not list known workspaces: {err}"))?
                    .into_iter()
                    .map(PathBuf::from)
                    .collect();
            if let Some(root) = &lookup_workspace_root {
                workspaces.push(root.clone());
            }
            self.validate_configured_account(backend, dir, &workspaces)?;
        }
        let custom_binary = self.custom_cli_binary(backend);
        let fallback_cmd = terminal_command(
            backend,
            method,
            custom_binary.as_deref(),
            account.as_deref().map(Path::new),
        );
        let key = (backend, account.clone());

        let (status, cancel, previous, done) = {
            let mut guard = self.lock_state();
            let previous = match guard.claim(backend) {
                Ok(previous) => previous,
                Err(running) => {
                    Self::setup_rejects_sign_in(&running)?;
                    if running.account != account {
                        let running_name =
                            self.account_display_name(backend, running.account.as_deref());
                        return Err(format!(
                            "A sign-in or sign-out for {running_name} is already running."
                        ));
                    }
                    return Ok(running);
                }
            };
            guard.bump(key.clone());
            let status = ProviderLoginStatus {
                login_id: Uuid::new_v4().to_string(),
                backend,
                account: account.clone(),
                action: ProviderLoginAction::SignIn,
                method,
                phase: ProviderLoginPhase::Starting,
                terminal_command: fallback_cmd,
            };
            let cancel = self.shutdown.child_token();
            let done = CancellationToken::new();
            guard.active.insert(
                backend,
                ActiveLogin {
                    status: status.clone(),
                    owner: caller_id,
                    prompt: None,
                    cancel: cancel.clone(),
                    done: done.clone(),
                },
            );
            (status, cancel, previous, done)
        };

        let _ = self.tx.send(global_login_event(status.clone()));

        let service = Arc::clone(self);
        let login_id = status.login_id.clone();
        let handle = tokio::spawn(async move {
            let _done = done.drop_guard();
            // Two CLI logins at once would fight over the callback port.
            if let Some(previous) = previous {
                previous.cancelled().await;
            }
            let (prog_tx, mut prog_rx) = mpsc::channel::<LoginProgress>(8);
            let svc_prog = Arc::clone(&service);
            let lid_prog = login_id.clone();
            let progress_task = tokio::spawn(async move {
                while let Some(progress) = prog_rx.recv().await {
                    let updated = {
                        let mut guard = svc_prog.lock_state();
                        if let Some(active) = guard.active.get_mut(&backend)
                            && active.status.login_id == lid_prog
                            && !active.cancel.is_cancelled()
                        {
                            match progress {
                                LoginProgress::Waiting(prompt) => {
                                    let phase = match active.status.method {
                                        ProviderLoginMethod::Browser => {
                                            ProviderLoginPhase::WaitingForBrowser {
                                                prompt_ready: prompt.is_some(),
                                            }
                                        }
                                        ProviderLoginMethod::DeviceCode => {
                                            ProviderLoginPhase::WaitingForDeviceCode
                                        }
                                    };
                                    active.prompt = prompt;
                                    active.status.phase = phase;
                                }
                                LoginProgress::Checking => {
                                    active.prompt = None;
                                    active.status.phase = ProviderLoginPhase::Checking;
                                }
                            }
                            Some(active.status.clone())
                        } else {
                            None
                        }
                    };
                    if let Some(status) = updated {
                        let _ = svc_prog.tx.send(global_login_event(status));
                    }
                }
            });

            let dir_ready = if let Some(dir) = &account {
                let path = PathBuf::from(dir);
                blocking(move || {
                    create_owner_only_dir(&path).map_err(crate::CoreError::InvalidData)
                })
                .await
                .is_ok()
            } else {
                true
            };

            let outcome = if !dir_ready {
                drop(prog_tx);
                LoginOutcome::Failed(ProviderLoginFailure::CliFailed)
            } else {
                match service
                    .context_with_dir(lookup_workspace_root, account.as_ref().map(PathBuf::from))
                    .await
                {
                    _ if cancel.is_cancelled() => {
                        drop(prog_tx);
                        LoginOutcome::Cancelled
                    }
                    Some(ctx) => sign_in(backend, method, &program, &ctx, prog_tx, cancel).await,
                    None => {
                        drop(prog_tx);
                        LoginOutcome::Failed(ProviderLoginFailure::CliFailed)
                    }
                }
            };
            let _ = progress_task.await;

            let (final_status, notify_change, reprobe) = {
                let mut guard = service.lock_state();
                let mut notify_change = false;
                let mut reprobe = false;
                guard.bump(key.clone());
                let final_phase = match outcome {
                    LoginOutcome::Succeeded(state) => {
                        guard.cache.insert(key.clone(), state);
                        guard.models.remove(&key);
                        guard.accounts.remove(&key);
                        service.send_models(&guard);
                        notify_change = true;
                        reprobe = true;
                        ProviderLoginPhase::Succeeded
                    }
                    LoginOutcome::Unconfirmed => {
                        guard.models.remove(&key);
                        guard.accounts.remove(&key);
                        service.send_models(&guard);
                        reprobe = true;
                        ProviderLoginPhase::Unconfirmed
                    }
                    LoginOutcome::Cancelled => ProviderLoginPhase::Cancelled,
                    LoginOutcome::Failed(reason) => ProviderLoginPhase::Failed { reason },
                };
                let final_status = match guard.active.remove(&backend) {
                    Some(mut active) if active.status.login_id == login_id => {
                        active.prompt = None;
                        active.status.phase = final_phase;
                        guard.last_final.insert(backend, active.status.clone());
                        Some(active.status)
                    }
                    Some(other) => {
                        guard.active.insert(backend, other);
                        None
                    }
                    None => None,
                };
                (final_status, notify_change, reprobe)
            };

            if let Some(final_status) = final_status {
                let _ = service.tx.send(global_login_event(final_status));
            }
            if notify_change {
                service
                    .broadcast_sign_in_changed(settings_change.clone(), true)
                    .await;
            }
            if reprobe {
                service.spawn_probe(backend, account, settings_change);
            }
        });
        self.record_task(handle);
        Ok(status)
    }

    /// Starts a sign-out flow for `(backend, account)`.
    pub(super) async fn start_sign_out(
        self: &Arc<Self>,
        backend: BackendKind,
        account: Option<String>,
        lookup_workspace_root: Option<PathBuf>,
        caller_id: CallerId,
        settings_change: Option<SettingsChange>,
    ) -> Result<ProviderLoginStatus, String> {
        if !matches!(backend, BackendKind::Claude | BackendKind::Codex) {
            return Err("Sign-out is only supported for Claude Code and Codex.".to_string());
        }
        let Some(program) = self.program_for(backend) else {
            return Err("Provider program is not configured.".to_string());
        };
        if let Some(dir) = &account {
            let store = Arc::clone(&self.store);
            let mut workspaces: Vec<PathBuf> =
                blocking(move || store.workspace_and_worktree_paths())
                    .await
                    .map_err(|err| format!("could not list known workspaces: {err}"))?
                    .into_iter()
                    .map(PathBuf::from)
                    .collect();
            if let Some(root) = &lookup_workspace_root {
                workspaces.push(root.clone());
            }
            self.validate_configured_account(backend, dir, &workspaces)?;
        }
        let custom_binary = self.custom_cli_binary(backend);
        let fallback_cmd = logout_terminal_command(
            backend,
            custom_binary.as_deref(),
            account.as_deref().map(Path::new),
        );
        let key = (backend, account.clone());

        let (status, previous, done) = {
            let mut guard = self.lock_state();
            let previous = match guard.claim(backend) {
                Ok(previous) => previous,
                Err(running) => {
                    Self::setup_rejects_sign_in(&running)?;
                    if running.account != account {
                        let running_name =
                            self.account_display_name(backend, running.account.as_deref());
                        return Err(format!(
                            "A sign-in or sign-out for {running_name} is already running."
                        ));
                    }
                    return Ok(running);
                }
            };
            guard.bump(key.clone());
            let status = ProviderLoginStatus {
                login_id: Uuid::new_v4().to_string(),
                backend,
                account: account.clone(),
                action: ProviderLoginAction::SignOut,
                method: ProviderLoginMethod::Browser,
                phase: ProviderLoginPhase::Starting,
                terminal_command: fallback_cmd,
            };
            let done = CancellationToken::new();
            guard.active.insert(
                backend,
                ActiveLogin {
                    status: status.clone(),
                    owner: caller_id,
                    prompt: None,
                    cancel: self.shutdown.child_token(),
                    done: done.clone(),
                },
            );
            (status, previous, done)
        };

        let _ = self.tx.send(global_login_event(status.clone()));

        let service = Arc::clone(self);
        let login_id = status.login_id.clone();
        let handle = tokio::spawn(async move {
            let _done = done.drop_guard();
            if let Some(previous) = previous {
                previous.cancelled().await;
            }
            let outcome = if account
                .as_deref()
                .is_some_and(|dir| !Path::new(dir).is_dir())
            {
                // A non-existent account folder is already signed out; do not create it.
                LoginOutcome::Succeeded(CliSignIn::SignedOut)
            } else {
                match service
                    .context_with_dir(lookup_workspace_root, account.as_ref().map(PathBuf::from))
                    .await
                {
                    Some(ctx) => sign_out(backend, &program, &ctx).await,
                    None => LoginOutcome::Failed(ProviderLoginFailure::CliFailed),
                }
            };
            let (final_status, notify_change, reprobe) = {
                let mut guard = service.lock_state();
                let mut notify_change = false;
                let mut reprobe = false;
                guard.bump(key.clone());
                let final_phase = match outcome {
                    LoginOutcome::Succeeded(state) => {
                        guard.cache.insert(key.clone(), state);
                        guard.models.remove(&key);
                        guard.accounts.remove(&key);
                        service.send_models(&guard);
                        notify_change = true;
                        reprobe = true;
                        ProviderLoginPhase::Succeeded
                    }
                    LoginOutcome::Unconfirmed => {
                        guard.models.remove(&key);
                        guard.accounts.remove(&key);
                        service.send_models(&guard);
                        reprobe = true;
                        ProviderLoginPhase::Unconfirmed
                    }
                    LoginOutcome::Cancelled => ProviderLoginPhase::Cancelled,
                    LoginOutcome::Failed(reason) => ProviderLoginPhase::Failed { reason },
                };
                let final_status = match guard.active.remove(&backend) {
                    Some(mut active) if active.status.login_id == login_id => {
                        active.prompt = None;
                        active.status.phase = final_phase;
                        guard.last_final.insert(backend, active.status.clone());
                        Some(active.status)
                    }
                    Some(other) => {
                        guard.active.insert(backend, other);
                        None
                    }
                    None => None,
                };
                (final_status, notify_change, reprobe)
            };

            if let Some(final_status) = final_status {
                let _ = service.tx.send(global_login_event(final_status));
            }
            if notify_change {
                service
                    .broadcast_sign_in_changed(settings_change.clone(), true)
                    .await;
            }
            if reprobe {
                service.spawn_probe(backend, account, settings_change);
            }
        });
        self.record_task(handle);
        Ok(status)
    }

    /// Returns the private login prompt only to the caller that started `login_id`.
    pub(super) fn get_prompt(
        &self,
        login_id: &str,
        caller_id: CallerId,
    ) -> Result<PromptReply, String> {
        let guard = self.lock_state();
        let Some(active) = guard
            .active
            .values()
            .find(|a| a.status.login_id == login_id)
        else {
            // Not a rejection, which clients treat as a failure of their own work.
            return guard
                .finished(login_id)
                .map(PromptReply::Over)
                .ok_or_else(|| "No active sign-in matches that ID.".to_string());
        };
        if active.owner != caller_id {
            return Err(
                "Only the client that started this sign-in can request its link.".to_string(),
            );
        }
        if let Some(prompt) = &active.prompt {
            return Ok(PromptReply::Prompt(prompt.clone()));
        }
        let mut status = active.status.clone();
        if active.cancel.is_cancelled() {
            status.phase = ProviderLoginPhase::Cancelled;
        }
        Ok(PromptReply::Over(status))
    }

    /// Cancels an active sign-in by `login_id`. Any privileged caller may cancel.
    pub(super) fn cancel_login(&self, login_id: &str) -> Result<ProviderLoginStatus, String> {
        let mut guard = self.lock_state();
        let Some(active) = guard
            .active
            .values_mut()
            .find(|a| a.status.login_id == login_id)
        else {
            // Cancelling a login that already ended is not an error.
            return guard
                .finished(login_id)
                .ok_or_else(|| "No active sign-in matches that ID.".to_string());
        };
        if active.status.action.is_setup() {
            return Err("An install or update cannot be cancelled.".to_string());
        }
        active.prompt = None;
        active.cancel.cancel();
        let mut status = active.status.clone();
        status.phase = ProviderLoginPhase::Cancelled;
        Ok(status)
    }

    fn spawn_sign_in_changed(
        self: &Arc<Self>,
        settings_change: Option<SettingsChange>,
        announce: bool,
    ) {
        let service = Arc::clone(self);
        let handle = tokio::spawn(async move {
            service
                .broadcast_sign_in_changed(settings_change, announce)
                .await;
        });
        self.record_task(handle);
    }

    /// Sends the health list, and the settings too if `announce` is set.
    async fn broadcast_sign_in_changed(
        &self,
        settings_change: Option<SettingsChange>,
        announce: bool,
    ) {
        let secrets = settings_change.as_ref().map(|sc| sc.source.secrets());
        self.broadcast_health(secrets).await;
        if let Some(change) = settings_change.filter(|_| announce) {
            let res = blocking(move || {
                let mut applied = change.source.lock();
                let state = change.sync(&mut applied)?;
                change.announce(state);
                Ok(())
            })
            .await;
            if let Err(err) = res {
                warn!(error = %err, "failed to announce settings after sign-in change");
            }
        }
    }

    /// Sends the complete provider health list to every client.
    pub(super) async fn broadcast_health(&self, secrets: Option<Arc<dyn SecretStore>>) {
        let config = self.live_config.current();
        let default_backend = config
            .routing
            .default_backend
            .unwrap_or(self.default_backend);
        let rate_limits = Arc::clone(&self.rate_limits);
        let probe_dir = self.config_dir.clone();
        let providers = blocking(move || {
            Ok(evaluate_provider_health(
                &config,
                default_backend,
                secrets.as_deref(),
                &rate_limits,
                &probe_dir,
                now_unix_secs(),
            ))
        })
        .await;
        if let Ok(mut providers) = providers {
            // Sent under the lock, so an older state never arrives last.
            let guard = self.lock_state();
            apply_sign_in(&guard, &mut providers, now_unix_secs());
            let _ = self.tx.send(health_event(providers));
        }
    }
}

fn create_owner_only_dir(path: &Path) -> Result<(), String> {
    if path.is_dir() {
        return Ok(());
    }
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(path)
        .map_err(|err| format!("failed to create account directory: {err}"))?;
    restrict_path_to_owner(path).map_err(|err| {
        // The next attempt would otherwise accept the unprotected folder as an existing one.
        let _ = std::fs::remove_dir(path);
        format!("failed to restrict account directory permissions: {err}")
    })
}

fn apply_sign_in(state: &SignInState, providers: &mut [ProviderHealthEntry], now_unix: i64) {
    for entry in providers {
        if (entry.acp_agent.is_none()
            && matches!(entry.backend, BackendKind::Claude | BackendKind::Codex))
            || (entry.backend == BackendKind::Acp && entry.acp_agent.as_deref() == Some("agy"))
        {
            let default_key = (entry.backend, None);
            if let Some(sign_in) = state.cache.get(&default_key).copied() {
                entry.sign_in = Some(sign_in);
            }
            entry.cli_version = state.versions.get(&entry.backend).cloned();
            entry.sign_in_checking = state.checking.contains_key(&default_key);
            entry.setup = state.setup.view(
                entry.backend,
                entry.cli_version.as_deref(),
                entry.setup.as_ref(),
            );
            entry.accounts = state
                .accounts
                .get(&default_key)
                .map(|(_, accounts)| accounts.clone())
                .unwrap_or_default();
            for account in &mut entry.named_accounts {
                let key = (entry.backend, Some(account.dir.clone()));
                account.sign_in = state.cache.get(&key).copied();
                account.sign_in_checking = state.checking.contains_key(&key);
                account.rate_limited_until = state
                    .rate_limits
                    .get(&key)
                    .copied()
                    .filter(|&ts| ts > now_unix);
            }
        }
        if let Some(provider) = entry.llm_provider {
            entry.sign_in_checking = state.api.get(&provider).is_some_and(|api| api.checking);
        }
    }
}

/// The live, never stored, health list that every client shows.
pub(super) fn health_event(providers: Vec<ProviderHealthEntry>) -> EventEnvelope {
    EventEnvelope {
        session_id: String::new(),
        seq: 0,
        event: ServerEvent::ProviderHealthUpdated { providers },
    }
}

fn global_login_event(status: ProviderLoginStatus) -> EventEnvelope {
    EventEnvelope {
        session_id: String::new(),
        seq: 0,
        event: ServerEvent::ProviderLoginUpdated { status },
    }
}

fn listed_effort(
    state: &SignInState,
    backend: BackendKind,
    account: Option<&str>,
    model: Option<&str>,
    effort: Option<String>,
) -> Option<String> {
    let requested = effort.as_deref()?;
    let Some((_, ModelCatalog::Live { models } | ModelCatalog::Stale { models })) =
        state.models.get(&(backend, account.map(str::to_string)))
    else {
        return effort;
    };
    // Without a model, Zeal does not know which one the CLI picks, so any entry counts.
    let considered: Vec<&AdvertisedModel> = match explicit_model(model) {
        None => models.iter().collect(),
        Some(id) => match models.iter().find(|m| m.id == id) {
            Some(exact) => vec![exact],
            None => models.iter().filter(|m| same_model(id, &m.id)).collect(),
        },
    };
    let listed = considered.is_empty()
        || considered.iter().any(|m| {
            m.reasoning_efforts
                .iter()
                .any(|level| level.eq_ignore_ascii_case(requested))
        });
    if !listed {
        debug!(
            ?backend,
            effort = requested,
            "effort not listed by the CLI, using its default"
        );
        return None;
    }
    effort
}

fn models_event_from(state: &SignInState) -> EventEnvelope {
    let mut providers = Vec::new();
    for backend in [BackendKind::Claude, BackendKind::Codex, BackendKind::Acp] {
        if let Some((_, catalog)) = state.models.get(&(backend, None)) {
            providers.push(ProviderModels {
                backend,
                llm_provider: None,
                account: None,
                catalog: catalog.clone(),
            });
        }
        let mut named: Vec<(&String, &ModelCatalog)> = state
            .models
            .iter()
            .filter_map(|((b, acc), (_, catalog))| {
                if *b == backend {
                    acc.as_ref().map(|dir| (dir, catalog))
                } else {
                    None
                }
            })
            .collect();
        named.sort_by_key(|(a, _)| *a);
        for (dir, catalog) in named {
            providers.push(ProviderModels {
                backend,
                llm_provider: None,
                account: Some(dir.clone()),
                catalog: catalog.clone(),
            });
        }
    }
    providers.extend(state.api_provider_models());
    EventEnvelope {
        session_id: String::new(),
        seq: 0,
        event: ServerEvent::ProviderModelsUpdated { providers },
    }
}

impl CoreEngine {
    /// Enables guided CLI sign-in, sign-out, and sign-in status probes using the
    /// globally configured CLI binaries.
    #[must_use]
    pub fn with_cli_sign_in(mut self, config_dir: PathBuf) -> Self {
        self.install_sign_in(config_dir, None);
        self
    }

    /// Enables guided CLI sign-in with explicit test programs for Claude and Codex.
    #[must_use]
    pub fn with_cli_sign_in_programs(
        mut self,
        claude: CliProgram,
        codex: CliProgram,
        config_dir: PathBuf,
    ) -> Self {
        let mut map = HashMap::new();
        map.insert(BackendKind::Claude, claude);
        map.insert(BackendKind::Codex, codex);
        self.install_sign_in(config_dir, Some(map));
        self
    }

    fn install_sign_in(
        &mut self,
        config_dir: PathBuf,
        overrides: Option<HashMap<BackendKind, CliProgram>>,
    ) {
        let (on_spawn, on_exit) = self.process_callbacks();
        let service = Arc::new(SignInService::new(
            config_dir,
            self.state_dir.clone(),
            Arc::clone(&self.store),
            self.config.clone(),
            Arc::clone(&self.rate_limits),
            self.default_backend,
            self.tx.clone(),
            on_spawn,
            on_exit,
            overrides,
            Arc::clone(&self.backends.cli_locks),
        ));
        let hook_svc = Arc::clone(&service);
        self.add_caller_revocation_hook(Arc::new(move |caller_id| {
            hook_svc.cancel_for_caller(caller_id);
        }));
        self.sign_in = Some(service);
    }

    /// Replaces the package manager and the npm registry, for tests.
    #[must_use]
    pub fn with_cli_setup_hooks(
        self,
        installer: Option<CliProgram>,
        registry: Option<String>,
    ) -> Self {
        if let Some(service) = &self.sign_in {
            *service.hooks() = SetupHooks {
                installer,
                registry,
            };
        }
        self
    }

    /// Returns current provider login status envelopes for a lagged privileged client.
    #[must_use]
    pub fn missed_provider_logins(&self) -> Vec<EventEnvelope> {
        self.sign_in
            .as_ref()
            .map_or_else(Vec::new, |svc| svc.status_envelopes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeal_protocol::CliAuthMethod;

    #[test]
    fn only_a_listed_effort_reaches_the_cli() {
        let model = |id: &str, efforts: &[&str]| AdvertisedModel {
            id: id.to_string(),
            display_name: id.to_string(),
            description: String::new(),
            is_default: false,
            reasoning_efforts: efforts.iter().map(|e| e.to_string()).collect(),
            default_reasoning_effort: None,
            input_modalities: Vec::new(),
            context_window_tokens: None,
        };
        let backend = BackendKind::Claude;
        let listed = vec![model("opus", &["high", "max"]), model("haiku", &[])];
        let with = |catalog| {
            let mut state = SignInState::default();
            state.models.insert((backend, None), (None, catalog));
            state
        };
        let live = with(ModelCatalog::Live {
            models: listed.clone(),
        });
        let stale = with(ModelCatalog::Stale { models: listed });
        let failed = with(ModelCatalog::Failed);
        for (state, model, effort, passes) in [
            (&live, Some("opus"), "MAX", true),
            (&live, Some("opus"), "xhigh", false),
            (&live, Some("haiku"), "high", false),
            (&live, Some("my-own-model"), "xhigh", true),
            (&live, None, "max", true),
            (&live, None, "xhigh", false),
            (&stale, Some("opus"), "xhigh", false),
            (&failed, Some("opus"), "xhigh", true),
        ] {
            let sent = listed_effort(state, backend, None, model, Some(effort.to_string()));
            assert_eq!(sent.is_some(), passes, "{model:?} {effort}");
        }

        // An API list names no efforts for OpenAI, so it must not drop the chosen one (#40).
        let mut api = SignInState::default();
        let provider = LlmProviderKind::OpenAi;
        api.claim_api(provider, Some("key".to_string()), false);
        api.finish_api(provider, "key", Ok(vec![model("gpt-x", &[])]));
        let effort = Some("high".to_string());
        assert_eq!(
            listed_effort(
                &api,
                BackendKind::Native,
                None,
                Some("openai/gpt-x"),
                effort.clone()
            ),
            effort
        );
    }

    #[test]
    fn late_and_unknown_probes_do_not_overwrite_newer_state() {
        let mut state = SignInState::default();
        let key = (BackendKind::Codex, None);
        let signed_in = CliSignIn::SignedIn {
            method: CliAuthMethod::Subscription,
        };
        let started = state.generation(&key);
        // A login finishes while the probe runs.
        state.bump(key.clone());
        state.cache.insert(key.clone(), signed_in);
        assert!(!state.apply_probe(key.clone(), started, CliSignIn::SignedOut));
        let current = state.generation(&key);
        assert!(!state.apply_probe(key.clone(), current, CliSignIn::Unknown));
        assert_eq!(state.cache.get(&key), Some(&signed_in));
        assert!(state.apply_probe(key.clone(), current, CliSignIn::SignedOut));
        // Onboarding blocks on `SignedOut`, so a failed check must not keep it.
        assert!(state.apply_probe(key, current, CliSignIn::Unknown));
    }

    #[test]
    fn apply_models_transitions_and_generation_gating() {
        use zeal_protocol::AdvertisedModel;

        let model = |id: &str| AdvertisedModel {
            id: id.to_string(),
            display_name: id.to_string(),
            description: String::new(),
            is_default: false,
            reasoning_efforts: Vec::new(),
            default_reasoning_effort: None,
            input_modalities: Vec::new(),
            context_window_tokens: None,
        };
        let signed_in = CliSignIn::SignedIn {
            method: CliAuthMethod::Subscription,
        };
        let key = (BackendKind::Codex, None);

        let mut state = SignInState::default();
        let g0 = state.start_probe(key.clone()).expect("start probe g0");
        // Same generation blocks a second probe.
        assert_eq!(state.start_probe(key.clone()), None);

        // Bumping generation allows a new probe even while g0 is still in flight.
        state.bump(key.clone());
        let g1 = state
            .start_probe(key.clone())
            .expect("new generation may start while old probe is in flight");
        assert_ne!(g0, g1);

        // Late g0 reply is ignored and does not clear g1's in-flight marker.
        let late = CliProbe {
            sign_in: signed_in,
            account: Some(1),
            accounts: Vec::new(),
            version: None,
            incompatible: false,
            models: Some(Ok(vec![model("old-model")])),
        };
        state.finish_probe(&key, g0);
        assert_eq!(state.in_flight_probes.get(&key), Some(&g1));
        assert!(!state.apply_models(key.clone(), g0, &late));
        assert!(!state.models.contains_key(&key));

        // Current g1 reply sets Live.
        let live_a = CliProbe {
            sign_in: signed_in,
            account: Some(10),
            accounts: Vec::new(),
            version: None,
            incompatible: false,
            models: Some(Ok(vec![model("gpt-a")])),
        };
        state.finish_probe(&key, g1);
        assert!(state.apply_models(key.clone(), g1, &live_a));
        assert_eq!(
            state.models.get(&key).map(|(_, c)| c),
            Some(&ModelCatalog::Live {
                models: vec![model("gpt-a")]
            })
        );

        // Same account + failure -> Stale keeping earlier models.
        let fail_same = CliProbe {
            sign_in: signed_in,
            account: Some(10),
            accounts: Vec::new(),
            version: None,
            incompatible: false,
            models: Some(Err(ModelListError::Failed)),
        };
        assert!(state.apply_models(key.clone(), g1, &fail_same));
        assert_eq!(
            state.models.get(&key).map(|(_, c)| c),
            Some(&ModelCatalog::Stale {
                models: vec![model("gpt-a")]
            })
        );

        // Unknown account + failure -> keeps earlier models and old hash.
        let fail_unknown = CliProbe {
            sign_in: CliSignIn::Unknown,
            account: None,
            accounts: Vec::new(),
            version: None,
            incompatible: false,
            models: Some(Err(ModelListError::Failed)),
        };
        assert!(!state.apply_models(key.clone(), g1, &fail_unknown));
        assert_eq!(state.models.get(&key).map(|(h, _)| *h), Some(Some(10)));

        // Different account + failure -> Failed with no models.
        let fail_other = CliProbe {
            sign_in: signed_in,
            account: Some(20),
            accounts: Vec::new(),
            version: None,
            incompatible: false,
            models: Some(Err(ModelListError::Failed)),
        };
        assert!(state.apply_models(key.clone(), g1, &fail_other));
        assert_eq!(
            state.models.get(&key).map(|(_, c)| c),
            Some(&ModelCatalog::Failed)
        );

        // Expired cached sign-in turns Ok models into Stale.
        state.cache.insert(key.clone(), CliSignIn::Expired);
        let live_b = CliProbe {
            sign_in: signed_in,
            account: Some(20),
            accounts: Vec::new(),
            version: None,
            incompatible: false,
            models: Some(Ok(vec![model("gpt-b")])),
        };
        assert!(state.apply_models(key.clone(), g1, &live_b));
        assert_eq!(
            state.models.get(&key).map(|(_, c)| c),
            Some(&ModelCatalog::Stale {
                models: vec![model("gpt-b")]
            })
        );

        // SignedOut removes the entry.
        let signed_out = CliProbe {
            sign_in: CliSignIn::SignedOut,
            account: None,
            accounts: Vec::new(),
            version: None,
            incompatible: false,
            models: None,
        };
        assert!(state.apply_models(key.clone(), g1, &signed_out));
        assert!(!state.models.contains_key(&key));
    }

    #[test]
    fn apply_accounts_discards_stale_generations_and_isolates_profile_switches() {
        use zeal_protocol::{ProviderAccountInfo, ProviderQuotaStatus, ProviderQuotaWindow};

        let make_account = |identity: &str, pct: Option<u8>| ProviderAccountInfo {
            masked_identity: identity.to_string(),
            avatar_initial: Some('P'),
            avatar_tone: 1,
            auth_method: CliAuthMethod::Subscription,
            plan: Some("ChatGPT Plus".to_string()),
            in_use: true,
            quota_status: if pct.is_some() {
                ProviderQuotaStatus::Reported
            } else {
                ProviderQuotaStatus::Unavailable
            },
            quota_windows: pct
                .map(|p| {
                    vec![ProviderQuotaWindow {
                        label: "Session".to_string(),
                        used_percent: p,
                        window_minutes: Some(300),
                        resets_at_unix: Some(1_760_003_600),
                    }]
                })
                .unwrap_or_default(),
            quota_updated_at_unix: pct.map(|_| 1_760_000_000),
        };
        let signed_in = CliSignIn::SignedIn {
            method: CliAuthMethod::Subscription,
        };
        let key = (BackendKind::Codex, None);

        let mut state = SignInState::default();
        let g0 = state.start_probe(key.clone()).expect("g0");
        state.bump(key.clone());
        let g1 = state.start_probe(key.clone()).expect("g1");

        // Stale g0 reply is discarded.
        let stale_probe = CliProbe {
            sign_in: signed_in,
            account: Some(1),
            accounts: vec![make_account(
                "o\u{2022}\u{2022}\u{2022}@example.test",
                Some(90),
            )],
            version: None,
            incompatible: false,
            models: None,
        };
        assert!(!state.apply_accounts(key.clone(), g0, &stale_probe));
        assert!(!state.accounts.contains_key(&key));

        // Current g1 reply populates account A with reported limits.
        let probe_a = CliProbe {
            sign_in: signed_in,
            account: Some(10),
            accounts: vec![make_account(
                "a\u{2022}\u{2022}\u{2022}@example.test",
                Some(60),
            )],
            version: None,
            incompatible: false,
            models: None,
        };
        assert!(state.apply_accounts(key.clone(), g1, &probe_a));
        assert_eq!(
            state.accounts.get(&key).expect("a").1[0].quota_status,
            ProviderQuotaStatus::Reported
        );

        // Same account with unavailable quota preserves earlier windows as Stale.
        let probe_a_no_quota = CliProbe {
            sign_in: signed_in,
            account: Some(10),
            accounts: vec![make_account("a\u{2022}\u{2022}\u{2022}@example.test", None)],
            version: None,
            incompatible: false,
            models: None,
        };
        assert!(state.apply_accounts(key.clone(), g1, &probe_a_no_quota));
        let cached_a = &state.accounts.get(&key).expect("a stale").1[0];
        assert_eq!(cached_a.quota_status, ProviderQuotaStatus::Stale);
        assert_eq!(cached_a.quota_windows.len(), 1);

        let unidentified = CliProbe {
            account: None,
            ..probe_a_no_quota.clone()
        };
        assert!(state.apply_accounts(key.clone(), g1, &unidentified));
        assert!(state.accounts[&key].1[0].quota_windows.is_empty());
        assert!(state.apply_accounts(key.clone(), g1, &probe_a));

        // Different account (profile switch) never carries over previous account's windows.
        let probe_b = CliProbe {
            sign_in: signed_in,
            account: Some(20),
            accounts: vec![make_account("b\u{2022}\u{2022}\u{2022}@example.test", None)],
            version: None,
            incompatible: false,
            models: None,
        };
        assert!(state.apply_accounts(key.clone(), g1, &probe_b));
        let cached_b = &state.accounts.get(&key).expect("b").1[0];
        assert_eq!(
            cached_b.masked_identity,
            "b\u{2022}\u{2022}\u{2022}@example.test"
        );
        assert_eq!(cached_b.quota_status, ProviderQuotaStatus::Unavailable);
        assert!(cached_b.quota_windows.is_empty());

        // Signed out clears cached accounts.
        let signed_out = CliProbe {
            sign_in: CliSignIn::SignedOut,
            account: None,
            accounts: Vec::new(),
            version: None,
            incompatible: false,
            models: None,
        };
        assert!(state.apply_accounts(key.clone(), g1, &signed_out));
        assert!(!state.accounts.contains_key(&key));
    }
}
