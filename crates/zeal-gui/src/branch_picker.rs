//! The branch and worktree picker that opens from the checkout button.

use crate::state::GuiState;
use std::collections::HashMap;
use zeal_protocol::{
    CheckoutBranch, CheckoutBranchList, CheckoutMode, ClientCommand, WorkspaceRef,
};

/// What the picker waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BranchChoice {
    Switch,
    Worktree,
}

/// Identifies the checkout a cached branch list or open picker belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct BranchPickerScope {
    session_id: String,
    workspace_key: String,
    worktree_id: Option<String>,
}

impl BranchPickerScope {
    #[must_use]
    pub(crate) fn new(
        session_id: String,
        workspace_root: &str,
        worktree_id: Option<String>,
    ) -> Self {
        Self {
            session_id,
            workspace_key: crate::state::workspace_cache_key(workspace_root),
            worktree_id,
        }
    }
}

/// Exact row target captured by a click handler so list refreshes cannot shift a click.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BranchRowTarget {
    Branch(String),
    WorktreeAction,
}

#[derive(Debug, Clone)]
struct InFlightBranchRead {
    scope: BranchPickerScope,
    invalidated: bool,
}

/// Transient, in-memory branch list cache and in-flight read tracker owned by the GUI.
#[derive(Debug, Default)]
pub(crate) struct BranchPickerCache {
    entries: HashMap<BranchPickerScope, CheckoutBranchList>,
    in_flight: HashMap<String, InFlightBranchRead>,
}

impl BranchPickerCache {
    fn begin_in_flight(&mut self, scope: BranchPickerScope) {
        self.in_flight.insert(
            scope.session_id.clone(),
            InFlightBranchRead {
                scope,
                invalidated: false,
            },
        );
    }

    pub(crate) fn invalidate_session(&mut self, session_id: &str) {
        self.entries
            .retain(|scope, _| scope.session_id != session_id);
        if let Some(read) = self.in_flight.get_mut(session_id) {
            read.invalidated = true;
        }
    }

    fn invalidate_workspace(&mut self, workspace_root: &str) {
        let key = crate::state::workspace_cache_key(workspace_root);
        self.entries.retain(|scope, _| scope.workspace_key != key);
        for read in self.in_flight.values_mut() {
            if read.scope.workspace_key == key {
                read.invalidated = true;
            }
        }
    }

    fn forget_session(&mut self, session_id: &str) {
        self.entries
            .retain(|scope, _| scope.session_id != session_id);
        self.in_flight.remove(session_id);
    }

    fn forget_workspace(&mut self, workspace_root: &str) {
        let key = crate::state::workspace_cache_key(workspace_root);
        self.entries.retain(|scope, _| scope.workspace_key != key);
        self.in_flight
            .retain(|_, read| read.scope.workspace_key != key);
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.in_flight.clear();
    }
}

#[derive(Debug, Clone, Default)]
pub struct BranchPicker {
    pub query: String,
    /// Index into the matching branches; one past them is the pinned action.
    pub selected: usize,
    /// `None` until the daemon answers or a valid cached entry is reused.
    pub list: Option<CheckoutBranchList>,
    /// The next chosen branch is the base of a new worktree.
    pub new_worktree: bool,
    pub pending: Option<BranchChoice>,
    pub error: Option<String>,
    /// True while a list read or refresh is outstanding for this picker's scope.
    pub refreshing: bool,
    /// Checkout/session scope this picker was opened for.
    pub scope: BranchPickerScope,
    error_from_refresh: bool,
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

    fn apply_refreshed_list(&mut self, list: CheckoutBranchList) {
        let had_list = self.list.is_some();
        let (was_pinned, prev_name) = if had_list {
            let prev = self.matches();
            (
                self.selected == prev.len(),
                prev.get(self.selected).map(|b| b.name.clone()),
            )
        } else {
            (false, None)
        };
        let is_unavailable = list.unavailable.is_some();
        let worktree_blocked = list.worktree_blocked.is_some();
        self.list = Some(list);
        self.refreshing = false;
        if self.error_from_refresh {
            self.error = None;
            self.error_from_refresh = false;
        }
        if is_unavailable {
            self.new_worktree = false;
            self.selected = 0;
            return;
        }
        if worktree_blocked {
            self.new_worktree = false;
        }
        if !had_list {
            self.select_current();
            return;
        }
        let matches = self.matches();
        if was_pinned {
            self.selected = matches.len();
        } else if let Some(name) = prev_name {
            if let Some(pos) = matches.iter().position(|b| b.name == name) {
                self.selected = pos;
            } else {
                // Keep selection on a valid branch when the previous branch disappears.
                self.selected = self.selected.min(matches.len().saturating_sub(1));
            }
        } else {
            self.select_current();
        }
    }
}

