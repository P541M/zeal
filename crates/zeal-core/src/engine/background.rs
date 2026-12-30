//! Permissions, usage and events of turns that run outside a chat.

use super::*;
use crate::trust::ProjectPolicy;

pub(crate) enum Role {
    Queue(Arc<TaskQueueScheduler>),
    Child(String),
    Reviewer(String),
}

pub(crate) struct Permissions {
    pub store: Arc<EventStore>,
    pub broker: Option<Arc<PermissionBroker>>,
    pub mode: AutonomyMode,
    pub policy: ProjectPolicy,
    pub session_id: String,
    pub backend: BackendKind,
    pub role: Role,
    pub root: PathBuf,
    pub cancel: CancellationToken,
    pub on_spawn: Option<ChildPidCallback>,
}

impl Permissions {
    pub fn callback(mut self) -> PermissionCallback {
        let hooks = self
            .broker
            .as_ref()
            .and_then(|b| {
                b.hooks_dir
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone()
            })
            .map(|dir| HookSet::load_global(&dir))
            .transpose()
            .map(|global| {
                let mut hooks = global.unwrap_or_default();
                hooks.extend(std::mem::take(&mut self.policy.hooks));
                hooks
            });
        let context = Arc::new((self, hooks));
        Arc::new(move |query| {
            let context = context.clone();
            Box::pin(async move {
                let (permissions, hooks) = context.as_ref();
                permissions.decide(query, hooks).await
            })
        })
    }

    async fn evaluate(
        &self,
        req: &ToolPermissionRequest,
        input: &serde_json::Value,
        hooks: &Result<HookSet, String>,
    ) -> BrokerVerdict {
        let Some(broker) = &self.broker else {
            return BrokerVerdict::Deny {
                reason: "no permission broker configured for delegated child".into(),
                rule_matched: "missing_broker".into(),
            };
        };
        if matches!(self.role, Role::Reviewer(_))
            && !matches!(req.action, ToolActionKind::Read | ToolActionKind::Search)
        {
            return BrokerVerdict::Deny {
                reason: "cross-agent reviewer runs in strict read-only Plan mode".into(),
                rule_matched: "review:read_only".into(),
            };
        }
        let verdict =
            broker.evaluate_with_overlay(self.mode, &self.root, req, &self.policy.overlay);
        if matches!(verdict, BrokerVerdict::Deny { .. }) {
            return verdict;
        }
        let Ok(hooks) = hooks else {
            return BrokerVerdict::Deny {
                reason: "could not load global hooks".into(),
                rule_matched: "hook:load".into(),
            };
        };
        for hook in hooks
            .stage(HookStage::PreTool)
            .filter(|h| h.applies_to(&req.tool_name, req.action.as_str()))
        {
            let ctx = HookContext {
                session_id: &self.session_id,
                workspace_root: &self.root,
                tool: Some((&req.tool_name, input)),
            };
            let outcome = run_hook(hook, ctx, self.on_spawn.as_ref(), &self.cancel).await;
            if !outcome.ok {
                return BrokerVerdict::Deny {
                    reason: format!("blocked by hook '{}': {}", hook.name, outcome.detail),
                    rule_matched: format!("hook:{}", hook.name),
                };
            }
        }
        verdict
    }

    async fn decide(
        &self,
        query: BackendPermissionQuery,
        hooks: &Result<HookSet, String>,
    ) -> BackendPermissionReply {
        let (action, target_paths, command) = if self.backend == BackendKind::Native {
            PermissionBroker::classify_native_tool(&query.tool_name, &query.input, &self.root)
        } else {
            PermissionBroker::classify_tool(&query.tool_name, &query.input, &self.root)
        };
        let backend = self.backend.as_str().to_string();
        let raw = query.input.to_string();
        let raw_args_json =
            crate::permissions::storable_args(&backend, &query.tool_name, &raw).into_owned();
        let safe_input = crate::permissions::is_browser_call(&backend, &query.tool_name)
            .then(|| serde_json::from_str(&raw_args_json).unwrap_or_default());
        let req = ToolPermissionRequest {
            session_id: self.session_id.clone(),
            agent_id: match &self.role {
                Role::Queue(_) => None,
                Role::Child(id) | Role::Reviewer(id) => Some(id.clone()),
            },
            backend,
            tool_name: query.tool_name.clone(),
            action,
            target_paths,
            command,
            raw_args_json,
        };
        let verdict = self
            .evaluate(&req, safe_input.as_ref().unwrap_or(&query.input), hooks)
            .await;
        let target = match &self.role {
            Role::Queue(queue) => PermissionTarget::Task {
                queue,
                workspace_root: &self.root,
            },
            _ => PermissionTarget::Unattended,
        };
        resolve_permission(&self.store, req, query, verdict, &self.cancel, target).await
    }
}

/// Records what a background turn used.
pub(crate) struct Ledger {
    pub store: Arc<EventStore>,
    pub session_id: String,
    pub backend: BackendKind,
    pub model: Option<String>,
    pub default_model: String,
}

impl Ledger {
    /// Waits for `completed` once the backend sends no more events. Without an answer,
    /// whoever started the turn is gone, and it counts as incomplete.
    pub async fn record(self, usage: TurnUsage, completed: oneshot::Receiver<bool>) {
        let completed = completed.await.unwrap_or(false);
        let (provider, model) =
            resolve_ledger_model(self.backend, self.model.as_deref(), &self.default_model);
        let incomplete = !completed || usage.has_gaps();
        record_turn_usage(
            &self.store,
            &self.session_id,
            self.backend,
            provider,
            model,
            usage,
            1,
            incomplete,
        )
        .await;
    }
}

