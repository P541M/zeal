//! Local IPC daemon server, authentication, and client transport for Zeal.

pub mod auth;
pub mod client;
pub mod ipc;
pub mod server;

use thiserror::Error;
use zeal_core::CoreError;
use zeal_protocol::ProtocolError;

pub use auth::{ChildPidRegistry, ControlToken};
pub use client::DaemonClient;
pub use server::DaemonServer;
pub use zeal_protocol::PROTOCOL_VERSION;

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

    /// IPC connection closed unexpectedly.
    #[error("daemon transport closed")]
    Closed,
}