impl GuiState {
    pub(crate) fn current_branch_picker_scope(&self) -> Option<BranchPickerScope> {
        let session_id = self.active_session_id.clone()?;
        Some(BranchPickerScope::new(
            session_id,
            &self.workspace_root,
            self.active_worktree_id.clone(),
        ))
    }

    /// Opens the picker shell immediately for the active chat, reusing any valid
    /// checkout-scoped rows while refreshing and coalescing duplicate in-flight reads.
    pub fn open_branch_picker(&mut self) -> Option<ClientCommand> {
        if self.worktree_pending {
            return None;
        }
        let scope = self.current_branch_picker_scope()?;
        let session_id = scope.session_id.clone();
        self.focus_composer();
        self.slash_open = false;
        self.mention_suggestions.clear();

        let cached = self.branch_picker_cache.entries.get(&scope).cloned();
        let should_request = !self.branch_picker_cache.in_flight.contains_key(&session_id);
        let mut picker = BranchPicker {
            list: cached,
            refreshing: true,
            scope: scope.clone(),
            ..BranchPicker::default()
        };
        if picker.list.is_some() {
            picker.select_current();
        }
        self.branch_picker = Some(picker);
        if should_request {
            self.branch_picker_cache.begin_in_flight(scope);
            Some(ClientCommand::ListCheckoutBranches { session_id })
        } else {
            None
        }
    }

    pub fn set_branch_query(&mut self, query: &str) {
        if let Some(picker) = self.branch_picker.as_mut() {
            picker.query = query.to_string();
            picker.selected = 0;
            if !picker.error_from_refresh {
                picker.error = None;
            }
        }
    }

    /// Leaves the choice of a base, or closes the picker.
    pub fn escape_branch_picker(&mut self) {
        match self.branch_picker.as_mut() {
            Some(picker) if picker.new_worktree && picker.pending.is_none() => {
                picker.new_worktree = false;
                picker.error = None;
                picker.error_from_refresh = false;
            }
            _ => self.branch_picker = None,
        }
    }

    /// Acts on row `index`: a matching branch, or the pinned action after them.
    pub fn activate_branch_row(&mut self, index: usize) -> Option<ClientCommand> {
        let current_scope = self.current_branch_picker_scope()?;
        let target = {
            let picker = self.branch_picker.as_ref()?;
            if picker.scope != current_scope {
                self.branch_picker = None;
                return None;
            }
            picker.list.as_ref()?;
            match picker.matches().get(index) {
                Some(branch) => BranchRowTarget::Branch(branch.name.clone()),
                None => BranchRowTarget::WorktreeAction,
            }
        };
        self.activate_branch_target(&current_scope, target)
    }

