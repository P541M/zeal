//! Dedicated background `tokio` runtime bridge connecting `zeal-gui` to
//! `zeal-daemon` (IPC) or in-process `zeal-core` (`--no-daemon`).

use crate::GuiError;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;
use tokio::sync::mpsc as tokio_mpsc;
use tracing::{debug, warn};
use zeal_core::{CoreEngine, InProcessClient, ZealPaths};
use zeal_daemon::DaemonClient;
use zeal_protocol::{ClientCommand, ClientKind, EventEnvelope};

const COMMAND_CAPACITY: usize = 256;

enum BridgeTransport {
    Daemon(DaemonClient),
    InProcess {
        client: InProcessClient,
        engine: Arc<CoreEngine>,
    },
}

impl BridgeTransport {
    async fn send_command(&self, cmd: ClientCommand) -> Result<(), GuiError> {
        match self {
            Self::Daemon(client) => client.send_command(cmd).await.map_err(Into::into),
            Self::InProcess { client, .. } => client.send_command(cmd).await.map_err(Into::into),
        }
    }

    async fn recv_event(&mut self) -> Result<Option<EventEnvelope>, GuiError> {
        match self {
            Self::Daemon(client) => client.recv_event().await.map_err(Into::into),
            Self::InProcess { client, .. } => client.recv_event().await.map_err(Into::into),
        }
    }

    async fn shutdown(self) {
        // Dropping `DaemonClient` disconnects cleanly without stopping `zeal-daemon`
        // or cancelling any active agent turn. Only `--no-daemon` shuts down its
        // own in-process engine.
        if let Self::InProcess { client, engine } = self {
            drop(client);
            engine.shutdown().await;
        }
    }
}

/// Non-blocking bridge between the main-thread GPUI event loop and an async
/// `zeal-daemon` / `zeal-core` client living on its own OS thread.
pub struct GuiBridge {
    cmd_tx: Option<tokio_mpsc::Sender<ClientCommand>>,
    event_rx: Mutex<mpsc::Receiver<EventEnvelope>>,
    worker: Option<JoinHandle<()>>,
}

impl GuiBridge {
    /// Connects to an existing `zeal-daemon` or spawns one detached using `exe_path`.
    pub fn connect_daemon(paths: ZealPaths, exe_path: PathBuf) -> Result<Self, GuiError> {
        Self::spawn_with(move || {
            let rt = build_runtime()?;
            let client = rt.block_on(DaemonClient::connect_or_spawn(
                &paths,
                &exe_path,
                ClientKind::Gui,
            ))?;
            Ok((rt, BridgeTransport::Daemon(client)))
        })
    }

    /// Connects to an already-running `zeal-daemon` without auto-spawning.
    pub fn connect_daemon_existing(paths: ZealPaths) -> Result<Self, GuiError> {
        Self::spawn_with(move || {
            let rt = build_runtime()?;
            let client = rt.block_on(DaemonClient::connect(&paths, ClientKind::Gui))?;
            Ok((rt, BridgeTransport::Daemon(client)))
        })
    }

    /// Connects directly to an in-process `CoreEngine` for `--no-daemon` mode.
    pub fn connect_in_process(engine: Arc<CoreEngine>) -> Result<Self, GuiError> {
        Self::spawn_with(move || {
            let rt = build_runtime()?;
            let client = rt.block_on(InProcessClient::connect(Arc::clone(&engine)))?;
            Ok((rt, BridgeTransport::InProcess { client, engine }))
        })
    }

    fn spawn_with<F>(connect: F) -> Result<Self, GuiError>
    where
        F: FnOnce() -> Result<(tokio::runtime::Runtime, BridgeTransport), GuiError>
            + Send
            + 'static,
    {
        let (cmd_tx, mut cmd_rx) = tokio_mpsc::channel::<ClientCommand>(COMMAND_CAPACITY);
        let (event_tx, event_rx) = mpsc::channel::<EventEnvelope>();
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), GuiError>>(1);

        let worker = std::thread::Builder::new()
            .name("zeal-gui-bridge".to_string())
            .spawn(move || {
                let (rt, mut transport) = match connect() {
                    Ok(pair) => {
                        let _ = ready_tx.send(Ok(()));
                        pair
                    }
                    Err(err) => {
                        let _ = ready_tx.send(Err(err));
                        return;
                    }
                };

                rt.block_on(async move {
                    loop {
                        tokio::select! {
                            maybe_cmd = cmd_rx.recv() => {
                                let Some(cmd) = maybe_cmd else {
                                    debug!("zeal-gui bridge command channel closed; disconnecting");
                                    break;
                                };
                                if let Err(err) = transport.send_command(cmd).await {
                                    warn!(error = %err, "failed to send command from zeal-gui bridge");
                                    break;
                                }
                            }
                            recv_res = transport.recv_event() => {
                                match recv_res {
                                    Ok(Some(envelope)) => {
                                        if event_tx.send(envelope).is_err() {
                                            debug!("zeal-gui bridge event receiver dropped");
                                            break;
                                        }
                                    }
                                    Ok(None) => {
                                        debug!("zeal-gui bridge transport closed by peer");
                                        break;
                                    }
                                    Err(err) => {
                                        warn!(error = %err, "zeal-gui bridge transport recv error");
                                        break;
                                    }
                                }
                            }
                        }
                    }
                    transport.shutdown().await;
                });
            })
            .map_err(|err| GuiError::Bridge(format!("failed to spawn bridge thread: {err}")))?;

        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                cmd_tx: Some(cmd_tx),
                event_rx: Mutex::new(event_rx),
                worker: Some(worker),
            }),
            Ok(Err(err)) => {
                let _ = worker.join();
                Err(err)
            }
            Err(_) => {
                let _ = worker.join();
                Err(GuiError::Bridge(
                    "bridge thread exited before signaling readiness".to_string(),
                ))
            }
        }
    }

    /// Queues a [`ClientCommand`] for asynchronous delivery without blocking the UI thread.
    pub fn send(&self, cmd: ClientCommand) -> Result<(), GuiError> {
        let Some(tx) = self.cmd_tx.as_ref() else {
            return Err(GuiError::Bridge("bridge is closed".to_string()));
        };
        tx.try_send(cmd)
            .map_err(|err| GuiError::Bridge(format!("failed to queue command: {err}")))
    }

    /// Returns the next buffered [`EventEnvelope`] immediately if available.
    #[must_use]
    pub fn try_recv_event(&self) -> Option<EventEnvelope> {
        self.event_rx.lock().ok()?.try_recv().ok()
    }

    /// Waits up to `timeout` for the next [`EventEnvelope`].
    #[must_use]
    pub fn recv_event_timeout(&self, timeout: Duration) -> Option<EventEnvelope> {
        self.event_rx.lock().ok()?.recv_timeout(timeout).ok()
    }
}

impl Drop for GuiBridge {
    fn drop(&mut self) {
        // Close command channel so the bridge task exits cleanly and drops the client
        // without killing `zeal-daemon`.
        self.cmd_tx.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn build_runtime() -> Result<tokio::runtime::Runtime, GuiError> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|err| GuiError::Bridge(format!("failed to build tokio runtime: {err}")))
}
