//! Internal MCP Bridge dispatcher and native `spawn_agent` tool wiring.

use super::{CommandOutcome, CoreEngine, EngineShared, blocking};
use crate::CoreError;
use crate::bridge::{
    AgentCapability, BridgeDispatcher, DEFAULT_MAX_DELEGATION_DEPTH, InternalMcpBridge,
};
use crate::memory::NewMemory;
use crate::orchestrator::{DelegationRequest, Orchestrator};
use crate::trust::WorkspaceTrust;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use zeal_agents::{ExternalToolDef, ExternalToolOutput, ExternalToolSet, ExternalTools};
use zeal_protocol::{AutonomyMode, BackendKind, MemoryProvenance, MemoryScope};
use zeal_tools::lsp::LspManager;

/// Wires live Zeal subsystems (Orchestrator, SymbolIndexes, LspManager, Memory)
/// into the capability-scoped [`InternalMcpBridge`].
pub(super) struct CoreBridgeDispatcher {
    shared: EngineShared,
    orchestrator: Arc<Orchestrator>,
    bridge_url: Arc<tokio::sync::OnceCell<String>>,
    cancel: CancellationToken,
}

impl CoreBridgeDispatcher {
    pub(super) fn new(
        shared: EngineShared,
        orchestrator: Arc<Orchestrator>,
        bridge_url: Arc<tokio::sync::OnceCell<String>>,
        cancel: CancellationToken,
    ) -> Self {
        Self {
            shared,
            orchestrator,
            bridge_url,
            cancel,
        }
    }
}

impl BridgeDispatcher for CoreBridgeDispatcher {
    fn call_tool<'a>(
        &'a self,
        cap: &'a AgentCapability,
        tool_name: &'a str,
        args: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send + 'a>> {
        let cap = cap.clone();
        let tool = tool_name.to_string();
        Box::pin(async move {
            match tool.as_str() {
                "zeal_spawn_agent" => {
                    let prompt = args
                        .get("prompt")
                        .and_then(Value::as_str)
                        .ok_or_else(|| "missing required string argument 'prompt'".to_string())?
                        .to_string();
                    let backend_str = args
                        .get("backend")
                        .and_then(Value::as_str)
                        .ok_or_else(|| "missing required string argument 'backend'".to_string())?;
                    let backend = parse_backend(backend_str)?;
                    let model = args
                        .get("model")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    let acp_agent = args
                        .get("acp_agent")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    let read_only = args
                        .get("read_only")
                        .and_then(Value::as_bool)
                        .unwrap_or(true);
                    let url = self.bridge_url.get().cloned();
                    let res = self
                        .orchestrator
                        .spawn_child(
                            DelegationRequest {
                                parent_session_id: cap.session_id.clone(),
                                parent_agent_id: Some(cap.agent_id.clone()),
                                prompt,
                                backend,
                                model,
                                acp_agent,
                                read_only,
                            },
                            &cap,
                            url,
                            &self.cancel,
                        )
                        .await
                        .map_err(|err| err.to_string())?;
                    Ok(json!({
                        "agent_id": res.agent_id,
                        "summary": res.summary,
                        "worktree_id": res.worktree_id,
                        "branch": res.branch,
                        "diff_stat": res.diff_stat,
                    }))
                }
                "zeal_message_agent" => {
                    let agent_id = args
                        .get("agent_id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim();
                    let message = args
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim();
                    if agent_id.is_empty() || message.is_empty() {
                        return Err("agent_id and message are required".to_string());
                    }
                    Err(format!(
                        "direct follow-up messaging to child '{agent_id}' is not supported while stateless; spawn a child with the follow-up prompt"
                    ))
                }
                "zeal_repo_map" => {
                    let max_chars = args
                        .get("max_chars")
                        .and_then(Value::as_u64)
                        .map_or(6000, |v| usize::try_from(v).unwrap_or(6000));
                    let root = cap
                        .worktree_path
                        .as_deref()
                        .unwrap_or(cap.workspace_root.as_path());
                    let map = self.shared.symbols.repo_map(root, &[], max_chars).await;
                    Ok(json!({ "repo_map": map.unwrap_or_default() }))
                }
                "zeal_lsp_diagnostics" => {
                    let Some(lsp) = self.shared.lsp.as_ref() else {
                        return Ok(json!({ "diagnostics": [] }));
                    };
                    let root = cap
                        .worktree_path
                        .as_deref()
                        .unwrap_or(cap.workspace_root.as_path());
                    let report =
                        lsp_diagnostics_json(lsp, root, args.get("path").and_then(Value::as_str))
                            .await;
                    Ok(report)
                }
                "zeal_memory_search" => {
                    let query = args
                        .get("query")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    let limit = args
                        .get("limit")
                        .and_then(Value::as_u64)
                        .map_or(10, |v| usize::try_from(v).unwrap_or(10))
                        .min(50);
                    let store = Arc::clone(&self.shared.store);
                    let root = cap.workspace_root.to_string_lossy().into_owned();
                    let entries =
                        blocking(move || store.find_memories(&root, query.as_deref(), limit))
                            .await
                            .map_err(|err| err.to_string())?;
                    Ok(json!({ "memories": entries }))
                }
                "zeal_memory_save" => {
                    // Defense-in-depth: strictly enforce workspace-only scope and external taint provenance.
                    if let Some(scope) = args.get("scope").and_then(Value::as_str)
                        && !scope.eq_ignore_ascii_case("workspace")
                    {
                        return Err(
                            "zeal_memory_save over Internal MCP Bridge only permits 'workspace' scope"
                                .to_string(),
                        );
                    }
                    let content = args
                        .get("content")
                        .and_then(Value::as_str)
                        .ok_or_else(|| "missing required string argument 'content'".to_string())?
                        .to_string();
                    let store = Arc::clone(&self.shared.store);
                    let root = cap.workspace_root.to_string_lossy().into_owned();
                    let sid = cap.session_id.clone();
                    let saved = blocking(move || {
                        store.save_memory(&NewMemory {
                            scope: MemoryScope::Workspace,
                            workspace_root: &root,
                            content: &content,
                            provenance: MemoryProvenance::ExternalTainted,
                            approved_by_user: false,
                            source_session_id: Some(&sid),
                        })
                    })
                    .await
                    .map_err(|err| err.to_string())?;
                    Ok(json!({ "memory": saved }))
                }
                other => Err(format!("unknown internal bridge tool '{other}'")),
            }
        })
    }

