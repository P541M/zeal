use crate::CoreError;
use crate::config::ZealConfig;
use crate::store::{EventStore, SessionRecord};
use std::sync::Arc;
use tokio::sync::{Mutex, broadcast};
use zeal_protocol::{ClientCommand, EventEnvelope, ServerEvent};

/// Default capacity of the live event broadcast channel.
const BROADCAST_CAPACITY: usize = 1024;

/// Result of executing a [`ClientCommand`] against [`CoreEngine`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandOutcome {
    Accepted {
        session_id: Option<String>,
    },
    Replay {
        session_id: String,
        events: Vec<EventEnvelope>,
    },
    Rejected {
        reason: String,
    },
}

/// Core session command processor backed by [`EventStore`] and live broadcast.
pub struct CoreEngine {
    store: Arc<EventStore>,
    /// Serializes SQLite writes + broadcast emission so broadcast consumers
    /// observe events in strictly monotonic `seq` order.
    write_lock: Mutex<()>,
    tx: broadcast::Sender<EventEnvelope>,
    config: ZealConfig,
}

impl CoreEngine {
    /// Creates a new [`CoreEngine`] wrapping `store` and `config`.
    #[must_use]
    pub fn new(store: EventStore, config: ZealConfig) -> Self {
        let (tx, _rx) = broadcast::channel(BROADCAST_CAPACITY);
        Self {
            store: Arc::new(store),
            write_lock: Mutex::new(()),
            tx,
            config,
        }
    }

    /// Returns the active [`ZealConfig`].
    #[must_use]
    pub fn config(&self) -> &ZealConfig {
        &self.config
    }

    /// Subscribes to live [`EventEnvelope`]s emitted after SQLite persistence.
    #[must_use]
    pub fn subscribe_broadcast(&self) -> broadcast::Receiver<EventEnvelope> {
        self.tx.subscribe()
    }

    /// Queries persisted events for `session_id` with `seq > last_seen_seq`.
    pub async fn events_since(
        &self,
        session_id: &str,
        last_seen_seq: u64,
    ) -> Result<Vec<EventEnvelope>, CoreError> {
        let store = Arc::clone(&self.store);
        let session_id = session_id.to_string();
        tokio::task::spawn_blocking(move || store.events_since(&session_id, last_seen_seq))
            .await
            .map_err(|err| CoreError::Internal(format!("blocking task failed: {err}")))?
    }

    /// Lists all persisted sessions.
    pub async fn list_sessions(&self) -> Result<Vec<SessionRecord>, CoreError> {
        let store = Arc::clone(&self.store);
        tokio::task::spawn_blocking(move || store.list_sessions())
            .await
            .map_err(|err| CoreError::Internal(format!("blocking task failed: {err}")))?
    }

    /// Handles a [`ClientCommand`], enforcing `allow_privileged` for privileged
    /// commands, persisting resulting events to SQLite, and broadcasting them
    /// after commit.
    pub async fn handle_command(
        &self,
        cmd: ClientCommand,
        allow_privileged: bool,
    ) -> Result<CommandOutcome, CoreError> {
        if cmd.is_privileged() && !allow_privileged {
            return Ok(CommandOutcome::Rejected {
                reason: "privileged command rejected for unprivileged caller".to_string(),
            });
        }

        match cmd {
            ClientCommand::CreateSession {
                workspace_root,
                title,
                ..
            } => {
                let _guard = self.write_lock.lock().await;
                let store = Arc::clone(&self.store);
                let (session_id, envelope) = tokio::task::spawn_blocking(move || {
                    let session = store.create_session(&workspace_root, title.as_deref())?;
                    let env = store.append_event(
                        &session.id,
                        None,
                        &ServerEvent::SessionCreated {
                            session_id: session.id.clone(),
                            title: session.title,
                        },
                    )?;
                    Ok::<_, CoreError>((session.id, env))
                })
                .await
                .map_err(|err| CoreError::Internal(format!("blocking task failed: {err}")))??;

                let _ = self.tx.send(envelope);
                Ok(CommandOutcome::Accepted {
                    session_id: Some(session_id),
                })
            }

            ClientCommand::SubscribeSession {
                session_id,
                last_seen_seq,
            } => {
                let events = self.events_since(&session_id, last_seen_seq).await?;
                Ok(CommandOutcome::Replay { session_id, events })
            }

            ClientCommand::SendMessage {
                session_id,
                content,
            } => {
                let mut turn_events = Vec::new();
                turn_events.push(ServerEvent::UserMessage {
                    content: content.clone(),
                });
                turn_events.push(ServerEvent::AgentStateChanged {
                    state: "streaming".to_string(),
                });
                for chunk in echo_chunks(&content) {
                    turn_events.push(ServerEvent::TokenDelta { text: chunk });
                }
                turn_events.push(ServerEvent::TurnCompleted);
                turn_events.push(ServerEvent::AgentStateChanged {
                    state: "idle".to_string(),
                });

                let _guard = self.write_lock.lock().await;
                for event in turn_events {
                    let store = Arc::clone(&self.store);
                    let sid = session_id.clone();
                    let envelope =
                        tokio::task::spawn_blocking(move || store.append_event(&sid, None, &event))
                            .await
                            .map_err(|err| {
                                CoreError::Internal(format!("blocking task failed: {err}"))
                            })??;
                    let _ = self.tx.send(envelope);
                }

                Ok(CommandOutcome::Accepted {
                    session_id: Some(session_id),
                })
            }

            ClientCommand::CancelTurn { session_id } => Ok(CommandOutcome::Accepted {
                session_id: Some(session_id),
            }),

            ClientCommand::SetAutonomyMode { session_id, mode } => {
                let _guard = self.write_lock.lock().await;
                let store = Arc::clone(&self.store);
                let sid = session_id.clone();
                let envelope = tokio::task::spawn_blocking(move || {
                    store.update_autonomy_mode(&sid, mode)?;
                    store.append_event(
                        &sid,
                        None,
                        &ServerEvent::SessionUpdated {
                            session_id: sid.clone(),
                            autonomy_mode: mode,
                            active_backend: zeal_protocol::BackendKind::Echo,
                            model: None,
                        },
                    )
                })
                .await
                .map_err(|err| CoreError::Internal(format!("blocking task failed: {err}")))??;

                let _ = self.tx.send(envelope);
                Ok(CommandOutcome::Accepted {
                    session_id: Some(session_id),
                })
            }

            ClientCommand::ListSessions
            | ClientCommand::ApprovePermission { .. }
            | ClientCommand::DenyPermission { .. }
            | ClientCommand::SetSessionBackend { .. }
            | ClientCommand::TrustWorkspace { .. }
            | ClientCommand::UpdateSettings { .. } => {
                Ok(CommandOutcome::Accepted { session_id: None })
            }
        }
    }
}

/// Splits the Phase 0 echo reply (`"echo: {content}"`) into one or more UTF-8
/// chunks whose concatenation equals `format!("echo: {content}")`.
fn echo_chunks(content: &str) -> Vec<String> {
    let full = format!("echo: {content}");
    let chunks: Vec<String> = full.split_inclusive(' ').map(str::to_string).collect();
    if chunks.is_empty() {
        vec![full]
    } else {
        chunks
    }
}
