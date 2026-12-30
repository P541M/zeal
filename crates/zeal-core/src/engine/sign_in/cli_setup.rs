//! Installing and updating provider CLIs, and keeping them unchanged while in use.
//!
//! An install or update is another action in the sign-in slot of its CLI. The
//! command a client sends is only compared with the one core builds itself.

use super::{ActiveLogin, SignInService, global_login_event};
use crate::engine::{CallerId, SettingsChange, blocking};
use crate::health::cli_setup_entry;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError};
use std::time::Duration;
use tokio::sync::{OwnedRwLockReadGuard, RwLock};
use tokio_util::sync::CancellationToken;
use tracing::debug;
use uuid::Uuid;
use zeal_agents::AgentError;
use zeal_agents::login::probe_cli;
use zeal_agents::login::{CliProbe, CliProgram, LoginContext, LoginOutcome, parse_cli_version};
use zeal_agents::process::resolve_outside_workspaces;
use zeal_agents::setup::{Os, Places, SetupPlan, SetupProgram, plan, run_setup};
use zeal_protocol::{
    BackendKind, CliSetup, ProviderLoginAction, ProviderLoginMethod, ProviderLoginPhase,
    ProviderLoginStatus,
};

const NPM_REGISTRY: &str = "https://registry.npmjs.org";
const REGISTRY_TIMEOUT: Duration = Duration::from_secs(10);
/// Codex's answer is about 19 KB.
const MAX_REGISTRY_BYTES: usize = 64 * 1024;

/// The newest releases the registry named. Kept in memory only.
#[derive(Debug, Clone, Default)]
struct DistTags {
    latest: Option<String>,
    stable: Option<String>,
}

#[derive(Default)]
pub(super) struct SetupState {
    pub(super) plans: HashMap<BackendKind, SetupPlan>,
    pub(super) incompatible: HashSet<BackendKind>,
    latest: HashMap<BackendKind, DistTags>,
    check_failed: HashSet<BackendKind>,
}

impl SetupState {
    /// What clients see. Without a plan of its own, `fallback` from the health
    /// check is completed with what was probed and checked.
    pub(super) fn view(
        &self,
        backend: BackendKind,
        version: Option<&str>,
        fallback: Option<&CliSetup>,
    ) -> Option<CliSetup> {
        let plan = self.plans.get(&backend);
        let stable = plan.is_some_and(|plan| plan.stable_channel);
        let latest = self
            .latest
            .get(&backend)
            .and_then(|tags| if stable { &tags.stable } else { &tags.latest }.as_deref());
        let installed = match plan {
            Some(plan) => plan.installed,
            None => fallback?.state != zeal_protocol::CliInstallState::Missing,
        };
        let mut view = cli_setup_entry(
            installed,
            self.incompatible.contains(&backend),
            version,
            latest,
        );
        view.check_failed = self.check_failed.contains(&backend);
        match plan {
            Some(plan) => {
                view.command.clone_from(&plan.command);
                view.runnable = plan.runnable();
                view.docs_url = plan.docs_url.to_string();
            }
            None => {
                let fallback = fallback?;
                view.command.clone_from(&fallback.command);
                view.runnable = fallback.runnable;
                view.docs_url.clone_from(&fallback.docs_url);
            }
        }
        Some(view)
    }
}

/// Stand-ins for the package manager and the registry, so that tests reach neither.
#[derive(Default)]
pub(super) struct SetupHooks {
    pub(super) installer: Option<CliProgram>,
    pub(super) registry: Option<String>,
}

const fn display_name(backend: BackendKind) -> &'static str {
    match backend {
        BackendKind::Claude => "Claude Code",
        _ => "Codex",
    }
}

/// One lock per CLI: turns and probes read, an install or update writes.
#[derive(Default)]
pub(super) struct CliLocks {
    claude: Arc<RwLock<()>>,
    codex: Arc<RwLock<()>>,
}

impl CliLocks {
    fn get(&self, backend: BackendKind) -> Option<&Arc<RwLock<()>>> {
        match backend {
            BackendKind::Claude => Some(&self.claude),
            BackendKind::Codex => Some(&self.codex),
            _ => None,
        }
    }
}

/// Holds the CLI of `backend` unchanged until the guard is dropped. Waits for a
/// running install or update, unless `cancel` fires first.
pub(in crate::engine) async fn use_cli(
    service: Option<&Arc<SignInService>>,
    backend: BackendKind,
    cancel: &CancellationToken,
) -> Result<Option<OwnedRwLockReadGuard<()>>, AgentError> {
    let Some(lock) = service.and_then(|service| service.locks.get(backend)) else {
        return Ok(None);
    };
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(AgentError::Cancelled),
        guard = Arc::clone(lock).read_owned() => Ok(Some(guard)),
    }
}

