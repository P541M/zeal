use crate::CoreError;
use crate::engine::{CallerGuard, CommandOutcome, CoreEngine};
use crate::terminal::TerminalFollower;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{broadcast, mpsc};
use zeal_protocol::{ClientCommand, ClientKind, EventEnvelope, ServerEvent};

/// Capacity of the client-to-engine command channel.
const COMMAND_CHANNEL_CAPACITY: usize = 256;

/// Capacity of the engine-to-client event channel.
const EVENT_CHANNEL_CAPACITY: usize = 1024;

/// In-process transport client for `--no-daemon` mode.
///
/// Mirrors the async command/event interface of the daemon IPC client so UI
/// frontends (`zeal-tui`, `zeal-gui`) can wrap both in a thin enum without
/// `async-trait`.
pub struct InProcessClient {
    cmd_tx: mpsc::Sender<ClientCommand>,
    event_rx: mpsc::Receiver<EventEnvelope>,
}

impl InProcessClient {
    /// Connects a new in-process client to `engine`, spawning a background
    /// task that bridges commands and deduplicated session event streams.
    pub async fn connect(engine: Arc<CoreEngine>) -> Result<Self, CoreError> {
        Self::connect_as(engine, ClientKind::Tui).await
    }

    /// Like [`Self::connect`], for a client of another kind.
    pub async fn connect_as(engine: Arc<CoreEngine>, kind: ClientKind) -> Result<Self, CoreError> {
        let broadcast_rx = engine.subscribe_broadcast();
        let terminal_rx = engine.subscribe_terminal_events();
        let browser_rx = engine.subscribe_browser_events();
        let (cmd_tx, cmd_rx) = mpsc::channel(COMMAND_CHANNEL_CAPACITY);
        let (event_tx, event_rx) = mpsc::channel(EVENT_CHANNEL_CAPACITY);

        let caller = engine.register_client(kind);

        tokio::spawn(run_transport_loop(
            engine,
            caller,
            broadcast_rx,
            terminal_rx,
            browser_rx,
            cmd_rx,
            event_tx,
        ));

        Ok(Self { cmd_tx, event_rx })
    }

    /// Sends a [`ClientCommand`] to the underlying [`CoreEngine`].
    pub async fn send_command(&self, cmd: ClientCommand) -> Result<(), CoreError> {
        self.cmd_tx
            .send(cmd)
            .await
            .map_err(|_| CoreError::Internal("in-process transport closed".to_string()))
    }

    /// Receives the next [`EventEnvelope`] for this client, or `None` if the
    /// transport has closed cleanly.
    pub async fn recv_event(&mut self) -> Result<Option<EventEnvelope>, CoreError> {
        Ok(self.event_rx.recv().await)
    }
}

async fn send_rejected(event_tx: &mpsc::Sender<EventEnvelope>, reason: String) -> bool {
    event_tx
        .send(EventEnvelope {
            session_id: String::new(),
            seq: 0,
            event: ServerEvent::CommandRejected { reason },
        })
        .await
        .is_ok()
}

