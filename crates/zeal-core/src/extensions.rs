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
use zeal_plugins::{Override, PluginCatalog};
use zeal_protocol::{
    AutonomyMode, ExtensionScope, McpServerInfo, McpServerState, PluginInfo, WorkspaceTrustState,
    redact_secrets,
};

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
        self.manager
            .stop_where(root, |spec| spec.origin == Origin::Project)
            .await;
    }

    /// Stops the `stdio` servers of `root` and blocks new ones until the guard drops.
    pub async fn pause(&self, root: &Path) -> McpPause {
        self.manager.pause(root).await
    }

    /// Stops all servers.
    pub async fn shutdown(&self) {
        self.manager.shutdown().await;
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
                Ok(result) => ExternalToolOutput {
                    content: result.text,
                    is_error: result.is_error,
                    image: None,
                },
                Err(err) => ExternalToolOutput::error(redact_secrets(&err.to_string())),
            }
        })
    }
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