    /// Acts on an explicit branch or pinned-action target, guarding against stale
    /// workspace/session scopes and shifted branch rows.
    pub fn activate_branch_target(
        &mut self,
        expected_scope: &BranchPickerScope,
        target: BranchRowTarget,
    ) -> Option<ClientCommand> {
        let current_scope = self.current_branch_picker_scope()?;
        if &current_scope != expected_scope {
            if self
                .branch_picker
                .as_ref()
                .is_some_and(|p| p.scope != current_scope)
            {
                self.branch_picker = None;
            }
            return None;
        }
        let session_id = current_scope.session_id.clone();
        let picker = self.branch_picker.as_mut()?;
        if picker.scope != current_scope {
            self.branch_picker = None;
            return None;
        }
        if picker.pending.is_some() {
            return None;
        }
        let list = picker.list.as_ref()?;
        let branch = match target {
            BranchRowTarget::Branch(name) => Some(
                picker
                    .matches()
                    .into_iter()
                    .find(|b| b.name == name)?
                    .clone(),
            ),
            BranchRowTarget::WorktreeAction => None,
        };
        picker.error = None;
        picker.error_from_refresh = false;
        let Some(branch) = branch else {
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
            if let Some(reason) = &list.worktree_blocked {
                picker.new_worktree = false;
                picker.error = Some(reason.clone());
                return None;
            }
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

    /// Clears in-flight read state when sending `ListCheckoutBranches` fails locally.
    pub fn fail_branch_list_send(&mut self, session_id: &str) {
        self.branch_picker_cache.in_flight.remove(session_id);
        if self.active_session_id.as_deref() == Some(session_id)
            && let Some(picker) = self.branch_picker.as_mut()
        {
            picker.refreshing = false;
            picker.error = Some("Could not refresh branches.".to_string());
            picker.error_from_refresh = true;
        }
    }

    pub(crate) fn apply_checkout_branches(&mut self, session_id: String, list: CheckoutBranchList) {
        let read = self.branch_picker_cache.in_flight.remove(&session_id);
        let active_matches = self.active_session_id.as_deref() == Some(session_id.as_str());
        let current_scope = active_matches
            .then(|| self.current_branch_picker_scope())
            .flatten();

        let Some(read) = read else { return };
        if read.invalidated || current_scope.as_ref() != Some(&read.scope) {
            if let Some(scope) = current_scope
                && self
                    .branch_picker
                    .as_ref()
                    .is_some_and(|p| p.scope == scope)
            {
                self.branch_picker_cache.begin_in_flight(scope.clone());
                if let Some(picker) = self.branch_picker.as_mut() {
                    picker.refreshing = true;
                }
                self.pending_git_commands
                    .push(ClientCommand::ListCheckoutBranches {
                        session_id: scope.session_id,
                    });
            }
            return;
        }
        let Some(scope) = current_scope else {
            return;
        };

        self.branch_picker_cache
            .entries
            .insert(scope.clone(), list.clone());
        if let Some(picker) = self.branch_picker.as_mut()
            && picker.scope == scope
        {
            picker.apply_refreshed_list(list);
        }
    }

    pub(crate) fn apply_checkout_switched(&mut self, branch: String) {
        self.branch_picker = None;
        self.invalidate_branch_picker_workspace(&self.workspace_root.clone());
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
        let active_session = self.active_session_id.clone();
        let Some(picker) = self.branch_picker.as_mut() else {
            if let Some(session_id) = active_session.as_deref() {
                self.branch_picker_cache.in_flight.remove(session_id);
            }
            return;
        };
        match picker.pending.take() {
            Some(BranchChoice::Worktree) => {
                if self.active_worktree_id.is_none() {
                    self.checkout_mode = CheckoutMode::Local;
                }
                picker.error_from_refresh = false;
            }
            Some(BranchChoice::Switch) => {
                picker.error_from_refresh = false;
            }
            None if picker.refreshing || picker.list.is_none() => {
                picker.refreshing = false;
                picker.error_from_refresh = true;
                if let Some(session_id) = active_session.as_deref() {
                    self.branch_picker_cache.in_flight.remove(session_id);
                }
            }
            None => return,
        }
        picker.error = Some(reason.to_string());
    }

    pub(crate) fn invalidate_branch_picker_workspace(&mut self, workspace_root: &str) {
        self.branch_picker_cache
            .invalidate_workspace(workspace_root);
    }

    pub(crate) fn invalidate_branch_picker_session(&mut self, session_id: &str) {
        self.branch_picker_cache.invalidate_session(session_id);
    }

    pub(crate) fn forget_branch_picker_session(&mut self, session_id: &str) {
        self.branch_picker_cache.forget_session(session_id);
    }

    pub(crate) fn forget_branch_picker_workspace(&mut self, workspace_root: &str) {
        self.branch_picker_cache.forget_workspace(workspace_root);
    }

    pub(crate) fn clear_branch_picker_cache(&mut self) {
        self.branch_picker_cache.clear();
        if let Some(picker) = self.branch_picker.as_mut() {
            picker.refreshing = false;
        }
    }

    pub(crate) fn sync_branch_picker_scope(&mut self) {
        let current_scope = self.current_branch_picker_scope();
        if self
            .branch_picker
            .as_ref()
            .is_some_and(|picker| current_scope.as_ref() != Some(&picker.scope))
        {
            self.branch_picker = None;
        }
    }
}
