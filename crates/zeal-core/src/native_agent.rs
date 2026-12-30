//! Native Rust agent backend driving direct LLM SSE providers (`zeal-llm`),
//! native file/search/shell tools (`zeal-tools`), and `SKILL.md` progressive disclosure.

use crate::activity;
use crate::code_intel::{SymbolIndexes, is_excluded};
use crate::config::{
    ContextConfig, LiveConfig, LlmConfig, MemoryConfig, RepoMapConfig, ZealConfig,
};
use crate::context::{self, Budget, Conversation, FRAME_RULES, Trust, frame};
use crate::instructions::{DisabledSkills, ProjectContext, SkillSources};
use crate::memory::NewMemory;
use crate::permissions::{is_mcp_tool, redact_secrets};
use crate::pins;
use crate::store::EventStore;
use futures_util::future::join_all;
use serde::Deserialize;
use serde_json::{Value, json};
use std::future::Future;
use std::path::Path;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use zeal_agents::{
    AgentBackend, AgentError, BackendEvent, BackendPermissionQuery, BackendPermissionReply,
    BackendTurnRequest, ChildPidCallback, ExternalToolSet, PermissionCallback, SideQuestion,
    SideReply, ToolImage, ToolResultCallback,
};
use zeal_llm::{
    AnthropicProvider, ContentBlock, GeminiProvider, LlmError, LlmMessage, LlmProvider, LlmRequest,
    LlmStreamEvent, MessageRole, OpenAiProvider, SecretStore, ToolDefinition,
    parse_provider_and_model,
};
use zeal_protocol::{
    ActivityKind, BackendKind, EventEnvelope, LlmProviderKind, MemoryEntry, MemoryProvenance,
    MemoryScope, ServerEvent,
};
use zeal_tools::search::{list_files_excluding, search_files_excluding};
use zeal_tools::symbols::Symbol;
use zeal_tools::{
    AstOutlineArgs, EditFileArgs, ListFilesArgs, ReadFileArgs, RunShellArgs, SearchFilesArgs,
    SymbolSearchArgs, WriteFileArgs, ast_outline, edit_file, read_file, run_shell_sandboxed,
    write_file,
};

/// Most symbols in the result of `ast_outline`.
const MAX_OUTLINE_SYMBOLS: usize = 300;
const COMPACTION_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_MEMORY_SEARCH_RESULTS: usize = 20;

#[derive(Deserialize)]
struct SaveMemoryArgs {
    scope: MemoryScope,
    content: String,
}

#[derive(Deserialize)]
struct SearchMemoryArgs {
    query: String,
}

#[derive(Debug)]
enum CompactError {
    Cancelled,
    Nothing,
    Failed(String),
}

struct CompactedOutput {
    summary: String,
    through_seq: u64,
    tokens_before: u64,
    tokens_after: u64,
}

/// Renders symbols as the redacted result of a tool, with `note` on the last line.
fn render_symbols(symbols: &[Symbol], note: Option<String>) -> (String, bool) {
    match serde_json::to_string_pretty(symbols) {
        Ok(json) => {
            let note = note.map(|note| format!("\n[{note}]")).unwrap_or_default();
            (format!("{}{note}", redact_secrets(&json)), false)
        }
        Err(err) => (redact_secrets(&err.to_string()), true),
    }
}

/// Skill directories of the enabled plugins, with the plugin ID. A reload replaces them.
pub(crate) type PluginSkillDirs = Arc<RwLock<Vec<(String, PathBuf)>>>;

/// Native Rust agent backend implementing [`AgentBackend`] over `zeal-llm` and `zeal-tools`.
pub struct NativeAgentBackend {
    store: Arc<EventStore>,
    config: LiveConfig,
    symbol_indexes: Arc<SymbolIndexes>,
    config_dir: PathBuf,
    secrets: Option<Arc<dyn SecretStore>>,
    provider_override: Option<Arc<dyn LlmProvider>>,
    /// Skill directories of enabled plugins, with the plugin ID.
    plugin_skills: PluginSkillDirs,
}

impl NativeAgentBackend {
    /// Creates a production [`NativeAgentBackend`] resolving API keys from `secrets`.
    #[must_use]
    pub fn new(
        store: Arc<EventStore>,
        config: LlmConfig,
        config_dir: PathBuf,
        secrets: Arc<dyn SecretStore>,
    ) -> Self {
        Self {
            store,
            config: LiveConfig::new(ZealConfig {
                llm: config,
                ..ZealConfig::default()
            }),
            symbol_indexes: Arc::new(SymbolIndexes::default()),
            config_dir,
            secrets: Some(secrets),
            provider_override: None,
            plugin_skills: PluginSkillDirs::default(),
        }
    }

    /// Creates a [`NativeAgentBackend`] backed by an explicit [`LlmProvider`]
    /// (used for deterministic scripted tests).
    #[must_use]
    pub fn with_provider_override(
        store: Arc<EventStore>,
        config: LlmConfig,
        config_dir: PathBuf,
        provider: Arc<dyn LlmProvider>,
    ) -> Self {
        Self {
            store,
            config: LiveConfig::new(ZealConfig {
                llm: config,
                ..ZealConfig::default()
            }),
            symbol_indexes: Arc::new(SymbolIndexes::default()),
            config_dir,
            secrets: None,
            provider_override: Some(provider),
            plugin_skills: PluginSkillDirs::default(),
        }
    }

    /// Configures repository map injection for this backend.
    #[must_use]
    pub fn with_repo_map(self, config: RepoMapConfig) -> Self {
        self.config.update(|live| live.repo_map = config);
        self
    }

    /// Configures context budgeting/compaction and scoped memory settings for this backend.
    #[must_use]
    pub fn with_context(self, context: ContextConfig, memory: MemoryConfig) -> Self {
        self.config.update(|live| {
            live.context = context;
            live.memory = memory;
        });
        self
    }

    /// Adds the skill directories of enabled plugins, with the plugin ID.
    #[must_use]
    pub fn with_plugin_skills(mut self, dirs: Vec<(String, PathBuf)>) -> Self {
        self.plugin_skills = Arc::new(RwLock::new(dirs));
        self
    }

    /// Makes the next turn use the current state of `config` and `plugin_skills`.
    #[must_use]
    pub(crate) fn with_live_config(
        mut self,
        config: LiveConfig,
        plugin_skills: PluginSkillDirs,
    ) -> Self {
        self.config = config;
        self.plugin_skills = plugin_skills;
        self
    }

    /// Shares a workspace symbol index cache with the core engine.
    #[must_use]
    pub(crate) fn with_symbol_indexes(mut self, symbol_indexes: Arc<SymbolIndexes>) -> Self {
        self.symbol_indexes = symbol_indexes;
        self
    }

    fn resolve_provider(
        &self,
        config: &LlmConfig,
        model_spec: Option<&str>,
    ) -> Result<(Arc<dyn LlmProvider>, LlmProviderKind, String), AgentError> {
        let raw_model = model_spec
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(config.default_model.as_str());
        let (kind, model) = parse_provider_and_model(raw_model);

        if let Some(ref ov) = self.provider_override {
            return Ok((Arc::clone(ov), kind, model));
        }

        let Some(ref secrets) = self.secrets else {
            return Err(AgentError::Unavailable(
                "no secret store configured for NativeAgentBackend".to_string(),
            ));
        };

        let api_key = secrets
            .get_api_key(kind)
            .map_err(|err| AgentError::Unavailable(err.to_string()))?
            .ok_or_else(|| {
                AgentError::Unavailable(format!(
                    "missing API key for '{}' (set env var or run `zeal auth set-key {}`)",
                    kind.as_str(),
                    kind.as_str()
                ))
            })?;

        let provider: Arc<dyn LlmProvider> = match kind {
            LlmProviderKind::Anthropic => Arc::new(AnthropicProvider::new(
                api_key,
                config.anthropic_base_url.clone(),
            )),
            LlmProviderKind::OpenAi => {
                Arc::new(OpenAiProvider::new(api_key, config.openai_base_url.clone()))
            }
            LlmProviderKind::Gemini => {
                Arc::new(GeminiProvider::new(api_key, config.gemini_base_url.clone()))
            }
        };
        Ok((provider, kind, model))
    }
}

struct CancelOnDrop(CancellationToken);
impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