    fn extra_tools(&self, _cap: &AgentCapability) -> Vec<Value> {
        Vec::new()
    }
}

async fn lsp_diagnostics_json(lsp: &LspManager, root: &Path, maybe_path: Option<&str>) -> Value {
    if let Some(rel) = maybe_path {
        let target = root.join(rel);
        let report = lsp
            .after_edit(root, &target, Duration::from_millis(250))
            .await;
        let rendered = report.map(|r| r.render(root)).unwrap_or_default();
        return json!({ "path": rel, "diagnostics": rendered });
    }
    let reports = lsp
        .unreported_errors(root, Duration::from_millis(250))
        .await;
    let rendered: Vec<String> = reports.into_iter().map(|r| r.render(root)).collect();
    json!({ "diagnostics": rendered })
}

fn parse_backend(raw: &str) -> Result<BackendKind, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "native" => Ok(BackendKind::Native),
        "claude" => Ok(BackendKind::Claude),
        "codex" => Ok(BackendKind::Codex),
        "acp" => Ok(BackendKind::Acp),
        "echo" => Ok(BackendKind::Echo),
        other => Err(format!("unknown backend '{other}'")),
    }
}

/// Composes optional MCP tools with Zeal's native `spawn_agent` tool so the
/// native agent can delegate to any registered backend through [`Orchestrator`].
pub(super) struct SpawnAgentToolSet {
    defs: Vec<ExternalToolDef>,
    inner: Option<ExternalToolSet>,
    orchestrator: Arc<Orchestrator>,
    parent_cap: AgentCapability,
    bridge_url: Option<String>,
}

impl SpawnAgentToolSet {
    pub(super) fn wrap(
        inner: Option<ExternalToolSet>,
        orchestrator: Arc<Orchestrator>,
        parent_cap: AgentCapability,
        bridge_url: Option<String>,
    ) -> ExternalToolSet {
        let mut defs = inner
            .as_ref()
            .map(|t| t.definitions().to_vec())
            .unwrap_or_default();
        defs.push(ExternalToolDef {
            name: "spawn_agent".to_string(),
            description: "Delegate a subtask to a child subagent on any backend (read-only shares workspace; writing creates an isolated worktree).".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "prompt": { "type": "string" },
                    "backend": { "type": "string", "enum": ["native", "claude", "codex", "acp", "echo"] },
                    "model": { "type": "string" },
                    "acp_agent": { "type": "string" },
                    "read_only": { "type": "boolean" }
                },
                "required": ["prompt", "backend"]
            }),
        });
        ExternalToolSet::new(Arc::new(Self {
            defs,
            inner,
            orchestrator,
            parent_cap,
            bridge_url,
        }))
    }
}

impl ExternalTools for SpawnAgentToolSet {
    fn definitions(&self) -> &[ExternalToolDef] {
        &self.defs
    }

