//! Native file, ripgrep search, and ConPTY/PTY shell tools for Zeal's native agent.

pub mod fs_tools;
pub mod lsp;
pub mod search;
pub mod shell;
pub mod symbols;

pub use fs_tools::{
    EditFileArgs, EditFileOutput, MAX_READ_BYTES, MAX_READ_LINES, ReadFileArgs, ReadFileOutput,
    WriteFileArgs, edit_file, read_file, sha256_hex, write_file,
};
pub use search::{ListFilesArgs, SearchFilesArgs, SearchMatch, list_files, search_files};
pub use shell::{
    DEFAULT_SHELL_TIMEOUT_SECS, MAX_SHELL_OUTPUT_BYTES, OutputChunkCallback, RunShellArgs,
    ShellOutput, SpawnPidHook, run_shell, run_shell_sandboxed,
};
pub use symbols::{
    AstOutlineArgs, MAX_INDEX_FILE_BYTES, MAX_INDEX_FILES, PathFilter, RefreshStats, Symbol,
    SymbolIndex, SymbolKind, SymbolSearchArgs, ast_outline,
};

use std::path::PathBuf;
use std::time::Duration;
use thiserror::Error;

/// Errors returned by `zeal-tools` operations.
#[derive(Debug, Error)]
pub enum ToolError {
    /// Filesystem or PTY I/O error.
    #[error("tool I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// Invalid or missing tool arguments.
    #[error("invalid tool arguments: {0}")]
    InvalidArgs(String),

    /// File content changed on disk relative to `expected_sha256`.
    #[error("stale file '{path}': expected sha256 '{expected}', actual '{actual}'")]
    StaleFile {
        path: PathBuf,
        expected: String,
        actual: String,
    },

    /// Exact search/replace failed because `old_text` matched 0 or >1 locations.
    #[error("edit mismatch: {0}")]
    EditMismatch(String),

    /// Unified diff patch failed to parse or match file context.
    #[error("patch failed: {0}")]
    PatchFailed(String),

    /// Search pattern or walker error.
    #[error("search error: {0}")]
    Search(String),

    /// Shell spawn or PTY error.
    #[error("shell error: {0}")]
    Shell(String),

    /// Shell command timed out.
    #[error("command timed out after {0:?}")]
    Timeout(Duration),

    /// Caller cancelled the tool execution.
    #[error("tool execution cancelled")]
    Cancelled,
}
