//! Authenticated local IPC client and daemon auto-spawn helper.

use crate::ipc::{self, IpcStream};
use crate::{BUSY_PREFIX, DaemonError};
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::io::WriteHalf;
use tokio::sync::{Mutex, mpsc};
use tokio::task::JoinHandle;
use zeal_core::ZealPaths;
use zeal_core::paths::{ENV_CONFIG_DIR, ENV_IPC_ENDPOINT, ENV_STATE_DIR};
use zeal_protocol::{
    ClientCommand, ClientKind, EventEnvelope, Hello, HelloResponse, PROTOCOL_VERSION, ServerEvent,
    read_frame, write_frame,
};

/// Maximum duration to wait for an auto-spawned daemon to accept connections.
const SPAWN_TIMEOUT: Duration = Duration::from_secs(3);

/// Initial retry interval while waiting for an auto-spawned daemon.
const SPAWN_INITIAL_BACKOFF: Duration = Duration::from_millis(25);

/// Maximum retry interval while waiting for an auto-spawned daemon.
const SPAWN_MAX_BACKOFF: Duration = Duration::from_millis(100);

/// Capacity of the background IPC reader event channel.
const EVENT_CHANNEL_CAPACITY: usize = 1024;

/// Result of [`DaemonClient::stop_daemon`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopOutcome {
    NotRunning,
    Stopped,
    /// The daemon keeps running because of the work it names.
    Busy(String),
}

/// Authenticated IPC client connected to a running `zeal-daemon`.
pub struct DaemonClient {
    event_rx: mpsc::Receiver<Result<EventEnvelope, DaemonError>>,
    reader_task: JoinHandle<()>,
    writer: Mutex<WriteHalf<IpcStream>>,
    daemon_pid: u32,
}

impl Drop for DaemonClient {
    fn drop(&mut self) {
        self.reader_task.abort();
    }
}

