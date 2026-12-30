//! Side questions: one request without tools, outside the queue of turns.

use super::turn_context::{MentionPlace, MentionUse};
use super::{
    CommandOutcome, CoreEngine, EngineShared, blocking, record_turn_usage, resolve_ledger_model,
    workspace_globs,
};
use crate::CoreError;
use crate::permissions::redact_secrets;
use crate::providers::ProviderId;
use crate::side_chat::promotable;
use crate::store::SessionRecord;
use crate::trust::WorkspaceTrust;
use crate::usage::TurnUsage;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tracing::warn;
use zeal_agents::{AgentBackend, AgentError, SideQuestion};
use zeal_protocol::{BackendKind, ServerEvent, SideChatTarget, explicit_model};

/// Running side question state for one session.
pub(super) struct RunningSideChat {
    cancel: CancellationToken,
    question_seq: Option<u64>,
    thread_id: Option<String>,
}

/// The running side question of each session.
pub(super) type SideChats = Arc<Mutex<HashMap<String, RunningSideChat>>>;

/// Maximum allowed length for a client-supplied side chat thread id.
const MAX_THREAD_ID_LEN: usize = 128;

/// Maximum allowed character length for a quoted message excerpt.
pub const MAX_SIDE_QUOTE_CHARS: usize = 8_000;

/// Maximum combined character length for a side question plus its quote.
pub const MAX_SIDE_COMBINED_CHARS: usize = 24_000;

/// Longest wait for cancelled side questions to store their end.
const END_WAIT: Duration = Duration::from_secs(2);

/// Tasks of side questions, so that a shutdown can wait for their last event.
pub(super) type SideTasks = Arc<Mutex<JoinSet<()>>>;

/// Allows one side question per session at a time.
struct SideClaim {
    running: SideChats,
    session_id: String,
    cancel: CancellationToken,
}

impl SideClaim {
    fn new(running: &SideChats, session_id: &str, thread_id: Option<String>) -> Option<Self> {
        let mut map = running.lock().ok()?;
        if map.contains_key(session_id) {
            return None;
        }
        let cancel = CancellationToken::new();
        map.insert(
            session_id.to_string(),
            RunningSideChat {
                cancel: cancel.clone(),
                question_seq: None,
                thread_id,
            },
        );
        Some(Self {
            running: Arc::clone(running),
            session_id: session_id.to_string(),
            cancel,
        })
    }

    fn set_question_seq(&self, seq: u64) {
        if let Ok(mut map) = self.running.lock()
            && let Some(entry) = map.get_mut(&self.session_id)
        {
            entry.question_seq = Some(seq);
        }
    }
}

impl Drop for SideClaim {
    fn drop(&mut self) {
        if let Ok(mut map) = self.running.lock() {
            map.remove(&self.session_id);
        }
    }
}

fn rejected(reason: impl Into<String>) -> CommandOutcome {
    CommandOutcome::Rejected {
        reason: reason.into(),
    }
}

fn explicit(value: Option<String>) -> Option<String> {
    explicit_model(value.as_deref()).map(str::to_string)
}

