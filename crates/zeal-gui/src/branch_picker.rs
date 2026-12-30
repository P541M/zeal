//! The branch and worktree picker that opens from the checkout button.

use crate::state::GuiState;
use zeal_protocol::{
    CheckoutBranch, CheckoutBranchList, CheckoutMode, ClientCommand, WorkspaceRef,
};

/// What the picker waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BranchChoice {
    Switch,
    Worktree,
}

#[derive(Debug, Clone, Default)]
pub struct BranchPicker {
    pub query: String,
    /// Index into the matching branches; one past them is the pinned action.
    pub selected: usize,
    /// `None` until the daemon answers.
    pub list: Option<CheckoutBranchList>,
    /// The next chosen branch is the base of a new worktree.
    pub new_worktree: bool,
    pub pending: Option<BranchChoice>,
    pub error: Option<String>,
}

impl BranchPicker {
    /// The branches that match the search.
    #[must_use]
    pub fn matches(&self) -> Vec<&CheckoutBranch> {
        let query = self.query.trim().to_lowercase();
        self.list
            .iter()
            .flat_map(|list| &list.branches)
            .filter(|branch| branch.name.to_lowercase().contains(&query))
            .collect()
    }

    /// Moves the highlight over the matches and the pinned action.
    pub fn move_selection(&mut self, delta: isize) {
        let rows = self.matches().len() as isize + 1;
        self.selected = (self.selected as isize + delta).rem_euclid(rows) as usize;
    }

    fn select_current(&mut self) {
        let current = self.list.as_ref().and_then(|list| list.current.clone());
        self.selected = self
            .matches()
            .iter()
            .position(|branch| Some(&branch.name) == current.as_ref())
            .unwrap_or(0);
    }
}

impl GuiState {
    /// Opens the picker for the active chat and asks for its branches.
    pub fn open_branch_picker(&mut self) -> Option<ClientCommand> {
        if self.worktree_pending {
            return None;
        }
        let session_id = self.active_session_id.clone()?;
        self.focus_composer();
        self.slash_open = false;
        self.mention_suggestions.clear();
        self.branch_picker = Some(BranchPicker::default());
        Some(ClientCommand::ListCheckoutBranches { session_id })
    }

    pub fn set_branch_query(&mut self, query: &str) {
        if let Some(picker) = self.branch_picker.as_mut() {
            picker.query = query.to_string();
            picker.selected = 0;
            picker.error = None;
        }
    }

    /// Leaves the choice of a base, or closes the picker.
    pub fn escape_branch_picker(&mut self) {
        match self.branch_picker.as_mut() {
            Some(picker) if picker.new_worktree && picker.pending.is_none() => {
                picker.new_worktree = false;
                picker.error = None;
            }
            _ => self.branch_picker = None,
        }
    }

    /// Acts on row `index`: a matching branch, or the pinned action after them.
    pub fn activate_branch_row(&mut self, index: usize) -> Option<ClientCommand> {
        let session_id = self.active_session_id.clone()?;
        let picker = self.branch_picker.as_mut()?;
        if picker.pending.is_some() {
            return None;
        }
        let list = picker.list.as_ref()?;
        picker.error = None;
        let Some(branch) = picker.matches().get(index).map(|b| (*b).clone()) else {
            if let Some(reason) = &list.worktree_blocked {
                picker.error = Some(reason.clone());
            } else if list.unavailable.is_none() {
                picker.new_worktree = !picker.new_worktree;
                picker.query.clear();
                picker.select_current();
            }
            return None;
        };
        if picker.new_worktree {
            picker.pending = Some(BranchChoice::Worktree);
            self.worktree_pending = true;
            self.checkout_mode = CheckoutMode::Worktree;
            return Some(ClientCommand::CreateWorktree {
                session_id,
                label: None,
                base: Some(branch.name),
            });
        }
        if list.current.as_ref() == Some(&branch.name) {
            self.branch_picker = None;
            return None;
        }
        let elsewhere = branch
            .worktree_path
            .map(|path| format!("'{}' is checked out in {path}.", branch.name));
        if let Some(reason) = list.switch_blocked.clone().or(elsewhere) {
            picker.error = Some(reason);
            return None;
        }
        picker.pending = Some(BranchChoice::Switch);
        Some(ClientCommand::SwitchCheckoutBranch {
            session_id,
            branch: branch.name,
        })
    }

    pub(crate) fn apply_checkout_branches(&mut self, list: CheckoutBranchList) {
        if let Some(picker) = self.branch_picker.as_mut() {
            picker.list = Some(list);
            picker.select_current();
        }
    }

    pub(crate) fn apply_checkout_switched(&mut self, branch: String) {
        self.branch_picker = None;
        self.status_message = Some(format!("Switched to {branch}"));
        if let Some(info) = self.workspace_info.as_mut() {
            info.git_branch = Some(branch);
        }
        // The files changed, and with them what the repository configures.
        let mut commands = vec![ClientCommand::GetWorkspaceInfo {
            workspace_root: self.workspace_root.clone(),
        }];
        if let Some(session_id) = self.active_session_id.clone() {
            commands.push(ClientCommand::GetWorkspaceTrust {
                workspace: WorkspaceRef::Session { session_id },
            });
        }
        commands.extend(self.request_summary_refresh());
        commands.extend(self.request_branch_refresh());
        self.pending_git_commands.extend(commands);
    }

    /// The worktree that the picker asked for exists.
    pub(crate) fn finish_branch_worktree(&mut self) {
        if self
            .branch_picker
            .as_ref()
            .is_some_and(|picker| picker.pending == Some(BranchChoice::Worktree))
        {
            self.branch_picker = None;
            let mut commands: Vec<_> = self.request_summary_refresh().into_iter().collect();
            commands.extend(self.request_branch_refresh());
            self.pending_git_commands.extend(commands);
        }
    }

    pub(crate) fn reject_branch_choice(&mut self, reason: &str) {
        let Some(picker) = self.branch_picker.as_mut() else {
            return;
        };
        match picker.pending.take() {
            Some(BranchChoice::Worktree) => {
                if self.active_worktree_id.is_none() {
                    self.checkout_mode = CheckoutMode::Local;
                }
            }
            Some(BranchChoice::Switch) => {}
            // Only a refused listing is left to explain.
            None if picker.list.is_none() => {}
            None => return,
        }
        picker.error = Some(reason.to_string());
    }
}
