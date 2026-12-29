//! Provider CLI sign-in, sign-out, and sign-in status cache for `CoreEngine`.

use super::{CallerId, CoreEngine, SettingsChange, blocking, now_unix_secs};
use crate::config::LiveConfig;
use crate::health::evaluate_provider_health;
use crate::routing::RateLimitTracker;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::warn;
use uuid::Uuid;
use zeal_agents::ChildPidCallback;
use zeal_agents::login::{
    CliProgram, LoginContext, LoginOutcome, LoginProgress, LoginPrompt, probe_sign_in, sign_in,
    sign_out, terminal_command,
};
use zeal_protocol::{
    BackendKind, CliSignIn, EventEnvelope, ProviderHealthEntry, ProviderLoginAction,
    ProviderLoginMethod, ProviderLoginPhase, ProviderLoginStatus, ServerEvent,
};

struct ActiveLogin {
    status: ProviderLoginStatus,
    owner: CallerId,
    prompt: Option<LoginPrompt>,
    cancel: CancellationToken,
}

#[derive(Default)]
struct SignInState {
    cache: HashMap<BackendKind, CliSignIn>,
    active: HashMap<BackendKind, ActiveLogin>,
    last_final: HashMap<BackendKind, ProviderLoginStatus>,
    in_flight_probes: HashSet<BackendKind>,
}

/// Manages external CLI sign-in flows, sign-out, and cached sign-in status.
pub(super) struct SignInService {
    state: Mutex<SignInState>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
    shutdown: CancellationToken,
    config_dir: PathBuf,
    live_config: LiveConfig,
    rate_limits: Arc<RateLimitTracker>,
    default_backend: BackendKind,
    tx: broadcast::Sender<EventEnvelope>,
    on_spawn: ChildPidCallback,
    on_exit: ChildPidCallback,
    override_programs: Option<HashMap<BackendKind, CliProgram>>,
}