impl AgentBackend for NativeAgentBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Native
    }

    fn answer<'a>(
        &'a self,
        question: SideQuestion,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<SideReply, AgentError>> + Send + 'a>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(AgentError::Cancelled);
            }
            let (provider, _provider_kind, model) =
                self.resolve_provider(&self.config.current().llm, question.model.as_deref())?;
            let store = Arc::clone(&self.store);
            let sid = question.session_id.clone();
            let events = tokio::task::spawn_blocking(move || store.events_since(&sid, 0))
                .await
                .map_err(|err| AgentError::Protocol(format!("failed to load history: {err}")))?
                .map_err(|err| AgentError::Protocol(format!("failed to load history: {err}")))?;
            if cancel.is_cancelled() {
                return Err(AgentError::Cancelled);
            }
            crate::side_chat::answer(provider, &model, &events, &question, cancel).await
        })
    }

    fn compact<'a>(
        &'a self,
        req: BackendTurnRequest,
        event_tx: mpsc::Sender<BackendEvent>,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(AgentError::Cancelled);
            }
            let config = self.config.current();
            let (provider, provider_kind, model) =
                self.resolve_provider(&config.llm, req.model.as_deref())?;
            let budget = Budget::new(
                &config.context,
                provider_kind,
                &model,
                config.llm.max_tokens,
            );

            let store = Arc::clone(&self.store);
            let sid = req.session_id.clone();
            let events = tokio::task::spawn_blocking(move || store.events_since(&sid, 0))
                .await
                .map_err(|err| AgentError::Protocol(format!("failed to load history: {err}")))?
                .map_err(|err| AgentError::Protocol(format!("failed to load history: {err}")))?;
            if cancel.is_cancelled() {
                return Err(AgentError::Cancelled);
            }

            let before_conv = context::build_conversation(&events, req.turn_seq, "");
            let tokens_before = context::estimate_messages(&before_conv.messages);

            match compact_history(
                &provider,
                &model,
                &req.session_id,
                &events,
                req.turn_seq,
                config.context.keep_recent_turns,
                budget,
                tokens_before,
                0,
                &[],
                "",
                false,
                &event_tx,
                &cancel,
            )
            .await
            {
                Ok(_) => Ok(()),
                Err(CompactError::Cancelled) => Err(AgentError::Cancelled),
                Err(CompactError::Nothing) => {
                    let _ = event_tx
                        .send(BackendEvent::ContextCompactionFailed {
                            reason: "nothing to compact".to_string(),
                        })
                        .await;
                    Ok(())
                }
                Err(CompactError::Failed(reason)) => {
                    let _ = event_tx
                        .send(BackendEvent::ContextCompactionFailed {
                            reason: redact_secrets(&reason),
                        })
                        .await;
                    Ok(())
                }
            }
        })
    }

    fn run_turn<'a>(
        &'a self,
        req: BackendTurnRequest,
        event_tx: mpsc::Sender<BackendEvent>,
        on_permission: PermissionCallback,
        on_spawn: Option<ChildPidCallback>,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>> {
        Box::pin(async move {
            let config = self.config.current();
            let (provider, provider_kind, model) =
                self.resolve_provider(&config.llm, req.model.as_deref())?;
            let budget = Budget::new(
                &config.context,
                provider_kind,
                &model,
                config.llm.max_tokens,
            );

            let plugin_dirs = self
                .plugin_skills
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            let store = Arc::clone(&self.store);
            let session_id = req.session_id.clone();
            let turn_root = req.workspace_root.clone();
            let disabled = tokio::task::spawn_blocking(move || {
                // A turn in a worktree follows the switches of the main folder.
                let root = match store.get_session(&session_id) {
                    Ok(session) => session.workspace_root,
                    Err(crate::CoreError::SessionNotFound(_)) => {
                        turn_root.to_string_lossy().into_owned()
                    }
                    Err(err) => return Err(err),
                };
                DisabledSkills::load(&store, &root)
            })
            .await
            .map_err(|err| AgentError::Protocol(format!("failed to load skills: {err}")))?
            .map_err(|err| AgentError::Protocol(format!("failed to load skills: {err}")))?;
            let project_ctx = ProjectContext::discover_with(&SkillSources {
                workspace_root: &req.workspace_root,
                config_dir: &self.config_dir,
                plugin_dirs: &plugin_dirs,
                project_allowed: req.project_config_trusted,
                disabled: &disabled,
            })
            .unwrap_or_default();
            let mut system_prompt = project_ctx.render_system_prompt(&req.workspace_root);
            if config.repo_map.enabled {
                let map = self.symbol_indexes.repo_map(
                    &req.workspace_root,
                    &req.protected_globs,
                    config.repo_map.max_chars,
                );
                let map = tokio::select! {
                    biased;
                    () = cancel.cancelled() => return Err(AgentError::Cancelled),
                    map = map => map,
                };
                if let Some(map_section) = map {
                    system_prompt.push_str("\n\n");
                    system_prompt.push_str(&map_section);
                }
            }

            let store = Arc::clone(&self.store);
            let sid = req.session_id.clone();
            let ws_root = req.workspace_root.clone();
            let protected_globs = req.protected_globs.clone();
            let prompt_for_mem = req.prompt.clone();
            let mem_enabled = config.memory.enabled;
            let mem_max_chars = config.memory.max_inject_chars;
            let (mut events, pins_block, injected_memories, mut tainted) =
                tokio::task::spawn_blocking(move || {
                    let events = store.events_since(&sid, 0)?;
                    let session_pins = store.pins(&sid)?;
                    let pins_block = pins::render_pins(&ws_root, &session_pins, &protected_globs);
                    let tainted = context::history_is_tainted(&events, &ws_root);
                    let ws_str = ws_root.to_string_lossy();
                    let memories = if mem_enabled && mem_max_chars > 0 {
                        match store.memories_for_prompt(&ws_str, &prompt_for_mem, mem_max_chars) {
                            Ok(m) => m,
                            Err(err) => {
                                tracing::warn!(
                                    session_id = %sid,
                                    error = %err,
                                    "failed to load prompt memories; continuing without them"
                                );
                                Vec::new()
                            }
                        }
                    } else {
                        Vec::new()
                    };
                    Ok::<_, crate::CoreError>((events, pins_block, memories, tainted))
                })
                .await
                .map_err(|err| {
                    AgentError::Protocol(format!("failed to load session state: {err}"))
                })?
                .map_err(|err| {
                    AgentError::Protocol(format!("failed to load session state: {err}"))
                })?;

            let mut turn_context_blocks = Vec::new();
            if let Some(pins_block) = pins_block {
                turn_context_blocks.push(ContentBlock::Text { text: pins_block });
            }
            turn_context_blocks.extend(render_memories(&injected_memories));
            turn_context_blocks.extend(
                req.attachments
                    .iter()
                    .map(|text| ContentBlock::Text { text: text.clone() }),
            );

            let mut tools = native_tool_definitions_for(config.memory.enabled);
            for external in req.external_tools.iter().flat_map(|set| set.definitions()) {
                // A built-in tool keeps its name.
                if tools.iter().all(|tool| tool.name != external.name) {
                    tools.push(ToolDefinition {
                        name: external.name.clone(),
                        description: external.description.clone(),
                        input_schema: external.input_schema.clone(),
                    });
                }
            }

            let mut conversation = context::build_conversation(&events, req.turn_seq, &req.prompt);
            inject_turn_context(&mut conversation, &turn_context_blocks);

            let base_fixed_tokens = estimate_fixed_tokens(&system_prompt, &tools);
            let initial_tokens = base_fixed_tokens
                .saturating_add(context::estimate_messages(&conversation.messages));

            if req.allow_auto_compact
                && config.context.auto_compact
                && initial_tokens > budget.threshold
            {
                match compact_history(
                    &provider,
                    &model,
                    &req.session_id,
                    &events,
                    req.turn_seq,
                    config.context.keep_recent_turns,
                    budget,
                    initial_tokens,
                    base_fixed_tokens,
                    &turn_context_blocks,
                    &req.prompt,
                    true,
                    &event_tx,
                    &cancel,
                )
                .await
                {
                    Ok(compacted) => {
                        let next_seq = events.last().map_or(0, |e| e.seq).saturating_add(1);
                        events.push(EventEnvelope {
                            session_id: req.session_id.clone(),
                            seq: next_seq,
                            event: ServerEvent::ContextCompacted {
                                summary: compacted.summary,
                                through_seq: compacted.through_seq,
                                tokens_before: compacted.tokens_before,
                                tokens_after: compacted.tokens_after,
                                automatic: true,
                            },
                        });
                        conversation =
                            context::build_conversation(&events, req.turn_seq, &req.prompt);
                        inject_turn_context(&mut conversation, &turn_context_blocks);
                    }
                    Err(CompactError::Cancelled) => return Err(AgentError::Cancelled),
                    Err(CompactError::Nothing) => {}
                    Err(CompactError::Failed(reason)) => {
                        let _ = event_tx
                            .send(BackendEvent::ContextCompactionFailed {
                                reason: redact_secrets(&reason),
                            })
                            .await;
                    }
                }
            }

            if has_framed_blocks(&conversation.messages) {
                system_prompt.push_str("\n\n");
                system_prompt.push_str(FRAME_RULES);
            }
            let fixed_tokens = estimate_fixed_tokens(&system_prompt, &tools);

            let taint_emitted = std::sync::atomic::AtomicBool::new(false);
            let mut last_measured_input: Option<u64> = None;
            let mut tokens_added_since_measure: u64 = 0;

            let max_steps = config.llm.max_steps.max(1);
            for _step in 0..max_steps {
                if cancel.is_cancelled() {
                    return Err(AgentError::Cancelled);
                }

                let measured =
                    last_measured_input.map(|m| m.saturating_add(tokens_added_since_measure));
                context::fit(&mut conversation, fixed_tokens, measured, budget)
                    .map_err(|err| AgentError::Protocol(err.to_string()))?;

                let llm_req = LlmRequest {
                    model: model.clone(),
                    system: Some(system_prompt.clone()),
                    messages: conversation.messages.clone(),
                    tools: tools.clone(),
                    max_tokens: config.llm.max_tokens,
                    reasoning_effort: req.effort.clone(),
                    prompt_caching: config.llm.prompt_caching,
                };

                let (stream_tx, mut stream_rx) = mpsc::channel::<LlmStreamEvent>(128);
                let prov = Arc::clone(&provider);
                let cancel_llm = cancel.child_token();
                let _llm_cancel_guard = CancelOnDrop(cancel_llm.clone());
                let llm_task =
                    tokio::spawn(async move { prov.stream(llm_req, stream_tx, cancel_llm).await });

                let mut assistant_blocks: Vec<ContentBlock> = Vec::new();
                let mut text_buf = String::new();
                let mut thinking_buf = String::new();
                let mut thinking_sig = String::new();
                let mut tool_calls = Vec::new();

                while let Some(ev) = stream_rx.recv().await {
                    match ev {
                        LlmStreamEvent::ThinkingDelta(delta) => {
                            thinking_buf.push_str(&delta);
                            if event_tx
                                .send(BackendEvent::ThinkingDelta(delta))
                                .await
                                .is_err()
                            {
                                return Err(AgentError::Cancelled);
                            }
                        }
                        LlmStreamEvent::ThinkingSignature(sig) => {
                            thinking_sig.push_str(&sig);
                        }
                        LlmStreamEvent::TextDelta(delta) => {
                            text_buf.push_str(&delta);
                            if event_tx
                                .send(BackendEvent::TokenDelta(delta))
                                .await
                                .is_err()
                            {
                                return Err(AgentError::Cancelled);
                            }
                        }
                        LlmStreamEvent::ToolUseComplete {
                            id,
                            name,
                            input,
                            gemini,
                        } => {
                            tool_calls.push((id, name, input, gemini));
                        }
                        LlmStreamEvent::ModelReported(model) => {
                            if event_tx
                                .send(BackendEvent::ModelReported(model))
                                .await
                                .is_err()
                            {
                                return Err(AgentError::Cancelled);
                            }
                        }
                        LlmStreamEvent::Usage(u) => {
                            if let Some(input) = u.input_tokens {
                                last_measured_input = Some(input);
                                tokens_added_since_measure = 0;
                            }
                            let _ = event_tx
                                .send(BackendEvent::UsageUpdated {
                                    input_tokens: u.input_tokens,
                                    cached_tokens: u.cached_tokens,
                                    output_tokens: u.output_tokens,
                                    cost_micros: u.cost_micros,
                                    context_window_tokens: None,
                                })
                                .await;
                        }
                        LlmStreamEvent::RateLimited {
                            reset_at_unix,
                            message,
                        } => {
                            let _ = event_tx
                                .send(BackendEvent::RateLimitHit {
                                    reset_at_unix,
                                    message,
                                })
                                .await;
                        }
                        LlmStreamEvent::Done => {}
                    }
                }

                let llm_res = llm_task
                    .await
                    .map_err(|err| AgentError::Protocol(format!("LLM task panicked: {err}")))?;
                if let Err(err) = llm_res {
                    return Err(match err {
                        LlmError::Cancelled => AgentError::Cancelled,
                        other => AgentError::Protocol(other.to_string()),
                    });
                }

                if !thinking_buf.is_empty() || !thinking_sig.is_empty() {
                    let signature = if thinking_sig.is_empty() {
                        None
                    } else {
                        Some(thinking_sig)
                    };
                    assistant_blocks.push(ContentBlock::Thinking {
                        text: thinking_buf,
                        signature,
                    });
                }
                if !text_buf.is_empty() {
                    assistant_blocks.push(ContentBlock::Text { text: text_buf });
                }
                for (id, name, input, gemini) in &tool_calls {
                    assistant_blocks.push(ContentBlock::ToolUse {
                        id: id.clone(),
                        name: name.clone(),
                        input: input.clone(),
                        gemini: gemini.clone(),
                    });
                }
                if !assistant_blocks.is_empty() {
                    let msg = LlmMessage {
                        role: MessageRole::Assistant,
                        content: assistant_blocks,
                    };
                    tokens_added_since_measure = tokens_added_since_measure
                        .saturating_add(context::estimate_messages(std::slice::from_ref(&msg)));
                    conversation.messages.push(msg);
                }

                if tool_calls.is_empty() {
                    let _ = event_tx.send(BackendEvent::TurnCompleted).await;
                    return Ok(());
                }

                // Parallel execution when every tool call in the batch is read-only;
                // sequential execution whenever any mutating, memory-write, or shell tool is present.
                let all_read_only = tool_calls
                    .iter()
                    .all(|(_, name, _, _)| is_read_only_tool(name));
                let result_blocks = if all_read_only {
                    let futs = tool_calls.into_iter().map(|(id, name, input, _)| {
                        execute_single_tool(
                            id,
                            name,
                            input,
                            req.session_id.clone(),
                            req.workspace_root.clone(),
                            project_ctx.clone(),
                            &self.store,
                            config.memory.enabled,
                            tainted,
                            &taint_emitted,
                            &self.symbol_indexes,
                            &req.protected_globs,
                            req.external_tools.as_ref(),
                            &event_tx,
                            &on_permission,
                            &on_spawn,
                            &req.after_tool,
                            req.sandbox_policy.as_ref(),
                            &cancel,
                        )
                    });
                    let tool_results = join_all(futs).await;
                    let mut out = Vec::with_capacity(tool_results.len());
                    let mut images = Vec::new();
                    for res in tool_results {
                        let (block, image, call_tainted) = res?;
                        tainted |= call_tainted;
                        out.push(block);
                        images.extend(image);
                    }
                    out.append(&mut images);
                    out
                } else {
                    let mut out = Vec::with_capacity(tool_calls.len());
                    let mut images = Vec::new();
                    for (id, name, input, _) in tool_calls {
                        if cancel.is_cancelled() {
                            return Err(AgentError::Cancelled);
                        }
                        let (block, image, call_tainted) = execute_single_tool(
                            id,
                            name,
                            input,
                            req.session_id.clone(),
                            req.workspace_root.clone(),
                            project_ctx.clone(),
                            &self.store,
                            config.memory.enabled,
                            tainted,
                            &taint_emitted,
                            &self.symbol_indexes,
                            &req.protected_globs,
                            req.external_tools.as_ref(),
                            &event_tx,
                            &on_permission,
                            &on_spawn,
                            &req.after_tool,
                            req.sandbox_policy.as_ref(),
                            &cancel,
                        )
                        .await?;
                        tainted |= call_tainted;
                        out.push(block);
                        images.extend(image);
                    }
                    out.append(&mut images);
                    out
                };
                let result_msg = LlmMessage {
                    role: MessageRole::User,
                    content: result_blocks,
                };
                tokens_added_since_measure = tokens_added_since_measure.saturating_add(
                    context::estimate_messages(std::slice::from_ref(&result_msg)),
                );
                conversation.messages.push(result_msg);
            }

            Err(AgentError::Protocol(format!(
                "native agent exceeded max_steps ({max_steps}) without completing"
            )))
        })
    }
}