/// Adds the numbers of a usage report to `usage`. Other events change nothing.
pub(crate) fn add_usage(usage: &mut TurnUsage, event: &BackendEvent) {
    if let BackendEvent::UsageUpdated {
        input_tokens,
        cached_tokens,
        output_tokens,
        cost_micros,
        ..
    } = event
    {
        usage.add(*input_tokens, *cached_tokens, *output_tokens, *cost_micros);
    }
}

/// What clients see of `event` and the store keeps, without secrets. `None` for events that
/// need more than being passed on, or that say nothing. Answer and thinking text comes from
/// [`RedactedEvents`], which has redacted it.
pub(crate) fn client_event(event: BackendEvent) -> Option<ServerEvent> {
    Some(match event {
        BackendEvent::ThinkingDelta(text) => ServerEvent::ThinkingDelta { text },
        BackendEvent::TokenDelta(text) => ServerEvent::TokenDelta { text },
        BackendEvent::ToolCallStarted {
            call_id,
            tool_name,
            input_summary,
            target,
            detail,
        } => {
            let is_browser = browser::bridge_tool(&tool_name).is_some();
            ServerEvent::ToolCallStarted {
                call_id,
                // An external agent summarizes its input, typed text and all.
                input_summary: if is_browser {
                    String::new()
                } else {
                    zeal_protocol::sanitize_single_line_text(&redact_secrets(&input_summary))
                },
                target: if is_browser {
                    None
                } else {
                    target.map(|t| zeal_protocol::sanitize_single_line_text(&redact_secrets(&t)))
                },
                detail: if is_browser {
                    None
                } else {
                    detail.map(|d| zeal_protocol::sanitize_terminal_text(&redact_secrets(&d)))
                },
                tool_name,
            }
        }
        BackendEvent::ToolCallOutput {
            call_id,
            chunk,
            is_error,
        } => ServerEvent::ToolCallOutput {
            call_id,
            chunk: zeal_protocol::sanitize_terminal_text(&redact_secrets(&chunk)),
            is_error,
        },
        BackendEvent::ToolCallCompleted {
            call_id,
            is_error,
            summary,
            status,
            output,
            total_output_bytes,
            truncated,
        } => ServerEvent::ToolCallCompleted {
            call_id,
            is_error,
            summary: zeal_protocol::sanitize_single_line_text(&redact_secrets(&summary)),
            status: Some(status),
            duration_ms: None,
            output_preview: output
                .map(|o| zeal_protocol::sanitize_terminal_text(&redact_secrets(&o))),
            total_output_bytes,
            truncated,
            has_more_output: false,
        },
        BackendEvent::UsageUpdated {
            input_tokens,
            cached_tokens,
            output_tokens,
            cost_micros,
            context_window_tokens,
        } => {
            [
                input_tokens,
                cached_tokens,
                output_tokens,
                cost_micros,
                context_window_tokens,
            ]
            .iter()
            .any(Option::is_some)
            .then_some(())?;
            ServerEvent::UsageUpdated {
                input_tokens,
                cached_tokens,
                output_tokens,
                cost_micros,
                context_window_tokens,
            }
        }
        BackendEvent::ContextCompacted {
            summary,
            through_seq,
            tokens_before,
            tokens_after,
            automatic,
        } => ServerEvent::ContextCompacted {
            summary: redact_secrets(&summary),
            through_seq,
            tokens_before,
            tokens_after,
            automatic,
        },
        BackendEvent::ContextCompactionFailed { reason } => ServerEvent::ContextCompactionFailed {
            reason: redact_secrets(&reason),
        },
        BackendEvent::ContextTainted { source } => ServerEvent::ContextTainted {
            source: redact_secrets(&source),
        },
        BackendEvent::PlanUpdated {
            explanation,
            entries,
        } => {
            let entries: Vec<zeal_protocol::PlanEntry> = entries
                .into_iter()
                .map(|e| zeal_protocol::PlanEntry {
                    content: zeal_protocol::sanitize_single_line_text(&redact_secrets(&e.content)),
                    status: e.status,
                    active_form: e
                        .active_form
                        .map(|s| zeal_protocol::sanitize_single_line_text(&redact_secrets(&s)))
                        .filter(|s| !s.is_empty()),
                })
                .filter(|e| !e.content.is_empty())
                .collect();
            if entries.is_empty() {
                return None;
            }
            ServerEvent::PlanUpdated {
                explanation: explanation
                    .map(|s| zeal_protocol::sanitize_single_line_text(&redact_secrets(&s)))
                    .filter(|s| !s.is_empty()),
                entries,
            }
        }
        BackendEvent::ExternalSessionId(_)
        | BackendEvent::ModelReported(_)
        | BackendEvent::RateLimitHit { .. }
        | BackendEvent::TurnCompleted => return None,
    })
}

/// Sanitizes a raw provider-reported model ID: redacts secrets, collapses to a single
/// line, trims, and caps at 200 characters on a char boundary. Returns `None` if empty.
pub(crate) fn sanitize_reported_model(raw: &str) -> Option<String> {
    let clean = zeal_protocol::sanitize_single_line_text(&redact_secrets(raw));
    let trimmed = clean.trim();
    if trimmed.is_empty() {
        return None;
    }
    let capped = match trimmed.char_indices().nth(200) {
        Some((end, _)) => trimmed[..end].trim_end(),
        None => trimmed,
    };
    if capped.is_empty() {
        None
    } else {
        Some(capped.to_string())
    }
}
