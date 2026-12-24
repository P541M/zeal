//! Native Rust agent backend driving direct LLM SSE providers (`zeal-llm`),
//! native file/search/shell tools (`zeal-tools`), and `SKILL.md` progressive disclosure.

use crate::code_intel::{SymbolIndexes, is_excluded};
use crate::config::{LlmConfig, RepoMapConfig};
use crate::instructions::ProjectContext;
use crate::permissions::redact_secrets;
use crate::store::EventStore;
use futures_util::future::join_all;
use serde_json::{Value, json};
use std::future::Future;
use std::path::Path;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use zeal_agents::{
    AgentBackend, AgentError, BackendEvent, BackendPermissionQuery, BackendPermissionReply,
    BackendTurnRequest, ChildPidCallback, PermissionCallback, ToolResultCallback,
};
use zeal_llm::{
    AnthropicProvider, ContentBlock, GeminiProvider, LlmError, LlmMessage, LlmProvider, LlmRequest,
    LlmStreamEvent, MessageRole, OpenAiProvider, SecretStore, ToolDefinition,
    parse_provider_and_model,
};
use zeal_protocol::{BackendKind, LlmProviderKind, ServerEvent};
use zeal_tools::symbols::Symbol;
use zeal_tools::{
    AstOutlineArgs, EditFileArgs, ListFilesArgs, ReadFileArgs, RunShellArgs, SearchFilesArgs,
    SymbolSearchArgs, WriteFileArgs, ast_outline, edit_file, list_files, read_file, run_shell,
    search_files, write_file,
};

/// Most symbols in the result of `ast_outline`.
const MAX_OUTLINE_SYMBOLS: usize = 300;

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

/// Native Rust agent backend implementing [`AgentBackend`] over `zeal-llm` and `zeal-tools`.
pub struct NativeAgentBackend {
    store: Arc<EventStore>,
    config: LlmConfig,
    repo_map: RepoMapConfig,
    symbol_indexes: Arc<SymbolIndexes>,
    config_dir: PathBuf,
    secrets: Option<Arc<dyn SecretStore>>,
    provider_override: Option<Arc<dyn LlmProvider>>,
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
            config,
            repo_map: RepoMapConfig::default(),
            symbol_indexes: Arc::new(SymbolIndexes::default()),
            config_dir,
            secrets: Some(secrets),
            provider_override: None,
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
            config,
            repo_map: RepoMapConfig::default(),
            symbol_indexes: Arc::new(SymbolIndexes::default()),
            config_dir,
            secrets: None,
            provider_override: Some(provider),
        }
    }

    /// Configures repository map injection for this backend.
    #[must_use]
    pub fn with_repo_map(mut self, config: RepoMapConfig) -> Self {
        self.repo_map = config;
        self
    }

    fn resolve_provider(
        &self,
        model_spec: Option<&str>,
    ) -> Result<(Arc<dyn LlmProvider>, String), AgentError> {
        let raw_model = model_spec
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(self.config.default_model.as_str());
        let (kind, model) = parse_provider_and_model(raw_model);

        if let Some(ref ov) = self.provider_override {
            return Ok((Arc::clone(ov), model));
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
                self.config.anthropic_base_url.clone(),
            )),
            LlmProviderKind::OpenAi => Arc::new(OpenAiProvider::new(
                api_key,
                self.config.openai_base_url.clone(),
            )),
            LlmProviderKind::Gemini => Arc::new(GeminiProvider::new(
                api_key,
                self.config.gemini_base_url.clone(),
            )),
        };
        Ok((provider, model))
    }
}