/// Runs one compaction and sends its event. Shared by `compact` and the start of a turn.
#[allow(clippy::too_many_arguments)]
async fn compact_history(
    provider: &Arc<dyn LlmProvider>,
    model: &str,
    session_id: &str,
    events: &[EventEnvelope],
    turn_seq: u64,
    keep_turns: usize,
    budget: Budget,
    tokens_before: u64,
    fixed_tokens: u64,
    turn_context_blocks: &[ContentBlock],
    prompt: &str,
    automatic: bool,
    event_tx: &mpsc::Sender<BackendEvent>,
    cancel: &CancellationToken,
) -> Result<CompactedOutput, CompactError> {
    if cancel.is_cancelled() {
        return Err(CompactError::Cancelled);
    }

    let max_kept_tokens = budget.threshold / 2;
    let max_transcript_bytes = context::max_transcript_bytes(budget);

    let Some(plan) = context::plan_compaction(
        events,
        turn_seq,
        keep_turns,
        max_kept_tokens,
        max_transcript_bytes,
    ) else {
        return Err(CompactError::Nothing);
    };

    let llm_req = context::summary_request(model, &plan);
    let (stream_tx, mut stream_rx) = mpsc::channel::<LlmStreamEvent>(64);
    let prov = Arc::clone(provider);
    let cancel_llm = cancel.child_token();
    let _llm_cancel_guard = CancelOnDrop(cancel_llm.clone());
    let llm_task = tokio::spawn(async move { prov.stream(llm_req, stream_tx, cancel_llm).await });

    let mut summary_text = String::new();
    let mut called_tool = false;
    let mut usage_reported = false;

    let stream_loop = async {
        loop {
            let maybe_ev = tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(CompactError::Cancelled),
                ev = stream_rx.recv() => ev,
            };
            let Some(ev) = maybe_ev else {
                break;
            };
            if cancel.is_cancelled() {
                return Err(CompactError::Cancelled);
            }
            match ev {
                LlmStreamEvent::TextDelta(delta) => {
                    summary_text.push_str(&delta);
                }
                LlmStreamEvent::ToolUseComplete { .. } => {
                    called_tool = true;
                }
                LlmStreamEvent::Usage(u) => {
                    usage_reported = true;
                    let _ = event_tx
                        .send(BackendEvent::UsageUpdated {
                            input_tokens: u.input_tokens,
                            cached_tokens: u.cached_tokens,
                            output_tokens: u.output_tokens,
                            cost_micros: u.cost_micros,
                            context_window_tokens: None,
                        })
                        .await;
                }
                LlmStreamEvent::RateLimited {
                    reset_at_unix,
                    message,
                } => {
                    let _ = event_tx
                        .send(BackendEvent::RateLimitHit {
                            reset_at_unix,
                            message,
                        })
                        .await;
                }
                LlmStreamEvent::ThinkingDelta(_)
                | LlmStreamEvent::ThinkingSignature(_)
                | LlmStreamEvent::ModelReported(_)
                | LlmStreamEvent::Done => {}
            }
        }
        if cancel.is_cancelled() {
            return Err(CompactError::Cancelled);
        }
        let llm_res = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(CompactError::Cancelled),
            res = llm_task => res.map_err(|err| CompactError::Failed(format!("compaction task panicked: {err}")))?,
        };
        if cancel.is_cancelled() {
            return Err(CompactError::Cancelled);
        }
        if let Err(err) = llm_res {
            return Err(match err {
                LlmError::Cancelled => CompactError::Cancelled,
                other => CompactError::Failed(redact_secrets(&other.to_string())),
            });
        }
        Ok(())
    };

    let streamed = tokio::time::timeout(COMPACTION_TIMEOUT, stream_loop).await;
    if !usage_reported {
        // An empty report marks the usage totals as incomplete.
        let _ = event_tx
            .send(BackendEvent::UsageUpdated {
                input_tokens: None,
                cached_tokens: None,
                output_tokens: None,
                cost_micros: None,
                context_window_tokens: None,
            })
            .await;
    }
    match streamed {
        Ok(Ok(())) => {}
        Ok(Err(err)) => {
            if cancel.is_cancelled() {
                return Err(CompactError::Cancelled);
            }
            return Err(err);
        }
        Err(_) => {
            if cancel.is_cancelled() {
                return Err(CompactError::Cancelled);
            }
            return Err(CompactError::Failed(
                "compaction timed out after 120s".to_string(),
            ));
        }
    }

    if cancel.is_cancelled() {
        return Err(CompactError::Cancelled);
    }

    let summary = context::accept_summary(&summary_text, called_tool)
        .map_err(|reason| CompactError::Failed(redact_secrets(&reason)))?;

    if cancel.is_cancelled() {
        return Err(CompactError::Cancelled);
    }

    let mut preview_events = events.to_vec();
    let next_seq = preview_events.last().map_or(0, |e| e.seq).saturating_add(1);
    preview_events.push(EventEnvelope {
        session_id: session_id.to_string(),
        seq: next_seq,
        event: ServerEvent::ContextCompacted {
            summary: summary.clone(),
            through_seq: plan.through_seq,
            tokens_before,
            tokens_after: 0,
            automatic,
        },
    });
    let mut after_conv = context::build_conversation(&preview_events, turn_seq, prompt);
    inject_turn_context(&mut after_conv, turn_context_blocks);
    let tokens_after =
        fixed_tokens.saturating_add(context::estimate_messages(&after_conv.messages));

    event_tx
        .send(BackendEvent::ContextCompacted {
            summary: summary.clone(),
            through_seq: plan.through_seq,
            tokens_before,
            tokens_after,
            automatic,
        })
        .await
        .map_err(|_| CompactError::Cancelled)?;

    Ok(CompactedOutput {
        summary,
        through_seq: plan.through_seq,
        tokens_before,
        tokens_after,
    })
}

