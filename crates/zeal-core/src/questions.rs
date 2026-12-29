//! Questions to the user, and what of them must not be stored.

use crate::permissions::redact_secrets;
use crate::store::EventStore;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use tokio::sync::broadcast;
use tracing::warn;
use zeal_protocol::{EventEnvelope, PermissionRequestDetails, ServerEvent};

/// Full detail of open questions that must not be stored, by request id.
#[derive(Clone, Default)]
pub(crate) struct LiveQuestions(Arc<Mutex<HashMap<String, String>>>);

impl LiveQuestions {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, String>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn add(&self, request_id: &str, detail: String) -> LiveQuestion {
        self.lock().insert(request_id.to_string(), detail);
        LiveQuestion {
            questions: self.clone(),
            request_id: request_id.to_string(),
        }
    }

    /// Gives the open questions in `events` their full detail back.
    pub(crate) fn restore(&self, events: &mut [EventEnvelope]) {
        let live = self.lock();
        if live.is_empty() {
            return;
        }
        for envelope in events {
            if let ServerEvent::PermissionRequested {
                request_id, detail, ..
            } = &mut envelope.event
                && let Some(full) = live.get(request_id)
            {
                detail.clone_from(full);
            }
        }
    }
}

/// An open question. Its full detail is forgotten when this is dropped, also when whoever
/// asked goes away without an answer.
#[must_use]
pub(crate) struct LiveQuestion {
    questions: LiveQuestions,
    request_id: String,
}

impl Drop for LiveQuestion {
    fn drop(&mut self) {
        self.questions.lock().remove(&self.request_id);
    }
}

pub(crate) struct Question {
    pub session_id: String,
    pub request_id: String,
    pub tool_name: String,
    pub summary: String,
    pub detail: String,
    /// The detail that is stored, if `detail` must not be.
    pub stored_detail: Option<String>,
    /// Structured metadata for full client-side reviewability.
    pub details: Option<PermissionRequestDetails>,
}

/// Stores and sends a `PermissionRequested`. With a `stored_detail`, `detail` reaches the
/// clients of this run of the engine but is never written.
pub(crate) async fn ask(
    store: &Arc<EventStore>,
    write_lock: &tokio::sync::Mutex<()>,
    tx: &broadcast::Sender<EventEnvelope>,
    questions: &LiveQuestions,
    question: Question,
) -> Option<LiveQuestion> {
    let session_id = question.session_id;
    let shown = redact_secrets(&question.detail);
    // Known before the row exists, so that a replay never shows less than a live client.
    let live = question
        .stored_detail
        .is_some()
        .then(|| questions.add(&question.request_id, shown.clone()));
    let row = ServerEvent::PermissionRequested {
        request_id: question.request_id,
        session_id: session_id.clone(),
        tool_name: question.tool_name,
        summary: question.summary,
        detail: question.stored_detail.unwrap_or_else(|| shown.clone()),
        details: question.details,
    };
    let _guard = write_lock.lock().await;
    let (store, session) = (Arc::clone(store), session_id.clone());
    match tokio::task::spawn_blocking(move || store.append_event(&session, None, &row)).await {
        Ok(Ok(mut envelope)) => {
            if let ServerEvent::PermissionRequested { detail, .. } = &mut envelope.event {
                *detail = shown;
            }
            let _ = tx.send(envelope);
        }
        Ok(Err(err)) => warn!(session_id, error = %err, "failed to persist event"),
        Err(err) => warn!(session_id, error = %err, "failed to persist event"),
    }
    live
}
