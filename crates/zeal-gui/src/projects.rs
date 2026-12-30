//! Headless model of the Projects and Archived Chats pages in Settings.
//!
//! A project is a workspace root of a chat, as in the sidebar. Nothing here grants workspace
//! trust: the trust state is only read.

use crate::actions::{PendingConfirmation, sanitize_single_line};
use crate::right_pane::{normalize_workspace_key, session_activity_ts};
use crate::state::GuiState;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use zeal_protocol::{ClientCommand, SessionSummary, WorkspaceRef, WorkspaceTrustState};

/// Whether the folder of a project can be reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderStatus {
    Available,
    Missing,
    /// The drive or network share that holds the folder is not there.
    DriveUnavailable,
}

/// Looks for `path` on disk. A network share can take a long time to answer, so this must
/// not run on the UI thread.
#[must_use]
pub fn probe_folder(path: &Path) -> FolderStatus {
    if path.is_dir() {
        FolderStatus::Available
    } else if path.ancestors().last().is_some_and(|root| {
        // A relative path ends in an empty one, which is not a drive.
        !root.as_os_str().is_empty() && !root.exists()
    }) {
        FolderStatus::DriveUnavailable
    } else {
        FolderStatus::Missing
    }
}

/// The workspace root to store for a folder that the user chose.
pub fn chosen_project_folder(path: &Path, state_dir: Option<&Path>) -> Result<String, String> {
    if !path.is_dir() {
        return Err("That folder does not exist.".to_string());
    }
    zeal_core::check_default_workspace(path, state_dir)
        .map_err(|reason| reason.explanation().to_string())?;
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let root = resolved.to_string_lossy();
    Ok(root.strip_prefix(r"\\?\").unwrap_or(&root).to_string())
}

/// State of the two pages that is not part of the session list.
#[derive(Debug, Default)]
pub struct ProjectsPage {
    pub search: String,
    pub archive_search: String,
    /// Workspace key of the project whose archived chats are shown, empty for chats without
    /// a project. `None` shows all.
    pub archive_filter: Option<String>,
    folders: HashMap<String, FolderStatus>,
    checking: HashSet<String>,
    trust: HashMap<String, WorkspaceTrustState>,
}

impl ProjectsPage {
    /// Records the answer to a trust query.
    pub(crate) fn note_trust(&mut self, root: &str, state: WorkspaceTrustState) {
        self.trust.insert(normalize_workspace_key(root), state);
    }
}

/// One project on the Projects page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectRow {
    pub root: String,
    pub name: String,
    pub initial: char,
    /// Chats in the sidebar.
    pub chats: usize,
    pub archived: usize,
    /// The latest chat that is not archived.
    pub open_session: Option<String>,
    /// `None` until the folder was looked for.
    pub folder: Option<FolderStatus>,
    pub trust: Option<WorkspaceTrustState>,
}

impl GuiState {
    fn project_roots(&self) -> Vec<String> {
        self.left_pane
            .known_projects(&self.sessions, &self.workspace_root)
    }

    fn sessions_of<'a>(&'a self, key: &'a str) -> impl Iterator<Item = &'a SessionSummary> {
        self.sessions
            .iter()
            .filter(move |s| normalize_workspace_key(s.workspace_root.trim()) == key)
    }

    /// The projects in sidebar order whose name or location contains the search text.
    #[must_use]
    pub fn project_rows(&self) -> Vec<ProjectRow> {
        let query = self.projects_page.search.trim().to_lowercase();
        self.project_roots()
            .into_iter()
            .filter_map(|root| {
                let key = normalize_workspace_key(&root);
                let name = self.left_pane.project_display_name(&root);
                if !name.to_lowercase().contains(&query) && !root.to_lowercase().contains(&query) {
                    return None;
                }
                let (archived, mut live): (Vec<_>, Vec<_>) =
                    self.sessions_of(&key).partition(|s| s.archived);
                live.sort_by_key(|s| std::cmp::Reverse(session_activity_ts(s)));
                Some(ProjectRow {
                    initial: name
                        .chars()
                        .find(|c| c.is_alphanumeric())
                        .and_then(|c| c.to_uppercase().next())
                        .unwrap_or('?'),
                    name,
                    chats: live.len(),
                    archived: archived.len(),
                    open_session: live.first().map(|s| s.session_id.clone()),
                    folder: self.projects_page.folders.get(&key).copied(),
                    trust: self.projects_page.trust.get(&key).copied(),
                    root,
                })
            })
            .collect()
    }

    /// The projects that have archived chats, as `(workspace key, label)`. A name that two
    /// projects share is followed by the parent folder.
    #[must_use]
    pub fn archived_project_filters(&self) -> Vec<(String, String)> {
        let archived: HashSet<String> = self
            .sessions
            .iter()
            .filter(|s| s.archived)
            .map(|s| normalize_workspace_key(s.workspace_root.trim()))
            .collect();
        let roots = self.project_roots();
        let names: Vec<String> = roots
            .iter()
            .map(|root| self.left_pane.project_display_name(root))
            .collect();
        let mut filters: Vec<(String, String)> = roots
            .iter()
            .zip(&names)
            .map(|(root, name)| {
                let parent = Path::new(root)
                    .parent()
                    .and_then(Path::file_name)
                    .map(|parent| sanitize_single_line(&parent.to_string_lossy()));
                let label = match parent {
                    Some(parent) if names.iter().filter(|other| *other == name).count() > 1 => {
                        format!("{name} ({parent})")
                    }
                    _ => name.clone(),
                };
                (normalize_workspace_key(root), label)
            })
            .filter(|(key, _)| archived.contains(key))
            .collect();
        if archived.contains("") {
            filters.push((String::new(), "No project".to_string()));
        }
        filters
    }

    /// Shows only the archived chats of the project at `root`.
    pub fn show_archived_of(&mut self, root: &str) {
        self.projects_page.archive_search.clear();
        self.projects_page.archive_filter = Some(normalize_workspace_key(root.trim()));
    }

    /// The project filter in effect. One whose last chat was restored no longer applies.
    #[must_use]
    pub fn archive_filter(&self) -> Option<&str> {
        let key = self.projects_page.archive_filter.as_deref()?;
        self.sessions
            .iter()
            .any(|s| s.archived && normalize_workspace_key(s.workspace_root.trim()) == key)
            .then_some(key)
    }

    /// Archived chats that match the search text and the project filter, latest first.
    #[must_use]
    pub fn archived_rows(&self) -> Vec<&SessionSummary> {
        let query = self.projects_page.archive_search.trim().to_lowercase();
        let filter = self.archive_filter();
        let mut rows: Vec<&SessionSummary> = self
            .sessions
            .iter()
            .filter(|s| {
                s.archived
                    && filter
                        .is_none_or(|key| normalize_workspace_key(s.workspace_root.trim()) == key)
                    && (s.title.to_lowercase().contains(&query)
                        || s.workspace_root.to_lowercase().contains(&query))
            })
            .collect();
        rows.sort_by_key(|s| std::cmp::Reverse(session_activity_ts(s)));
        rows
    }

    /// The project folders to look for now. Those still being looked for are left out.
    #[must_use]
    pub fn start_project_probes(&mut self) -> Vec<String> {
        let roots = self.project_roots();
        roots
            .into_iter()
            .filter(|root| {
                self.projects_page
                    .checking
                    .insert(normalize_workspace_key(root))
            })
            .collect()
    }

    /// Records where a folder was found, and returns the query for its trust state.
    #[must_use]
    pub fn apply_folder_status(
        &mut self,
        root: &str,
        status: FolderStatus,
    ) -> Option<ClientCommand> {
        let key = normalize_workspace_key(root);
        self.projects_page.checking.remove(&key);
        self.projects_page.folders.insert(key.clone(), status);
        if status != FolderStatus::Available {
            // A folder that is not there has no configuration to judge.
            self.projects_page.trust.remove(&key);
            return None;
        }
        Some(ClientCommand::GetWorkspaceTrust {
            workspace: WorkspaceRef::Path {
                workspace_root: root.to_string(),
            },
        })
    }

    /// Asks to archive every chat of a project, which takes it out of the sidebar.
    pub fn request_hide_project(&mut self, root: &str) {
        let key = normalize_workspace_key(root);
        let session_ids: Vec<String> = self
            .sessions_of(&key)
            .filter(|s| !s.archived)
            .map(|s| s.session_id.clone())
            .collect();
        if session_ids.is_empty() {
            return;
        }
        let display_name = self.left_pane.project_display_name(root);
        self.request_confirmation(PendingConfirmation::HideProject {
            display_name,
            session_ids,
        });
    }

    /// Asks to move every chat of the project at `from` to the folder `to`.
    pub fn request_relocate_project(&mut self, from: &str, to: &str) {
        let key = normalize_workspace_key(from);
        if key == normalize_workspace_key(to) {
            return;
        }
        let session_ids: Vec<String> = self
            .sessions_of(&key)
            .map(|s| s.session_id.clone())
            .collect();
        if session_ids.is_empty() {
            return;
        }
        self.request_confirmation(PendingConfirmation::RelocateProject {
            from: from.to_string(),
            to: to.to_string(),
            session_ids,
        });
    }
}
