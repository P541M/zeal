//! Local IPC daemon server, authentication, and client transport for Zeal.

pub mod auth;
pub mod client;
pub mod ipc;
pub mod server;

use thiserror::Error;
use zeal_core::CoreError;
use zeal_protocol::ProtocolError;

pub use auth::{ChildPidRegistry, ControlToken};
pub use client::{DaemonClient, StopOutcome};
pub use server::DaemonServer;
pub use zeal_protocol::PROTOCOL_VERSION;

/// What a window of another version tells the user.
const UPDATED_MESSAGE: &str = "Zeal was updated. Close this window and open it again.";
/// Start of the answer of a daemon that does not stop because of running work.
const BUSY_PREFIX: &str = "Zeal is busy:";

/// Errors returned by `zeal-daemon` server, client, and IPC operations.
#[derive(Debug, Error)]
pub enum DaemonError {
    /// Underlying OS or socket/pipe I/O error.
    #[error("daemon I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// Wire protocol framing or serialization error.
    #[error("daemon protocol error: {0}")]
    Protocol(#[from] ProtocolError),

    /// Core engine or storage error.
    #[error("daemon core error: {0}")]
    Core(#[from] CoreError),

    /// Client `Hello` handshake was rejected by the daemon.
    #[error("daemon authentication rejected: {0}")]
    AuthRejected(String),

    /// Another daemon instance is already bound to the target IPC endpoint.
    #[error("IPC endpoint already bound: {0}")]
    PipeAlreadyBound(String),

    /// Auto-spawned daemon did not begin accepting connections before timeout.
    #[error("timed out waiting for spawned daemon to accept connections")]
    SpawnTimeout,

    /// Security descriptor, SID, or peer-credential error.
    #[error("daemon security error: {0}")]
    Security(String),

    /// The daemon and this program are of different versions.
    #[error("{UPDATED_MESSAGE}")]
    Updated,

    /// The daemon refused a command.
    #[error("the daemon refused: {0}")]
    Rejected(String),

    /// The daemon did not end within the time limit.
    #[error("the daemon did not stop in time")]
    StopTimeout,

    /// IPC connection closed unexpectedly.
    #[error("daemon transport closed")]
    Closed,
}

impl DaemonError {
    /// What a client tells the user when it has no connection.
    #[must_use]
    pub fn recovery_guidance(&self) -> String {
        match self {
            Self::Updated => UPDATED_MESSAGE.to_string(),
            Self::AuthRejected(_) => {
                "The Zeal daemon did not accept this window. Reconnect to sign in again."
                    .to_string()
            }
            Self::SpawnTimeout => {
                "The Zeal daemon took too long to start. Try to reconnect again.".to_string()
            }
            Self::Closed | Self::Io(_) => {
                "Lost the connection to the Zeal daemon. Reconnect to restore this chat."
                    .to_string()
            }
            other => format!("Could not connect to the Zeal daemon: {other}"),
        }
    }

    /// Whether connecting again can help. It cannot after an update.
    #[must_use]
    pub const fn can_reconnect(&self) -> bool {
        !matches!(self, Self::Updated)
    }
}
