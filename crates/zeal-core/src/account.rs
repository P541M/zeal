//! Named external CLI accounts of chats, subagents and reviewers.

use crate::config::ZealConfig;
use crate::settings::validate_account_folder;
use crate::store::EventStore;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use zeal_agents::AgentBackend;

/// The backend that runs as `account`, or why it cannot. `None` is the default account.
///
/// A missing or unsafe account is an error, never a fallback to another account. Reads the
/// disk and the store, so it belongs in a blocking task.
pub(crate) fn account_backend(
    backend: Arc<dyn AgentBackend>,
    account: Option<&str>,
    config: &ZealConfig,
    store: &EventStore,
    state_dir: &Path,
    config_dir: Option<&Path>,
    workspace_root: &Path,
) -> Result<Arc<dyn AgentBackend>, String> {
    let Some(dir) = account else {
        return Ok(backend);
    };
    let kind = backend.kind();
    let refuse = |why: String| {
        format!(
            "{why} Add the folder {dir} under [accounts.{}] and sign in again, or switch this \
             chat to another account.",
            kind.as_str()
        )
    };
    if !config.accounts.contains_dir(kind, dir) {
        return Err(refuse(
            "The account of this chat is not set up.".to_string(),
        ));
    }
    let others: Vec<PathBuf> = config
        .accounts
        .all_entries()
        .filter(|(other, _, path)| !(*other == kind && path.to_string_lossy() == dir))
        .map(|(_, _, path)| path.to_path_buf())
        .collect();
    let mut workspaces: Vec<PathBuf> = store
        .workspace_and_worktree_paths()
        .map_err(|err| format!("could not list known workspaces: {err}"))?
        .into_iter()
        .map(PathBuf::from)
        .collect();
    workspaces.push(workspace_root.to_path_buf());
    let path = Path::new(dir);
    validate_account_folder(
        path,
        &others,
        state_dir,
        config_dir.unwrap_or(state_dir),
        &workspaces,
        dirs::home_dir().as_deref(),
    )
    .map_err(|err| refuse(format!("The account folder cannot be used: {err}.")))?;
    if !path.is_dir() {
        return Err(refuse("The account folder is missing.".to_string()));
    }
    backend.for_config_dir(path).ok_or_else(|| {
        format!(
            "{} does not support separate accounts",
            backend.kind().as_str()
        )
    })
}
