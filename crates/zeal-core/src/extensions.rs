//! MCP servers and plugins as tools of the native agent and as targets of mentions.

use crate::config::{SandboxSettings, ZealConfig};
use crate::permissions::{
    BrokerVerdict, MAX_TOOL_NAME_LEN, PermissionBroker, ToolActionKind, ToolPermissionRequest,
    hashed_tool_name, provider_safe_name,
};
use crate::sandbox::{SandboxNetwork, build_mcp_sandbox_policy, prepare_mcp_server_dir};
use crate::trust::WorkspaceTrust;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use zeal_agents::{ExternalToolDef, ExternalToolOutput, ExternalToolSet, ExternalTools};
use zeal_llm::SecretStore;
use zeal_mcp::{
    Limits, ManagerHooks, McpError, McpInUse, McpManager, McpPause, McpServerConfig, Origin,
    Resolver, ServerSpec, ServerStatus, ToolInfo, ValueRef,
};
use zeal_plugins::{MAX_MANIFEST_BYTES, Override, PluginCatalog};
use zeal_protocol::{
    AutonomyMode, ConnectionAccessHint, ConnectionAction, ConnectionEntry, ConnectionHealth,
    ConnectionKey, ConnectionMembership, ConnectionPrerequisiteCheck, ConnectionRequirement,
    ConnectionRequirementKind, ConnectionRequirementStatus, ConnectionSourceKind, ExtensionScope,
    McpServerInfo, McpServerState, PluginInfo, PullChecksState, PullKey, PullLink,
    PullLookupOutcome, PullMetadata, PullRecord, PullState, PullSuggestion, WorkspaceTrustState,
    redact_secrets,
};

/// TTL for cached pull request metadata and branch discovery results (seconds).
const PULL_CACHE_TTL_SECS: i64 = 60;
/// Maximum number of branch discovery suggestions returned per query.
const MAX_PULL_SUGGESTIONS: usize = 20;
/// Maximum length of a sanitized PR title or branch name.
const MAX_PULL_TEXT_LEN: usize = 240;
/// Maximum length of short display strings in a projected connection entry.
const MAX_CONNECTION_SHORT_LEN: usize = 240;
/// Maximum length of detail or purpose strings in a projected connection entry.
const MAX_CONNECTION_DETAIL_LEN: usize = 512;

/// Result of a read-only GitHub PR lookup/discovery request.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PullReadResult {
    pub pulls: Vec<PullRecord>,
    pub suggestions: Vec<PullSuggestion>,
    pub discovery_outcome: Option<PullLookupOutcome>,
}

/// Optional callback invoked when a structured `github` MCP creation tool succeeds.
pub type CreatedPullCallback = Arc<dyn Fn(PullKey) + Send + Sync>;

/// Injectable Unix-seconds clock used for PR cache TTL and rate-limit throttling.
pub type PullLookupClock = Arc<dyn Fn() -> i64 + Send + Sync>;

type SuggestionCacheKey = (String, String, String, String);

#[derive(Default)]
struct PullCache {
    meta: HashMap<(String, String, String, u64), PullMetadata>,
    suggestions: HashMap<SuggestionCacheKey, (i64, Vec<PullSuggestion>)>,
    retry_until_unix: Option<i64>,
}

/// Longest time a turn waits for its servers. Slower ones join a later turn.
const TURN_WAIT: Duration = Duration::from_secs(10);
/// Most MCP tools offered in one turn.
const MAX_TOOLS: usize = 128;
/// Most bytes of names, descriptions, and schemas offered in one turn.
const MAX_DEFINITION_BYTES: usize = 64 * 1024;
/// Prefix that keeps the servers of a repository apart from all others.
const PROJECT_PREFIX: &str = "project-";

/// Plugins, global servers, and server limits of the user's configuration.
struct Configured {
    sandbox: SandboxSettings,
    catalog: Arc<PluginCatalog>,
    servers: BTreeMap<String, McpServerConfig>,
}

impl Configured {
    /// The running servers by name: those of the user and of enabled plugins.
    fn server(&self, name: &str) -> Option<&McpServerConfig> {
        self.servers.get(name).or_else(|| {
            self.catalog
                .enabled()
                .find(|plugin| plugin.id == name)
                .map(|plugin| &plugin.server)
        })
    }

    fn names(&self) -> impl Iterator<Item = &String> {
        self.servers
            .keys()
            .chain(self.catalog.enabled().map(|plugin| &plugin.id))
    }
}

/// MCP servers of the user, of plugins, and of trusted repositories.
pub struct Extensions {
    configured: RwLock<Arc<Configured>>,
    manager: McpManager,
    /// Working directory of global and plugin servers: `npx` in the workspace would run
    /// programs from the repository.
    server_dir: PathBuf,
    /// Puts the network plan into the policies of `stdio` servers.
    network: Arc<SandboxNetwork>,
    state_dir: PathBuf,
    turn_wait: Duration,
    /// Problems already reported, by workspace, as server and kind of problem.
    reported: Mutex<HashMap<String, HashSet<(String, Problem)>>>,
    pull_cache: Mutex<PullCache>,
    pull_clock: RwLock<PullLookupClock>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Problem {
    Failed,
    Slow,
    LeftOut,
    Unusable,
}

/// One plugin call that is ready to run. The user's manifest fixed the tool and arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedMention {
    /// Full name as the permission rules see it.
    pub tool_name: String,
    pub args: Value,
    /// Whether the server says that the tool writes or destroys something.
    pub declared_write: bool,
    /// Whether an argument came from the `origin` remote, which the repository controls.
    pub uses_origin: bool,
    server: String,
    tool: String,
}

impl Extensions {
    #[must_use]
    pub fn new(
        config: &ZealConfig,
        catalog: Arc<PluginCatalog>,
        state_dir: &Path,
        secrets: Arc<dyn SecretStore>,
        hooks: ManagerHooks,
        limits: Limits,
    ) -> Self {
        let server_dir = prepare_mcp_server_dir(state_dir);
        let turn_wait = TURN_WAIT.min(limits.start_timeout);
        Self {
            configured: RwLock::new(Arc::new(Configured {
                sandbox: config.sandbox.clone(),
                catalog,
                servers: config.mcp.servers.clone(),
            })),
            manager: McpManager::new(hooks, value_resolver(secrets), limits),
            server_dir,
            state_dir: state_dir.to_path_buf(),
            network: SandboxNetwork::new(state_dir.to_path_buf()),
            turn_wait,
            reported: Mutex::new(HashMap::new()),
            pull_cache: Mutex::new(PullCache::default()),
            pull_clock: RwLock::new(Arc::new(crate::store::now_unix_secs)),
        }
    }

    /// Overrides the clock used for PR metadata cache expiration and rate-limit throttling.
    pub fn set_pull_lookup_clock(&self, clock: PullLookupClock) {
        if let Ok(mut guard) = self.pull_clock.write() {
            *guard = clock;
        }
    }

    fn pull_now(&self) -> i64 {
        self.pull_clock
            .read()
            .unwrap_or_else(PoisonError::into_inner)()
    }

    /// Clears all cached pull request metadata, suggestions, and retry timers.
    pub fn clear_pull_cache(&self) {
        if let Ok(mut cache) = self.pull_cache.lock() {
            *cache = PullCache::default();
        }
    }

    /// Shares the proxy of the engine.
    #[must_use]
    pub(crate) fn with_sandbox_network(mut self, network: Arc<SandboxNetwork>) -> Self {
        self.network = network;
        self
    }

    fn configured(&self) -> Arc<Configured> {
        Arc::clone(
            &self
                .configured
                .read()
                .unwrap_or_else(PoisonError::into_inner),
        )
    }

    /// Uses changed settings from the next turn on. Returns the servers that are no longer
    /// what the user approved, because they are gone or start differently.
    pub fn reload(&self, config: &ZealConfig, catalog: PluginCatalog) -> Vec<String> {
        self.clear_pull_cache();
        let next = Arc::new(Configured {
            sandbox: config.sandbox.clone(),
            catalog: Arc::new(catalog),
            servers: config.mcp.servers.clone(),
        });
        let previous = std::mem::replace(
            &mut *self
                .configured
                .write()
                .unwrap_or_else(PoisonError::into_inner),
            Arc::clone(&next),
        );
        previous
            .names()
            .filter(|name| previous.server(name) != next.server(name))
            .cloned()
            .collect()
    }

    /// Servers of the user, plus those of a trusted project, minus disabled ones.
    fn specs(&self, trust: &WorkspaceTrust) -> Vec<ServerSpec> {
        let root = PathBuf::from(&trust.workspace_root);
        let configured = self.configured();
        let global = configured
            .servers
            .iter()
            .map(|(name, config)| (name.clone(), config, Origin::Global));
        let plugins = configured
            .catalog
            .enabled()
            .map(|plugin| (plugin.id.clone(), &plugin.server, Origin::Plugin));
        // The policy of a restricted workspace holds no servers; checking the state as well
        // keeps this safe if that ever changes.
        let trusted = trust.state == WorkspaceTrustState::Trusted;
        let project = trust
            .policy
            .mcp
            .servers
            .iter()
            .filter(|_| trusted)
            .map(|(name, config)| (project_name(name), config, Origin::Project));
        global
            .chain(plugins)
            .chain(project)
            .filter(|(name, _, _)| !trust.policy.mcp.disabled.contains(name))
            .map(|(name, config, origin)| {
                let sandbox_policy = (!config.command.is_empty()).then(|| {
                    let mut policy = build_mcp_sandbox_policy(
                        &configured.sandbox,
                        &root,
                        &self.state_dir,
                        &name,
                        origin,
                    );
                    self.network.apply(&configured.sandbox, None, &mut policy);
                    policy
                });
                ServerSpec {
                    name,
                    config: config.clone(),
                    cwd: match origin {
                        Origin::Project => root.clone(),
                        Origin::Global | Origin::Plugin => self.server_dir.clone(),
                    },
                    origin,
                    workspace_root: root.clone(),
                    sandbox_policy,
                }
            })
            .collect()
    }

