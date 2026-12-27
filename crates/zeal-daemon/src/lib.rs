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