impl DaemonClient {
    /// Connects to an already-running daemon at `paths.ipc_endpoint`,
    /// authenticating with the token stored in `paths.control_token_file`.
    pub async fn connect(paths: &ZealPaths, kind: ClientKind) -> Result<Self, DaemonError> {
        let control_token = std::fs::read_to_string(&paths.control_token_file)?
            .trim()
            .to_string();

        let mut stream = ipc::connect_raw(&paths.ipc_endpoint).await?;

        write_frame(
            &mut stream,
            &Hello {
                protocol_version: PROTOCOL_VERSION,
                client_kind: kind,
                control_token,
            },
        )
        .await?;

        let response: Option<HelloResponse> = read_frame(&mut stream).await?;
        let daemon_pid = match response {
            Some(HelloResponse::Accepted { daemon_pid }) => daemon_pid,
            Some(HelloResponse::Rejected { reason }) => {
                return Err(if reason.contains("unsupported protocol version") {
                    DaemonError::Updated
                } else {
                    DaemonError::AuthRejected(reason)
                });
            }
            None => return Err(DaemonError::Closed),
        };

        let (mut reader, writer) = tokio::io::split(stream);
        let (event_tx, event_rx) = mpsc::channel(EVENT_CHANNEL_CAPACITY);

        // Dedicated reader task so `DaemonClient::recv_event` is cancel-safe
        // when used inside `tokio::select!` or `tokio::time::timeout`.
        let reader_task = tokio::spawn(async move {
            loop {
                match read_frame::<_, EventEnvelope>(&mut reader).await {
                    Ok(Some(envelope)) => {
                        if event_tx.send(Ok(envelope)).await.is_err() {
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(err) => {
                        let _ = event_tx.send(Err(DaemonError::Protocol(err))).await;
                        break;
                    }
                }
            }
        });

        Ok(Self {
            event_rx,
            reader_task,
            writer: Mutex::new(writer),
            daemon_pid,
        })
    }

    /// Connects to an existing daemon, or spawns `exe_path daemon --background`
    /// detached and retries with short backoff up to 3 seconds if no daemon is
    /// currently listening.
    pub async fn connect_or_spawn(
        paths: &ZealPaths,
        exe_path: &Path,
        kind: ClientKind,
    ) -> Result<Self, DaemonError> {
        match Self::connect(paths, kind).await {
            Ok(client) => return Ok(client),
            Err(err) if should_spawn_on_error(&err) => {}
            Err(err) => return Err(err),
        }

        spawn_detached_daemon(paths, exe_path)?;

        let deadline = Instant::now() + SPAWN_TIMEOUT;
        let mut backoff = SPAWN_INITIAL_BACKOFF;

        loop {
            match Self::connect(paths, kind).await {
                Ok(client) => return Ok(client),
                Err(err) if should_retry_after_spawn(&err) => {
                    let now = Instant::now();
                    if now >= deadline {
                        return match err {
                            DaemonError::AuthRejected(_) => Err(err),
                            _ => Err(DaemonError::SpawnTimeout),
                        };
                    }
                    let sleep_for = backoff.min(deadline.saturating_duration_since(now));
                    tokio::time::sleep(sleep_for).await;
                    backoff = (backoff * 2).min(SPAWN_MAX_BACKOFF);
                }
                Err(err) => return Err(err),
            }
        }
    }

    /// Asks the daemon of `paths` to stop and waits until it has ended, at most `wait`.
    /// With `force`, running turns, tasks and terminals are interrupted.
    pub async fn stop_daemon(
        paths: &ZealPaths,
        force: bool,
        wait: Duration,
    ) -> Result<StopOutcome, DaemonError> {
        let deadline = Instant::now() + wait;
        tokio::time::timeout(wait, Self::stop(paths, force, deadline))
            .await
            .unwrap_or(Err(DaemonError::StopTimeout))
    }

    async fn stop(
        paths: &ZealPaths,
        force: bool,
        deadline: Instant,
    ) -> Result<StopOutcome, DaemonError> {
        // Asked of the endpoint itself: a missing token file must not look like a stopped
        // daemon.
        match ipc::connect_raw(&paths.ipc_endpoint).await {
            Ok(probe) => drop(probe),
            Err(DaemonError::Io(err))
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
                ) =>
            {
                return Ok(StopOutcome::NotRunning);
            }
            Err(err) => return Err(err),
        }

        let mut client = Self::connect(paths, ClientKind::Cli).await?;
        // Opened before the request, so that the process ID cannot be of a new process.
        let process = if client.daemon_pid == std::process::id() {
            None
        } else {
            process_end::Watch::open(client.daemon_pid)?
        };
        client
            .send_command(ClientCommand::ShutdownDaemon { force })
            .await?;
        // The daemon closes the connection after its work has ended.
        while let Ok(Some(envelope)) = client.recv_event().await {
            if let ServerEvent::CommandRejected { reason } = envelope.event {
                return if reason.starts_with(BUSY_PREFIX) {
                    Ok(StopOutcome::Busy(reason))
                } else {
                    Err(DaemonError::Rejected(reason))
                };
            }
        }
        drop(client);

        if let Some(process) = process {
            let left = deadline.saturating_duration_since(Instant::now());
            let ended = tokio::task::spawn_blocking(move || process.wait(left))
                .await
                .unwrap_or(false);
            if !ended {
                return Err(DaemonError::StopTimeout);
            }
        }
        Ok(StopOutcome::Stopped)
    }

    /// Returns the OS process ID of the connected daemon.
    #[must_use]
    pub fn daemon_pid(&self) -> u32 {
        self.daemon_pid
    }

    /// Sends a [`ClientCommand`] frame to the daemon.
    pub async fn send_command(&self, cmd: ClientCommand) -> Result<(), DaemonError> {
        let mut writer = self.writer.lock().await;
        write_frame(&mut *writer, &cmd).await?;
        Ok(())
    }

    /// Receives the next [`EventEnvelope`] from the daemon, or `None` on clean
    /// stream EOF.
    ///
    /// This method is cancel-safe and may be used directly inside
    /// `tokio::select!` or `tokio::time::timeout`.
    pub async fn recv_event(&mut self) -> Result<Option<EventEnvelope>, DaemonError> {
        match self.event_rx.recv().await {
            Some(Ok(envelope)) => Ok(Some(envelope)),
            Some(Err(err)) => Err(err),
            None => Ok(None),
        }
    }
}

/// Waiting for the end of a process that is not a child of this one.
#[cfg(windows)]
mod process_end {
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_INVALID_PARAMETER, GetLastError, HANDLE, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };

    pub struct Watch(HANDLE);

    // SAFETY: a process handle may be used and closed from any thread.
    unsafe impl Send for Watch {}