    /// Starts what is needed and returns the fixed tool set of a turn, with notices as
    /// `(server, message)` for problems that are new since the last turn.
    pub async fn turn_tools(
        &self,
        trust: &WorkspaceTrust,
        cancel: &CancellationToken,
    ) -> (Option<ExternalToolSet>, Vec<(String, String)>) {
        self.turn_tools_with_hook(trust, cancel, None).await
    }

    /// Like [`Self::turn_tools`], invoking `on_created_pull` when a structured
    /// `github` MCP PR creation tool succeeds for the session's repository.
    pub async fn turn_tools_with_hook(
        &self,
        trust: &WorkspaceTrust,
        cancel: &CancellationToken,
        on_created_pull: Option<(String, String, CreatedPullCallback)>,
    ) -> (Option<ExternalToolSet>, Vec<(String, String)>) {
        let root = Path::new(&trust.workspace_root);
        let statuses = tokio::select! {
            biased;
            () = cancel.cancelled() => return (None, Vec::new()),
            statuses = self.manager.ensure(root, self.specs(trust), self.turn_wait) => statuses,
        };

        let mut problems: Vec<(String, Problem, String)> = Vec::new();
        for status in &statuses {
            match status.state {
                McpServerState::Failed => {
                    let detail = status.detail.as_deref().unwrap_or("unknown reason");
                    problems.push((
                        status.name.clone(),
                        Problem::Failed,
                        format!("not available: {detail}. Use /mcp restart to try again."),
                    ));
                }
                McpServerState::Starting => problems.push((
                    status.name.clone(),
                    Problem::Slow,
                    "still starting; its tools are offered once it is ready".to_string(),
                )),
                _ => {}
            }
        }

        for status in statuses.iter().filter(|status| status.left_out > 0) {
            problems.push((
                status.name.clone(),
                Problem::Unusable,
                format!(
                    "{} tools were left out because their name or an annotation is not usable",
                    status.left_out
                ),
            ));
        }
        let (definitions, routes, left_out) = select_tools(&statuses);
        for (server, count) in left_out {
            problems.push((
                server,
                Problem::LeftOut,
                format!(
                    "{count} tools were left out (limit: {MAX_TOOLS} tools and {} KB per turn)",
                    MAX_DEFINITION_BYTES / 1024
                ),
            ));
        }

        let set = (!definitions.is_empty()).then(|| {
            ExternalToolSet::new(Arc::new(TurnTools {
                manager: self.manager.clone(),
                _in_use: self.manager.keep_running(root),
                root: root.to_path_buf(),
                definitions,
                routes,
                on_created_pull,
            }))
        });
        (set, self.new_notices(&trust.workspace_root, problems))
    }

    fn new_notices(
        &self,
        root: &str,
        problems: Vec<(String, Problem, String)>,
    ) -> Vec<(String, String)> {
        let current = problems
            .iter()
            .map(|(server, kind, _)| (server.clone(), *kind))
            .collect();
        let earlier = self
            .reported
            .lock()
            .map(|mut reported| reported.insert(root.to_string(), current))
            .ok()
            .flatten()
            .unwrap_or_default();
        problems
            .into_iter()
            .filter(|(server, kind, _)| !earlier.contains(&(server.clone(), *kind)))
            .map(|(server, _, message)| (server, redact_secrets(&message)))
            .collect()
    }

    /// IDs of all plugins, also of those that are off, so that their mentions get a reason.
    #[must_use]
    pub fn plugin_ids(&self) -> Vec<String> {
        let configured = self.configured();
        let plugins = configured.catalog.plugins.iter();
        plugins.map(|plugin| plugin.id.clone()).collect()
    }

    /// IDs of currently enabled plugins.
    #[must_use]
    pub fn enabled_plugin_ids(&self) -> HashSet<String> {
        let configured = self.configured();
        let plugins = configured.catalog.enabled();
        plugins.map(|p| p.id.clone()).collect()
    }

    /// Enabled plugins with their display names and configured `@plugin:pattern` mentions.
    #[must_use]
    pub fn enabled_plugin_mentions(&self) -> Vec<(String, String, Vec<String>)> {
        self.configured()
            .catalog
            .enabled()
            .map(|p| {
                let mentions = p
                    .mentions
                    .iter()
                    .map(|rule| format!("@{}:{}", p.id, rule.pattern))
                    .collect();
                (p.id.clone(), p.name.clone(), mentions)
            })
            .collect()
    }

    /// Returns Internal MCP Bridge tool descriptors for ready plugins in `allowed_plugins`.
    #[must_use]
    pub fn plugin_bridge_tools(
        &self,
        workspace_root: &Path,
        allowed_plugins: &HashSet<String>,
    ) -> Vec<Value> {
        if allowed_plugins.is_empty() {
            return Vec::new();
        }
        let configured = self.configured();
        let enabled: HashSet<&str> = configured
            .catalog
            .enabled()
            .map(|p| p.id.as_str())
            .collect();
        let mut out = Vec::new();
        for status in self.manager.status(workspace_root) {
            if status.state != McpServerState::Ready {
                continue;
            }
            if !allowed_plugins.contains(&status.name) || !enabled.contains(status.name.as_str()) {
                continue;
            }
            for tool in &status.tools {
                out.push(json!({
                    "name": format!("zeal_plugin_{}__{}", status.name, tool.name),
                    "description": tool.description,
                    "inputSchema": tool.input_schema,
                }));
            }
        }
        out
    }

    /// Invokes a plugin tool exposed over the Internal MCP Bridge after checking
    /// capability attenuation, plugin enablement, and [`PermissionBroker`].
    #[allow(clippy::too_many_arguments)]
    pub async fn call_plugin_bridge_tool(
        &self,
        trust: &WorkspaceTrust,
        allowed_plugins: &HashSet<String>,
        full_name: &str,
        args: Value,
        broker: &PermissionBroker,
        autonomy_mode: AutonomyMode,
        session_id: &str,
        agent_id: &str,
        cancel: &CancellationToken,
    ) -> Result<Value, String> {
        let (plugin_id, tool_name) = full_name
            .strip_prefix("zeal_plugin_")
            .and_then(|rest| rest.split_once("__"))
            .filter(|(p, t)| !p.is_empty() && !t.is_empty())
            .ok_or_else(|| format!("invalid plugin bridge tool name '{full_name}'"))?;
        if !allowed_plugins.contains(plugin_id) {
            return Err(format!(
                "plugin '{plugin_id}' is not enabled on this agent's capability"
            ));
        }
        let configured = self.configured();
        let plugin = configured
            .catalog
            .plugins
            .iter()
            .find(|p| p.id == plugin_id && p.enabled)
            .ok_or_else(|| format!("plugin '{plugin_id}' is not enabled"))?;
        let spec = self
            .specs(trust)
            .into_iter()
            .find(|s| s.name == plugin.id && s.origin == Origin::Plugin)
            .ok_or_else(|| format!("plugin '{plugin_id}' is disabled in this workspace"))?;

        let root = Path::new(&trust.workspace_root);
        let status = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err("cancelled".to_string()),
            status = self.manager.ensure_one(root, spec, self.turn_wait) => status,
        };
        let status = ready(status)?;
        let info = status
            .tools
            .iter()
            .find(|t| t.name == tool_name)
            .ok_or_else(|| format!("plugin '{plugin_id}' has no tool '{tool_name}'"))?;

        let mcp_name = format!("mcp__{plugin_id}__{tool_name}");
        let effective_mode = trust.policy.overlay.clamp(autonomy_mode);
        let verdict = if effective_mode == AutonomyMode::Plan || trust.state.is_restricted() {
            broker.evaluate_mention(&mcp_name, info.declared_write, &trust.policy.overlay)
        } else {
            let req = ToolPermissionRequest {
                session_id: session_id.to_string(),
                agent_id: Some(agent_id.to_string()),
                backend: "native".to_string(),
                tool_name: mcp_name.clone(),
                action: ToolActionKind::External,
                target_paths: Vec::new(),
                command: None,
                raw_args_json: args.to_string(),
            };
            broker.evaluate_with_overlay(effective_mode, root, &req, &trust.policy.overlay)
        };
        match verdict {
            BrokerVerdict::Allow { .. } => {}
            BrokerVerdict::Deny { reason, .. } => return Err(reason),
            BrokerVerdict::Ask { summary, .. } => {
                return Err(format!(
                    "plugin tool '{mcp_name}' requires user approval: {summary}"
                ));
            }
        }

