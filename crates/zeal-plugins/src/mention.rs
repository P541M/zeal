//! Mention syntax types parsed from user prompts.

/// A parsed `@` mention reference from a user prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mention {
    /// A file path (with optional 1-based inclusive line range) or directory path.
    Path {
        path: String,
        lines: Option<(u32, u32)>,
        quoted: bool,
    },
    /// A symbol name (`@symbol:Name`).
    Symbol(String),
    /// Working-tree diff (`@git-diff`).
    GitDiff,
    /// Staged diff (`@git-staged`).
    GitStaged,
    /// Branch diff against base (`@git-branch`).
    GitBranch,
    /// Single commit diff (`@commit:<sha>`).
    Commit(String),
    /// Plugin-provided mention (`@<plugin>:<item>`).
    Plugin { id: String, item: String },
}

/// A mention found in user text together with its display label as typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub label: String,
    pub mention: Mention,
}