fn render_memories(entries: &[MemoryEntry]) -> Vec<ContentBlock> {
    if entries.is_empty() {
        return Vec::new();
    }
    let mut user_lines = Vec::new();
    let mut data_lines = Vec::new();
    for entry in entries {
        let scope = match entry.scope {
            MemoryScope::Global => "global",
            MemoryScope::Workspace => "workspace",
        };
        let line = format!("- [{scope}] {}", entry.content);
        if entry.provenance == MemoryProvenance::User {
            user_lines.push(line);
        } else {
            data_lines.push(line);
        }
    }
    let mut blocks = Vec::new();
    if !user_lines.is_empty() {
        blocks.push(ContentBlock::Text {
            text: frame("memory", Trust::User, &user_lines.join("\n")),
        });
    }
    if !data_lines.is_empty() {
        blocks.push(ContentBlock::Text {
            text: frame("memory", Trust::Data, &data_lines.join("\n")),
        });
    }
    blocks
}

fn inject_turn_context(conversation: &mut Conversation, blocks: &[ContentBlock]) {
    if blocks.is_empty() {
        return;
    }
    if let Some(msg) = conversation.messages.get_mut(conversation.turn_start) {
        let insert_pos = msg.content.len().saturating_sub(1);
        for (offset, block) in blocks.iter().enumerate() {
            msg.content.insert(insert_pos + offset, block.clone());
        }
    }
}

fn has_framed_blocks(messages: &[LlmMessage]) -> bool {
    messages.iter().any(|m| {
        m.content.iter().any(|b| match b {
            ContentBlock::Text { text } => text.contains("<zeal-context "),
            _ => false,
        })
    })
}

fn estimate_fixed_tokens(system_prompt: &str, tools: &[ToolDefinition]) -> u64 {
    let mut total = context::estimate_tokens(system_prompt);
    for tool in tools {
        total = total
            .saturating_add(context::estimate_tokens(&tool.name))
            .saturating_add(context::estimate_tokens(&tool.description))
            .saturating_add(context::estimate_tokens(&tool.input_schema.to_string()));
    }
    total
}