        match self
            .manager
            .call(root, plugin_id, tool_name, args, cancel)
            .await
        {
            Ok(result) if result.is_error => Err(result.text),
            Ok(result) => Ok(json!({ "text": result.text })),
            Err(err) => Err(redact_secrets(&err.to_string())),
        }
    }

    /// Whether `server` may run in this workspace.
    #[must_use]
    pub fn offers(&self, trust: &WorkspaceTrust, server: &str) -> bool {
        self.specs(trust).iter().any(|spec| spec.name == server)
    }

    /// Finds the call behind a plugin mention and starts its server. Does not run it.
    pub async fn prepare_mention(
        &self,
        trust: &WorkspaceTrust,
        id: &str,
        item: &str,
        vars: &BTreeMap<&str, String>,
        cancel: &CancellationToken,
    ) -> Result<PreparedMention, String> {
        let configured = self.configured();
        let plugin = configured
            .catalog
            .plugins
            .iter()
            .find(|plugin| plugin.id == id)
            .ok_or_else(|| format!("no plugin '{id}'"))?;
        if !plugin.enabled {
            return Err(format!(
                "plugin '{id}' is off; set enabled = true under [plugins.{id}] in config.toml"
            ));
        }
        let call = plugin.resolve(item, vars)?;
        let spec = self
            .specs(trust)
            .into_iter()
            .find(|spec| spec.name == id && spec.origin == Origin::Plugin)
            .ok_or_else(|| format!("plugin '{id}' is disabled in this workspace"))?;

        let root = Path::new(&trust.workspace_root);
        let status = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err("cancelled".to_string()),
            status = self.manager.ensure_one(root, spec, self.turn_wait) => status,
        };
        let status = ready(status)?;
        let (full_name, info) = full_names(id, &status.tools)
            .into_iter()
            .find(|(_, info)| info.name == call.tool)
            .ok_or_else(|| format!("plugin '{id}': its server has no tool '{}'", call.tool))?;
        Ok(PreparedMention {
            tool_name: full_name,
            args: call.args,
            declared_write: info.declared_write,
            uses_origin: plugin.resolve(item, &BTreeMap::new()).is_err(),
            server: id.to_string(),
            tool: call.tool,
        })
    }

    /// Runs a prepared mention and returns its text, or the reason why there is none.
    pub async fn run_mention(
        &self,
        trust: &WorkspaceTrust,
        call: PreparedMention,
        cancel: &CancellationToken,
    ) -> Result<String, String> {
        let root = Path::new(&trust.workspace_root);
        match self
            .manager
            .call(root, &call.server, &call.tool, call.args, cancel)
            .await
        {
            Ok(result) if result.is_error => Err(result.text),
            Ok(result) => Ok(result.text),
            Err(err) => Err(redact_secrets(&err.to_string())),
        }
    }

    /// Restarts one server, also after repeated failures.
    pub async fn restart(&self, trust: &WorkspaceTrust, server: &str) -> Result<(), String> {
        let root = Path::new(&trust.workspace_root);
        let spec = self
            .specs(trust)
            .into_iter()
            .find(|spec| spec.name == server)
            .ok_or_else(|| format!("no MCP server '{server}' is available in this workspace"))?;
        let wait = self.manager.start_timeout();
        let was_active = self.manager.status(root).iter().any(|status| {
            status.name == server
                && matches!(
                    status.state,
                    McpServerState::Ready | McpServerState::Failed | McpServerState::Starting
                )
        });
        // Also replaces a configuration that has changed since the last start.
        let status = self.manager.ensure_one(root, spec, Duration::ZERO).await;
        if was_active && status.is_some_and(|s| s.state != McpServerState::Starting) {
            return self
                .manager
                .restart(root, server)
                .await
                .map_err(|err| redact_secrets(&err.to_string()));
        }
        ready(self.manager.wait_for(root, server, wait).await).map(|_| ())
    }

    /// Stops the servers of the repository at `root` because its trust ended.
    pub async fn withdraw_project(&self, root: &Path) {
        self.clear_pull_cache();
        self.manager
            .stop_where(root, |spec| spec.origin == Origin::Project)
            .await;
    }

    /// Stops the named servers across all workspaces and waits for exit.
    pub async fn stop_servers(&self, names: &[String]) {
        if !names.is_empty() {
            self.manager.stop_named_all(names).await;
        }
    }

    /// Stops the `stdio` servers of `root` and blocks new ones until the guard drops.
    pub async fn pause(&self, root: &Path) -> McpPause {
        self.manager.pause(root).await
    }

    /// Stops all servers.
    pub async fn shutdown(&self) {
        self.clear_pull_cache();
        self.manager.shutdown().await;
    }

    /// Reads pull request metadata and (only when `discover` is true) branch suggestions
    /// strictly through the enabled built-in read-only `github` plugin preset.
    ///
    /// Never calls project-configured or global MCP servers, and never invokes write tools.
    #[allow(clippy::too_many_arguments)]
    pub async fn read_session_pulls(
        &self,
        trust: &WorkspaceTrust,
        origin: Option<&(String, String)>,
        branch: Option<&str>,
        links: &[PullLink],
        discover: bool,
        refresh: bool,
        cancel: &CancellationToken,
    ) -> PullReadResult {
        let stale_records = |outcome: Option<PullLookupOutcome>, cache: &PullCache, scope: &str| {
            links
                .iter()
                .map(|link| {
                    let (ol, rl, num) = link.key.identity_key();
                    let metadata = cache
                        .meta
                        .get(&(scope.to_string(), ol, rl, num))
                        .cloned()
                        .map(|mut m| {
                            m.stale = true;
                            m
                        });
                    PullRecord {
                        link: link.clone(),
                        metadata,
                        outcome: outcome.clone(),
                        url: link.key.canonical_url(),
                    }
                })
                .collect::<Vec<_>>()
        };

        if links.is_empty() && !discover {
            return PullReadResult::default();
        }

        let configured = self.configured();
        let Some(plugin) = configured
            .catalog
            .enabled()
            .find(|p| p.id == "github")
            .cloned()
        else {
            let cache = self
                .pull_cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            return PullReadResult {
                pulls: stale_records(Some(PullLookupOutcome::Disabled), &cache, ""),
                suggestions: Vec::new(),
                discovery_outcome: discover.then_some(PullLookupOutcome::Disabled),
            };
        };
        let Some(spec) = self
            .specs(trust)
            .into_iter()
            .find(|s| s.name == "github" && s.origin == Origin::Plugin)
        else {
            let cache = self
                .pull_cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            return PullReadResult {
                pulls: stale_records(Some(PullLookupOutcome::Disabled), &cache, ""),
                suggestions: Vec::new(),
                discovery_outcome: discover.then_some(PullLookupOutcome::Disabled),
            };
        };

        // Authorization-and-endpoint scope string without embedding any secret value.
        let auth_scope = format!(
            "{}|{}|{}",
            plugin.server.url.as_deref().unwrap_or(""),
            plugin
                .server
                .bearer_from
                .as_ref()
                .map(ToString::to_string)
                .unwrap_or_default(),
            trust.workspace_root
        );
        let now = self.pull_now();

        // Check active rate-limit throttling window before touching the network.
        {
            let cache = self
                .pull_cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(until) = cache.retry_until_unix {
                if now < until {
                    let wait = u64::try_from(until - now).ok();
                    let outcome = PullLookupOutcome::RateLimited {
                        retry_after_secs: wait,
                    };
                    let suggestions = if discover {
                        if let (Some((o, r)), Some(br)) = (origin, branch) {
                            let sk = (
                                auth_scope.clone(),
                                o.to_ascii_lowercase(),
                                r.to_ascii_lowercase(),
                                br.to_string(),
                            );
                            cache
                                .suggestions
                                .get(&sk)
                                .map(|(_, list)| list.clone())
                                .unwrap_or_default()
                        } else {
                            Vec::new()
                        }
                    } else {
                        Vec::new()
                    };
                    return PullReadResult {
                        pulls: stale_records(Some(outcome.clone()), &cache, &auth_scope),
                        suggestions,
                        discovery_outcome: discover.then_some(outcome),
                    };
                }
            }
        }

        // Check if every requested item is already fresh in cache.
        let mut need_link_fetch = Vec::with_capacity(links.len());
        let mut cached_pulls: HashMap<(String, String, u64), PullMetadata> = HashMap::new();
        let mut cached_suggestions: Option<Vec<PullSuggestion>> = None;
        let need_discovery = if discover {
            if let (Some((o, r)), Some(br)) = (origin, branch) {
                let sk = (
                    auth_scope.clone(),
                    o.to_ascii_lowercase(),
                    r.to_ascii_lowercase(),
                    br.to_string(),
                );
                let cache = self
                    .pull_cache
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if !refresh
                    && let Some((ts, list)) = cache.suggestions.get(&sk)
                    && now.saturating_sub(*ts) < PULL_CACHE_TTL_SECS
                {
                    cached_suggestions = Some(list.clone());
                    false
                } else {
                    true
                }
            } else {
                false
            }
        } else {
            false
        };

        {
            let cache = self
                .pull_cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            for link in links {
                let id_key = link.key.identity_key();
                let ck = (
                    auth_scope.clone(),
                    id_key.0.clone(),
                    id_key.1.clone(),
                    id_key.2,
                );
                if let Some(meta) = cache.meta.get(&ck) {
                    if !refresh && now.saturating_sub(meta.checked_at_unix) < PULL_CACHE_TTL_SECS {
                        cached_pulls.insert(id_key, meta.clone());
                        continue;
                    }
                }
                need_link_fetch.push(link.clone());
            }
        }

        let discover_non_github = discover && (origin.is_none() || branch.is_none());
        if need_link_fetch.is_empty() && !need_discovery {
            let linked_keys: HashSet<(String, String, u64)> =
                links.iter().map(|l| l.key.identity_key()).collect();
            let pulls = links
                .iter()
                .map(|link| {
                    let meta = cached_pulls.get(&link.key.identity_key()).cloned();
                    PullRecord {
                        link: link.clone(),
                        outcome: meta.as_ref().map(|_| PullLookupOutcome::Ok),
                        metadata: meta,
                        url: link.key.canonical_url(),
                    }
                })
                .collect();
            let suggestions = cached_suggestions
                .unwrap_or_default()
                .into_iter()
                .filter(|s| !linked_keys.contains(&s.key.identity_key()))
                .collect();
            let discovery_outcome = if discover_non_github {
                Some(PullLookupOutcome::NonGitHub)
            } else if discover {
                Some(PullLookupOutcome::Ok)
            } else {
                None
            };
            return PullReadResult {
                pulls,
                suggestions,
                discovery_outcome,
            };
        }

        let root = Path::new(&trust.workspace_root);
        let status = tokio::select! {
            biased;
            () = cancel.cancelled() => {
                let cache = self
                    .pull_cache
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                return PullReadResult {
                    pulls: stale_records(Some(PullLookupOutcome::Offline), &cache, &auth_scope),
                    suggestions: Vec::new(),
                    discovery_outcome: discover.then_some(PullLookupOutcome::Offline),
                };
            }
            status = self.manager.ensure_one(root, spec, self.turn_wait) => status,
        };

        let status = match ready(status) {
            Ok(s) => s,
            Err(err_msg) => {
                let outcome = classify_lookup_error(&err_msg);
                self.record_lookup_failure(&outcome, now);
                let cache = self
                    .pull_cache
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                return PullReadResult {
                    pulls: stale_records(Some(outcome.clone()), &cache, &auth_scope),
                    suggestions: Vec::new(),
                    discovery_outcome: discover.then_some(outcome),
                };
            }
        };

        let read_tool = status.tools.iter().find(|t| {
            !t.declared_write && (t.name == "pull_request_read" || t.name == "get_pull_request")
        });
        let list_tool = status
            .tools
            .iter()
            .find(|t| !t.declared_write && t.name == "list_pull_requests");
        let status_tool = status
            .tools
            .iter()
            .find(|t| !t.declared_write && t.name == "get_pull_request_status");

        let mut results_by_key: HashMap<
            (String, String, u64),
            (Option<PullMetadata>, PullLookupOutcome),
        > = HashMap::new();
        for (k, m) in cached_pulls {
            results_by_key.insert(k, (Some(m), PullLookupOutcome::Ok));
        }

        for link in &need_link_fetch {
            let id_key = link.key.identity_key();
            let Some(tool) = read_tool else {
                let stale = self
                    .pull_cache
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .meta
                    .get(&(
                        auth_scope.clone(),
                        id_key.0.clone(),
                        id_key.1.clone(),
                        id_key.2,
                    ))
                    .cloned()
                    .map(|mut m| {
                        m.stale = true;
                        m
                    });
                results_by_key.insert(id_key, (stale, PullLookupOutcome::UnsupportedTool));
                continue;
            };
            let args = if tool.name == "pull_request_read" {
                json!({
                    "method": "get",
                    "owner": link.key.owner,
                    "repo": link.key.repo,
                    "pullNumber": link.key.number,
                })
            } else {
                json!({
                    "owner": link.key.owner,
                    "repo": link.key.repo,
                    "pull_number": link.key.number,
                })
            };
            match self
                .manager
                .call(root, "github", &tool.name, args, cancel)
                .await
            {
                Ok(res) if !res.is_error => {
                    let Ok(val) = serde_json::from_str::<Value>(&res.text) else {
                        results_by_key.insert(id_key, (None, PullLookupOutcome::Inaccessible));
                        continue;
                    };
                    if val.get("error").is_some() {
                        results_by_key.insert(id_key, (None, PullLookupOutcome::Inaccessible));
                        continue;
                    }
                    let checks = self
                        .fetch_pull_checks(root, read_tool, status_tool, &link.key, cancel)
                        .await;
                    if let Some(meta) = parse_pull_metadata(&val, checks, now) {
                        if let Ok(mut cache) = self.pull_cache.lock() {
                            cache.meta.insert(
                                (
                                    auth_scope.clone(),
                                    id_key.0.clone(),
                                    id_key.1.clone(),
                                    id_key.2,
                                ),
                                meta.clone(),
                            );
                        }
                        results_by_key.insert(id_key, (Some(meta), PullLookupOutcome::Ok));
                    } else {
                        results_by_key.insert(id_key, (None, PullLookupOutcome::UnsupportedTool));
                    }
                }
                Ok(res) => {
                    let outcome = classify_lookup_error(&res.text);
                    self.record_lookup_failure(&outcome, now);
                    let stale = self
                        .pull_cache
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .meta
                        .get(&(
                            auth_scope.clone(),
                            id_key.0.clone(),
                            id_key.1.clone(),
                            id_key.2,
                        ))
                        .cloned()
                        .map(|mut m| {
                            m.stale = true;
                            m
                        });
                    results_by_key.insert(id_key, (stale, outcome));
                }
                Err(err) => {
                    let outcome = classify_lookup_error(&err.to_string());
                    self.record_lookup_failure(&outcome, now);
                    let stale = self
                        .pull_cache
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .meta
                        .get(&(
                            auth_scope.clone(),
                            id_key.0.clone(),
                            id_key.1.clone(),
                            id_key.2,
                        ))
                        .cloned()
                        .map(|mut m| {
                            m.stale = true;
                            m
                        });
                    results_by_key.insert(id_key, (stale, outcome));
                }
            }
        }

        let linked_keys: HashSet<(String, String, u64)> =
            links.iter().map(|l| l.key.identity_key()).collect();
        let (suggestions, discovery_outcome) = if discover_non_github {
            (Vec::new(), Some(PullLookupOutcome::NonGitHub))
        } else if need_discovery {
            let (Some((orig_owner, orig_repo)), Some(active_branch)) = (origin, branch) else {
                return PullReadResult {
                    pulls: links
                        .iter()
                        .map(|link| {
                            let (metadata, outcome) = results_by_key
                                .remove(&link.key.identity_key())
                                .unwrap_or((None, PullLookupOutcome::NonGitHub));
                            PullRecord {
                                link: link.clone(),
                                metadata,
                                outcome: Some(outcome),
                                url: link.key.canonical_url(),
                            }
                        })
                        .collect(),
                    suggestions: Vec::new(),
                    discovery_outcome: Some(PullLookupOutcome::NonGitHub),
                };
            };
            let Some(tool) = list_tool else {
                return PullReadResult {
                    pulls: links
                        .iter()
                        .map(|link| {
                            let (metadata, outcome) = results_by_key
                                .remove(&link.key.identity_key())
                                .unwrap_or((None, PullLookupOutcome::UnsupportedTool));
                            PullRecord {
                                link: link.clone(),
                                metadata,
                                outcome: Some(outcome),
                                url: link.key.canonical_url(),
                            }
                        })
                        .collect(),
                    suggestions: Vec::new(),
                    discovery_outcome: Some(PullLookupOutcome::UnsupportedTool),
                };
            };
            let args = json!({
                "owner": orig_owner,
                "repo": orig_repo,
                "state": "all",
                "head": format!("{orig_owner}:{active_branch}"),
            });
            match self
                .manager
                .call(root, "github", &tool.name, args, cancel)
                .await
            {
                Ok(res) if !res.is_error => {
                    let parsed = serde_json::from_str::<Value>(&res.text)
                        .ok()
                        .map(|val| {
                            parse_pull_suggestions(&val, (orig_owner, orig_repo), active_branch)
                        })
                        .unwrap_or_default();
                    if let Ok(mut cache) = self.pull_cache.lock() {
                        cache.suggestions.insert(
                            (
                                auth_scope,
                                orig_owner.to_ascii_lowercase(),
                                orig_repo.to_ascii_lowercase(),
                                active_branch.to_string(),
                            ),
                            (now, parsed.clone()),
                        );
                    }
                    let filtered = parsed
                        .into_iter()
                        .filter(|s| !linked_keys.contains(&s.key.identity_key()))
                        .collect();
                    (filtered, Some(PullLookupOutcome::Ok))
                }
                Ok(res) => {
                    let outcome = classify_lookup_error(&res.text);
                    self.record_lookup_failure(&outcome, now);
                    (Vec::new(), Some(outcome))
                }
                Err(err) => {
                    let outcome = classify_lookup_error(&err.to_string());
                    self.record_lookup_failure(&outcome, now);
                    (Vec::new(), Some(outcome))
                }
            }
        } else if discover {
            let filtered = cached_suggestions
                .unwrap_or_default()
                .into_iter()
                .filter(|s| !linked_keys.contains(&s.key.identity_key()))
                .collect();
            (filtered, Some(PullLookupOutcome::Ok))
        } else {
            (Vec::new(), None)
        };

        let pulls = links
            .iter()
            .map(|link| {
                let (metadata, outcome) = results_by_key
                    .remove(&link.key.identity_key())
                    .unwrap_or((None, PullLookupOutcome::Offline));
                PullRecord {
                    link: link.clone(),
                    metadata,
                    outcome: Some(outcome),
                    url: link.key.canonical_url(),
                }
            })
            .collect();

        PullReadResult {
            pulls,
            suggestions,
            discovery_outcome,
        }
    }

    async fn fetch_pull_checks(
        &self,
        root: &Path,
        read_tool: Option<&ToolInfo>,
        status_tool: Option<&ToolInfo>,
        key: &PullKey,
        cancel: &CancellationToken,
    ) -> PullChecksState {
        let (name, args) = if let Some(t) = status_tool {
            (
                t.name.as_str(),
                json!({
                    "owner": key.owner,
                    "repo": key.repo,
                    "pull_number": key.number,
                }),
            )
        } else if let Some(t) = read_tool.filter(|t| t.name == "pull_request_read") {
            (
                t.name.as_str(),
                json!({
                    "method": "get_status",
                    "owner": key.owner,
                    "repo": key.repo,
                    "pullNumber": key.number,
                }),
            )
        } else {
            return PullChecksState::Unavailable;
        };

        match self.manager.call(root, "github", name, args, cancel).await {
            Ok(res) if !res.is_error => serde_json::from_str::<Value>(&res.text)
                .ok()
                .map(|val| parse_checks_state(&val))
                .unwrap_or(PullChecksState::Unavailable),
            _ => PullChecksState::Unavailable,
        }
    }

    fn record_lookup_failure(&self, outcome: &PullLookupOutcome, now: i64) {
        if let Ok(mut cache) = self.pull_cache.lock() {
            match outcome {
                PullLookupOutcome::RateLimited { retry_after_secs } => {
                    let delay = retry_after_secs.unwrap_or(60).min(3600) as i64;
                    cache.retry_until_unix = Some(now.saturating_add(delay));
                }
                PullLookupOutcome::Unauthenticated => {
                    cache.meta.clear();
                    cache.suggestions.clear();
                }
                _ => {}
            }
        }
    }

    /// Skill directories of the enabled plugins, with the plugin ID.
    #[must_use]
    pub fn skill_dirs(&self) -> Vec<(String, PathBuf)> {
        plugin_skill_dirs(&self.configured().catalog)
    }

    /// All known servers and plugins with their state, without any configured value.
    #[must_use]
    pub fn list(&self, trust: &WorkspaceTrust) -> (Vec<McpServerInfo>, Vec<PluginInfo>) {
        let configured = self.configured();
        let statuses: HashMap<String, ServerStatus> = self
            .manager
            .status(Path::new(&trust.workspace_root))
            .into_iter()
            .map(|status| (status.name.clone(), status))
            .collect();
        let project_state = match trust.state {
            WorkspaceTrustState::Trusted => None,
            _ => Some(McpServerState::Untrusted),
        };
        let global = configured
            .servers
            .iter()
            .map(|(name, config)| (name.clone(), config, ExtensionScope::Global, None));
        let plugins = configured
            .catalog
            .enabled()
            .map(|p| (p.id.clone(), &p.server, ExtensionScope::Plugin, None));
        let project = trust.declared_mcp.servers.iter().map(|(name, config)| {
            (
                project_name(name),
                config,
                ExtensionScope::Project,
                project_state,
            )
        });

        let servers = global
            .chain(plugins)
            .chain(project)
            .map(|(name, config, scope, fixed_state)| {
                let disabled = trust
                    .policy
                    .mcp
                    .disabled
                    .contains(&name)
                    .then_some(McpServerState::Disabled);
                let fixed_state = fixed_state.or(disabled);
                let status = statuses.get(&name).filter(|_| fixed_state.is_none());
                McpServerInfo {
                    scope,
                    target: target(config),
                    state: fixed_state
                        .or(status.map(|s| s.state))
                        .unwrap_or(McpServerState::Stopped),
                    tools: status
                        .map(|s| full_names(&name, &s.tools))
                        .unwrap_or_default()
                        .into_iter()
                        .map(|(full_name, _)| full_name)
                        .collect(),
                    variables: variables(config),
                    detail: status.and_then(|s| s.detail.clone()),
                    name,
                }
            })
            .collect();

        let plugins = configured
            .catalog
            .plugins
            .iter()
            .map(|plugin| PluginInfo {
                id: plugin.id.clone(),
                name: plugin.name.clone(),
                enabled: plugin.enabled,
                mentions: plugin
                    .mentions
                    .iter()
                    .map(|rule| format!("@{}:{}", plugin.id, rule.pattern))
                    .collect(),
                error: None,
            })
            .chain(
                configured
                    .catalog
                    .broken
                    .iter()
                    .map(|(id, reason)| PluginInfo {
                        id: id.clone(),
                        name: id.clone(),
                        enabled: false,
                        mentions: Vec::new(),
                        error: Some(redact_secrets(reason)),
                    }),
            )
            .collect();
        (servers, plugins)
    }

    /// Projects plugins and MCP servers into bounded, redacted connection entries without
    /// starting servers or probing secrets.
    ///
    /// When `trust` is `None`, only global sources (`BuiltinPreset`, `InstalledPlugin`,
    /// `GlobalMcp`, `InvalidPlugin`) are emitted with idle health and no discovered tools.
    #[must_use]
    pub fn project_connections(
        &self,
        catalog: &PluginCatalog,
        servers: &BTreeMap<String, McpServerConfig>,
        trust: Option<&WorkspaceTrust>,
    ) -> Vec<ConnectionEntry> {
        let statuses: HashMap<String, ServerStatus> = trust
            .map(|t| {
                self.manager
                    .status(Path::new(&t.workspace_root))
                    .into_iter()
                    .map(|status| (status.name.clone(), status))
                    .collect()
            })
            .unwrap_or_default();
        project_connections_with_statuses(catalog, servers, trust, &statuses)
    }
}

