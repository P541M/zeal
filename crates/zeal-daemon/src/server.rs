//! Authenticated local IPC daemon server.

use crate::auth::{ChildPidRegistry, ControlToken};
use crate::ipc::{IpcListener, IpcStream};
use crate::{BUSY_PREFIX, DaemonError, UPDATED_MESSAGE};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncWriteExt, WriteHalf};
use tokio::sync::{RwLock, broadcast, mpsc};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::{Instant, sleep_until, timeout};
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};
use zeal_core::terminal::TerminalFollower;
use zeal_core::{CommandOutcome, CoreEngine, EngineActivity, ZealPaths, replace_owner_only_file};
use zeal_protocol::{
    ClientCommand, EventEnvelope, Hello, HelloResponse, PROTOCOL_VERSION, ServerEvent, read_frame,
    write_frame,
};

fn idle_expired(
    since: &mut Option<Instant>,
    limit: Option<Duration>,
    clients: bool,
    activity: EngineActivity,
    queued: bool,
) -> bool {
    if clients || queued || activity != EngineActivity::default() {
        *since = None;
        return false;
    }
    limit.is_some_and(|duration| since.get_or_insert_with(Instant::now).elapsed() >= duration)
}

/// Capacity of the per-connection decoded command channel.
const CONNECTION_CMD_CAPACITY: usize = 256;

/// Longest time the engine gets to end its work when the daemon stops.
const ENGINE_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(8);
/// How long clients get to close their connection after the engine ended.
const CLOSE_GRACE: Duration = Duration::from_secs(2);
/// Longest wait for a client to take the stop notice.
const NOTICE_TIMEOUT: Duration = Duration::from_secs(1);
/// Longest wait for running commands before the daemon counts them as work.
const COMMAND_WAIT: Duration = Duration::from_secs(5);
/// Answer to every command once the daemon stops.
const STOPPING: &str = "Zeal is stopping.";

/// The state of stopping, shared by the accept loop and every connection.
#[derive(Default)]
struct Stopping {
    /// A client asked the daemon to stop.
    requested: CancellationToken,
    /// Every client is told, and commands are refused.
    announced: CancellationToken,
    /// The engine ended and the endpoint is released.
    finished: CancellationToken,
    /// Read while a command runs, so that the check for running work sees what it starts.
    commands: RwLock<()>,
}

impl Stopping {
    fn refuses_commands(&self) -> bool {
        self.requested.is_cancelled() || self.announced.is_cancelled()
    }

    /// Accepts a request to stop, or says why work keeps the daemon running.
    async fn request(&self, engine: &CoreEngine, force: bool) -> Result<(), String> {
        // Held until the request is accepted, so that no command starts work in between.
        let _no_commands = if force {
            None
        } else {
            let Ok(guard) = timeout(COMMAND_WAIT, self.commands.write()).await else {
                return Err(format!("{BUSY_PREFIX} a command is still running."));
            };
            let activity = engine.activity().await;
            if activity != EngineActivity::default() {
                return Err(busy_text(activity));
            }
            Some(guard)
        };
        self.requested.cancel();
        Ok(())
    }
}

fn busy_text(activity: EngineActivity) -> String {
    let count = |n: usize, what: &str| {
        let plural = if n == 1 { "" } else { "s" };
        format!("{n} {what}{plural}")
    };
    format!(
        "{BUSY_PREFIX} {}, {} and {}.",
        count(activity.turns, "running turn"),
        count(activity.tasks, "running task"),
        count(activity.terminals, "open terminal")
    )
}