    fn call<'a>(
        &'a self,
        name: &'a str,
        input: Value,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = ExternalToolOutput> + Send + 'a>> {
        if name != "spawn_agent" {
            if let Some(ref inner) = self.inner {
                return inner.call(name, input, cancel);
            }
            return Box::pin(async move {
                ExternalToolOutput {
                    content: "unknown tool".to_string(),
                    is_error: true,
                }
            });
        }
        Box::pin(async move {
            let Some(prompt) = input.get("prompt").and_then(Value::as_str) else {
                return ExternalToolOutput {
                    content: "missing required string argument 'prompt'".to_string(),
                    is_error: true,
                };
            };
            let Some(backend_str) = input.get("backend").and_then(Value::as_str) else {
                return ExternalToolOutput {
                    content: "missing required string argument 'backend'".to_string(),
                    is_error: true,
                };
            };
            let backend = match parse_backend(backend_str) {
                Ok(b) => b,
                Err(err) => {
                    return ExternalToolOutput {
                        content: err,
                        is_error: true,
                    };
                }
            };
            let read_only = input
                .get("read_only")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let req = DelegationRequest {
                parent_session_id: self.parent_cap.session_id.clone(),
                parent_agent_id: Some(self.parent_cap.agent_id.clone()),
                prompt: prompt.to_string(),
                backend,
                model: input
                    .get("model")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                acp_agent: input
                    .get("acp_agent")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                read_only,
            };
            match self
                .orchestrator
                .spawn_child(req, &self.parent_cap, self.bridge_url.clone(), &cancel)
                .await
            {
                Ok(res) => {
                    let payload = json!({
                        "agent_id": res.agent_id,
                        "summary": res.summary,
                        "worktree_id": res.worktree_id,
                        "branch": res.branch,
                        "diff_stat": res.diff_stat,
                    });
                    ExternalToolOutput {
                        content: serde_json::to_string_pretty(&payload)
                            .unwrap_or_else(|_| payload.to_string()),
                        is_error: false,
                    }
                }
                Err(err) => ExternalToolOutput {
                    content: err.to_string(),
                    is_error: true,
                },
            }
        })
    }
}

impl CoreEngine {
    /// Lazily starts the loopback Internal MCP Bridge and returns its URL.
    pub async fn ensure_bridge(&self) -> Result<String, CoreError> {
        let mut guard = self.bridge.lock().await;
        if let Some(ref bridge) = *guard {
            return Ok(bridge.endpoint_url().to_string());
        }
        let cancel = self.bridge_cancel.child_token();
        let dispatcher = Arc::new(CoreBridgeDispatcher::new(
            self.shared(),
            Arc::clone(&self.orchestrator),
            Arc::clone(&self.bridge_url),
            cancel.clone(),
        ));
        let bridge =
            InternalMcpBridge::start(Arc::clone(&self.capabilities), dispatcher, cancel).await?;
        let url = bridge.endpoint_url().to_string();
        let _ = self.bridge_url.set(url.clone());
        *guard = Some(bridge);
        Ok(url)
    }

    pub(super) async fn handle_spawn_agent(
        &self,
        session_id: String,
        prompt: String,
        backend: BackendKind,
        model: Option<String>,
        acp_agent: Option<String>,
        read_only: bool,
    ) -> Result<CommandOutcome, CoreError> {
        let store = Arc::clone(&self.store);
        let sid = session_id.clone();
        let (session, trust) = blocking(move || {
            let s = store.get_session(&sid)?;
            let t = WorkspaceTrust::evaluate(&store, &s.workspace_root);
            Ok((s, t))
        })
        .await?;
        let effective_mode = trust.policy.overlay.clamp(session.autonomy_mode);
        let enabled_plugins: HashSet<String> = self
            .extensions
            .as_ref()
            .map(|e| e.plugin_ids().into_iter().map(str::to_string).collect())
            .unwrap_or_default();
        let parent_cap = AgentCapability {
            agent_id: format!("root-{session_id}"),
            session_id: session_id.clone(),
            workspace_root: Path::new(&session.workspace_root).to_path_buf(),
            worktree_path: None,
            autonomy_mode: effective_mode,
            depth: 0,
            max_depth: DEFAULT_MAX_DELEGATION_DEPTH,
            enabled_plugins,
        };
        let bridge_url = self.ensure_bridge().await.ok();
        let orchestrator = Arc::clone(&self.orchestrator);
        let parent_cancel = {
            let turns = self.session_turns.lock().await;
            turns
                .get(&session_id)
                .and_then(|s| s.active_cancel.clone())
                .unwrap_or_else(|| self.bridge_cancel.child_token())
        };
        let reply_sid = parent_cap.session_id.clone();
        tokio::spawn(async move {
            let _ = orchestrator
                .spawn_child(
                    DelegationRequest {
                        parent_session_id: session_id,
                        parent_agent_id: Some(parent_cap.agent_id.clone()),
                        prompt,
                        backend,
                        model,
                        acp_agent,
                        read_only,
                    },
                    &parent_cap,
                    bridge_url,
                    &parent_cancel,
                )
                .await;
        });
        Ok(CommandOutcome::Accepted {
            session_id: Some(reply_sid),
        })
    }
}

/// Builds a root [`AgentCapability`] for a turn running under `autonomy_mode`.
pub(super) fn root_capability_for_turn(
    session_id: &str,
    workspace_root: &Path,
    autonomy_mode: AutonomyMode,
    enabled_plugins: HashSet<String>,
) -> AgentCapability {
    AgentCapability {
        agent_id: format!("root-{session_id}"),
        session_id: session_id.to_string(),
        workspace_root: workspace_root.to_path_buf(),
        worktree_path: None,
        autonomy_mode,
        depth: 0,
        max_depth: DEFAULT_MAX_DELEGATION_DEPTH,
        enabled_plugins,
    }
}
