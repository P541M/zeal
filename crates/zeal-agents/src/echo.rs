//! Deterministic echo backend used for Phase 0 compatibility, tests, and `--backend echo`.

use crate::{
    AgentBackend, AgentError, BackendEvent, BackendTurnRequest, ChildPidCallback,
    PermissionCallback,
};
use std::future::Future;
use std::pin::Pin;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use zeal_protocol::BackendKind;

/// Simple backend that echoes the prompt back in word-sized chunks.
#[derive(Debug, Default, Clone, Copy)]
pub struct EchoBackend;

impl EchoBackend {
    /// Creates a new [`EchoBackend`].
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl AgentBackend for EchoBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Echo
    }

    fn run_turn<'a>(
        &'a self,
        req: BackendTurnRequest,
        event_tx: mpsc::Sender<BackendEvent>,
        _on_permission: PermissionCallback,
        _on_spawn: Option<ChildPidCallback>,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>> {
        Box::pin(async move {
            for chunk in echo_chunks(&req.prompt) {
                if cancel.is_cancelled() {
                    return Err(AgentError::Cancelled);
                }
                if event_tx
                    .send(BackendEvent::TokenDelta(chunk))
                    .await
                    .is_err()
                {
                    return Err(AgentError::Cancelled);
                }
            }
            if cancel.is_cancelled() {
                return Err(AgentError::Cancelled);
            }
            let _ = event_tx.send(BackendEvent::TurnCompleted).await;
            Ok(())
        })
    }
}

fn echo_chunks(content: &str) -> Vec<String> {
    let full = format!("echo: {content}");
    let chunks: Vec<String> = full.split_inclusive(' ').map(str::to_string).collect();
    if chunks.is_empty() {
        vec![full]
    } else {
        chunks
    }
}
