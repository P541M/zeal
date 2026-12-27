//! Authenticated local IPC daemon server.

use crate::DaemonError;
use crate::auth::{ChildPidRegistry, ControlToken};
use crate::ipc::{IpcListener, IpcStream};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::io::{AsyncWriteExt, WriteHalf};
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};
use zeal_core::terminal::TerminalFollower;
use zeal_core::{CommandOutcome, CoreEngine, ZealPaths, write_owner_only_file};
use zeal_protocol::{
    ClientCommand, EventEnvelope, Hello, HelloResponse, PROTOCOL_VERSION, ServerEvent, read_frame,
    write_frame,
};

/// Capacity of the per-connection decoded command channel.
const CONNECTION_CMD_CAPACITY: usize = 256;

/// Local IPC server that authenticates clients via [`ControlToken`], checks
/// peer-PID ancestry against [`ChildPidRegistry`], and bridges [`CoreEngine`].
pub struct DaemonServer {
    paths: ZealPaths,
    engine: Arc<CoreEngine>,
    listener: IpcListener,
    control_token: ControlToken,
    child_registry: Arc<ChildPidRegistry>,
}

impl DaemonServer {
    /// Binds the platform IPC listener, generates a fresh 256-bit
    /// [`ControlToken`], and writes it with owner-only permissions to
    /// `paths.control_token_file`.
    pub fn bind(paths: ZealPaths, engine: Arc<CoreEngine>) -> Result<Self, DaemonError> {
        paths.ensure_dirs()?;
        let listener = IpcListener::bind(&paths.ipc_endpoint)?;
        let control_token = ControlToken::generate();
        write_owner_only_file(&paths.control_token_file, control_token.as_str().as_bytes())?;

        let child_registry = Arc::new(ChildPidRegistry::new());
        let hook_registry = Arc::clone(&child_registry);
        engine.set_child_pid_hook(Arc::new(move |pid| {
            hook_registry.register_child(pid);
        }));
        let exit_registry = Arc::clone(&child_registry);
        engine.set_child_pid_exit_hook(Arc::new(move |pid| {
            exit_registry.unregister_child(pid);
        }));

        Ok(Self {
            paths,
            engine,
            listener,
            control_token,
            child_registry,
        })
    }

    /// Returns the shared [`ChildPidRegistry`] for tracking daemon-spawned
    /// child processes.
    #[must_use]
    pub fn child_registry(&self) -> Arc<ChildPidRegistry> {
        Arc::clone(&self.child_registry)
    }

    /// Returns a reference to the active [`ControlToken`].
    #[must_use]
    pub fn control_token(&self) -> &ControlToken {
        &self.control_token
    }

    /// Returns the [`ZealPaths`] bound by this server.
    #[must_use]
    pub fn paths(&self) -> &ZealPaths {
        &self.paths
    }

    /// Runs the IPC accept loop until `shutdown` is cancelled.
    pub async fn serve(mut self, shutdown: CancellationToken) -> Result<(), DaemonError> {
        debug!(endpoint = %self.paths.ipc_endpoint, "zeal-daemon IPC server listening");

        loop {
            tokio::select! {
                () = shutdown.cancelled() => {
                    debug!("zeal-daemon shutting down");
                    break;
                }
                accept_res = self.listener.accept() => {
                    match accept_res {
                        Ok(stream) => {
                            let peer_pid = match stream.peer_pid() {
                                Ok(pid) => pid,
                                Err(err) => {
                                    warn!(error = %err, "failed to read IPC peer PID; closing connection");
                                    continue;
                                }
                            };

                            let engine = Arc::clone(&self.engine);
                            let token = self.control_token.clone();
                            let registry = Arc::clone(&self.child_registry);
                            let conn_shutdown = shutdown.child_token();

                            tokio::spawn(async move {
                                handle_connection(
                                    stream,
                                    peer_pid,
                                    engine,
                                    token,
                                    registry,
                                    conn_shutdown,
                                )
                                .await;
                            });
                        }
                        Err(err) => {
                            warn!(error = %err, "IPC accept error");
                        }
                    }
                }
            }
        }

        self.engine.shutdown().await;
        Ok(())
    }
}