#[allow(clippy::too_many_arguments)]
async fn execute_single_tool(
    call_id: String,
    tool_name: String,
    input: Value,
    session_id: String,
    workspace_root: PathBuf,
    project_ctx: ProjectContext,
    store: &Arc<EventStore>,
    memory_enabled: bool,
    tainted: bool,
    taint_emitted: &std::sync::atomic::AtomicBool,
    symbol_indexes: &SymbolIndexes,
    protected_globs: &[String],
    external_tools: Option<&ExternalToolSet>,
    event_tx: &mpsc::Sender<BackendEvent>,
    on_permission: &PermissionCallback,
    on_spawn: &Option<ChildPidCallback>,
    after_tool: &Option<ToolResultCallback>,
    sandbox_policy: Option<&zeal_sandbox::SandboxPolicy>,
    cancel: &CancellationToken,
) -> Result<(ContentBlock, Option<ContentBlock>, bool), AgentError> {
    if cancel.is_cancelled() {
        return Err(AgentError::Cancelled);
    }
    // Nothing to decide about a tool that this turn doesn't have.
    if is_mcp_tool(&tool_name) && external_tool(external_tools, &tool_name).is_none() {
        return Ok((
            ContentBlock::ToolResult {
                tool_use_id: call_id,
                content: format!("tool '{tool_name}' is not available in this turn"),
                is_error: true,
            },
            None,
            false,
        ));
    }
    let query = BackendPermissionQuery {
        request_id: call_id.clone(),
        tool_name: tool_name.clone(),
        input: input.clone(),
    };
    let perm_reply = on_permission(query).await;
    if cancel.is_cancelled() {
        return Err(AgentError::Cancelled);
    }
    if let BackendPermissionReply::Deny { message } = perm_reply {
        let (input_summary, target, detail) = summarize_native_input(&tool_name, &input);
        let _ = event_tx
            .send(BackendEvent::ToolCallStarted {
                call_id: call_id.clone(),
                tool_name: tool_name.clone(),
                input_summary,
                target,
                detail,
            })
            .await;
        let clean_msg = zeal_protocol::sanitize_single_line_text(&redact_secrets(&message));
        let summary = format!("Permission denied: {clean_msg}");
        let output_text = format!(
            "Permission denied: {}",
            zeal_protocol::sanitize_terminal_text(&redact_secrets(&message))
        );
        let _ = event_tx
            .send(BackendEvent::ToolCallCompleted {
                call_id: call_id.clone(),
                is_error: true,
                summary,
                status: zeal_protocol::ToolCallStatus::Denied,
                output: Some(output_text),
                total_output_bytes: None,
                truncated: false,
            })
            .await;
        return Ok((
            ContentBlock::ToolResult {
                tool_use_id: call_id,
                content: format!("Permission denied: {message}"),
                is_error: true,
            },
            None,
            false,
        ));
    }

    let effective_input = match perm_reply {
        BackendPermissionReply::Allow {
            updated_input: Some(updated),
        } => updated,
        _ => input,
    };

    let (input_summary, target, detail) = summarize_native_input(&tool_name, &effective_input);
    let mut call_tainted = {
        let (name, input, root) = (
            tool_name.clone(),
            effective_input.clone(),
            workspace_root.clone(),
        );
        tokio::task::spawn_blocking(move || context::taints_input(&name, &input, &root))
            .await
            .unwrap_or(true)
    };
    if call_tainted && !taint_emitted.swap(true, std::sync::atomic::Ordering::AcqRel) {
        let _ = event_tx
            .send(BackendEvent::ContextTainted {
                source: tool_name.clone(),
            })
            .await;
    }
    let _ = event_tx
        .send(BackendEvent::ToolCallStarted {
            call_id: call_id.clone(),
            tool_name: tool_name.clone(),
            input_summary,
            target,
            detail,
        })
        .await;

    let (mut output, is_error, result_tainted, image, display, was_cancelled) = run_tool_dispatch(
        &call_id,
        &tool_name,
        &effective_input,
        &session_id,
        &workspace_root,
        project_ctx,
        store,
        memory_enabled,
        tainted || call_tainted,
        symbol_indexes,
        protected_globs,
        external_tools,
        event_tx,
        on_spawn,
        sandbox_policy,
        cancel,
    )
    .await;

    if result_tainted {
        call_tainted = true;
        if !taint_emitted.swap(true, std::sync::atomic::Ordering::AcqRel) {
            let _ = event_tx
                .send(BackendEvent::ContextTainted {
                    source: tool_name.clone(),
                })
                .await;
        }
    }
    if let Some(after_tool) = after_tool
        && !is_error
        && !was_cancelled
        && !cancel.is_cancelled()
        && let Some(note) = (after_tool.0)(tool_name, effective_input).await
    {
        output.push_str("\n\n");
        output.push_str(&note);
    }

    let cancelled = was_cancelled || cancel.is_cancelled();
    let (status, completed_is_error, completed_summary) = if cancelled {
        (
            zeal_protocol::ToolCallStatus::Cancelled,
            false,
            "Cancelled".to_string(),
        )
    } else if is_error {
        (zeal_protocol::ToolCallStatus::Failed, true, display.summary)
    } else {
        (
            zeal_protocol::ToolCallStatus::Completed,
            false,
            display.summary,
        )
    };

    let _ = event_tx
        .send(BackendEvent::ToolCallCompleted {
            call_id: call_id.clone(),
            is_error: completed_is_error,
            summary: completed_summary,
            status,
            output: display.output,
            total_output_bytes: display.total_bytes,
            truncated: display.truncated,
        })
        .await;

    if cancelled {
        return Err(AgentError::Cancelled);
    }

    Ok((
        ContentBlock::ToolResult {
            tool_use_id: call_id,
            content: output,
            is_error,
        },
        image.map(|image| ContentBlock::Image {
            media_type: image.media_type,
            data_base64: image.data_base64,
        }),
        call_tainted,
    ))
}

struct NativeToolDisplay {
    summary: String,
    output: Option<String>,
    total_bytes: Option<u64>,
    truncated: bool,
}