impl SignInService {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        config_dir: PathBuf,
        live_config: LiveConfig,
        rate_limits: Arc<RateLimitTracker>,
        default_backend: BackendKind,
        tx: broadcast::Sender<EventEnvelope>,
        on_spawn: ChildPidCallback,
        on_exit: ChildPidCallback,
        override_programs: Option<HashMap<BackendKind, CliProgram>>,
    ) -> Self {
        Self {
            state: Mutex::new(SignInState::default()),
            tasks: Mutex::new(Vec::new()),
            shutdown: CancellationToken::new(),
            config_dir,
            live_config,
            rate_limits,
            default_backend,
            tx,
            on_spawn,
            on_exit,
            override_programs,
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
            if active.owner == caller_id {
                active.cancel.cancel();
            }
        }
    }

    /// Overlays cached CLI sign-in states onto `providers`.
    pub(super) fn apply_cached_sign_in(&self, providers: &mut [ProviderHealthEntry]) {
        let guard = self.lock_state();
        for entry in providers {
            if entry.acp_agent.is_none()
                && matches!(entry.backend, BackendKind::Claude | BackendKind::Codex)
                && let Some(sign_in) = guard.cache.get(&entry.backend).copied()
            {
                entry.sign_in = Some(sign_in);
            }
        }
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
        out
    }

    /// Resolves the trusted CLI program for `backend` from overrides or global config.
    fn program_for(&self, backend: BackendKind) -> Option<CliProgram> {
        if let Some(overrides) = &self.override_programs {
            return overrides.get(&backend).cloned();
        }
        match backend {
            BackendKind::Claude => Some(CliProgram {
                binary: PathBuf::from("claude"),
                extra_args: Vec::new(),
            }),
            BackendKind::Codex => {
                let cfg = self.live_config.current();
                let binary = cfg
                    .codex
                    .binary
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("codex");
                Some(CliProgram {
                    binary: PathBuf::from(binary),
                    extra_args: cfg.codex.extra_args.clone(),
                })
            }
            _ => None,
        }
    }

    fn custom_codex_binary(&self) -> Option<String> {
        self.live_config
            .current()
            .codex
            .binary
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    }

    fn context(&self, lookup_workspace_root: PathBuf) -> LoginContext {
        LoginContext {
            lookup_workspace_root,
            working_dir: self.config_dir.clone(),
            on_spawn: Some(Arc::clone(&self.on_spawn)),
            on_exit: Some(Arc::clone(&self.on_exit)),
        }
    }

    /// Records a real turn auth failure for `backend`, marking it `Expired`.
    pub(super) fn record_auth_failure(
        self: &Arc<Self>,
        backend: BackendKind,
        settings_change: Option<SettingsChange>,
    ) {
        if !matches!(backend, BackendKind::Claude | BackendKind::Codex) {
            return;
        }
        let changed = {
            let mut guard = self.lock_state();
            let prev = guard.cache.insert(backend, CliSignIn::Expired);
            prev != Some(CliSignIn::Expired)
        };
        if changed {
            self.spawn_sign_in_changed(settings_change);
        }
    }

    /// Clears `Expired` after a turn completes successfully on `backend`.
    pub(super) fn record_turn_completed(
        self: &Arc<Self>,
        backend: BackendKind,
        settings_change: Option<SettingsChange>,
    ) {
        if !matches!(backend, BackendKind::Claude | BackendKind::Codex) {
            return;
        }
        let was_expired = {
            let mut guard = self.lock_state();
            if guard.cache.get(&backend) == Some(&CliSignIn::Expired) {
                guard.cache.remove(&backend);
                true
            } else {
                false
            }
        };
        if was_expired {
            self.spawn_sign_in_changed(settings_change);
        }
    }

    /// Triggers single-flight background probes for Claude and Codex.
    pub(super) fn spawn_probes(self: &Arc<Self>, settings_change: Option<SettingsChange>) {
        if self.shutdown.is_cancelled() {
            return;
        }
        for backend in [BackendKind::Claude, BackendKind::Codex] {
            let should_run = {
                let mut guard = self.lock_state();
                guard.in_flight_probes.insert(backend)
            };
            if !should_run {
                continue;
            }
            let Some(program) = self.program_for(backend) else {
                let mut guard = self.lock_state();
                guard.in_flight_probes.remove(&backend);
                continue;
            };
            let service = Arc::clone(self);
            let ctx = self.context(self.config_dir.clone());
            let sc = settings_change.clone();
            let handle = tokio::spawn(async move {
                let probed = tokio::select! {
                    () = service.shutdown.cancelled() => {
                        let mut guard = service.lock_state();
                        guard.in_flight_probes.remove(&backend);
                        return;
                    }
                    res = probe_sign_in(backend, &program, &ctx) => res,
                };
                let changed = {
                    let mut guard = service.lock_state();
                    guard.in_flight_probes.remove(&backend);
                    // A `SignedIn` probe must not clear `Expired`, since the CLI may only
                    // be reading a cached token that the server already rejected.
                    let existing = guard.cache.get(&backend).copied();
                    if existing == Some(CliSignIn::Expired)
                        && matches!(probed, CliSignIn::SignedIn { .. })
                    {
                        false
                    } else {
                        guard.cache.insert(backend, probed) != Some(probed)
                    }
                };
                if changed {
                    service.broadcast_sign_in_changed(sc).await;
                }
            });
            self.record_task(handle);
        }
    }

    /// Starts a sign-in flow or returns the already-active status for `backend`.
    pub(super) fn start_login(
        self: &Arc<Self>,
        backend: BackendKind,
        method: ProviderLoginMethod,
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
        let custom_codex = (backend == BackendKind::Codex)
            .then(|| self.custom_codex_binary())
            .flatten();
        let fallback_cmd = terminal_command(backend, method, custom_codex.as_deref());

        let (status, cancel) = {
            let mut guard = self.lock_state();
            if let Some(existing) = guard.active.get(&backend) {
                return Ok(existing.status.clone());
            }
            let status = ProviderLoginStatus {
                login_id: Uuid::new_v4().to_string(),
                backend,
                action: ProviderLoginAction::SignIn,
                method,
                phase: ProviderLoginPhase::Starting,
                terminal_command: fallback_cmd,
            };
            let cancel = self.shutdown.child_token();
            guard.active.insert(
                backend,
                ActiveLogin {
                    status: status.clone(),
                    owner: caller_id,
                    prompt: None,
                    cancel: cancel.clone(),
                },
            );
            (status, cancel)
        };

        let _ = self.tx.send(global_login_event(status.clone()));

        let service = Arc::clone(self);
        let ctx = self.context(lookup_workspace_root.unwrap_or_else(|| self.config_dir.clone()));
        let login_id = status.login_id.clone();
        let handle = tokio::spawn(async move {
            let (prog_tx, mut prog_rx) = mpsc::channel::<LoginProgress>(8);
            let svc_prog = Arc::clone(&service);
            let lid_prog = login_id.clone();
            let progress_task = tokio::spawn(async move {
                while let Some(progress) = prog_rx.recv().await {
                    let updated = {
                        let mut guard = svc_prog.lock_state();
                        if let Some(active) = guard.active.get_mut(&backend)
                            && active.status.login_id == lid_prog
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

            let outcome = sign_in(backend, method, &program, &ctx, prog_tx, cancel).await;
            let _ = progress_task.await;

            let (final_status, notify_change) = {
                let mut guard = service.lock_state();
                let mut notify_change = false;
                let final_phase = match outcome {
                    LoginOutcome::Succeeded(state) => {
                        guard.cache.insert(backend, state);
                        notify_change = true;
                        ProviderLoginPhase::Succeeded
                    }
                    LoginOutcome::Unconfirmed => ProviderLoginPhase::Unconfirmed,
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
                (final_status, notify_change)
            };

            if let Some(final_status) = final_status {
                let _ = service.tx.send(global_login_event(final_status));
            }
            if notify_change {
                service.broadcast_sign_in_changed(settings_change).await;
            }
        });
        self.record_task(handle);
        Ok(status)
    }

    /// Starts a sign-out flow for `backend`.
    pub(super) fn start_sign_out(
        self: &Arc<Self>,
        backend: BackendKind,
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
        let custom_codex = (backend == BackendKind::Codex)
            .then(|| self.custom_codex_binary())
            .flatten();
        let fallback_cmd = terminal_command(
            backend,
            ProviderLoginMethod::Browser,
            custom_codex.as_deref(),
        );

        let status = {
            let mut guard = self.lock_state();
            if let Some(existing) = guard.active.get(&backend) {
                return Ok(existing.status.clone());
            }
            let status = ProviderLoginStatus {
                login_id: Uuid::new_v4().to_string(),
                backend,
                action: ProviderLoginAction::SignOut,
                method: ProviderLoginMethod::Browser,
                phase: ProviderLoginPhase::Starting,
                terminal_command: fallback_cmd,
            };
            guard.active.insert(
                backend,
                ActiveLogin {
                    status: status.clone(),
                    owner: caller_id,
                    prompt: None,
                    cancel: self.shutdown.child_token(),
                },
            );
            status
        };

        let _ = self.tx.send(global_login_event(status.clone()));

        let service = Arc::clone(self);
        let ctx = self.context(lookup_workspace_root.unwrap_or_else(|| self.config_dir.clone()));
        let login_id = status.login_id.clone();
        let handle = tokio::spawn(async move {
            let outcome = sign_out(backend, &program, &ctx).await;
            let (final_status, notify_change) = {
                let mut guard = service.lock_state();
                let mut notify_change = false;
                let final_phase = match outcome {
                    LoginOutcome::Succeeded(state) => {
                        guard.cache.insert(backend, state);
                        notify_change = true;
                        ProviderLoginPhase::Succeeded
                    }
                    LoginOutcome::Unconfirmed => ProviderLoginPhase::Unconfirmed,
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
                (final_status, notify_change)
            };

            if let Some(final_status) = final_status {
                let _ = service.tx.send(global_login_event(final_status));
            }
            if notify_change {
                service.broadcast_sign_in_changed(settings_change).await;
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
    ) -> Result<LoginPrompt, String> {
        let guard = self.lock_state();
        let active = guard
            .active
            .values()
            .find(|a| a.status.login_id == login_id)
            .ok_or_else(|| "No active sign-in matches that ID.".to_string())?;
        if active.owner != caller_id {
            return Err(
                "Only the client that started this sign-in can request its link.".to_string(),
            );
        }
        active
            .prompt
            .clone()
            .ok_or_else(|| "The sign-in link is not ready yet.".to_string())
    }

    /// Cancels an active sign-in by `login_id`. Any privileged caller may cancel.
    pub(super) fn cancel_login(&self, login_id: &str) -> Result<ProviderLoginStatus, String> {
        let mut guard = self.lock_state();
        let active = guard
            .active
            .values_mut()
            .find(|a| a.status.login_id == login_id)
            .ok_or_else(|| "No active sign-in matches that ID.".to_string())?;
        active.prompt = None;
        active.cancel.cancel();
        let mut status = active.status.clone();
        status.phase = ProviderLoginPhase::Cancelled;
        Ok(status)
    }

    fn spawn_sign_in_changed(self: &Arc<Self>, settings_change: Option<SettingsChange>) {
        let service = Arc::clone(self);
        let handle = tokio::spawn(async move {
            service.broadcast_sign_in_changed(settings_change).await;
        });
        self.record_task(handle);
    }

    async fn broadcast_sign_in_changed(&self, settings_change: Option<SettingsChange>) {
        let config = self.live_config.current();
        let default_backend = config
            .routing
            .default_backend
            .unwrap_or(self.default_backend);
        let rate_limits = Arc::clone(&self.rate_limits);
        let secrets = settings_change.as_ref().map(|sc| sc.source.secrets());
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
            self.apply_cached_sign_in(&mut providers);
            let _ = self.tx.send(EventEnvelope {
                session_id: String::new(),
                seq: 0,
                event: ServerEvent::ProviderHealthUpdated { providers },
            });
        }
        if let Some(change) = settings_change {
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
}

fn global_login_event(status: ProviderLoginStatus) -> EventEnvelope {
    EventEnvelope {
        session_id: String::new(),
        seq: 0,
        event: ServerEvent::ProviderLoginUpdated { status },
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
            self.config.clone(),
            Arc::clone(&self.rate_limits),
            self.default_backend,
            self.tx.clone(),
            on_spawn,
            on_exit,
            overrides,
        ));
        let hook_svc = Arc::clone(&service);
        self.add_caller_revocation_hook(Arc::new(move |caller_id| {
            hook_svc.cancel_for_caller(caller_id);
        }));
        self.sign_in = Some(service);
    }

    /// Returns current provider login status envelopes for a lagged privileged client.
    #[must_use]
    pub fn missed_provider_logins(&self) -> Vec<EventEnvelope> {
        self.sign_in
            .as_ref()
            .map_or_else(Vec::new, |svc| svc.status_envelopes())
    }
}