impl AgentBackend for NativeAgentBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Native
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
            let (provider, model) = self.resolve_provider(req.model.as_deref())?;
            let project_ctx =
                ProjectContext::discover(&req.workspace_root, &self.config_dir).unwrap_or_default();
            let mut system_prompt = project_ctx.render_system_prompt(&req.workspace_root);
            if self.repo_map.enabled {
                let map = self.symbol_indexes.repo_map(
                    &req.workspace_root,
                    &req.protected_globs,
                    self.repo_map.max_chars,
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
            let tools = native_tool_definitions();

            let mut messages = self
                .reconstruct_messages(&req.session_id, &req.prompt)
                .await?;

            let max_steps = self.config.max_steps.max(1);
            for _step in 0..max_steps {
                if cancel.is_cancelled() {
                    return Err(AgentError::Cancelled);
                }

                let llm_req = LlmRequest {
                    model: model.clone(),
                    system: Some(system_prompt.clone()),
                    messages: messages.clone(),
                    tools: tools.clone(),
                    max_tokens: self.config.max_tokens,
                    reasoning_effort: req.effort.clone(),
                    prompt_caching: self.config.prompt_caching,
                };

                let (stream_tx, mut stream_rx) = mpsc::channel::<LlmStreamEvent>(128);
                let prov = Arc::clone(&provider);
                let cancel_llm = cancel.child_token();
                struct CancelOnDrop(CancellationToken);
                impl Drop for CancelOnDrop {
                    fn drop(&mut self) {
                        self.0.cancel();
                    }
                }
                let _llm_cancel_guard = CancelOnDrop(cancel_llm.clone());
                let llm_task =
                    tokio::spawn(async move { prov.stream(llm_req, stream_tx, cancel_llm).await });

                let mut assistant_blocks: Vec<ContentBlock> = Vec::new();
                let mut text_buf = String::new();
                let mut thinking_buf = String::new();
                let mut thinking_sig = String::new();
                let mut tool_calls: Vec<(String, String, Value)> = Vec::new();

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
                        LlmStreamEvent::ToolUseComplete { id, name, input } => {
                            tool_calls.push((id, name, input));
                        }
                        LlmStreamEvent::Usage(u) => {
                            let _ = event_tx
                                .send(BackendEvent::UsageUpdated {
                                    input_tokens: u.input_tokens,
                                    cached_tokens: u.cached_tokens,
                                    output_tokens: u.output_tokens,
                                    cost_micros: u.cost_micros,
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

                if !thinking_buf.is_empty() {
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
                for (id, name, input) in &tool_calls {
                    assistant_blocks.push(ContentBlock::ToolUse {
                        id: id.clone(),
                        name: name.clone(),
                        input: input.clone(),
                    });
                }
                if !assistant_blocks.is_empty() {
                    messages.push(LlmMessage {
                        role: MessageRole::Assistant,
                        content: assistant_blocks,
                    });
                }

                if tool_calls.is_empty() {
                    let _ = event_tx.send(BackendEvent::TurnCompleted).await;
                    return Ok(());
                }

                // Parallel execution when every tool call in the batch is read-only;
                // sequential execution whenever any mutating or shell tool is present.
                let all_read_only = tool_calls
                    .iter()
                    .all(|(_, name, _)| is_read_only_tool(name));
                let result_blocks = if all_read_only {
                    let futs = tool_calls.into_iter().map(|(id, name, input)| {
                        execute_single_tool(
                            id,
                            name,
                            input,
                            req.workspace_root.clone(),
                            project_ctx.clone(),
                            &self.symbol_indexes,
                            &req.protected_globs,
                            &event_tx,
                            &on_permission,
                            &on_spawn,
                            &req.after_tool,
                            &cancel,
                        )
                    });
                    let tool_results = join_all(futs).await;
                    let mut out = Vec::with_capacity(tool_results.len());
                    for res in tool_results {
                        out.push(res?);
                    }
                    out
                } else {
                    let mut out = Vec::with_capacity(tool_calls.len());
                    for (id, name, input) in tool_calls {
                        if cancel.is_cancelled() {
                            return Err(AgentError::Cancelled);
                        }
                        let block = execute_single_tool(
                            id,
                            name,
                            input,
                            req.workspace_root.clone(),
                            project_ctx.clone(),
                            &self.symbol_indexes,
                            &req.protected_globs,
                            &event_tx,
                            &on_permission,
                            &on_spawn,
                            &req.after_tool,
                            &cancel,
                        )
                        .await?;
                        out.push(block);
                    }
                    out
                };
                messages.push(LlmMessage {
                    role: MessageRole::User,
                    content: result_blocks,
                });
            }

            Err(AgentError::Protocol(format!(
                "native agent exceeded max_steps ({max_steps}) without completing"
            )))
        })
    }
}

impl NativeAgentBackend {
    async fn reconstruct_messages(
        &self,
        session_id: &str,
        current_prompt: &str,
    ) -> Result<Vec<LlmMessage>, AgentError> {
        let store = Arc::clone(&self.store);
        let sid = session_id.to_string();
        let events = tokio::task::spawn_blocking(move || store.events_since(&sid, 0))
            .await
            .map_err(|err| AgentError::Protocol(format!("failed to load history: {err}")))?
            .map_err(|err| AgentError::Protocol(format!("failed to load history: {err}")))?;

        let mut messages: Vec<LlmMessage> = Vec::new();
        let mut assistant_buf = String::new();

        for env in events {
            match env.event {
                // Feedback of a verification gate reached the model as a prompt.
                ServerEvent::UserMessage { content }
                | ServerEvent::VerificationFailed {
                    feedback: content, ..
                } => {
                    if !assistant_buf.is_empty() {
                        messages.push(LlmMessage {
                            role: MessageRole::Assistant,
                            content: vec![ContentBlock::Text {
                                text: std::mem::take(&mut assistant_buf),
                            }],
                        });
                    }
                    if let Some(last) = messages.last_mut()
                        && last.role == MessageRole::User
                        && let Some(ContentBlock::Text { text }) = last.content.last_mut()
                    {
                        text.push_str("\n\n");
                        text.push_str(&content);
                    } else {
                        messages.push(LlmMessage {
                            role: MessageRole::User,
                            content: vec![ContentBlock::Text { text: content }],
                        });
                    }
                }
                ServerEvent::TokenDelta { text } => {
                    assistant_buf.push_str(&text);
                }
                ServerEvent::ToolCallStarted { .. } => {
                    if !assistant_buf.is_empty() && !assistant_buf.ends_with('\n') {
                        assistant_buf.push('\n');
                    }
                }
                ServerEvent::TurnCompleted if !assistant_buf.is_empty() => {
                    messages.push(LlmMessage {
                        role: MessageRole::Assistant,
                        content: vec![ContentBlock::Text {
                            text: std::mem::take(&mut assistant_buf),
                        }],
                    });
                }
                _ => {}
            }
        }
        if !assistant_buf.is_empty() {
            messages.push(LlmMessage {
                role: MessageRole::Assistant,
                content: vec![ContentBlock::Text {
                    text: assistant_buf,
                }],
            });
        }

        // CoreEngine persists UserMessage right before invoking run_turn; avoid
        // duplicating the trailing user message if it already matches or ends with `current_prompt`.
        let already_tail = messages.last().is_some_and(|m| {
            m.role == MessageRole::User
                && matches!(m.content.as_slice(), [ContentBlock::Text { text }] if text == current_prompt || text.ends_with(&format!("\n\n{current_prompt}")))
        });
        if !already_tail {
            if let Some(last) = messages.last_mut()
                && last.role == MessageRole::User
                && let Some(ContentBlock::Text { text }) = last.content.last_mut()
            {
                text.push_str("\n\n");
                text.push_str(current_prompt);
            } else {
                messages.push(LlmMessage {
                    role: MessageRole::User,
                    content: vec![ContentBlock::Text {
                        text: current_prompt.to_string(),
                    }],
                });
            }
        }

        Ok(messages)
    }
}

#[allow(clippy::too_many_arguments)]
async fn execute_single_tool(
    call_id: String,
    tool_name: String,
    input: Value,
    workspace_root: PathBuf,
    project_ctx: ProjectContext,
    symbol_indexes: &SymbolIndexes,
    protected_globs: &[String],
    event_tx: &mpsc::Sender<BackendEvent>,
    on_permission: &PermissionCallback,
    on_spawn: &Option<ChildPidCallback>,
    after_tool: &Option<ToolResultCallback>,
    cancel: &CancellationToken,
) -> Result<ContentBlock, AgentError> {
    if cancel.is_cancelled() {
        return Err(AgentError::Cancelled);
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
        return Ok(ContentBlock::ToolResult {
            tool_use_id: call_id,
            content: format!("Permission denied: {message}"),
            is_error: true,
        });
    }

    let effective_input = match perm_reply {
        BackendPermissionReply::Allow {
            updated_input: Some(updated),
        } => updated,
        _ => input,
    };

    let input_summary = summarize_input(&effective_input);
    let _ = event_tx
        .send(BackendEvent::ToolCallStarted {
            call_id: call_id.clone(),
            tool_name: tool_name.clone(),
            input_summary,
        })
        .await;

    let (mut output, is_error) = run_tool_dispatch(
        &call_id,
        &tool_name,
        &effective_input,
        &workspace_root,
        project_ctx,
        symbol_indexes,
        protected_globs,
        event_tx,
        on_spawn,
        cancel,
    )
    .await;

    let summary = truncate_first_line(&output, 120);
    if let Some(after_tool) = after_tool
        && !is_error
        && let Some(note) = (after_tool.0)(tool_name, effective_input).await
    {
        output.push_str("\n\n");
        output.push_str(&note);
    }
    let _ = event_tx
        .send(BackendEvent::ToolCallCompleted {
            call_id: call_id.clone(),
            is_error,
            summary,
        })
        .await;

    if cancel.is_cancelled() {
        return Err(AgentError::Cancelled);
    }

    Ok(ContentBlock::ToolResult {
        tool_use_id: call_id,
        content: output,
        is_error,
    })
}

#[allow(clippy::too_many_arguments)]
async fn run_tool_dispatch(
    call_id: &str,
    tool_name: &str,
    input: &Value,
    workspace_root: &Path,
    project_ctx: ProjectContext,
    symbol_indexes: &SymbolIndexes,
    protected_globs: &[String],
    event_tx: &mpsc::Sender<BackendEvent>,
    on_spawn: &Option<ChildPidCallback>,
    cancel: &CancellationToken,
) -> (String, bool) {
    let ws = workspace_root.to_path_buf();
    let input_owned = input.clone();
    match tool_name {
        "read_file" => {
            spawn_tool_blocking(
                move || match serde_json::from_value::<ReadFileArgs>(input_owned) {
                    Ok(args) => match read_file(&ws, &args) {
                        Ok(out) => serde_json::to_string_pretty(&out)
                            .map(|s| (s, false))
                            .unwrap_or_else(|e| (e.to_string(), true)),
                        Err(e) => (e.to_string(), true),
                    },
                    Err(e) => (format!("invalid read_file arguments: {e}"), true),
                },
            )
            .await
        }
        "edit_file" => {
            spawn_tool_blocking(
                move || match serde_json::from_value::<EditFileArgs>(input_owned) {
                    Ok(args) => match edit_file(&ws, &args) {
                        Ok(out) => serde_json::to_string_pretty(&out)
                            .map(|s| (s, false))
                            .unwrap_or_else(|e| (e.to_string(), true)),
                        Err(e) => (e.to_string(), true),
                    },
                    Err(e) => (format!("invalid edit_file arguments: {e}"), true),
                },
            )
            .await
        }
        "write_file" => {
            spawn_tool_blocking(move || {
                match serde_json::from_value::<WriteFileArgs>(input_owned) {
                    Ok(args) => match write_file(&ws, &args) {
                        Ok(out) => serde_json::to_string_pretty(&out)
                            .map(|s| (s, false))
                            .unwrap_or_else(|e| (e.to_string(), true)),
                        Err(e) => (e.to_string(), true),
                    },
                    Err(e) => (format!("invalid write_file arguments: {e}"), true),
                }
            })
            .await
        }
        "search_files" => {
            spawn_tool_blocking(move || {
                match serde_json::from_value::<SearchFilesArgs>(input_owned) {
                    Ok(args) => match search_files(&ws, &args) {
                        Ok(out) => serde_json::to_string_pretty(&out)
                            .map(|s| (s, false))
                            .unwrap_or_else(|e| (e.to_string(), true)),
                        Err(e) => (e.to_string(), true),
                    },
                    Err(e) => (format!("invalid search_files arguments: {e}"), true),
                }
            })
            .await
        }
        "list_files" => {
            spawn_tool_blocking(move || {
                match serde_json::from_value::<ListFilesArgs>(input_owned) {
                    Ok(args) => match list_files(&ws, &args) {
                        Ok(out) => serde_json::to_string_pretty(&out)
                            .map(|s| (s, false))
                            .unwrap_or_else(|e| (e.to_string(), true)),
                        Err(e) => (e.to_string(), true),
                    },
                    Err(e) => (format!("invalid list_files arguments: {e}"), true),
                }
            })
            .await
        }
        "symbol_search" => match serde_json::from_value::<SymbolSearchArgs>(input_owned) {
            Ok(args) => match symbol_indexes.search(&ws, protected_globs, args).await {
                Ok(found) => {
                    let note = (!found.complete).then(|| {
                        "The index is not complete, so symbols may be missing.".to_string()
                    });
                    render_symbols(&found.symbols, note)
                }
                Err(e) => (redact_secrets(&e.to_string()), true),
            },
            Err(e) => (format!("invalid symbol_search arguments: {e}"), true),
        },
        "ast_outline" => {
            let globs = protected_globs.to_vec();
            spawn_tool_blocking(move || {
                match serde_json::from_value::<AstOutlineArgs>(input_owned) {
                    Ok(args) => match ast_outline(&ws, &args, &|rel| is_excluded(rel, &globs)) {
                        Ok(symbols) => {
                            let shown = &symbols[..symbols.len().min(MAX_OUTLINE_SYMBOLS)];
                            let omitted = symbols.len() - shown.len();
                            let note = (omitted > 0).then(|| {
                                format!("{omitted} more symbols not shown. Use `symbol_search` with this path.")
                            });
                            render_symbols(shown, note)
                        }
                        Err(e) => (redact_secrets(&e.to_string()), true),
                    },
                    Err(e) => (format!("invalid ast_outline arguments: {e}"), true),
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
                return (
                    "invalid load_skill arguments: missing 'name'".to_string(),
                    true,
                );
            };
            spawn_tool_blocking(move || match project_ctx.load_skill_body(&name) {
                Ok(Some(body)) => (body, false),
                Ok(None) => (format!("skill '{name}' not found"), true),
                Err(e) => (e.to_string(), true),
            })
            .await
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
                match run_shell(workspace_root, &args, on_output, spawn_hook, cancel.clone()).await
                {
                    Ok(out) => match serde_json::to_string_pretty(&out) {
                        Ok(s) => (s, out.timed_out || out.exit_code.is_some_and(|c| c != 0)),
                        Err(e) => (e.to_string(), true),
                    },
                    Err(e) => (e.to_string(), true),
                }
            }
            Err(e) => (format!("invalid run_shell arguments: {e}"), true),
        },
        other => (format!("unknown native tool: '{other}'"), true),
    }
}

async fn spawn_tool_blocking<F>(f: F) -> (String, bool)
where
    F: FnOnce() -> (String, bool) + Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .unwrap_or_else(|err| (format!("tool task failed: {err}"), true))
}

fn is_read_only_tool(name: &str) -> bool {
    matches!(
        name,
        "read_file"
            | "search_files"
            | "list_files"
            | "load_skill"
            | "symbol_search"
            | "ast_outline"
    )
}

fn summarize_input(input: &Value) -> String {
    if let Some(cmd) = input.get("command").and_then(Value::as_str) {
        return truncate_first_line(cmd, 120);
    }
    if let Some(path) = input.get("path").and_then(Value::as_str) {
        return truncate_first_line(path, 120);
    }
    if let Some(name) = input.get("name").and_then(Value::as_str) {
        return truncate_first_line(name, 120);
    }
    truncate_first_line(&input.to_string(), 120)
}

fn truncate_first_line(s: &str, max_chars: usize) -> String {
    let redacted = crate::permissions::redact_secrets(s);
    let first = redacted.lines().next().unwrap_or("");
    let mut iter = first.chars();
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
    vec![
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
    ]
}