    impl Watch {
        /// `None` if the process has ended already.
        pub fn open(pid: u32) -> std::io::Result<Option<Self>> {
            // SAFETY: no pointers are passed; the result is checked.
            let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
            if !handle.is_null() {
                return Ok(Some(Self(handle)));
            }
            // SAFETY: reads the error of the call above on the same thread.
            if unsafe { GetLastError() } == ERROR_INVALID_PARAMETER {
                return Ok(None);
            }
            Err(std::io::Error::last_os_error())
        }

        /// Returns `true` if the process ended within `limit`.
        pub fn wait(self, limit: Duration) -> bool {
            let millis = u32::try_from(limit.as_millis()).unwrap_or(u32::MAX - 1);
            // SAFETY: the handle is open until `self` is dropped.
            unsafe { WaitForSingleObject(self.0, millis) == WAIT_OBJECT_0 }
        }
    }

    impl Drop for Watch {
        fn drop(&mut self) {
            // SAFETY: the handle was opened by `open` and is closed once.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

/// Elsewhere a running program can be replaced, so the closed connection is enough.
#[cfg(not(windows))]
mod process_end {
    use std::time::Duration;

    pub struct Watch;

    impl Watch {
        pub fn open(_pid: u32) -> std::io::Result<Option<Self>> {
            Ok(None)
        }

        pub fn wait(self, _limit: Duration) -> bool {
            true
        }
    }
}

fn should_spawn_on_error(err: &DaemonError) -> bool {
    match err {
        DaemonError::Io(io_err) => matches!(
            io_err.kind(),
            std::io::ErrorKind::NotFound
                | std::io::ErrorKind::ConnectionRefused
                | std::io::ErrorKind::ConnectionReset
        ),
        // The daemon ended during the handshake.
        DaemonError::Closed => true,
        _ => false,
    }
}

fn should_retry_after_spawn(err: &DaemonError) -> bool {
    match err {
        DaemonError::Io(io_err) => matches!(
            io_err.kind(),
            std::io::ErrorKind::NotFound
                | std::io::ErrorKind::ConnectionRefused
                | std::io::ErrorKind::ConnectionReset
                | std::io::ErrorKind::PermissionDenied
        ),
        DaemonError::Closed | DaemonError::AuthRejected(_) => true,
        _ => false,
    }
}

fn spawn_detached_daemon(paths: &ZealPaths, exe_path: &Path) -> Result<(), DaemonError> {
    let mut cmd = std::process::Command::new(exe_path);
    cmd.args(["daemon", "--background"])
        .env(ENV_CONFIG_DIR, &paths.config_dir)
        .env(ENV_STATE_DIR, &paths.state_dir)
        .env(ENV_IPC_ENDPOINT, &paths.ipc_endpoint)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, DETACHED_PROCESS};
        cmd.creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS);
    }

    let _child = cmd.spawn()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_retry_after_spawn_retries_stale_token_auth_rejected_and_transient_io() {
        assert!(should_retry_after_spawn(&DaemonError::AuthRejected(
            "invalid control token".to_string()
        )));
        assert!(should_retry_after_spawn(&DaemonError::Closed));
        assert!(should_retry_after_spawn(&DaemonError::Io(
            std::io::Error::new(std::io::ErrorKind::NotFound, "not found")
        )));
        assert!(should_retry_after_spawn(&DaemonError::Io(
            std::io::Error::new(std::io::ErrorKind::ConnectionRefused, "refused")
        )));
        assert!(should_retry_after_spawn(&DaemonError::Io(
            std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied")
        )));

        assert!(!should_retry_after_spawn(&DaemonError::PipeAlreadyBound(
            "pipe".to_string()
        )));
        assert!(!should_retry_after_spawn(&DaemonError::SpawnTimeout));
        assert!(!should_retry_after_spawn(&DaemonError::Security(
            "acl".to_string()
        )));
    }

    #[test]
    fn should_spawn_on_error_does_not_spawn_on_auth_rejected() {
        assert!(!should_spawn_on_error(&DaemonError::AuthRejected(
            "invalid control token".to_string()
        )));
        assert!(should_spawn_on_error(&DaemonError::Io(
            std::io::Error::new(std::io::ErrorKind::NotFound, "missing pipe")
        )));
        assert!(should_spawn_on_error(&DaemonError::Io(
            std::io::Error::new(std::io::ErrorKind::ConnectionRefused, "refused")
        )));
        assert!(should_spawn_on_error(&DaemonError::Closed));
        assert!(!should_spawn_on_error(&DaemonError::Updated));
    }
}