/// Aborts the task when the connection ends in any way.
struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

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
        // A client can read this file while the daemon starts, and must not see it empty.
        replace_owner_only_file(&paths.control_token_file, control_token.as_str().as_bytes())?;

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

    /// Runs the daemon until `shutdown` is cancelled or a client asks it to stop. Then
    /// tells every client, ends the engine's work and releases the endpoint.
    pub async fn serve(self, shutdown: CancellationToken) -> Result<(), DaemonError> {
        let Self {
            paths,
            engine,
            mut listener,
            control_token,
            child_registry,
        } = self;
        debug!(endpoint = %paths.ipc_endpoint, "zeal-daemon IPC server listening");

        engine.start_task_queue().await;
        let idle_limit = engine
            .config()
            .daemon
            .idle_shutdown_secs
            .filter(|secs| *secs != 0)
            .map(Duration::from_secs);
        let mut idle_since = None;
        let stopping = Arc::new(Stopping::default());
        let mut connections = JoinSet::new();
        let update_checks = AbortOnDrop(tokio::spawn({
            let engine = Arc::clone(&engine);
            async move { engine.run_update_checks().await }
        }));

        loop {
            if idle_limit.is_some() {
                let connected = !connections.is_empty();
                let queued = !connected && engine.has_queued_tasks().await.unwrap_or(true);
                let activity = if connected || queued {
                    EngineActivity::default()
                } else {
                    engine.activity().await
                };
                if idle_expired(&mut idle_since, idle_limit, connected, activity, queued) {
                    break;
                }
            }
            // Recheck detached work once a second until the idle countdown can begin.
            let delay = idle_since
                .zip(idle_limit)
                .map_or(Duration::from_secs(1), |(start, limit)| {
                    limit.saturating_sub(start.elapsed())
                });
            tokio::select! {
                () = tokio::time::sleep(delay), if idle_limit.is_some() && connections.is_empty() => {}
                () = shutdown.cancelled() => break,
                () = stopping.requested.cancelled() => break,
                Some(_) = connections.join_next(), if !connections.is_empty() => {}
                accept_res = listener.accept() => {
                    match accept_res {
                        Ok(stream) => {
                            let peer_pid = match stream.peer_pid() {
                                Ok(pid) => pid,
                                Err(err) => {
                                    warn!(error = %err, "failed to read IPC peer PID; closing connection");
                                    continue;
                                }
                            };

                            connections.spawn(handle_connection(
                                stream,
                                peer_pid,
                                Arc::clone(&engine),
                                control_token.clone(),
                                Arc::clone(&child_registry),
                                Arc::clone(&stopping),
                            ));
                        }
                        Err(err) => {
                            warn!(error = %err, "IPC accept error");
                        }
                    }
                }
            }
        }

        debug!("zeal-daemon shutting down");
        drop(update_checks);
        stopping.announced.cancel();
        if timeout(ENGINE_SHUTDOWN_TIMEOUT, engine.shutdown())
            .await
            .is_err()
        {
            warn!("the engine did not end in time");
        }
        drop(listener);
        stopping.finished.cancel();
        let drained = timeout(CLOSE_GRACE + NOTICE_TIMEOUT, async {
            while connections.join_next().await.is_some() {}
        })
        .await;
        if drained.is_err() {
            // A client that does not read must not keep the daemon alive.
            connections.shutdown().await;
        }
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
    stopping: Arc<Stopping>,
) {
    let (mut reader, mut writer) = tokio::io::split(stream);

    // 1. Authenticate via Hello handshake before accepting any ClientCommand.
    let hello: Hello = tokio::select! {
        () = stopping.announced.cancelled() => return,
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
        // Clients of other versions show this text as it is.
        let reason = format!(
            "{UPDATED_MESSAGE} (unsupported protocol version {} (expected {PROTOCOL_VERSION}))",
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
    let mut browser_rx = engine.subscribe_browser_events();
    // Dropped with the connection, which ends what it watches.
    let mut watcher = engine.browser_watcher();
    // Dropped with the connection, revoking caller-bound previews.
    let caller = engine.register_client(hello.client_kind);

    // Dedicated cancel-safe reader task so `tokio::select!` never drops
    // `read_frame` mid-frame.
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<ClientCommand>(CONNECTION_CMD_CAPACITY);
    let mut reader_task = AbortOnDrop(tokio::spawn(async move {
        while let Ok(Some(cmd)) = read_frame::<_, ClientCommand>(&mut reader).await {
            if cmd_tx.send(cmd).await.is_err() {
                break;
            }
        }
    }));

    // Active session subscriptions mapped to their highest delivered sequence number.
    let mut subscriptions: HashMap<String, u64> = HashMap::new();
    // Highest sequence number already delivered to this client per session.
    let mut delivered_seq: HashMap<String, u64> = HashMap::new();
    let mut terminals = TerminalFollower::default();
    let mut told_to_stop = false;
    let mut asked_to_stop = false;
    let mut close_at: Option<Instant> = None;

    loop {
        tokio::select! {
            () = stopping.announced.cancelled(), if !told_to_stop => {
                told_to_stop = true;
                let notice = EventEnvelope {
                    session_id: String::new(),
                    seq: 0,
                    event: ServerEvent::DaemonStopping {
                        reason: STOPPING.to_string(),
                    },
                };
                if !matches!(
                    timeout(NOTICE_TIMEOUT, write_frame(&mut writer, &notice)).await,
                    Ok(Ok(()))
                ) {
                    break;
                }
            }

            () = stopping.finished.cancelled(), if close_at.is_none() => {
                // The client that asked waits for the end of the connection.
                if asked_to_stop {
                    break;
                }
                close_at = Some(Instant::now() + CLOSE_GRACE);
            }

            () = sleep_until(close_at.unwrap_or_else(Instant::now)), if close_at.is_some() => {
                break;
            }

            maybe_cmd = cmd_rx.recv() => {
                let Some(cmd) = maybe_cmd else {
                    break;
                };

                match cmd {
                    ClientCommand::ShutdownDaemon { force } => {
                        let refused = if !allow_privileged {
                            Some("privileged command rejected for unprivileged caller".to_string())
                        } else if stopping.refuses_commands() {
                            Some(STOPPING.to_string())
                        } else {
                            stopping.request(&engine, force).await.err()
                        };
                        match refused {
                            Some(reason) => {
                                if !send_rejected(&mut writer, reason).await {
                                    return;
                                }
                            }
                            None => asked_to_stop = true,
                        }
                    }

                    _ if stopping.refuses_commands() => {
                        if !send_rejected(&mut writer, STOPPING.to_string()).await {
                            return;
                        }
                    }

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
                                engine.note_session_open(caller.id(), &session_id);
                                subscriptions.insert(session_id.clone(), high_water);
                                for env in events {
                                    if env.seq > high_water {
                                        high_water = env.seq;
                                        subscriptions.insert(session_id.clone(), high_water);
                                        delivered_seq.insert(session_id.clone(), high_water);
                                        if write_frame(&mut writer, &env).await.is_err() {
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
                                    return;
                                }
                            }
                            Err(err) => {
                                if !send_rejected(&mut writer, err.to_string()).await {
                                    return;
                                }
                            }
                        }
                    }

                    other_cmd => {
                        if allow_privileged && !watcher.forward(&other_cmd) {
                            continue;
                        }
                        let is_create_session =
                            matches!(other_cmd, ClientCommand::CreateSession { .. });
                        let is_get_settings = matches!(other_cmd, ClientCommand::GetSettings);

                        let outcome = {
                            let _running = stopping.commands.read().await;
                            if stopping.refuses_commands() {
                                Ok(CommandOutcome::Rejected {
                                    reason: STOPPING.to_string(),
                                })
                            } else {
                                engine
                                    .handle_command_from_caller(
                                        other_cmd,
                                        allow_privileged,
                                        caller.id(),
                                    )
                                    .await
                            }
                        };
                        match outcome {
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
                                                        if write_frame(&mut writer, &env)
                                                            .await
                                                            .is_err()
                                                        {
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
                                                    && write_frame(&mut writer, &created)
                                                        .await
                                                        .is_err()
                                                {
                                                    return;
                                                }
                                            }
                                            Err(err) => {
                                                if !send_rejected(&mut writer, err.to_string())
                                                    .await
                                                {
                                                    return;
                                                }
                                            }
                                        }
                                    } else if let Ok(events) = engine.events_since(&sid, 0).await
                                        && let Some(created) = events.into_iter().find(|env| {
                                            matches!(env.event, ServerEvent::SessionCreated { .. })
                                        })
                                        && write_frame(&mut writer, &created).await.is_err()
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
                                        if write_frame(&mut writer, &env).await.is_err() {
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
                                    return;
                                }
                                // After the settings, which the client may wait for.
                                if is_get_settings
                                    && let Some(env) = engine.stored_update()
                                    && write_frame(&mut writer, &env).await.is_err()
                                {
                                    return;
                                }
                            }
                            Ok(CommandOutcome::Rejected { reason }) => {
                                if !send_rejected(&mut writer, reason).await {
                                    return;
                                }
                            }
                            Err(err) => {
                                if !send_rejected(&mut writer, err.to_string()).await {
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
                                return;
                            }
                        } else if let Some(high_water) =
                            subscriptions.get_mut(&envelope.session_id)
                            && envelope.seq > *high_water
                        {
                            *high_water = envelope.seq;
                            delivered_seq.insert(envelope.session_id.clone(), envelope.seq);
                            if write_frame(&mut writer, &envelope).await.is_err() {
                                return;
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        // Settings and provider login statuses are not in the store, so lost
                        // updates are sent again.
                        if allow_privileged {
                            if let Some(envelope) = engine.missed_settings().await
                                && write_frame(&mut writer, &envelope).await.is_err()
                            {
                                return;
                            }
                            for envelope in engine.missed_provider_logins() {
                                if write_frame(&mut writer, &envelope).await.is_err() {
                                    return;
                                }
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
                                            if write_frame(&mut writer, &env).await.is_err() {
                                                return;
                                            }
                                        }
                                    }
                                }
                                Err(err) => {
                                    if !send_rejected(&mut writer, err.to_string()).await {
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
                            return;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        // A slow client loses old output, but must not miss that a terminal
                        // ended. Persisted events are on their own channel.
                        for env in engine.catch_up_terminals(&terminals) {
                            terminals.note(&env.event);
                            if write_frame(&mut writer, &env).await.is_err() {
                                return;
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => {}
                }
            }

            browser_res = browser_rx.recv(), if allow_privileged => {
                match browser_res {
                    Ok(envelope) => {
                        if subscriptions.contains_key(&envelope.session_id)
                            && write_frame(&mut writer, &envelope).await.is_err()
                        {
                            return;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        // Lost frames are replaced by newer ones; a lost status is not.
                        for session_id in subscriptions.keys() {
                            if let Some(envelope) = engine.browser_status(session_id)
                                && write_frame(&mut writer, &envelope).await.is_err()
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

    // Wait for the reader, so that the connection is closed when this task ends.
    reader_task.0.abort();
    let _ = (&mut reader_task.0).await;
    let _ = writer.shutdown().await;
}

#[cfg(test)]
mod idle_tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn idle_requires_an_uninterrupted_timeout() {
        let mut since = None;
        let timeout = Some(Duration::from_secs(10));
        let idle = EngineActivity::default();
        for (clients, activity, queued) in [
            (true, idle, false),
            (false, EngineActivity { turns: 1, ..idle }, false),
            (false, EngineActivity { tasks: 1, ..idle }, false),
            (false, idle, true),
        ] {
            assert!(!idle_expired(&mut since, timeout, false, idle, false));
            tokio::time::advance(Duration::from_secs(10)).await;
            assert!(!idle_expired(
                &mut since, timeout, clients, activity, queued
            ));
        }
        assert!(!idle_expired(&mut since, timeout, false, idle, false));
        tokio::time::advance(Duration::from_secs(10)).await;
        assert!(idle_expired(&mut since, timeout, false, idle, false));
        assert!(!idle_expired(&mut since, None, false, idle, false));
    }
}