impl NativeToolDisplay {
    fn from_text(text: &str) -> Self {
        Self {
            summary: truncate_first_line(text, 120),
            output: (!text.is_empty()).then(|| text.to_string()),
            total_bytes: None,
            truncated: false,
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_tool_dispatch(
    call_id: &str,
    tool_name: &str,
    input: &Value,
    session_id: &str,
    workspace_root: &Path,
    project_ctx: ProjectContext,
    store: &Arc<EventStore>,
    memory_enabled: bool,
    tainted: bool,
    symbol_indexes: &SymbolIndexes,
    protected_globs: &[String],
    external_tools: Option<&ExternalToolSet>,
    event_tx: &mpsc::Sender<BackendEvent>,
    on_spawn: &Option<ChildPidCallback>,
    sandbox_policy: Option<&zeal_sandbox::SandboxPolicy>,
    cancel: &CancellationToken,
) -> (
    String,
    bool,
    bool,
    Option<ToolImage>,
    NativeToolDisplay,
    bool,
) {
    let ws = workspace_root.to_path_buf();
    let input_owned = input.clone();
    if tool_name == "search_memory" {
        if !memory_enabled {
            let msg = "memory tools are disabled".to_string();
            let disp = NativeToolDisplay::from_text(&msg);
            return (msg, true, false, None, disp, false);
        }
        let store = Arc::clone(store);
        let (output, is_error, tainted) = tokio::task::spawn_blocking(move || {
            match serde_json::from_value::<SearchMemoryArgs>(input_owned) {
                Ok(args) => {
                    let ws_str = ws.to_string_lossy();
                    let query = (!args.query.trim().is_empty()).then_some(args.query.as_str());
                    match store.find_memories(&ws_str, query, MAX_MEMORY_SEARCH_RESULTS) {
                        Ok(entries) => {
                            if entries.is_empty() {
                                ("No matching memories found.".to_string(), false, false)
                            } else {
                                let has_tainted = entries.iter().any(|e| {
                                    e.provenance == MemoryProvenance::ExternalTainted && !e.approved
                                });
                                let mut out = format!("Found {} memories:", entries.len());
                                for entry in &entries {
                                    let scope = match entry.scope {
                                        MemoryScope::Global => "global",
                                        MemoryScope::Workspace => "workspace",
                                    };
                                    let prov = match entry.provenance {
                                        MemoryProvenance::User => "user",
                                        MemoryProvenance::VerifiedTurn => "verified_turn",
                                        MemoryProvenance::ExternalTainted => "external_tainted",
                                    };
                                    let flag = if entry.provenance
                                        == MemoryProvenance::ExternalTainted
                                        && !entry.approved
                                    {
                                        " [tainted, unapproved]"
                                    } else {
                                        ""
                                    };
                                    out.push_str(&format!(
                                        "\n- [{scope}][{prov}]{flag} {}",
                                        entry.content
                                    ));
                                }
                                (out, false, has_tainted)
                            }
                        }
                        Err(e) => (redact_secrets(&e.to_string()), true, false),
                    }
                }
                Err(e) => (format!("invalid search_memory arguments: {e}"), true, false),
            }
        })
        .await
        .unwrap_or_else(|err| (format!("tool task failed: {err}"), true, false));
        let disp = NativeToolDisplay::from_text(&output);
        return (output, is_error, tainted, None, disp, false);
    }

    let mut image = None;
    let mut cancelled = false;
    let (output, is_error, display) = match tool_name {
        "read_file" => {
            spawn_tool_blocking_display(move || {
                match serde_json::from_value::<ReadFileArgs>(input_owned) {
                    Ok(args) => match read_file(&ws, &args) {
                        Ok(out) => {
                            let summary = if out.total_lines == 0 {
                                "Read empty file".to_string()
                            } else {
                                format!(
                                    "Read lines {}–{} of {}",
                                    out.start_line, out.end_line, out.total_lines
                                )
                            };
                            let disp = NativeToolDisplay {
                                summary,
                                output: (!out.content.is_empty()).then(|| out.content.clone()),
                                total_bytes: None,
                                truncated: out.truncated,
                            };
                            match serde_json::to_string_pretty(&out) {
                                Ok(s) => (s, false, disp),
                                Err(e) => {
                                    let msg = e.to_string();
                                    let d = NativeToolDisplay::from_text(&msg);
                                    (msg, true, d)
                                }
                            }
                        }
                        Err(e) => {
                            let msg = e.to_string();
                            let d = NativeToolDisplay::from_text(&msg);
                            (msg, true, d)
                        }
                    },
                    Err(e) => {
                        let msg = format!("invalid read_file arguments: {e}");
                        let d = NativeToolDisplay::from_text(&msg);
                        (msg, true, d)
                    }
                }
            })
            .await
        }
        "edit_file" => {
            spawn_tool_blocking_display(move || {
                match serde_json::from_value::<EditFileArgs>(input_owned) {
                    Ok(args) => match edit_file(&ws, &args) {
                        Ok(out) => {
                            let (add, del) = count_diff_lines(&out.unified_diff);
                            let summary = if add > 0 || del > 0 {
                                format!("Edited {} (+{add} −{del})", args.path)
                            } else {
                                format!("Edited {}", args.path)
                            };
                            let disp = NativeToolDisplay {
                                summary,
                                output: (!out.unified_diff.is_empty())
                                    .then(|| out.unified_diff.clone()),
                                total_bytes: None,
                                truncated: false,
                            };
                            match serde_json::to_string_pretty(&out) {
                                Ok(s) => (s, false, disp),
                                Err(e) => {
                                    let msg = e.to_string();
                                    let d = NativeToolDisplay::from_text(&msg);
                                    (msg, true, d)
                                }
                            }
                        }
                        Err(e) => {
                            let msg = e.to_string();
                            let d = NativeToolDisplay::from_text(&msg);
                            (msg, true, d)
                        }
                    },
                    Err(e) => {
                        let msg = format!("invalid edit_file arguments: {e}");
                        let d = NativeToolDisplay::from_text(&msg);
                        (msg, true, d)
                    }
                }
            })
            .await
        }
        "write_file" => {
            spawn_tool_blocking_display(move || {
                match serde_json::from_value::<WriteFileArgs>(input_owned) {
                    Ok(args) => {
                        let lines = args.content.lines().count();
                        match write_file(&ws, &args) {
                            Ok(out) => {
                                let summary = format!("Wrote {} ({lines} lines)", args.path);
                                let diff_or_content = if !out.unified_diff.is_empty() {
                                    Some(out.unified_diff.clone())
                                } else if !args.content.is_empty() {
                                    Some(args.content.clone())
                                } else {
                                    None
                                };
                                let disp = NativeToolDisplay {
                                    summary,
                                    output: diff_or_content,
                                    total_bytes: None,
                                    truncated: false,
                                };
                                match serde_json::to_string_pretty(&out) {
                                    Ok(s) => (s, false, disp),
                                    Err(e) => {
                                        let msg = e.to_string();
                                        let d = NativeToolDisplay::from_text(&msg);
                                        (msg, true, d)
                                    }
                                }
                            }
                            Err(e) => {
                                let msg = e.to_string();
                                let d = NativeToolDisplay::from_text(&msg);
                                (msg, true, d)
                            }
                        }
                    }
                    Err(e) => {
                        let msg = format!("invalid write_file arguments: {e}");
                        let d = NativeToolDisplay::from_text(&msg);
                        (msg, true, d)
                    }
                }
            })
            .await
        }
        "search_files" => {
            let globs = protected_globs.to_vec();
            spawn_tool_blocking_display(move || {
                match serde_json::from_value::<SearchFilesArgs>(input_owned) {
                    Ok(args) => {
                        match search_files_excluding(&ws, &args, &|rel| is_excluded(rel, &globs)) {
                            Ok(out) => {
                                let files: std::collections::HashSet<&str> =
                                    out.iter().map(|m| m.path.as_str()).collect();
                                let summary = if out.is_empty() {
                                    "No matches".to_string()
                                } else {
                                    format!(
                                        "{} {} in {} {}",
                                        out.len(),
                                        if out.len() == 1 { "match" } else { "matches" },
                                        files.len(),
                                        if files.len() == 1 { "file" } else { "files" }
                                    )
                                };
                                let formatted = out
                                    .iter()
                                    .map(|m| {
                                        format!(
                                            "{}:{}: {}",
                                            m.path,
                                            m.line_number,
                                            m.line_text.trim_end()
                                        )
                                    })
                                    .collect::<Vec<_>>()
                                    .join("\n");
                                let disp = NativeToolDisplay {
                                    summary,
                                    output: (!formatted.is_empty()).then_some(formatted),
                                    total_bytes: None,
                                    truncated: args.max_results.is_some_and(|cap| out.len() >= cap),
                                };
                                match serde_json::to_string_pretty(&out) {
                                    Ok(s) => (s, false, disp),
                                    Err(e) => {
                                        let msg = e.to_string();
                                        let d = NativeToolDisplay::from_text(&msg);
                                        (msg, true, d)
                                    }
                                }
                            }
                            Err(e) => {
                                let msg = e.to_string();
                                let d = NativeToolDisplay::from_text(&msg);
                                (msg, true, d)
                            }
                        }
                    }
                    Err(e) => {
                        let msg = format!("invalid search_files arguments: {e}");
                        let d = NativeToolDisplay::from_text(&msg);
                        (msg, true, d)
                    }
                }
            })
            .await
        }
        "list_files" => {
            let globs = protected_globs.to_vec();
            spawn_tool_blocking_display(move || {
                match serde_json::from_value::<ListFilesArgs>(input_owned) {
                    Ok(args) => {
                        match list_files_excluding(&ws, &args, &|rel| is_excluded(rel, &globs)) {
                            Ok(out) => {
                                let truncated =
                                    args.max_results.is_some_and(|cap| out.len() >= cap);
                                let summary = if truncated {
                                    format!("{} files, truncated", out.len())
                                } else if out.len() == 1 {
                                    "1 file".to_string()
                                } else {
                                    format!("{} files", out.len())
                                };
                                let formatted = out.join("\n");
                                let disp = NativeToolDisplay {
                                    summary,
                                    output: (!formatted.is_empty()).then_some(formatted),
                                    total_bytes: None,
                                    truncated,
                                };
                                match serde_json::to_string_pretty(&out) {
                                    Ok(s) => (s, false, disp),
                                    Err(e) => {
                                        let msg = e.to_string();
                                        let d = NativeToolDisplay::from_text(&msg);
                                        (msg, true, d)
                                    }
                                }
                            }
                            Err(e) => {
                                let msg = e.to_string();
                                let d = NativeToolDisplay::from_text(&msg);
                                (msg, true, d)
                            }
                        }
                    }
                    Err(e) => {
                        let msg = format!("invalid list_files arguments: {e}");
                        let d = NativeToolDisplay::from_text(&msg);
                        (msg, true, d)
                    }
                }
            })
            .await
        }
        "symbol_search" => match serde_json::from_value::<SymbolSearchArgs>(input_owned) {
            Ok(args) => match symbol_indexes.search(&ws, protected_globs, args).await {
                Ok(found) => {
                    let count = found.symbols.len();
                    let note = (!found.complete).then(|| {
                        "The index is not complete, so symbols may be missing.".to_string()
                    });
                    let (text, is_err) = render_symbols(&found.symbols, note);
                    let disp = NativeToolDisplay {
                        summary: format!(
                            "{count} {}",
                            if count == 1 { "symbol" } else { "symbols" }
                        ),
                        output: (!text.is_empty()).then(|| text.clone()),
                        total_bytes: None,
                        truncated: false,
                    };
                    (text, is_err, disp)
                }
                Err(e) => {
                    let msg = redact_secrets(&e.to_string());
                    let d = NativeToolDisplay::from_text(&msg);
                    (msg, true, d)
                }
            },
            Err(e) => {
                let msg = format!("invalid symbol_search arguments: {e}");
                let d = NativeToolDisplay::from_text(&msg);
                (msg, true, d)
            }
        },
        "ast_outline" => {
            let globs = protected_globs.to_vec();
            spawn_tool_blocking_display(move || {
                match serde_json::from_value::<AstOutlineArgs>(input_owned) {
                    Ok(args) => match ast_outline(&ws, &args, &|rel| is_excluded(rel, &globs)) {
                        Ok(symbols) => {
                            let count = symbols.len();
                            let shown = &symbols[..symbols.len().min(MAX_OUTLINE_SYMBOLS)];
                            let omitted = symbols.len() - shown.len();
                            let note = (omitted > 0).then(|| {
                                format!("{omitted} more symbols not shown. Use `symbol_search` with this path.")
                            });
                            let (text, is_err) = render_symbols(shown, note);
                            let disp = NativeToolDisplay {
                                summary: format!(
                                    "{count} {}",
                                    if count == 1 { "symbol" } else { "symbols" }
                                ),
                                output: (!text.is_empty()).then(|| text.clone()),
                                total_bytes: None,
                                truncated: omitted > 0,
                            };
                            (text, is_err, disp)
                        }
                        Err(e) => {
                            let msg = redact_secrets(&e.to_string());
                            let d = NativeToolDisplay::from_text(&msg);
                            (msg, true, d)
                        }
                    },
                    Err(e) => {
                        let msg = format!("invalid ast_outline arguments: {e}");
                        let d = NativeToolDisplay::from_text(&msg);
                        (msg, true, d)
                    }
                }
            })
            .await
        }
        "load_skill" => {
            let Some(name) = input
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_string)
            else {
                let msg = "invalid load_skill arguments: missing 'name'".to_string();
                let d = NativeToolDisplay::from_text(&msg);
                return (msg, true, false, None, d, false);
            };
            match project_ctx.load_skill_body(&name) {
                Some(body) => {
                    activity::record(
                        store,
                        session_id,
                        ActivityKind::SkillCall,
                        &name,
                        BackendKind::Native,
                    )
                    .await;
                    let disp = NativeToolDisplay {
                        summary: format!("Loaded skill {name}"),
                        output: Some(body.to_string()),
                        total_bytes: None,
                        truncated: false,
                    };
                    (body.to_string(), false, disp)
                }
                None => {
                    let msg = format!("skill '{name}' not found");
                    let d = NativeToolDisplay::from_text(&msg);
                    (msg, true, d)
                }
            }
        }
        "run_shell" => match serde_json::from_value::<RunShellArgs>(input_owned) {
            Ok(args) => {
                let tx_chunk = event_tx.clone();
                let cid = call_id.to_string();
                let on_output = Some(Arc::new(move |chunk: String| {
                    let _ = tx_chunk.try_send(BackendEvent::ToolCallOutput {
                        call_id: cid.clone(),
                        chunk,
                        is_error: false,
                    });
                }) as zeal_tools::OutputChunkCallback);
                let spawn_hook = on_spawn.clone();
                match run_shell_sandboxed(
                    workspace_root,
                    &args,
                    sandbox_policy,
                    on_output,
                    spawn_hook,
                    cancel.clone(),
                )
                .await
                {
                    Ok(out) => {
                        let is_err = out.timed_out || out.exit_code.is_some_and(|c| c != 0);
                        let summary = if out.timed_out {
                            "Timed out".to_string()
                        } else if let Some(code) = out.exit_code {
                            format!("Exit {code}")
                        } else {
                            "Completed".to_string()
                        };
                        let disp = NativeToolDisplay {
                            summary,
                            output: (!out.output.is_empty()).then(|| out.output.clone()),
                            total_bytes: None,
                            truncated: false,
                        };
                        match serde_json::to_string_pretty(&out) {
                            Ok(s) => (s, is_err, disp),
                            Err(e) => {
                                let msg = e.to_string();
                                let d = NativeToolDisplay::from_text(&msg);
                                (msg, true, d)
                            }
                        }
                    }
                    Err(zeal_tools::ToolError::Cancelled) => {
                        cancelled = true;
                        let msg = "Cancelled".to_string();
                        let disp = NativeToolDisplay {
                            summary: msg.clone(),
                            output: None,
                            total_bytes: None,
                            truncated: false,
                        };
                        (msg, false, disp)
                    }
                    Err(e) => {
                        let msg = e.to_string();
                        let d = NativeToolDisplay::from_text(&msg);
                        (msg, true, d)
                    }
                }
            }
            Err(e) => {
                let msg = format!("invalid run_shell arguments: {e}");
                let d = NativeToolDisplay::from_text(&msg);
                (msg, true, d)
            }
        },
        "save_memory" => {
            if !memory_enabled {
                let msg = "memory tools are disabled".to_string();
                let d = NativeToolDisplay::from_text(&msg);
                return (msg, true, false, None, d, false);
            }
            let store = Arc::clone(store);
            let sid = session_id.to_string();
            spawn_tool_blocking_display(move || {
                match serde_json::from_value::<SaveMemoryArgs>(input_owned) {
                    Ok(args) => {
                        let ws_str = ws.to_string_lossy();
                        let provenance = if tainted {
                            MemoryProvenance::ExternalTainted
                        } else {
                            MemoryProvenance::VerifiedTurn
                        };
                        // `save_memory` only runs after `on_permission` allowed it, and the
                        // permission broker never allows `global` without explicit user approval.
                        let approved_by_user = args.scope == MemoryScope::Global;
                        let new = NewMemory {
                            scope: args.scope,
                            workspace_root: &ws_str,
                            content: &args.content,
                            provenance,
                            approved_by_user,
                            source_session_id: Some(&sid),
                        };
                        match store.save_memory(&new) {
                            Ok(entry) => {
                                let disp = NativeToolDisplay {
                                    summary: "Saved memory".to_string(),
                                    output: Some(entry.content.clone()),
                                    total_bytes: None,
                                    truncated: false,
                                };
                                serde_json::to_string_pretty(&entry)
                                    .map(|s| (s, false, disp))
                                    .unwrap_or_else(|e| {
                                        let msg = e.to_string();
                                        let d = NativeToolDisplay::from_text(&msg);
                                        (msg, true, d)
                                    })
                            }
                            Err(e) => {
                                let msg = redact_secrets(&e.to_string());
                                let d = NativeToolDisplay::from_text(&msg);
                                (msg, true, d)
                            }
                        }
                    }
                    Err(e) => {
                        let msg = format!("invalid save_memory arguments: {e}");
                        let d = NativeToolDisplay::from_text(&msg);
                        (msg, true, d)
                    }
                }
            })
            .await
        }
        "update_plan" => {
            #[derive(Deserialize)]
            struct UpdatePlanEntryArg {
                content: String,
                #[serde(default)]
                status: String,
                #[serde(default, alias = "activeForm")]
                active_form: Option<String>,
            }
            #[derive(Deserialize)]
            struct UpdatePlanArgs {
                #[serde(default)]
                explanation: Option<String>,
                entries: Vec<UpdatePlanEntryArg>,
            }
            match serde_json::from_value::<UpdatePlanArgs>(input_owned) {
                Ok(args) => {
                    let explanation =
                        zeal_agents::normalize_plan_explanation(args.explanation.as_deref());
                    let entries = zeal_agents::normalize_plan_entries(
                        args.entries
                            .into_iter()
                            .map(|e| (e.content, e.status, e.active_form)),
                    );
                    if entries.is_empty() {
                        let msg = "update_plan requires at least one non-empty entry".to_string();
                        let d = NativeToolDisplay::from_text(&msg);
                        (msg, true, d)
                    } else {
                        let count = entries.len();
                        let _ = event_tx
                            .send(BackendEvent::PlanUpdated {
                                explanation,
                                entries,
                            })
                            .await;
                        let msg = format!(
                            "Plan updated ({count} {})",
                            if count == 1 { "step" } else { "steps" }
                        );
                        let d = NativeToolDisplay {
                            summary: msg.clone(),
                            output: None,
                            total_bytes: None,
                            truncated: false,
                        };
                        (msg, false, d)
                    }
                }
                Err(e) => {
                    let msg = format!("invalid update_plan arguments: {e}");
                    let d = NativeToolDisplay::from_text(&msg);
                    (msg, true, d)
                }
            }
        }
        other => match external_tool(external_tools, other) {
            Some(tools) => {
                let result = tools.call(other, input_owned, cancel.clone()).await;
                image = result.image;
                let is_browser = crate::permissions::BROWSER_TOOLS.contains(&other);
                let disp = if is_browser {
                    NativeToolDisplay {
                        summary: if result.is_error {
                            truncate_first_line(&result.content, 120)
                        } else {
                            "Completed".to_string()
                        },
                        output: None,
                        total_bytes: None,
                        truncated: false,
                    }
                } else {
                    NativeToolDisplay::from_text(&result.content)
                };
                (result.content, result.is_error, disp)
            }
            None => {
                let msg = format!("unknown native tool: '{other}'");
                let d = NativeToolDisplay::from_text(&msg);
                (msg, true, d)
            }
        },
    };
    (output, is_error, false, image, display, cancelled)
}

/// The set of this turn if it has a tool called `name`.
fn external_tool<'a>(
    external_tools: Option<&'a ExternalToolSet>,
    name: &str,
) -> Option<&'a ExternalToolSet> {
    external_tools.filter(|set| set.definitions().iter().any(|tool| tool.name == name))
}

