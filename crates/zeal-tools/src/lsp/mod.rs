//! Language Server Protocol client, diagnostics tracking, and process management.

pub(crate) mod client;
pub(crate) mod diagnostics;
pub mod manager;
pub(crate) mod profile;
pub(crate) mod wire;

pub use manager::{ExcludeFn, LspManager, LspPause, ProcessHooks, ServerSpec, WorkspaceServers};

use std::io;
use std::path::{Path, PathBuf};
use thiserror::Error;

/// Diagnostic severity reported by a language server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Severity {
    Error,
    Warning,
}

/// A single diagnostic problem reported by a language server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub path: PathBuf,
    pub line: u32,
    pub column: u32,
    pub severity: Severity,
    pub code: Option<String>,
    pub message: String,
}

/// Outcome of waiting for language server diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LspStatus {
    Confirmed,
    NoResultYet,
    Unavailable(String),
}

/// Summary of newly introduced diagnostics from one language server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspReport {
    pub server: String,
    pub status: LspStatus,
    pub new: Vec<Problem>,
    pub compared: bool,
}

impl LspReport {
    /// Formats this report according to spec §4.2, capped at 20 problems and 4,000 characters.
    #[must_use]
    pub fn render(&self, workspace_root: &Path) -> String {
        diagnostics::render_report(self, workspace_root)
    }
}

/// Errors returned by the LSP framing and client layer.
#[derive(Debug, Error)]
pub enum LspError {
    #[error("LSP I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("LSP protocol error: {0}")]
    Protocol(String),
    #[error("LSP connection closed")]
    Closed,
    #[error("LSP request timed out")]
    Timeout,
}