/// Projects plugins and MCP servers into bounded, redacted connection entries using
/// pre-fetched server statuses (or an empty map when no runtime manager exists).
pub(crate) fn project_connections_with_statuses(
    catalog: &PluginCatalog,
    servers: &BTreeMap<String, McpServerConfig>,
    trust: Option<&WorkspaceTrust>,
    statuses: &HashMap<String, ServerStatus>,
) -> Vec<ConnectionEntry> {
    let mut entries = Vec::with_capacity(
        catalog.plugins.len()
            + catalog.broken.len()
            + servers.len()
            + trust.map_or(0, |t| t.declared_mcp.servers.len()),
    );

    // 1. Valid built-in and installed plugins (backing server merged into the same row).
    for plugin in &catalog.plugins {
        let source = if plugin.builtin {
            ConnectionSourceKind::BuiltinPreset
        } else {
            ConnectionSourceKind::InstalledPlugin
        };
        let membership = if plugin.enabled {
            ConnectionMembership::Connected
        } else {
            ConnectionMembership::Available
        };
        let (health, tools, tools_discovered, detail) = if plugin.enabled {
            project_runtime_state(&plugin.id, &plugin.id, statuses, trust, false)
        } else {
            (ConnectionHealth::Idle, Vec::new(), false, None)
        };
        let mut actions = Vec::new();
        if plugin.enabled {
            actions.push(ConnectionAction::Disconnect);
            if trust.is_some()
                && matches!(health, ConnectionHealth::Failed | ConnectionHealth::Idle)
            {
                actions.push(ConnectionAction::Restart);
            }
        } else {
            actions.push(ConnectionAction::Connect);
        }
        let mentions = plugin
            .mentions
            .iter()
            .map(|rule| {
                sanitize_bounded(
                    &format!("@{}:{}", plugin.id, rule.pattern),
                    MAX_CONNECTION_SHORT_LEN,
                )
            })
            .collect();
        let example_mentions = plugin
            .mentions
            .iter()
            .map(|rule| derive_example_mention(&plugin.id, &rule.pattern))
            .collect();

        entries.push(ConnectionEntry {
            key: ConnectionKey {
                source,
                id: plugin.id.clone(),
            },
            name: sanitize_bounded(&plugin.name, MAX_CONNECTION_SHORT_LEN),
            source,
            scope: ExtensionScope::Plugin,
            membership,
            health,
            access: plugin_access_hint(&plugin.server),
            purpose: plugin
                .description
                .as_deref()
                .map(|d| sanitize_bounded(d, MAX_CONNECTION_DETAIL_LEN))
                .filter(|d| !d.is_empty()),
            target: optional_target(&plugin.server),
            mentions,
            example_mentions,
            tools,
            tools_discovered,
            requirements: derive_requirements(&plugin.server),
            actions,
            detail,
            server_name: plugin.enabled.then(|| plugin.id.clone()),
        });
    }

    // 2. Broken or colliding plugin manifests (non-actionable).
    for (id, reason) in &catalog.broken {
        let safe_id = sanitize_bounded(id, MAX_CONNECTION_SHORT_LEN);
        entries.push(ConnectionEntry {
            key: ConnectionKey {
                source: ConnectionSourceKind::InvalidPlugin,
                id: safe_id.clone(),
            },
            name: safe_id,
            source: ConnectionSourceKind::InvalidPlugin,
            scope: ExtensionScope::Plugin,
            membership: ConnectionMembership::NeedsAttention,
            health: ConnectionHealth::Invalid,
            access: ConnectionAccessHint::LocalProcess,
            purpose: None,
            target: None,
            mentions: Vec::new(),
            example_mentions: Vec::new(),
            tools: Vec::new(),
            tools_discovered: false,
            requirements: Vec::new(),
            actions: Vec::new(),
            detail: Some(sanitize_bounded(reason, MAX_CONNECTION_DETAIL_LEN)),
            server_name: None,
        });
    }

    // 3. Standalone global MCP servers.
    for (name, config) in servers {
        let (health, tools, tools_discovered, detail) =
            project_runtime_state(name, name, statuses, trust, false);
        let mut actions = vec![ConnectionAction::RemoveGlobalServer];
        if trust.is_some() && matches!(health, ConnectionHealth::Failed | ConnectionHealth::Idle) {
            actions.push(ConnectionAction::Restart);
        }
        entries.push(ConnectionEntry {
            key: ConnectionKey {
                source: ConnectionSourceKind::GlobalMcp,
                id: name.clone(),
            },
            name: sanitize_bounded(name, MAX_CONNECTION_SHORT_LEN),
            source: ConnectionSourceKind::GlobalMcp,
            scope: ExtensionScope::Global,
            membership: ConnectionMembership::Connected,
            health,
            access: plugin_access_hint(config),
            purpose: None,
            target: optional_target(config),
            mentions: Vec::new(),
            example_mentions: Vec::new(),
            tools,
            tools_discovered,
            requirements: derive_requirements(config),
            actions,
            detail,
            server_name: Some(name.clone()),
        });
    }

    // 4. Project MCP servers (only when a workspace trust context is supplied).
    if let Some(t) = trust {
        for (name, config) in &t.declared_mcp.servers {
            let prefixed = project_name(name);
            let (health, tools, tools_discovered, detail) =
                project_runtime_state(&prefixed, &prefixed, statuses, Some(t), true);
            let actions = if health == ConnectionHealth::Restricted {
                vec![ConnectionAction::InspectTrust]
            } else {
                Vec::new()
            };
            entries.push(ConnectionEntry {
                key: ConnectionKey {
                    source: ConnectionSourceKind::ProjectMcp,
                    id: name.clone(),
                },
                name: sanitize_bounded(name, MAX_CONNECTION_SHORT_LEN),
                source: ConnectionSourceKind::ProjectMcp,
                scope: ExtensionScope::Project,
                membership: ConnectionMembership::Workspace,
                health,
                access: plugin_access_hint(config),
                purpose: None,
                target: optional_target(config),
                mentions: Vec::new(),
                example_mentions: Vec::new(),
                tools,
                tools_discovered,
                requirements: derive_requirements(config),
                actions,
                detail,
                server_name: Some(prefixed),
            });
        }
    }

    entries.sort_by(|a, b| {
        (
            a.name.to_ascii_lowercase(),
            source_order(a.source),
            a.key.id.as_str(),
        )
            .cmp(&(
                b.name.to_ascii_lowercase(),
                source_order(b.source),
                b.key.id.as_str(),
            ))
    });
    entries
}