async fn spawn_tool_blocking_display<F>(f: F) -> (String, bool, NativeToolDisplay)
where
    F: FnOnce() -> (String, bool, NativeToolDisplay) + Send + 'static,
{
    tokio::task::spawn_blocking(f).await.unwrap_or_else(|err| {
        let msg = format!("tool task failed: {err}");
        let d = NativeToolDisplay::from_text(&msg);
        (msg, true, d)
    })
}

fn count_diff_lines(diff: &str) -> (usize, usize) {
    let mut added = 0usize;
    let mut removed = 0usize;
    for line in diff.lines() {
        if line.starts_with("+++") || line.starts_with("---") {
            continue;
        }
        if line.starts_with('+') {
            added += 1;
        } else if line.starts_with('-') {
            removed += 1;
        }
    }
    (added, removed)
}

pub(crate) fn is_read_only_tool(name: &str) -> bool {
    matches!(
        name,
        "read_file"
            | "search_files"
            | "list_files"
            | "load_skill"
            | "symbol_search"
            | "ast_outline"
            | "search_memory"
            | "update_plan"
    )
}

/// What is stored of a browser call: never typed text, an expression or a query.
fn browser_summary(tool_name: &str, input: &Value) -> Option<String> {
    if !crate::permissions::BROWSER_TOOLS.contains(&tool_name) {
        return None;
    }
    let characters = |key: &str| {
        input
            .get(key)
            .and_then(Value::as_str)
            .map(|text| format!("{} characters", text.chars().count()))
    };
    let summary = match tool_name {
        "browser_open" => input
            .get("url")
            .and_then(Value::as_str)
            .map(zeal_browser::url_policy::display_url),
        "browser_click" => input.get("ref").map(|value| {
            value
                .as_u64()
                .map_or_else(String::new, |value| format!("ref={value}"))
        }),
        "browser_type" => characters("text"),
        "browser_eval_js" => characters("expression"),
        _ => None,
    };
    Some(summary.unwrap_or_default())
}