async fn send_rejected(writer: &mut WriteHalf<IpcStream>, reason: String) -> bool {
    write_frame(
        writer,
        &EventEnvelope {
            session_id: String::new(),
            seq: 0,
            event: ServerEvent::CommandRejected { reason },
        },
    )
    .await
    .is_ok()
}

async fn handle_connection(
    stream: IpcStream,
    peer_pid: u32,
    engine: Arc<CoreEngine>,
    control_token: ControlToken,
    child_registry: Arc<ChildPidRegistry>,
    shutdown: CancellationToken,
) {
    let (mut reader, mut writer) = tokio::io::split(stream);

    // 1. Authenticate via Hello handshake before accepting any ClientCommand.
    let hello: Hello = tokio::select! {
        () = shutdown.cancelled() => return,
        res = read_frame(&mut reader) => match res {
            Ok(Some(hello)) => hello,
            Ok(None) => return,
            Err(err) => {
                debug!(peer_pid, error = %err, "failed to read Hello frame");
                return;
            }
        }
    };

    if hello.protocol_version != PROTOCOL_VERSION {
        let reason = format!(
            "unsupported protocol version {} (expected {PROTOCOL_VERSION})",
            hello.protocol_version
        );
        let _ = write_frame(&mut writer, &HelloResponse::Rejected { reason }).await;
        let _ = writer.shutdown().await;
        return;
    }

    if !control_token.verify(&hello.control_token) {
        let _ = write_frame(
            &mut writer,
            &HelloResponse::Rejected {
                reason: "invalid control token".to_string(),
            },
        )
        .await;
        let _ = writer.shutdown().await;
        return;
    }

    if write_frame(
        &mut writer,
        &HelloResponse::Accepted {
            daemon_pid: std::process::id(),
        },
    )
    .await
    .is_err()
    {
        return;
    }

    debug!(
        peer_pid,
        client_kind = ?hello.client_kind,
        protocol_version = hello.protocol_version,
        "authenticated IPC client"
    );

    // 2. Determine privilege level from peer-PID ancestry (D18).
    let allow_privileged = !child_registry.is_descendant(peer_pid);

    // Subscribe to live broadcast before processing any commands so
    // subscribe-before-replay deduplication has zero gap.
    let mut broadcast_rx = engine.subscribe_broadcast();
    let mut terminal_rx = engine.subscribe_terminal_events();

    // Dedicated cancel-safe reader task so `tokio::select!` never drops
    // `read_frame` mid-frame.
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<ClientCommand>(CONNECTION_CMD_CAPACITY);
    let reader_task = tokio::spawn(async move {
        while let Ok(Some(cmd)) = read_frame::<_, ClientCommand>(&mut reader).await {
            if cmd_tx.send(cmd).await.is_err() {
                break;
            }
        }
    });

    // Active session subscriptions mapped to their highest delivered sequence number.
    let mut subscriptions: HashMap<String, u64> = HashMap::new();
    // Highest sequence number already delivered to this client per session.
    let mut delivered_seq: HashMap<String, u64> = HashMap::new();
    let mut terminals = TerminalFollower::default();

    loop {
        tokio::select! {
            () = shutdown.cancelled() => {
                break;
            }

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

                        match engine.events_since(&session_id, high_water).await {
                            Ok(events) => {
                                subscriptions.insert(session_id.clone(), high_water);
                                for env in events {
                                    if env.seq > high_water {
                                        high_water = env.seq;
                                        subscriptions.insert(session_id.clone(), high_water);
                                        delivered_seq.insert(session_id.clone(), high_water);
                                        if write_frame(&mut writer, &env).await.is_err() {
                                            reader_task.abort();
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
                                if write_frame(&mut writer, &replay_done).await.is_err() {
                                    reader_task.abort();
                                    return;
                                }
                            }
                            Err(err) => {
                                if !send_rejected(&mut writer, err.to_string()).await {
                                    reader_task.abort();
                                    return;
                                }
                            }
                        }
                    }

                    other_cmd => {
                        let is_create_session =
                            matches!(other_cmd, ClientCommand::CreateSession { .. });

                        match engine.handle_command(other_cmd, allow_privileged).await {
                            Ok(CommandOutcome::Accepted { session_id }) => {
                                if is_create_session
                                    && let Some(sid) = session_id
                                    && !subscriptions.contains_key(&sid)
                                {
                                    let already_delivered =
                                        delivered_seq.get(&sid).copied().unwrap_or(0);
                                    match engine.events_since(&sid, already_delivered).await {
                                        Ok(events) => {
                                            let mut high_water = already_delivered;
                                            for env in events {
                                                if env.seq > high_water {
                                                    high_water = env.seq;
                                                    delivered_seq.insert(sid.clone(), high_water);
                                                    if write_frame(&mut writer, &env).await.is_err() {
                                                        reader_task.abort();
                                                        return;
                                                    }
                                                }
                                            }
                                        }
                                        Err(err) => {
                                            if !send_rejected(&mut writer, err.to_string()).await {
                                                reader_task.abort();
                                                return;
                                            }
                                        }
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
                                        if write_frame(&mut writer, &env).await.is_err() {
                                            reader_task.abort();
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
                                if write_frame(&mut writer, &env).await.is_err() {
                                    reader_task.abort();
                                    return;
                                }
                            }
                            Ok(CommandOutcome::Direct(event)) => {
                                if event.is_privileged() && !allow_privileged {
                                    if !send_rejected(
                                        &mut writer,
                                        "privileged event cannot be delivered to a child process"
                                            .to_string(),
                                    )
                                    .await
                                    {
                                        reader_task.abort();
                                        return;
                                    }
                                    continue;
                                }
                                terminals.note(&event);
                                let env = EventEnvelope {
                                    session_id: String::new(),
                                    seq: 0,
                                    event,
                                };
                                if write_frame(&mut writer, &env).await.is_err() {
                                    reader_task.abort();
                                    return;
                                }
                            }
                            Ok(CommandOutcome::Rejected { reason }) => {
                                if !send_rejected(&mut writer, reason).await {
                                    reader_task.abort();
                                    return;
                                }
                            }
                            Err(err) => {
                                if !send_rejected(&mut writer, err.to_string()).await {
                                    reader_task.abort();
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
                        if envelope.event.is_privileged() && !allow_privileged {
                            continue;
                        }
                        let is_global = envelope.session_id.is_empty() && envelope.seq == 0;
                        if is_global {
                            if write_frame(&mut writer, &envelope).await.is_err() {
                                reader_task.abort();
                                return;
                            }
                        } else if let Some(high_water) =
                            subscriptions.get_mut(&envelope.session_id)
                            && envelope.seq > *high_water
                        {
                            *high_water = envelope.seq;
                            delivered_seq.insert(envelope.session_id.clone(), envelope.seq);
                            if write_frame(&mut writer, &envelope).await.is_err() {
                                reader_task.abort();
                                return;
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        // Settings are not in the store, so a lost change is sent again.
                        if allow_privileged
                            && let Some(envelope) = engine.missed_settings().await
                            && write_frame(&mut writer, &envelope).await.is_err()
                        {
                            reader_task.abort();
                            return;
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
                                            if write_frame(&mut writer, &env).await.is_err() {
                                                reader_task.abort();
                                                return;
                                            }
                                        }
                                    }
                                }
                                Err(err) => {
                                    if !send_rejected(&mut writer, err.to_string()).await {
                                        reader_task.abort();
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

            term_res = terminal_rx.recv(), if allow_privileged => {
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
                        if write_frame(&mut writer, &envelope).await.is_err() {
                            reader_task.abort();
                            return;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        // A slow client loses old output, but must not miss that a terminal
                        // ended. Persisted events are on their own channel.
                        for env in engine.catch_up_terminals(&terminals) {
                            terminals.note(&env.event);
                            if write_frame(&mut writer, &env).await.is_err() {
                                reader_task.abort();
                                return;
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => {}
                }
            }
        }
    }

    reader_task.abort();
    let _ = writer.shutdown().await;
}