/// Computes a deterministic revision digest over `config.toml`, discovered plugin
/// entries, broken plugin entries, and raw local manifest bytes without starting
/// any server or reading any secret.
pub(crate) fn connections_revision(
    config_sha256: &str,
    config_dir: &Path,
    catalog: &PluginCatalog,
) -> String {
    use std::fmt::Write as _;
    let mut material = String::new();
    let _ = writeln!(material, "config:{config_sha256}");

    let mut plugins: Vec<_> = catalog.plugins.iter().collect();
    plugins.sort_by(|a, b| a.id.cmp(&b.id));
    for plugin in plugins {
        let _ = writeln!(
            material,
            "plugin:{}:{}:{}",
            plugin.id, plugin.builtin, plugin.enabled
        );
    }

    let mut broken: Vec<_> = catalog.broken.iter().collect();
    broken.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    for (id, reason) in broken {
        let _ = writeln!(
            material,
            "broken:{id}:{}",
            zeal_tools::sha256_hex(reason.as_bytes())
        );
    }

    let plugins_root = config_dir.join("plugins");
    if let Ok(entries) = std::fs::read_dir(&plugins_root) {
        let mut dirs: Vec<(String, PathBuf)> = entries
            .flatten()
            .filter_map(|entry| {
                let path = entry.path();
                path.is_dir()
                    .then(|| (entry.file_name().to_string_lossy().into_owned(), path))
            })
            .collect();
        dirs.sort_by(|a, b| a.0.cmp(&b.0));

        for (dir_name, dir_path) in dirs {
            let manifest_path = dir_path.join("plugin.toml");
            match std::fs::symlink_metadata(&manifest_path) {
                Ok(meta) if meta.is_file() && meta.len() <= MAX_MANIFEST_BYTES as u64 => {
                    match std::fs::read(&manifest_path) {
                        Ok(bytes) => {
                            let _ = writeln!(
                                material,
                                "manifest:{dir_name}:{}",
                                zeal_tools::sha256_hex(&bytes)
                            );
                        }
                        Err(err) => {
                            let _ =
                                writeln!(material, "manifest:{dir_name}:read_err:{:?}", err.kind());
                        }
                    }
                }
                Ok(meta) if meta.is_file() => {
                    let _ = writeln!(material, "manifest:{dir_name}:oversized:{}", meta.len());
                }
                Ok(_) => {
                    let _ = writeln!(material, "manifest:{dir_name}:not_regular");
                }
                Err(err) => {
                    let _ = writeln!(material, "manifest:{dir_name}:meta_err:{:?}", err.kind());
                }
            }
        }
    }

    zeal_tools::sha256_hex(material.as_bytes())
}

