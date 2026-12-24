//! Tree-sitter symbol index, search, AST outline, and ranked repository map.

mod index;
mod lang;

pub use index::{MAX_INDEX_FILE_BYTES, MAX_INDEX_FILES, RefreshStats, SymbolIndex, ast_outline};

use serde::{Deserialize, Serialize};

/// Kind of extracted source code symbol.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SymbolKind {
    Module,
    Class,
    Struct,
    Enum,
    Trait,
    Interface,
    TypeAlias,
    Function,
    Method,
    Constant,
    Macro,
}

/// A single symbol extracted from a source file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Symbol {
    pub name: String,
    pub kind: SymbolKind,
    /// Path relative to the workspace root, using `/` separators.
    pub path: String,
    /// 1-based start line.
    pub line: u32,
    /// 1-based end line.
    pub end_line: u32,
    /// Nearest enclosing impl type, class, trait, or module.
    pub container: Option<String>,
    /// Single-line signature truncated before the body or `=`.
    pub signature: String,
}

/// Returns `true` for workspace-relative `/` paths that must not be read.
pub type PathFilter<'a> = &'a (dyn Fn(&str) -> bool + Sync);

/// Arguments for [`SymbolIndex::search`].
#[derive(Debug, Clone, Deserialize)]
pub struct SymbolSearchArgs {
    pub query: String,
    pub kind: Option<SymbolKind>,
    pub path: Option<String>,
    pub max_results: Option<usize>,
}

/// Arguments for [`ast_outline`].
#[derive(Debug, Clone, Deserialize)]
pub struct AstOutlineArgs {
    pub path: String,
}