async fn run_transport_loop(
    engine: Arc<CoreEngine>,
    caller: CallerGuard,
    mut broadcast_rx: broadcast::Receiver<EventEnvelope>,
    mut terminal_rx: broadcast::Receiver<EventEnvelope>,
    mut browser_rx: broadcast::Receiver<EventEnvelope>,
    mut cmd_rx: mpsc::Receiver<ClientCommand>,
    event_tx: mpsc::Sender<EventEnvelope>,
) {
    // Active session subscriptions mapped to their highest delivered sequence number.
    let mut subscriptions: HashMap<String, u64> = HashMap::new();
    // Highest sequence number already delivered to this client per session (including
    // `SessionCreated` forwarded from `CreateSession` prior to `SubscribeSession`).
    let mut delivered_seq: HashMap<String, u64> = HashMap::new();
    let mut terminals = TerminalFollower::default();
    let mut watcher = engine.browser_watcher();

    loop {
        tokio::select! {
            maybe_cmd = cmd_rx.recv() => {
                let Some(cmd) = maybe_cmd else {
                    break;
                };

                match cmd {
                    replay_cmd @ (ClientCommand::SubscribeSession { .. }
                    | ClientCommand::ResyncSession { .. }) => {
                        let (session_id, last_seen_seq, from_start) = match replay_cmd {
                            ClientCommand::SubscribeSession {
                                session_id,
                                last_seen_seq,
                            } => (session_id, last_seen_seq, false),
                            ClientCommand::ResyncSession { session_id } => (session_id, 0, true),
                            _ => continue,
                        };
                        let already_seen = subscriptions
                            .get(&session_id)
                            .copied()
                            .unwrap_or(0)
                            .max(delivered_seq.get(&session_id).copied().unwrap_or(0));
                        let mut high_water = if from_start {
                            0
                        } else {
                            last_seen_seq.max(already_seen)
                        };

                        // `broadcast_rx` is already subscribed before this query, so any
                        // events committed during or after `events_since` will be caught
                        // by the live broadcast arm and deduplicated via `high_water`.
                        match engine.events_since(&session_id, high_water).await {
                            Ok(events) => {
                                engine.note_session_open(caller.id(), &session_id);
                                subscriptions.insert(session_id.clone(), high_water);
                                for env in events {
                                    if env.seq > high_water {
                                        high_water = env.seq;
                                        subscriptions.insert(session_id.clone(), high_water);
                                        delivered_seq.insert(session_id.clone(), high_water);
                                        if event_tx.send(env).await.is_err() {
                                            return;
                                        }
                                    }
                                }
                                high_water = high_water.max(already_seen);
                                subscriptions.insert(session_id.clone(), high_water);
                                delivered_seq.insert(session_id.clone(), high_water);
                                let replay_done = EventEnvelope {
                                    session_id: session_id.clone(),
                                    seq: high_water,
                                    event: ServerEvent::ReplayComplete {
                                        session_id,
                                        last_seq: high_water,
                                    },
                                };
                                if event_tx.send(replay_done).await.is_err() {
                                    return;
                                }
                            }
                            Err(err) => {
                                if !send_rejected(&event_tx, err.to_string()).await {
                                    return;
                                }
                            }
                        }
                    }

                    other_cmd => {
                        if !watcher.forward(&other_cmd) {
                            continue;
                        }
                        let is_create_session =
                            matches!(other_cmd, ClientCommand::CreateSession { .. });
                        let is_get_settings = matches!(other_cmd, ClientCommand::GetSettings);

                        match engine
                            .handle_command_from_caller(other_cmd, true, caller.id())
                            .await
                        {
                            Ok(CommandOutcome::Accepted { session_id }) => {
                                if is_create_session
                                    && let Some(sid) = session_id
                                {
                                    if !subscriptions.contains_key(&sid) {
                                        let already_delivered =
                                            delivered_seq.get(&sid).copied().unwrap_or(0);
                                        match engine.events_since(&sid, already_delivered).await {
                                            Ok(events) if !events.is_empty() => {
                                                let mut high_water = already_delivered;
                                                for env in events {
                                                    if env.seq > high_water {
                                                        high_water = env.seq;
                                                        delivered_seq
                                                            .insert(sid.clone(), high_water);
                                                        if event_tx.send(env).await.is_err() {
                                                            return;
                                                        }
                                                    }
                                                }
                                            }
                                            Ok(_) => {
                                                if let Ok(events) =
                                                    engine.events_since(&sid, 0).await
                                                    && let Some(created) =
                                                        events.into_iter().find(|env| {
                                                            matches!(
                                                                env.event,
                                                                ServerEvent::SessionCreated { .. }
                                                            )
                                                        })
                                                    && event_tx.send(created).await.is_err()
                                                {
                                                    return;
                                                }
                                            }
                                            Err(err) => {
                                                if !send_rejected(&event_tx, err.to_string()).await
                                                {
                                                    return;
                                                }
                                            }
                                        }
                                    } else if let Ok(events) = engine.events_since(&sid, 0).await
                                        && let Some(created) = events.into_iter().find(|env| {
                                            matches!(env.event, ServerEvent::SessionCreated { .. })
                                        })
                                        && event_tx.send(created).await.is_err()
                                    {
                                        return;
                                    }
                                }
                            }
                            Ok(CommandOutcome::Replay { session_id, events }) => {
                                let mut high_water =
                                    delivered_seq.get(&session_id).copied().unwrap_or(0);
                                for env in events {
                                    if env.seq > high_water {
                                        high_water = env.seq;
                                        delivered_seq.insert(session_id.clone(), high_water);
                                        if event_tx.send(env).await.is_err() {
                                            return;
                                        }
                                    }
                                }
                            }
                            Ok(CommandOutcome::Sessions(sessions)) => {
                                let env = EventEnvelope {
                                    session_id: String::new(),
                                    seq: 0,
                                    event: ServerEvent::SessionList { sessions },
                                };
                                if event_tx.send(env).await.is_err() {
                                    return;
                                }
                            }
                            Ok(CommandOutcome::Direct(event)) => {
                                terminals.note(&event);
                                let env = EventEnvelope {
                                    session_id: String::new(),
                                    seq: 0,
                                    event,
                                };
                                if event_tx.send(env).await.is_err() {
                                    return;
                                }
                                // After the settings, which the client may wait for.
                                if is_get_settings
                                    && let Some(env) = engine.stored_update()
                                    && event_tx.send(env).await.is_err()
                                {
                                    return;
                                }
                            }
                            Ok(CommandOutcome::Rejected { reason }) => {
                                if !send_rejected(&event_tx, reason).await {
                                    return;
                                }
                            }
                            Err(err) => {
                                if !send_rejected(&event_tx, err.to_string()).await {
                                    return;
                                }
                            }
                        }
                    }
                }
            }

            recv_res = broadcast_rx.recv() => {
                match recv_res {
                    Ok(envelope) => {
                        let is_global = envelope.session_id.is_empty() && envelope.seq == 0;
                        if is_global {
                            if event_tx.send(envelope).await.is_err() {
                                return;
                            }
                        } else if let Some(high_water) =
                            subscriptions.get_mut(&envelope.session_id)
                            && envelope.seq > *high_water
                        {
                            *high_water = envelope.seq;
                            delivered_seq.insert(envelope.session_id.clone(), envelope.seq);
                            if event_tx.send(envelope).await.is_err() {
                                return;
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        // Settings and provider login statuses are not in the store, so lost
                        // updates are sent again.
                        if let Some(envelope) = engine.missed_settings().await
                            && event_tx.send(envelope).await.is_err()
                        {
                            return;
                        }
                        for envelope in engine.missed_provider_logins() {
                            if event_tx.send(envelope).await.is_err() {
                                return;
                            }
                        }
                        let session_ids: Vec<(String, u64)> = subscriptions
                            .iter()
                            .map(|(sid, seq)| (sid.clone(), *seq))
                            .collect();
                        for (sid, mut high_water) in session_ids {
                            match engine.events_since(&sid, high_water).await {
                                Ok(events) => {
                                    for env in events {
                                        if env.seq > high_water {
                                            high_water = env.seq;
                                            subscriptions.insert(sid.clone(), high_water);
                                            delivered_seq.insert(sid.clone(), high_water);
                                            if event_tx.send(env).await.is_err() {
                                                return;
                                            }
                                        }
                                    }
                                }
                                Err(err) => {
                                    if !send_rejected(&event_tx, err.to_string()).await {
                                        return;
                                    }
                                }
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        break;
                    }
                }
            }

            term_res = terminal_rx.recv() => {
                match term_res {
                    Ok(envelope) => {
                        let base_session_id = envelope
                            .session_id
                            .split("--term-")
                            .next()
                            .unwrap_or(&envelope.session_id);
                        if !subscriptions.contains_key(&envelope.session_id)
                            && !subscriptions.contains_key(base_session_id)
                        {
                            continue;
                        }
                        terminals.note(&envelope.event);
                        if event_tx.send(envelope).await.is_err() {
                            return;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        // A slow client loses old output, but must not miss that a terminal
                        // ended. Persisted events are on their own channel.
                        for env in engine.catch_up_terminals(&terminals) {
                            terminals.note(&env.event);
                            if event_tx.send(env).await.is_err() {
                                return;
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => {}
                }
            }

            browser_res = browser_rx.recv() => {
                match browser_res {
                    Ok(envelope) => {
                        if subscriptions.contains_key(&envelope.session_id)
                            && event_tx.send(envelope).await.is_err()
                        {
                            return;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        // Lost frames are replaced by newer ones; a lost status is not.
                        for session_id in subscriptions.keys() {
                            if let Some(envelope) = engine.browser_status(session_id)
                                && event_tx.send(envelope).await.is_err()
                            {
                                return;
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => {}
                }
            }
        }
    }
}