/// Loads the built-in and installed plugins with the settings in `[plugins.<id>]`.
#[must_use]
pub fn load_plugins(config: &ZealConfig, config_dir: &Path) -> PluginCatalog {
    let overrides = config
        .plugins
        .iter()
        .map(|(id, settings)| {
            (
                id.clone(),
                Override {
                    enabled: settings.enabled,
                    url: settings.url.clone(),
                    bearer_from: settings.bearer_from.clone(),
                },
            )
        })
        .collect();
    let servers: Vec<&str> = config.mcp.servers.keys().map(String::as_str).collect();
    PluginCatalog::load(config_dir, &overrides, &servers)
}

/// Skill directories of the enabled plugins, with the plugin ID.
pub(crate) fn plugin_skill_dirs(catalog: &PluginCatalog) -> Vec<(String, PathBuf)> {
    catalog
        .enabled()
        .filter_map(|plugin| Some((plugin.id.clone(), plugin.skills_dir.clone()?)))
        .collect()
}

fn ready(status: Option<ServerStatus>) -> Result<ServerStatus, String> {
    let Some(status) = status else {
        return Err("the MCP server was removed".to_string());
    };
    match status.state {
        McpServerState::Ready => Ok(status),
        McpServerState::Starting => Err(format!(
            "MCP server '{}' is still starting; try again in a moment",
            status.name
        )),
        _ => Err(redact_secrets(&status.detail.unwrap_or_else(|| {
            format!("MCP server '{}' is not running", status.name)
        }))),
    }
}

fn project_name(name: &str) -> String {
    format!("{PROJECT_PREFIX}{name}")
}

/// Program or host of a server. Arguments and paths of a URL can hold secrets.
fn target(config: &McpServerConfig) -> String {
    match (config.command.first(), config.url.as_deref()) {
        (Some(program), _) => redact_secrets(program),
        (None, Some(url)) => zeal_mcp::config::url_host(url),
        (None, None) => String::new(),
    }
}