impl CoreEngine {
    pub(super) async fn ask_side_question(
        &self,
        session_id: String,
        content: String,
        fresh: bool,
        thread_id: Option<String>,
        quote: Option<String>,
        target: Option<SideChatTarget>,
    ) -> Result<CommandOutcome, CoreError> {
        if content.trim().is_empty() {
            return Ok(rejected("a side question must not be empty"));
        }
        let quote = quote
            .map(|q| q.trim().to_string())
            .filter(|q| !q.is_empty());
        if let Some(q) = quote.as_deref() {
            let q_chars = q.chars().count();
            if q_chars > MAX_SIDE_QUOTE_CHARS {
                return Ok(rejected(format!(
                    "quoted excerpt is too long ({q_chars} chars); shorten it to {MAX_SIDE_QUOTE_CHARS} chars or fewer"
                )));
            }
            let combined = q_chars.saturating_add(content.chars().count());
            if combined > MAX_SIDE_COMBINED_CHARS {
                return Ok(rejected(format!(
                    "question and quoted excerpt exceed {MAX_SIDE_COMBINED_CHARS} chars; shorten the quote and try again"
                )));
            }
        }
        let thread_id = thread_id
            .map(|id| id.trim().to_string())
            .filter(|id| !id.is_empty());
        if thread_id
            .as_deref()
            .is_some_and(|id| id.len() > MAX_THREAD_ID_LEN)
        {
            return Ok(rejected("side chat thread id is too long"));
        }
        let content = redact_secrets(&content);
        let quote = quote.map(|q| redact_secrets(&q));
        let Some(backend) = self.backends.get(BackendKind::Native) else {
            return Ok(rejected("side chat needs the native agent"));
        };
        let store = Arc::clone(&self.store);
        let sid = session_id.clone();
        let session = blocking(move || store.get_session(&sid)).await?;
        let root_use = match self.use_root(&session.workspace_root).await? {
            Ok(root_use) => root_use,
            Err(reason) => return Ok(rejected(reason)),
        };
        let shared = self.shared();
        let config = self.config();
        let (model, reasoning_effort) = match target {
            Some(target) if target.backend != BackendKind::Native => {
                let name = ProviderId::for_route(
                    target.backend,
                    None,
                    target.acp_agent.as_deref(),
                    &config,
                )
                .map_or_else(|| "this agent".to_string(), |id| id.label());
                return Ok(rejected(format!(
                    "side chat cannot use {name}. It runs on API models only. Choose an Anthropic, \
                     OpenAI or Gemini API model for this side chat; usage is billed to that API key."
                )));
            }
            Some(target) => (explicit(target.model), explicit(target.reasoning_effort)),
            None => (
                shared
                    .config
                    .side_chat
                    .model
                    .clone()
                    .filter(|model| !model.trim().is_empty())
                    .or_else(|| {
                        (session.active_backend == BackendKind::Native)
                            .then(|| session.model.clone())
                            .flatten()
                    }),
                None,
            ),
        };
        let model = model.unwrap_or_else(|| config.llm.default_model.clone());
        if let Some(off) = config.off_provider(BackendKind::Native, Some(&model), None) {
            // A chat that already talks to this provider may also ask it on the side.
            let main = ProviderId::for_route(
                session.active_backend,
                session.model.as_deref(),
                session.acp_agent.as_deref(),
                &config,
            );
            if main.as_ref() != Some(&off) || !self.chat_keeps(&session, &off).await? {
                return Ok(rejected(off.off_reason()));
            }
        }
        let Some(claim) = SideClaim::new(&self.side_chats, &session_id, thread_id.clone()) else {
            return Ok(rejected(
                "a side question is still running; cancel it or wait for its answer",
            ));
        };

        let route = SideChatTarget {
            backend: BackendKind::Native,
            model: Some(model),
            acp_agent: None,
            reasoning_effort,
        };
        let question = ServerEvent::SideChatQuestion {
            content: content.clone(),
            fresh,
            thread_id,
            quote,
            target: Some(route.clone()),
        };
        let sid = session_id.clone();
        let question_seq = shared
            .commit(move |store| {
                let envelope = store.append_event(&sid, None, &question)?;
                Ok(Some((envelope.seq, envelope)))
            })
            .await?
            .ok_or_else(|| CoreError::Internal("side question was not stored".to_string()))?;
        claim.set_question_seq(question_seq);

        let mut tasks = self
            .side_tasks
            .lock()
            .map_err(|_| CoreError::Internal("side chat lock poisoned".to_string()))?;
        while tasks.try_join_next().is_some() {}
        tasks.spawn(async move {
            let _root_use = root_use;
            answer_side_question(
                &shared,
                &session,
                backend,
                question_seq,
                content,
                route,
                claim,
            )
            .await;
        });
        drop(tasks);
        Ok(CommandOutcome::Accepted {
            session_id: Some(session_id),
        })
    }

    pub(super) fn cancel_side_question(
        &self,
        session_id: String,
        question_seq: Option<u64>,
    ) -> CommandOutcome {
        if let Ok(map) = self.side_chats.lock()
            && let Some(entry) = map.get(&session_id)
        {
            match question_seq {
                Some(expected) if entry.question_seq != Some(expected) => {
                    return rejected("running side chat question does not match that sequence");
                }
                None if entry.thread_id.is_some() => {
                    return rejected("running side chat belongs to a specific thread");
                }
                _ => entry.cancel.cancel(),
            }
        }
        CommandOutcome::Accepted {
            session_id: Some(session_id),
        }
    }

    /// Cancels all side questions and waits a moment until their end is stored.
    pub(super) async fn end_side_questions(&self) {
        if let Ok(map) = self.side_chats.lock() {
            for entry in map.values() {
                entry.cancel.cancel();
            }
        }
        let Ok(mut tasks) = self.side_tasks.lock().map(|mut t| std::mem::take(&mut *t)) else {
            return;
        };
        let all_ended = async { while tasks.join_next().await.is_some() {} };
        if tokio::time::timeout(END_WAIT, all_ended).await.is_err() {
            warn!("a side question did not end in time");
        }
    }

