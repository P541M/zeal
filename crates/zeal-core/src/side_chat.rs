//! Side chat request construction, answering, and promotion into main turns.

use std::sync::Arc;
use tokio_util::sync::CancellationToken;
use zeal_agents::{AgentError, SideQuestion, SideReply};
use zeal_llm::LlmProvider;
use zeal_protocol::EventEnvelope;

/// Answers one side chat question without tools.
pub(crate) async fn answer(
    provider: Arc<dyn LlmProvider>,
    model: &str,
    events: &[EventEnvelope],
    question: &SideQuestion,
    cancel: CancellationToken,
) -> Result<SideReply, AgentError> {
    let _ = (provider, model, events, question, cancel);
    Err(AgentError::Unavailable(
        "side chat is not available yet".to_string(),
    ))
}