fn variables(config: &McpServerConfig) -> Vec<String> {
    config
        .env_from
        .values()
        .chain(config.headers_from.values())
        .chain(&config.bearer_from)
        .map(ValueRef::to_string)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn source_order(source: ConnectionSourceKind) -> u8 {
    match source {
        ConnectionSourceKind::BuiltinPreset => 0,
        ConnectionSourceKind::InstalledPlugin => 1,
        ConnectionSourceKind::GlobalMcp => 2,
        ConnectionSourceKind::ProjectMcp => 3,
        ConnectionSourceKind::InvalidPlugin => 4,
    }
}

fn sanitize_bounded(raw: &str, max_chars: usize) -> String {
    let redacted = redact_secrets(raw);
    let cleaned: String = redacted
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(max_chars).collect()
}

fn optional_target(config: &McpServerConfig) -> Option<String> {
    let raw = target(config);
    let safe = sanitize_bounded(&raw, MAX_CONNECTION_SHORT_LEN);
    (!safe.is_empty()).then_some(safe)
}

fn plugin_access_hint(config: &McpServerConfig) -> ConnectionAccessHint {
    let readonly = config.headers.iter().any(|(k, v)| {
        k.eq_ignore_ascii_case("X-MCP-Readonly") && v.trim().eq_ignore_ascii_case("true")
    });
    if readonly {
        ConnectionAccessHint::ReadOnly
    } else if !config.command.is_empty() {
        ConnectionAccessHint::LocalProcess
    } else {
        ConnectionAccessHint::RemoteEndpoint
    }
}

fn is_safe_requirement_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn derive_requirements(config: &McpServerConfig) -> Vec<ConnectionRequirement> {
    let mut seen = BTreeMap::new();
    for reference in config
        .env_from
        .values()
        .chain(config.headers_from.values())
        .chain(&config.bearer_from)
    {
        match reference {
            ValueRef::Env(name) => {
                let safe_name = sanitize_bounded(name, MAX_CONNECTION_SHORT_LEN);
                seen.entry((ConnectionRequirementKind::Env, safe_name.clone()))
                    .or_insert(ConnectionRequirement {
                        kind: ConnectionRequirementKind::Env,
                        name: safe_name,
                        setup_command: None,
                    });
            }
            ValueRef::Secret(name) => {
                let safe_name = sanitize_bounded(name, MAX_CONNECTION_SHORT_LEN);
                let setup_command =
                    is_safe_requirement_name(name).then(|| format!("zeal auth set-secret {name}"));
                seen.entry((ConnectionRequirementKind::Secret, safe_name.clone()))
                    .or_insert(ConnectionRequirement {
                        kind: ConnectionRequirementKind::Secret,
                        name: safe_name,
                        setup_command,
                    });
            }
        }
    }
    seen.into_values().collect()
}

/// Probes only the credential and environment references declared on a validated global
/// server definition. Never returns secret values or sends credentials over the network.
pub(crate) fn check_server_prerequisites(
    config: &McpServerConfig,
    secrets: &dyn SecretStore,
) -> Vec<ConnectionPrerequisiteCheck> {
    let mut seen: BTreeMap<(ConnectionRequirementKind, String), ConnectionPrerequisiteCheck> =
        BTreeMap::new();
    for reference in config
        .env_from
        .values()
        .chain(config.headers_from.values())
        .chain(&config.bearer_from)
    {
        match reference {
            ValueRef::Env(name) => {
                let safe_name = sanitize_bounded(name, MAX_CONNECTION_SHORT_LEN);
                let key = (ConnectionRequirementKind::Env, safe_name.clone());
                if seen.contains_key(&key) {
                    continue;
                }
                let (status, detail) = match std::env::var(name) {
                    Ok(val) if !val.is_empty() => (ConnectionRequirementStatus::Present, None),
                    Ok(_) | Err(std::env::VarError::NotPresent) => (
                        ConnectionRequirementStatus::Missing,
                        Some("Environment variable is not set.".to_string()),
                    ),
                    Err(std::env::VarError::NotUnicode(_)) => (
                        ConnectionRequirementStatus::Unavailable,
                        Some("Environment variable is not valid UTF-8.".to_string()),
                    ),
                };
                seen.insert(
                    key,
                    ConnectionPrerequisiteCheck {
                        requirement: ConnectionRequirement {
                            kind: ConnectionRequirementKind::Env,
                            name: safe_name,
                            setup_command: None,
                        },
                        status,
                        detail,
                    },
                );
            }
            ValueRef::Secret(name) => {
                let safe_name = sanitize_bounded(name, MAX_CONNECTION_SHORT_LEN);
                let key = (ConnectionRequirementKind::Secret, safe_name.clone());
                if seen.contains_key(&key) {
                    continue;
                }
                let setup_command =
                    is_safe_requirement_name(name).then(|| format!("zeal auth set-secret {name}"));
                let (status, detail) = match secrets.get_named(name) {
                    Ok(Some(secret)) => {
                        drop(secret);
                        (ConnectionRequirementStatus::Present, None)
                    }
                    Ok(None) => (
                        ConnectionRequirementStatus::Missing,
                        Some("Not found in the OS keychain.".to_string()),
                    ),
                    Err(err) => (
                        ConnectionRequirementStatus::Unavailable,
                        Some(sanitize_bounded(
                            &err.to_string(),
                            MAX_CONNECTION_DETAIL_LEN,
                        )),
                    ),
                };
                seen.insert(
                    key,
                    ConnectionPrerequisiteCheck {
                        requirement: ConnectionRequirement {
                            kind: ConnectionRequirementKind::Secret,
                            name: safe_name,
                            setup_command,
                        },
                        status,
                        detail,
                    },
                );
            }
        }
    }
    seen.into_values().collect()
}

fn derive_example_mention(plugin_id: &str, pattern: &str) -> String {
    let default_number = if pattern.contains("issue/") {
        "42"
    } else {
        "123"
    };
    let mut rendered = String::with_capacity(pattern.len() + plugin_id.len() + 2);
    rendered.push('@');
    rendered.push_str(plugin_id);
    rendered.push(':');

    let mut chars = pattern.chars();
    while let Some(ch) = chars.next() {
        if ch == '{' {
            let mut placeholder = String::new();
            let mut closed = false;
            for inner in chars.by_ref() {
                if inner == '}' {
                    closed = true;
                    break;
                }
                placeholder.push(inner);
            }
            if !closed {
                rendered.push('{');
                rendered.push_str(&placeholder);
                break;
            }
            match placeholder.as_str() {
                "number" => rendered.push_str(default_number),
                "owner" => rendered.push_str("owner"),
                "repo" => rendered.push_str("repo"),
                _ => rendered.push_str("value"),
            }
        } else {
            rendered.push(ch);
        }
    }
    sanitize_bounded(&rendered, MAX_CONNECTION_SHORT_LEN)
}

fn project_runtime_state(
    policy_name: &str,
    status_name: &str,
    statuses: &HashMap<String, ServerStatus>,
    trust: Option<&WorkspaceTrust>,
    is_project: bool,
) -> (ConnectionHealth, Vec<String>, bool, Option<String>) {
    let Some(t) = trust else {
        return (ConnectionHealth::Idle, Vec::new(), false, None);
    };
    if is_project && t.state != WorkspaceTrustState::Trusted {
        return (
            ConnectionHealth::Restricted,
            Vec::new(),
            false,
            Some("Workspace trust is required before this project server can run.".to_string()),
        );
    }
    if t.policy.mcp.disabled.iter().any(|name| name == policy_name) {
        return (
            ConnectionHealth::Restricted,
            Vec::new(),
            false,
            Some("Disabled in this workspace policy.".to_string()),
        );
    }
    let Some(status) = statuses.get(status_name) else {
        return (ConnectionHealth::Idle, Vec::new(), false, None);
    };
    let health = match status.state {
        McpServerState::Ready => ConnectionHealth::Ready,
        McpServerState::Starting => ConnectionHealth::Starting,
        McpServerState::Stopped => ConnectionHealth::Idle,
        McpServerState::Failed => ConnectionHealth::Failed,
        McpServerState::Disabled | McpServerState::Untrusted => ConnectionHealth::Restricted,
    };
    let tools_discovered = status.state == McpServerState::Ready;
    let tools = if tools_discovered {
        full_names(status_name, &status.tools)
            .into_iter()
            .map(|(full_name, _)| sanitize_bounded(&full_name, MAX_CONNECTION_SHORT_LEN))
            .collect()
    } else {
        Vec::new()
    };
    let detail = status
        .detail
        .as_deref()
        .map(|d| sanitize_bounded(d, MAX_CONNECTION_DETAIL_LEN))
        .filter(|d| !d.is_empty());
    (health, tools, tools_discovered, detail)
}

fn value_resolver(secrets: Arc<dyn SecretStore>) -> Resolver {
    Arc::new(move |reference| match reference {
        ValueRef::Env(name) => std::env::var(name)
            .ok()
            .filter(|value| !value.is_empty())
            .ok_or_else(|| format!("environment variable {name} is not set")),
        ValueRef::Secret(name) => match secrets.get_named(name) {
            Ok(Some(value)) => Ok(value.expose_secret().to_string()),
            Ok(None) => Err(format!(
                "secret '{name}' is not stored; run zeal auth set-secret {name}"
            )),
            Err(err) => Err(format!("failed to read secret '{name}': {err}")),
        },
    })
}

/// Full names of the tools of one server, safe for every provider and unique.
///
/// A name that needs no change always wins over one that does, so that a server can't push
/// a tool away from the name that a permission rule uses. Server names have no underscore,
/// so names of different servers never meet.
fn full_names<'a>(server: &str, tools: &'a [ToolInfo]) -> Vec<(String, &'a ToolInfo)> {
    let prefix = format!("mcp__{server}__");
    let safe_name = |tool: &str| provider_safe_name(&format!("{prefix}{tool}"));
    // Rules ignore letter case, so names may not differ in case alone.
    let mut uses: HashMap<String, usize> = HashMap::new();
    let mut originals: HashSet<&str> = HashSet::new();
    let mut unchanged: HashMap<String, &str> = HashMap::new();
    for tool in tools {
        if !originals.insert(&tool.name) {
            continue;
        }
        let safe = safe_name(&tool.name);
        let key = safe.to_ascii_lowercase();
        *uses.entry(key.clone()).or_insert(0) += 1;
        if safe[prefix.len()..] == tool.name {
            unchanged.entry(key).or_insert(&tool.name);
        }
    }

    let mut taken = HashSet::new();
    let mut names = Vec::with_capacity(tools.len());
    for tool in tools {
        let safe = safe_name(&tool.name);
        let key = safe.to_ascii_lowercase();
        let owns_name = match unchanged.get(&key) {
            Some(owner) => *owner == tool.name,
            None => uses.get(&key) == Some(&1),
        };
        let full_name = if owns_name && safe.len() <= MAX_TOOL_NAME_LEN {
            safe
        } else {
            hashed_tool_name(&safe, &tool.name)
        };
        // Only repeated tools and names made to look like a hashed one get here twice.
        if taken.insert(full_name.to_ascii_lowercase()) {
            names.push((full_name, tool));
        }
    }
    names
}

/// Full tool name to server and original tool name.
type Routes = HashMap<String, (String, String)>;

/// Picks the tools of a turn within the limits, and counts what is left out by server.
fn select_tools(
    statuses: &[ServerStatus],
) -> (Vec<ExternalToolDef>, Routes, BTreeMap<String, usize>) {
    let mut definitions = Vec::new();
    let mut routes = Routes::new();
    let mut left_out = BTreeMap::new();
    let mut bytes = 0usize;
    for status in statuses {
        if status.state != McpServerState::Ready {
            continue;
        }
        let names = full_names(&status.name, &status.tools);
        let mut skipped = status.tools.len() - names.len();
        for (name, tool) in names {
            let size = name.len() + tool.description.len() + tool.input_schema.to_string().len();
            if definitions.len() >= MAX_TOOLS || bytes + size > MAX_DEFINITION_BYTES {
                skipped += 1;
                continue;
            }
            bytes += size;
            routes.insert(name.clone(), (status.name.clone(), tool.name.clone()));
            definitions.push(ExternalToolDef {
                name,
                description: tool.description.clone(),
                input_schema: tool.input_schema.clone(),
            });
        }
        if skipped > 0 {
            left_out.insert(status.name.clone(), skipped);
        }
    }
    (definitions, routes, left_out)
}

/// Tools of one turn. The definitions stay as they are, also if a server restarts.
struct TurnTools {
    manager: McpManager,
    /// The servers stay up for the whole turn.
    _in_use: McpInUse,
    root: PathBuf,
    definitions: Vec<ExternalToolDef>,
    routes: Routes,
    on_created_pull: Option<(String, String, CreatedPullCallback)>,
}