    pub(super) async fn promote_side_answer(
        &self,
        session_id: String,
        question_seq: Option<u64>,
    ) -> Result<CommandOutcome, CoreError> {
        let sid = session_id.clone();
        let refusal = Arc::new(Mutex::new(None));
        let refused = Arc::clone(&refusal);
        // Checked and stored under one lock, so that a rewind can't come between.
        let stored = self
            .shared()
            .commit(move |store| {
                store.get_session(&sid)?;
                let events = store.events_since(&sid, 0)?;
                match promotable(&events, question_seq) {
                    Ok(question_seq) => {
                        let event = ServerEvent::SideChatPromoted { question_seq };
                        let envelope = store.append_event(&sid, None, &event)?;
                        Ok(Some(((), envelope)))
                    }
                    Err(reason) => {
                        if let Ok(mut slot) = refused.lock() {
                            *slot = Some(reason);
                        }
                        Ok(None)
                    }
                }
            })
            .await?;
        if stored.is_some() {
            return Ok(CommandOutcome::Accepted {
                session_id: Some(session_id),
            });
        }
        let reason = refusal.lock().ok().and_then(|mut slot| slot.take());
        Ok(rejected(reason.unwrap_or_else(|| {
            "no side chat answer to promote".to_string()
        })))
    }
}

async fn answer_side_question(
    shared: &EngineShared,
    session: &SessionRecord,
    backend: Arc<dyn AgentBackend>,
    question_seq: u64,
    content: String,
    route: SideChatTarget,
    claim: SideClaim,
) {
    let cancel = claim.cancel.clone();
    let attachments = side_attachments(shared, session, &content, &cancel).await;
    let question = SideQuestion {
        session_id: session.id.clone(),
        question_seq,
        model: route.model.clone(),
        reasoning_effort: route.reasoning_effort,
        question: content,
        attachments,
    };
    let reply = async {
        let _cli = shared
            .queue
            .deps
            .backends
            .use_cli(backend.kind(), &cancel)
            .await?;
        backend.answer(question, cancel.clone()).await
    }
    .await;

    let mut usage = TurnUsage::default();
    let (text, ledger) = match reply {
        Ok(reply) => {
            for report in &reply.usage {
                usage.add(
                    report.input_tokens,
                    report.cached_tokens,
                    report.output_tokens,
                    report.cost_micros,
                );
            }
            let names = (Some(reply.provider), Some(reply.model));
            (reply.text, Some(names))
        }
        Err(AgentError::Cancelled) => (
            Err("cancelled".to_string()),
            Some(resolve_ledger_model(
                BackendKind::Native,
                route.model.as_deref(),
                &shared.config.llm.default_model,
            )),
        ),
        // Nothing was sent, for example because there is no API key.
        Err(err) => (Err(err.to_string()), None),
    };
    if let Some((provider, model)) = ledger {
        let incomplete = text.is_err() || usage.has_gaps();
        record_turn_usage(
            &shared.store,
            &session.id,
            BackendKind::Native,
            provider,
            model,
            usage,
            0,
            incomplete,
        )
        .await;
    }

    let (content, error) = match text {
        Ok(text) => (redact_secrets(&text), None),
        Err(reason) => (String::new(), Some(redact_secrets(&reason))),
    };
    // Released first, so that a client that sees the answer can ask again at once.
    drop(claim);
    let sid = session.id.clone();
    let stored = shared
        .commit(move |store| {
            // A rewind may have removed the question in the meantime.
            let live = store
                .events_since(&sid, question_seq.saturating_sub(1))?
                .first()
                .is_some_and(|env| env.seq == question_seq);
            if !live {
                return Ok(None);
            }
            let answer = ServerEvent::SideChatAnswer {
                question_seq,
                content,
                error,
            };
            let envelope = store.append_event(&sid, None, &answer)?;
            Ok(Some(((), envelope)))
        })
        .await;
    if let Err(err) = stored {
        warn!(session_id = %session.id, error = %err, "failed to store a side chat answer");
    }
}

/// Local mentions of a side question. They need no trust, only the protected paths.
async fn side_attachments(
    shared: &EngineShared,
    session: &SessionRecord,
    content: &str,
    cancel: &CancellationToken,
) -> Vec<String> {
    let store = Arc::clone(&shared.store);
    let root = session.workspace_root.clone();
    let broker = Arc::clone(&shared.broker);
    let globs = blocking(move || {
        let trust = WorkspaceTrust::evaluate(&store, &root);
        let latest = store.latest_workspace_protected_globs(&root)?;
        Ok(workspace_globs(&broker, &trust, latest))
    })
    .await;
    let globs = match globs {
        Ok(globs) => globs,
        Err(err) => {
            warn!(error = %err, "side question without mentions: protected paths are unknown");
            return Vec::new();
        }
    };
    shared
        .attach_mentions(
            &session.id,
            content,
            MentionPlace {
                root: Path::new(&session.workspace_root),
                protected_globs: &globs,
                cancel,
            },
            MentionUse::SideChat,
        )
        .await
}