fn summarize_native_input(
    tool_name: &str,
    input: &Value,
) -> (String, Option<String>, Option<String>) {
    if let Some(summary) = browser_summary(tool_name, input) {
        let clean = truncate_first_line(&summary, 120);
        return (clean.clone(), (!clean.is_empty()).then_some(clean), None);
    }
    if let Some(cmd) = input.get("command").and_then(Value::as_str) {
        let summary = truncate_first_line(cmd, 120);
        let cwd = input
            .get("cwd")
            .and_then(Value::as_str)
            .map(|c| truncate_first_line(c, 200))
            .filter(|c| !c.is_empty());
        let detail = if cmd.contains('\n') || cmd.len() > 120 || cwd.is_some() {
            let clean = zeal_protocol::sanitize_terminal_text(&redact_secrets(cmd));
            let body = if let Some(dir) = cwd {
                format!("cwd: {dir}\n{}", clean.trim())
            } else {
                clean.trim().to_string()
            };
            Some(body)
        } else {
            None
        };
        return (
            summary.clone(),
            (!summary.is_empty()).then_some(summary),
            detail,
        );
    }
    if let Some(query) = input
        .get("query")
        .or_else(|| input.get("pattern"))
        .and_then(Value::as_str)
    {
        let q = truncate_first_line(query, 100);
        let scope = input
            .get("path")
            .and_then(Value::as_str)
            .map(|p| truncate_first_line(p, 80))
            .filter(|p| !p.is_empty());
        let combined = match scope.as_deref() {
            Some(dir) if !q.is_empty() => format!("{q} in {dir}"),
            _ => q,
        };
        let target_text = truncate_first_line(&combined, 120);
        // Preserve `path` (or JSON when path is absent) in `input_summary` so
        // `context::taints` never mistakes a query like `"/api/users"` for an
        // out-of-workspace path.
        let legacy_summary = match scope {
            Some(dir) => dir,
            None => truncate_first_line(&input.to_string(), 120),
        };
        return (
            legacy_summary,
            (!target_text.is_empty()).then_some(target_text),
            None,
        );
    }
    if let Some(path) = input.get("path").and_then(Value::as_str) {
        let clean_path = truncate_first_line(path, 160);
        let start = input.get("start_line").and_then(Value::as_u64);
        let end = input.get("end_line").and_then(Value::as_u64);
        let with_range = match (start, end) {
            (Some(s), Some(e)) => format!("{clean_path}:{s}-{e}"),
            (Some(s), None) => format!("{clean_path}:{s}"),
            _ => clean_path.clone(),
        };
        let summary = truncate_first_line(&clean_path, 120);
        let detail = (with_range != summary).then_some(with_range.clone());
        return (
            summary,
            (!with_range.is_empty()).then_some(with_range),
            detail,
        );
    }
    if let Some(name) = input.get("name").and_then(Value::as_str) {
        let summary = truncate_first_line(name, 120);
        return (
            summary.clone(),
            (!summary.is_empty()).then_some(summary),
            None,
        );
    }
    let summary = truncate_first_line(&input.to_string(), 120);
    (
        summary.clone(),
        (!summary.is_empty()).then_some(summary),
        None,
    )
}

fn truncate_first_line(s: &str, max_chars: usize) -> String {
    let redacted = crate::permissions::redact_secrets(s);
    let cleaned = zeal_protocol::sanitize_single_line_text(&redacted);
    let mut iter = cleaned.chars();
    let head: String = iter.by_ref().take(max_chars).collect();
    if iter.next().is_some() {
        format!("{head}...")
    } else {
        head
    }
}

/// JSON Schema definitions for Zeal's built-in native agent tools.
#[must_use]
pub fn native_tool_definitions() -> Vec<ToolDefinition> {
    native_tool_definitions_for(true)
}

fn native_tool_definitions_for(memory_enabled: bool) -> Vec<ToolDefinition> {
    let mut tools = vec![
        ToolDefinition {
            name: "read_file".to_string(),
            description: "Read a UTF-8 file with optional 1-indexed line range. Returns content and raw sha256 for safe editing.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "start_line": { "type": "integer" },
                    "end_line": { "type": "integer" }
                },
                "required": ["path"]
            }),
        },
        ToolDefinition {
            name: "edit_file".to_string(),
            description: "Edit a file using exact old_text/new_text replacement or a unified diff patch. Pass expected_sha256 from read_file when available.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "old_text": { "type": "string" },
                    "new_text": { "type": "string" },
                    "patch": { "type": "string" },
                    "replace_all": { "type": "boolean" },
                    "expected_sha256": { "type": "string" }
                },
                "required": ["path"]
            }),
        },
        ToolDefinition {
            name: "write_file".to_string(),
            description: "Create or overwrite a file with full UTF-8 contents, creating parent directories if needed.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "content": { "type": "string" },
                    "expected_sha256": { "type": "string" }
                },
                "required": ["path", "content"]
            }),
        },
        ToolDefinition {
            name: "search_files".to_string(),
            description: "Search workspace files using in-process ripgrep (respects .gitignore/.zealignore and excludes secret files).".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "path": { "type": "string" },
                    "regex": { "type": "boolean" },
                    "case_insensitive": { "type": "boolean" },
                    "max_results": { "type": "integer" }
                },
                "required": ["query"]
            }),
        },
        ToolDefinition {
            name: "list_files".to_string(),
            description: "List workspace files (respects .gitignore/.zealignore and excludes secret files).".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "max_results": { "type": "integer" }
                }
            }),
        },
        ToolDefinition {
            name: "run_shell".to_string(),
            description: "Execute a shell command inside a ConPTY/PTY with scrubbed env vars, timeout, and output streaming.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "command": { "type": "string" },
                    "cwd": { "type": "string" },
                    "timeout_secs": { "type": "integer" }
                },
                "required": ["command"]
            }),
        },
        ToolDefinition {
            name: "load_skill".to_string(),
            description: "Load the full SKILL.md body for a discovered skill by exact name.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string" }
                },
                "required": ["name"]
            }),
        },
        ToolDefinition {
            name: "symbol_search".to_string(),
            description: "Search indexed workspace symbols (Rust, Python, TypeScript) by name, kind, or path prefix.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "kind": {
                        "type": "string",
                        "enum": ["module", "class", "struct", "enum", "trait", "interface", "type_alias", "function", "method", "constant", "macro"]
                    },
                    "path": { "type": "string" },
                    "max_results": { "type": "integer" }
                },
                "required": ["query"]
            }),
        },
        ToolDefinition {
            name: "ast_outline".to_string(),
            description: "List the AST symbols (types, functions, methods, constants) in a single workspace file.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" }
                },
                "required": ["path"]
            }),
        },
        ToolDefinition {
            name: "update_plan".to_string(),
            description: "Publish or update a structured step-by-step task plan with discrete step statuses (pending, in_progress, completed, failed, cancelled).".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "explanation": { "type": "string" },
                    "entries": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "content": { "type": "string" },
                                "status": {
                                    "type": "string",
                                    "enum": ["pending", "in_progress", "completed", "failed", "cancelled"]
                                },
                                "active_form": { "type": "string" }
                            },
                            "required": ["content", "status"]
                        }
                    }
                },
                "required": ["entries"]
            }),
        },
    ];
    if memory_enabled {
        tools.push(ToolDefinition {
            name: "search_memory".to_string(),
            description: "Search global and workspace memories by keyword query (returns up to 20 entries; unapproved tainted entries are marked).".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" }
                },
                "required": ["query"]
            }),
        });
        tools.push(ToolDefinition {
            name: "save_memory".to_string(),
            description: "Save a concise one-line fact (max 300 chars) to workspace or global memory. Global memory always requires explicit user approval.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "scope": {
                        "type": "string",
                        "enum": ["workspace", "global"]
                    },
                    "content": { "type": "string" }
                },
                "required": ["scope", "content"]
            }),
        });
    }
    tools
}