impl ExternalTools for TurnTools {
    fn definitions(&self) -> &[ExternalToolDef] {
        &self.definitions
    }

    fn call<'a>(
        &'a self,
        name: &'a str,
        input: Value,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = ExternalToolOutput> + Send + 'a>> {
        Box::pin(async move {
            let Some((server, tool)) = self.routes.get(name) else {
                return ExternalToolOutput::error(format!("unknown tool '{name}'"));
            };
            let result: Result<_, McpError> = self
                .manager
                .call(&self.root, server, tool, input, &cancel)
                .await;
            match result {
                Ok(result) => {
                    if !result.is_error
                        && server == "github"
                        && let Some((owner, repo, cb)) = &self.on_created_pull
                        && let Ok(val) = serde_json::from_str::<Value>(&result.text)
                        && let Some(key) = crate::engine::pull_requests::extract_created_pull(
                            name,
                            &val,
                            (owner, repo),
                        )
                    {
                        cb(key);
                    }
                    ExternalToolOutput {
                        content: result.text,
                        is_error: result.is_error,
                        image: None,
                    }
                }
                Err(err) => ExternalToolOutput::error(redact_secrets(&err.to_string())),
            }
        })
    }
}

pub(crate) fn sanitize_pull_text(raw: &str) -> String {
    let redacted = redact_secrets(raw);
    let cleaned: String = redacted
        .chars()
        .map(|ch| {
            if ch.is_control() || ch == '\r' || ch == '\n' {
                ' '
            } else {
                ch
            }
        })
        .collect();
    let mut collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() > MAX_PULL_TEXT_LEN {
        collapsed = collapsed.chars().take(MAX_PULL_TEXT_LEN).collect();
    }
    collapsed
}

fn repo_full_name(obj: &Value, side: &str) -> Option<(String, String)> {
    let repo = obj.pointer(&format!("/{side}/repo"))?;
    if let Some(full) = repo.get("full_name").and_then(Value::as_str)
        && let Some((owner, name)) = full.split_once('/')
    {
        return Some((owner.to_string(), name.to_string()));
    }
    let owner = repo.pointer("/owner/login").and_then(Value::as_str)?;
    let name = repo.get("name").and_then(Value::as_str)?;
    Some((owner.to_string(), name.to_string()))
}

fn parse_pull_state(val: &Value) -> PullState {
    if val.get("merged").and_then(Value::as_bool) == Some(true)
        || val.get("merged_at").is_some_and(|v| !v.is_null())
    {
        return PullState::Merged;
    }
    if val.get("draft").and_then(Value::as_bool) == Some(true) {
        return PullState::Draft;
    }
    match val
        .get("state")
        .and_then(Value::as_str)
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("merged") => PullState::Merged,
        Some("closed") => PullState::Closed,
        _ => PullState::Open,
    }
}

fn parse_checks_state(val: &Value) -> PullChecksState {
    if let Some(state) = val.get("state").and_then(Value::as_str) {
        return match state.to_ascii_lowercase().as_str() {
            "success" | "passed" => PullChecksState::Passed,
            "failure" | "error" | "failed" => PullChecksState::Failed,
            "pending" | "in_progress" | "queued" => PullChecksState::Pending,
            _ => PullChecksState::Unavailable,
        };
    }
    if let Some(runs) = val.get("check_runs").and_then(Value::as_array) {
        if runs.is_empty() {
            return PullChecksState::Unavailable;
        }
        let mut any_pending = false;
        let mut any_failed = false;
        let mut any_passed = false;
        for run in runs {
            let status = run
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_ascii_lowercase();
            if status != "completed" {
                any_pending = true;
                continue;
            }
            match run
                .get("conclusion")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_ascii_lowercase()
                .as_str()
            {
                "success" | "neutral" | "skipped" => any_passed = true,
                "failure" | "cancelled" | "timed_out" | "action_required" => any_failed = true,
                _ => any_pending = true,
            }
        }
        return if any_failed {
            PullChecksState::Failed
        } else if any_pending {
            PullChecksState::Pending
        } else if any_passed {
            PullChecksState::Passed
        } else {
            PullChecksState::Unavailable
        };
    }
    PullChecksState::Unavailable
}

fn parse_pull_metadata(
    val: &Value,
    checks: PullChecksState,
    checked_at_unix: i64,
) -> Option<PullMetadata> {
    let title = sanitize_pull_text(val.get("title").and_then(Value::as_str)?);
    let head_branch = val
        .pointer("/head/ref")
        .and_then(Value::as_str)
        .map(sanitize_pull_text)
        .unwrap_or_default();
    let base_branch = val
        .pointer("/base/ref")
        .and_then(Value::as_str)
        .map(sanitize_pull_text)
        .unwrap_or_default();
    Some(PullMetadata {
        title,
        head_branch,
        base_branch,
        state: parse_pull_state(val),
        checks,
        checked_at_unix,
        stale: false,
    })
}

fn parse_pull_suggestions(
    val: &Value,
    origin: (&str, &str),
    active_branch: &str,
) -> Vec<PullSuggestion> {
    let Some(items) = val.as_array() else {
        return Vec::new();
    };
    let (orig_owner, orig_repo) = origin;
    let mut out = Vec::new();
    for item in items {
        let Some(number) = item
            .get("number")
            .and_then(Value::as_u64)
            .filter(|n| *n >= 1)
        else {
            continue;
        };
        let Some(head_ref) = item.pointer("/head/ref").and_then(Value::as_str) else {
            continue;
        };
        if head_ref != active_branch {
            continue;
        }
        let Some((head_owner, head_repo)) = repo_full_name(item, "head") else {
            continue;
        };
        let Some((base_owner, base_repo)) = repo_full_name(item, "base") else {
            continue;
        };
        if !head_owner.eq_ignore_ascii_case(orig_owner)
            || !head_repo.eq_ignore_ascii_case(orig_repo)
            || !base_owner.eq_ignore_ascii_case(orig_owner)
            || !base_repo.eq_ignore_ascii_case(orig_repo)
        {
            continue;
        }
        let Some(key) = (PullKey {
            owner: orig_owner.to_string(),
            repo: orig_repo.to_string(),
            number,
        })
        .validated() else {
            continue;
        };
        let title = item
            .get("title")
            .and_then(Value::as_str)
            .map(sanitize_pull_text)
            .unwrap_or_default();
        let base_branch = item
            .pointer("/base/ref")
            .and_then(Value::as_str)
            .map(sanitize_pull_text)
            .unwrap_or_default();
        out.push(PullSuggestion {
            key,
            title,
            head_branch: sanitize_pull_text(head_ref),
            base_branch,
            state: parse_pull_state(item),
        });
        if out.len() >= MAX_PULL_SUGGESTIONS {
            break;
        }
    }
    out
}

fn classify_lookup_error(raw: &str) -> PullLookupOutcome {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("429") || lower.contains("rate limit") || lower.contains("too many requests")
    {
        let retry_after_secs = lower.split("retry-after:").nth(1).and_then(|rest| {
            rest.trim()
                .split(|c: char| !c.is_ascii_digit())
                .next()
                .and_then(|d| d.parse::<u64>().ok())
        });
        return PullLookupOutcome::RateLimited { retry_after_secs };
    }
    if lower.contains("401")
        || lower.contains("unauthorized")
        || lower.contains("not stored")
        || lower.contains("bad credentials")
        || lower.contains("is not set")
    {
        return PullLookupOutcome::Unauthenticated;
    }
    if lower.contains("403")
        || lower.contains("404")
        || lower.contains("not found")
        || lower.contains("forbidden")
    {
        return PullLookupOutcome::Inaccessible;
    }
    PullLookupOutcome::Offline
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::EventStore;
    use zeal_llm::InMemorySecretStore;

    #[tokio::test]
    async fn reloaded_sandbox_limits_apply_to_servers() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let store = EventStore::open(&dir.path().join("zeal.db")).expect("store");
        let trust = WorkspaceTrust::evaluate(&store, &dir.path().to_string_lossy());
        let config = |max_processes: u32| {
            let raw = format!(
                "[sandbox]\nmax_processes = {max_processes}\n[mcp.servers.docs]\ncommand = [\"docs\"]\n"
            );
            ZealConfig::parse(Path::new("config.toml"), &raw).expect("config")
        };
        let catalog = || PluginCatalog::load(dir.path(), &BTreeMap::new(), &[]);
        let extensions = Extensions::new(
            &config(7),
            Arc::new(catalog()),
            &dir.path().join("state"),
            Arc::new(InMemorySecretStore::default()),
            ManagerHooks::default(),
            Limits::default(),
        );
        let limit = || {
            let specs = extensions.specs(&trust);
            let spec = specs.iter().find(|spec| spec.name == "docs");
            spec.and_then(|spec| spec.sandbox_policy.as_ref())
                .and_then(|policy| policy.max_processes)
        };
        assert_eq!(limit(), Some(7));
        extensions.reload(&config(9), catalog());
        assert_eq!(limit(), Some(9));

        // A server gets the list too.
        let has_proxy = || {
            let specs = extensions.specs(&trust);
            let spec = specs.iter().find(|spec| spec.name == "docs");
            spec.and_then(|spec| spec.sandbox_policy.as_ref())
                .is_some_and(|policy| policy.proxy.is_some() || !policy.allow_network)
        };
        assert!(!has_proxy());
        let mut listed = config(9);
        listed.sandbox.network_allowlist = vec!["a.test".to_string()];
        extensions.reload(&listed, catalog());
        assert!(has_proxy());
    }
}