impl SignInService {
    /// Builds the plan from the program that would run. Excludes every workspace
    /// in `ctx`, for the CLI and for the package manager.
    pub(super) async fn build_plan(
        &self,
        backend: BackendKind,
        ctx: &LoginContext,
    ) -> Option<SetupPlan> {
        let program = self.program_for(backend)?;
        let configured = match backend {
            BackendKind::Codex => PathBuf::from(
                self.custom_codex_binary()
                    .unwrap_or_else(|| "codex".to_string()),
            ),
            _ => PathBuf::from("claude"),
        };
        let version = self.lock_state().versions.get(&backend).cloned();
        let roots = ctx.excluded_roots.clone();
        let installer = self.hooks().installer.clone();
        blocking(move || {
            let resolved = resolve_outside_workspaces(&program.binary, &roots).ok();
            let find_tool = |name: &str| match &installer {
                Some(installer) => Some(installer.binary.clone()),
                None => resolve_outside_workspaces(Path::new(name), &roots).ok(),
            };
            Ok(plan(
                backend,
                &configured,
                resolved.as_deref(),
                version.as_deref(),
                Os::current(),
                &Places::from_env(),
                &find_tool,
            ))
        })
        .await
        .ok()
    }

    pub(super) fn hooks(&self) -> std::sync::MutexGuard<'_, SetupHooks> {
        self.hooks.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs the proposed install or update, only if it still is `command`.
    pub(in crate::engine) async fn start_setup(
        self: &Arc<Self>,
        backend: BackendKind,
        command: &str,
        caller_id: CallerId,
        settings_change: Option<SettingsChange>,
    ) -> Result<ProviderLoginStatus, String> {
        let (Some(program), Some(lock)) = (self.program_for(backend), self.locks.get(backend))
        else {
            return Err("Zeal installs and updates only Claude Code and Codex.".to_string());
        };
        let ctx = self.context(None).await;
        let Some(ctx) = ctx else {
            return Err("Zeal could not read the known workspaces. Try again.".to_string());
        };
        let Some(plan) = self.build_plan(backend, &ctx).await else {
            return Err("Zeal could not prepare the action. Try again.".to_string());
        };
        if plan.command.as_deref() != Some(command) {
            self.lock_state().setup.plans.insert(backend, plan);
            self.spawn_sign_in_changed(settings_change, false);
            return Err("The proposed action changed. Review it and try again.".to_string());
        }
        if !plan.runnable() {
            return Err("Zeal cannot run this action. Copy the command instead.".to_string());
        }
        let name = display_name(backend);

        let (status, cancel, previous, done, guard, before) = {
            let mut state = self.lock_state();
            if state
                .active
                .get(&backend)
                .is_some_and(|active| !active.cancel.is_cancelled())
            {
                return Err(format!(
                    "A sign-in, sign-out, install or update of {name} is already running."
                ));
            }
            if state.in_flight_probes.contains_key(&backend) {
                return Err(format!(
                    "Zeal is still checking {name}. Try again in a moment."
                ));
            }
            // Never queued, so that a turn and its child turns cannot deadlock.
            let Ok(guard) = Arc::clone(lock).try_write_owned() else {
                return Err(format!(
                    "{name} is working in Zeal. Update it when that finishes."
                ));
            };
            let previous = state.claim(backend).unwrap_or(None);
            state.bump(backend);
            let status = ProviderLoginStatus {
                login_id: Uuid::new_v4().to_string(),
                backend,
                action: plan.action,
                method: ProviderLoginMethod::Browser,
                phase: ProviderLoginPhase::Starting,
                terminal_command: command.to_string(),
            };
            let cancel = self.shutdown.child_token();
            let done = CancellationToken::new();
            state.active.insert(
                backend,
                ActiveLogin {
                    status: status.clone(),
                    owner: caller_id,
                    prompt: None,
                    cancel: cancel.clone(),
                    done: done.clone(),
                },
            );
            let before = state.versions.get(&backend).cloned();
            (status, cancel, previous, done, guard, before)
        };

        let _ = self.tx.send(global_login_event(status.clone()));

        let service = Arc::clone(self);
        let started = status.clone();
        let handle = tokio::spawn(async move {
            let _done = done.drop_guard();
            if let Some(previous) = previous {
                previous.cancelled().await;
            }
            service
                .finish_setup(started, plan, program, ctx, before, cancel)
                .await;
            drop(guard);
            service
                .broadcast_sign_in_changed(settings_change, true)
                .await;
        });
        self.record_task(handle);
        Ok(status)
    }

    /// Runs `plan`, looks for the CLI again and records what it found.
    async fn finish_setup(
        &self,
        mut status: ProviderLoginStatus,
        plan: SetupPlan,
        program: CliProgram,
        ctx: LoginContext,
        before: Option<String>,
        cancel: CancellationToken,
    ) {
        let backend = status.backend;
        let tool_args = match &plan.program {
            Some(SetupProgram::Tool(_)) => self
                .hooks()
                .installer
                .as_ref()
                .map_or_else(Vec::new, |installer| installer.extra_args.clone()),
            _ => Vec::new(),
        };
        let outcome = run_setup(&plan, &tool_args, &ctx, cancel.clone()).await;

        status.phase = ProviderLoginPhase::Checking;
        if let Some(active) = self.lock_state().active.get_mut(&backend) {
            active.status.phase = ProviderLoginPhase::Checking;
        }
        let _ = self.tx.send(global_login_event(status.clone()));
        let probe: Option<CliProbe> = tokio::select! {
            () = cancel.cancelled() => None,
            probe = probe_cli(backend, &program, &ctx, |_, _| {}) => Some(probe),
        };
        let version = probe.as_ref().and_then(|probe| probe.version.clone());
        let found = version.is_some();
        let unchanged = plan.action == ProviderLoginAction::Update && version == before;
        status.phase = match outcome {
            // Exit 0 alone says nothing: another copy may come first on `PATH`.
            LoginOutcome::Succeeded(_) if found && !unchanged => ProviderLoginPhase::Succeeded,
            LoginOutcome::Succeeded(_) | LoginOutcome::Unconfirmed => {
                ProviderLoginPhase::Unconfirmed
            }
            LoginOutcome::Cancelled => ProviderLoginPhase::Cancelled,
            LoginOutcome::Failed(reason) => ProviderLoginPhase::Failed { reason },
        };

        {
            let mut state = self.lock_state();
            state.bump(backend);
            let generation = state.generation(backend);
            state.cache.remove(&backend);
            state.models.remove(&backend);
            state.versions.remove(&backend);
            if let Some(probe) = &probe {
                state.apply_version(backend, generation, probe.version.as_deref());
                state.apply_probe(backend, generation, probe.sign_in);
                state.apply_models(backend, generation, probe);
                state.apply_incompatible(backend, probe.incompatible);
            }
        }
        // With the new version, which decides how a standalone Codex updates.
        let next = self.build_plan(backend, &ctx).await;
        let mut state = self.lock_state();
        if let Some(next) = next {
            state.setup.plans.insert(backend, next);
        }
        state.active.remove(&backend);
        state.last_final.insert(backend, status.clone());
        let _ = self.tx.send(global_login_event(status));
        self.send_models(&state);
    }

    /// Asks the registry for the newest releases of the installed CLIs. Only a
    /// user's request leads here.
    pub(in crate::engine) fn check_updates(
        self: &Arc<Self>,
        settings_change: Option<SettingsChange>,
    ) {
        let service = Arc::clone(self);
        let handle = tokio::spawn(async move {
            let check = async {
                let Some(ctx) = service.context(None).await else {
                    return;
                };
                for backend in [BackendKind::Claude, BackendKind::Codex] {
                    let Some(plan) = service.build_plan(backend, &ctx).await else {
                        continue;
                    };
                    let installed = plan.installed;
                    service.lock_state().setup.plans.insert(backend, plan);
                    if !installed {
                        continue;
                    }
                    let registry = service
                        .hooks()
                        .registry
                        .clone()
                        .unwrap_or_else(|| NPM_REGISTRY.to_string());
                    let tags = fetch_dist_tags(&registry, backend).await;
                    let mut state = service.lock_state();
                    match tags {
                        // A failed check keeps the previous answer.
                        None => {
                            state.setup.check_failed.insert(backend);
                        }
                        Some(tags) => {
                            state.setup.check_failed.remove(&backend);
                            state.setup.latest.insert(backend, tags);
                        }
                    }
                }
            };
            tokio::select! {
                () = service.shutdown.cancelled() => return,
                () = check => {}
            }
            service
                .broadcast_sign_in_changed(settings_change, false)
                .await;
        });
        self.record_task(handle);
    }

    /// Installs and updates that are running, so that an idle daemon stays up.
    pub(in crate::engine) fn running_setups(&self) -> usize {
        self.lock_state()
            .active
            .values()
            .filter(|active| active.status.action.is_setup())
            .count()
    }

    pub(super) fn setup_rejects_sign_in(status: &ProviderLoginStatus) -> Result<(), String> {
        if status.action.is_setup() {
            return Err(format!(
                "{} is being installed or updated. Try again when that finishes.",
                display_name(status.backend)
            ));
        }
        Ok(())
    }
}

/// The registry's `latest` and `stable` versions of a CLI's npm package.
async fn fetch_dist_tags(registry: &str, backend: BackendKind) -> Option<DistTags> {
    let package = match backend {
        BackendKind::Claude => "@anthropic-ai/claude-code",
        BackendKind::Codex => "@openai/codex",
        _ => return None,
    };
    let fetch = async {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(REGISTRY_TIMEOUT)
            .user_agent("zeal")
            .build()?;
        let mut response = client
            .get(format!("{registry}/-/package/{package}/dist-tags"))
            .send()
            .await?;
        if !response.status().is_success() {
            return Ok(None);
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            if body.len() + chunk.len() > MAX_REGISTRY_BYTES {
                return Ok(None);
            }
            body.extend_from_slice(&chunk);
        }
        Ok::<_, reqwest::Error>(Some(body))
    };
    let body = fetch
        .await
        .inspect_err(|err| debug!(error = %err, "CLI update check failed"))
        .ok()??;
    let value: serde_json::Value = serde_json::from_slice(&body).ok()?;
    let tag = |name: &str| value.get(name)?.as_str().and_then(parse_cli_version);
    let tags = DistTags {
        latest: tag("latest"),
        stable: tag("stable"),
    };
    tags.latest.is_some().then_some(tags)
}
