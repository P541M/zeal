//! Shared, headless-testable state for the Plugins & Connections hub popup and
//! the linked-only Settings → Plugins & Connections list.

use crate::actions::{InputFocus, sanitize_single_line};
use zeal_protocol::{
    ClientCommand, ConnectionEntry, ConnectionHealth, ConnectionKey, ConnectionMembership,
    ConnectionMutation, ConnectionPrerequisiteCheck, ConnectionSourceKind, ExtensionScope,
};

/// Maximum modal height for `viewport_height`, keeping breathing room around
/// the dialog while clamping to a readable range.
#[must_use]
pub fn dialog_max_height(viewport_height: f32) -> f32 {
    (viewport_height - 64.0).clamp(260.0, 620.0)
}

/// Maximum scrollable list height inside the dialog so short lists hug their
/// content and long lists scroll cleanly within `dialog_max_h`.
#[must_use]
pub fn list_scroll_max_height(dialog_max_h: f32, show_search: bool, details_open: bool) -> f32 {
    let header_h = 52.0;
    let search_h = if show_search { 52.0 } else { 0.0 };
    let footer_h = if details_open { 108.0 } else { 36.0 };
    (dialog_max_h - header_h - search_h - footer_h).max(80.0)
}

/// Returns whether a list row should display its health badge.
///
/// Omits the redundant `"Idle"` badge on unconnected `Available` rows while
/// keeping status badges visible for active, workspace, attention, and any
/// non-`Idle` entries.
#[must_use]
pub fn should_show_health_badge(entry: &ConnectionEntry) -> bool {
    !(entry.membership == ConnectionMembership::Available && entry.health == ConnectionHealth::Idle)
}

/// Where the Plugins & Connections hub was opened from so close restores origin.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum HubOrigin {
    #[default]
    Sidebar,
    Palette,
    Settings,
}

/// Active focus zone inside the Plugins & Connections hub dialog.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum HubFocus {
    #[default]
    Search,
    List,
    Detail,
    Confirm,
}

/// Explicit confirmation step inside the Plugins & Connections hub.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HubConfirmation {
    Connect {
        key: ConnectionKey,
    },
    DisconnectPlugin {
        key: ConnectionKey,
    },
    RemoveGlobalServer {
        key: ConnectionKey,
    },
    DirtySettings {
        key: ConnectionKey,
        action: ConnectionMutation,
    },
}

/// Entries grouped by saved membership in server order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HubGroups<'a> {
    pub connected: Vec<&'a ConnectionEntry>,
    pub available: Vec<&'a ConnectionEntry>,
    pub workspace: Vec<&'a ConnectionEntry>,
    pub needs_attention: Vec<&'a ConnectionEntry>,
}

impl<'a> HubGroups<'a> {
    /// Returns only non-empty groups in display order with their headings.
    #[must_use]
    pub fn visible_sections(&self) -> Vec<(&'static str, &[&'a ConnectionEntry])> {
        let mut sections = Vec::new();
        if !self.connected.is_empty() {
            sections.push(("Connected", self.connected.as_slice()));
        }
        if !self.available.is_empty() {
            sections.push(("Available", self.available.as_slice()));
        }
        if !self.workspace.is_empty() {
            sections.push((
                "Workspace connections · current project",
                self.workspace.as_slice(),
            ));
        }
        if !self.needs_attention.is_empty() {
            sections.push(("Needs attention", self.needs_attention.as_slice()));
        }
        sections
    }
}

/// Authoritative snapshot and dialog-local navigation state shared between the
/// Plugins & Connections popup and Settings → Plugins & Connections.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionsHubState {
    // Confirmed snapshot
    pub revision: Option<String>,
    pub entries: Vec<ConnectionEntry>,
    pub snapshot_session_id: Option<String>,
    pub workspace_trusted: Option<bool>,
    pub plugins_dir_hint: Option<String>,
    pub has_snapshot: bool,

    // Request correlation
    pub transport_generation: u64,
    pub next_request_id: u64,
    pub pending_list: Option<(u64, u64, Option<String>)>,
    pub pending_setup: Option<(u64, u64, ConnectionKey)>,
    pub pending_mutation: Option<(u64, u64, ConnectionKey, ConnectionMutation)>,
    pub awaiting_post_save_refresh: bool,

    // Dialog-local UI state
    pub open: bool,
    pub opened_from: HubOrigin,
    pub return_focus: InputFocus,
    pub focus: HubFocus,
    pub query: String,
    pub selected_key: Option<ConnectionKey>,
    pub detail_open: bool,
    pub confirmation: Option<HubConfirmation>,
    pub setup_check: Option<(
        ConnectionKey,
        Vec<ConnectionPrerequisiteCheck>,
        bool,
        Option<String>,
    )>,
    pub loading: bool,
    pub mutating: bool,
    pub checking_setup: bool,
    pub error: Option<String>,
    pub info_note: Option<String>,
    pub saved_refresh_needed: bool,
    pub announcement: Option<String>,
    pub list_scroll_index: usize,
    pub manifest_details_open: bool,
}

impl Default for ConnectionsHubState {
    fn default() -> Self {
        Self::new()
    }
}

impl ConnectionsHubState {
    /// Initializes an empty hub state with no snapshot loaded yet.
    #[must_use]
    pub fn new() -> Self {
        Self {
            revision: None,
            entries: Vec::new(),
            snapshot_session_id: None,
            workspace_trusted: None,
            plugins_dir_hint: None,
            has_snapshot: false,
            transport_generation: 0,
            next_request_id: 1,
            pending_list: None,
            pending_setup: None,
            pending_mutation: None,
            awaiting_post_save_refresh: false,
            open: false,
            opened_from: HubOrigin::Sidebar,
            return_focus: InputFocus::Composer,
            focus: HubFocus::Search,
            query: String::new(),
            selected_key: None,
            detail_open: false,
            confirmation: None,
            setup_check: None,
            loading: false,
            mutating: false,
            checking_setup: false,
            error: None,
            info_note: None,
            saved_refresh_needed: false,
            announcement: None,
            list_scroll_index: 0,
            manifest_details_open: false,
        }
    }

    fn alloc_request_id(&mut self) -> u64 {
        let id = self.next_request_id;
        self.next_request_id = self.next_request_id.wrapping_add(1).max(1);
        id
    }

    /// Starts a read-only `GetConnections` refresh for `session_id` (or global scope if `None`).
    #[must_use]
    pub fn request_refresh(&mut self, session_id: Option<String>) -> ClientCommand {
        let request_id = self.alloc_request_id();
        self.pending_list = Some((request_id, self.transport_generation, session_id.clone()));
        self.loading = true;
        ClientCommand::GetConnections {
            request_id,
            session_id,
        }
    }

    /// Retries a read-only refresh without repeating any previous mutation.
    #[must_use]
    pub fn retry_refresh(&mut self, session_id: Option<String>) -> ClientCommand {
        self.request_refresh(session_id)
    }

    /// Requests a prerequisite check for `key` against the confirmed snapshot revision.
    #[must_use]
    pub fn request_setup_check(&mut self, key: ConnectionKey) -> Option<ClientCommand> {
        if self.checking_setup
            || self.mutating
            || self.pending_setup.is_some()
            || self.pending_mutation.is_some()
        {
            return None;
        }
        let expected_revision = self.revision.clone()?;
        let request_id = self.alloc_request_id();
        self.pending_setup = Some((request_id, self.transport_generation, key.clone()));
        self.checking_setup = true;
        self.error = None;
        Some(ClientCommand::CheckConnectionSetup {
            request_id,
            key,
            expected_revision,
        })
    }

    /// Opens an in-dialog confirmation prompt and focuses it.
    pub fn begin_confirmation(&mut self, confirmation: HubConfirmation) {
        self.confirmation = Some(confirmation);
        self.focus = HubFocus::Confirm;
    }

    /// Submits a single revision-checked connection mutation.
    ///
    /// Suppresses duplicate clicks while another mutation is in flight, and
    /// routes through [`HubConfirmation::DirtySettings`] when Settings has
    /// unsaved raw TOML edits.
    #[must_use]
    pub fn request_mutation(
        &mut self,
        key: ConnectionKey,
        action: ConnectionMutation,
        settings_dirty: bool,
    ) -> Option<ClientCommand> {
        if self.mutating || self.pending_mutation.is_some() {
            return None;
        }
        if settings_dirty {
            self.confirmation = Some(HubConfirmation::DirtySettings { key, action });
            self.focus = HubFocus::Confirm;
            return None;
        }
        let Some(expected_revision) = self.revision.clone() else {
            self.error = Some("Refresh connections before saving changes.".to_string());
            return None;
        };
        let request_id = self.alloc_request_id();
        self.pending_mutation = Some((request_id, self.transport_generation, key, action.clone()));
        self.mutating = true;
        self.confirmation = None;
        self.error = None;
        Some(ClientCommand::UpdateConnection {
            request_id,
            action,
            expected_revision,
        })
    }

    /// Applies a `ConnectionsSnapshot` reply if it matches the active request,
    /// transport generation, and session scope. Returns `false` if stale and ignored.
    pub fn apply_snapshot(
        &mut self,
        request_id: u64,
        session_id: Option<String>,
        revision: String,
        workspace_trusted: Option<bool>,
        plugins_dir_hint: String,
        entries: Vec<ConnectionEntry>,
    ) -> bool {
        let Some((expected_id, expected_gen, expected_session)) = &self.pending_list else {
            return false;
        };
        if *expected_id != request_id
            || *expected_gen != self.transport_generation
            || *expected_session != session_id
        {
            return false;
        }

        let old_key = self.selected_key.clone();
        let old_pos = old_key
            .as_ref()
            .and_then(|key| self.visible_keys().iter().position(|k| k == key));

        self.pending_list = None;
        self.revision = Some(revision);
        self.snapshot_session_id = session_id;
        self.workspace_trusted = workspace_trusted;
        self.plugins_dir_hint = Some(plugins_dir_hint);
        self.entries = entries;
        self.has_snapshot = true;
        self.loading = false;
        self.error = None;
        self.saved_refresh_needed = false;
        self.awaiting_post_save_refresh = false;

        let new_visible = self.visible_keys();
        if let Some(key) = old_key {
            if let Some(new_pos) = new_visible.iter().position(|k| k == &key) {
                if let Some(prev) = old_pos
                    && prev != new_pos
                {
                    let name = self
                        .entry(&key)
                        .map(|e| sanitize_single_line(&e.name))
                        .unwrap_or_else(|| sanitize_single_line(&key.id));
                    self.announcement = Some(format!("{name} moved to position {}.", new_pos + 1));
                    self.list_scroll_index = new_pos;
                }
                self.selected_key = Some(key);
            } else if self.entries.iter().any(|e| e.key == key) {
                self.selected_key = Some(key);
            } else {
                self.selected_key = new_visible.first().cloned();
                self.detail_open = false;
                if self.focus == HubFocus::Detail {
                    self.focus = HubFocus::List;
                }
                self.list_scroll_index = 0;
            }
        } else if self.list_scroll_index >= new_visible.len() {
            self.list_scroll_index = 0;
        }
        true
    }

    /// Applies a `ConnectionSetupChecked` reply if it matches the pending request.
    pub fn apply_setup_checked(
        &mut self,
        request_id: u64,
        key: ConnectionKey,
        revision: String,
        prerequisites: Vec<ConnectionPrerequisiteCheck>,
        ready_to_connect: bool,
        detail: Option<String>,
    ) -> bool {
        let Some((expected_id, expected_gen, expected_key)) = &self.pending_setup else {
            return false;
        };
        if *expected_id != request_id
            || *expected_gen != self.transport_generation
            || expected_key != &key
        {
            return false;
        }
        self.pending_setup = None;
        self.checking_setup = false;
        if self.pending_list.is_none() && !self.awaiting_post_save_refresh {
            self.revision = Some(revision);
        }
        self.setup_check = Some((
            key,
            prerequisites,
            ready_to_connect,
            detail.map(|d| sanitize_single_line(&d)),
        ));
        true
    }

    /// Applies a successful `ConnectionUpdated` reply and queues a read-only refresh.
    #[must_use]
    pub fn apply_updated(
        &mut self,
        request_id: u64,
        action: ConnectionMutation,
        revision: String,
        note: Option<String>,
        session_id: Option<String>,
    ) -> Option<ClientCommand> {
        let Some((expected_id, expected_gen, _expected_key, expected_action)) =
            &self.pending_mutation
        else {
            return None;
        };
        if *expected_id != request_id
            || *expected_gen != self.transport_generation
            || expected_action != &action
        {
            return None;
        }
        self.pending_mutation = None;
        self.mutating = false;
        self.info_note = note.map(|n| sanitize_single_line(&n));
        self.revision = Some(revision);
        self.awaiting_post_save_refresh = true;
        self.error = None;
        Some(self.request_refresh(session_id))
    }

    /// Applies a `ConnectionActionFailed` reply matching an in-flight mutation or setup check.
    /// Preserves the last confirmed snapshot and membership.
    pub fn apply_action_failed(&mut self, request_id: u64, reason: String) -> bool {
        if let Some((expected_id, expected_gen, _, _)) = &self.pending_mutation
            && *expected_id == request_id
            && *expected_gen == self.transport_generation
        {
            self.pending_mutation = None;
            self.mutating = false;
            self.error = Some(sanitize_single_line(&reason));
            return true;
        }
        if let Some((expected_id, expected_gen, _)) = &self.pending_setup
            && *expected_id == request_id
            && *expected_gen == self.transport_generation
        {
            self.pending_setup = None;
            self.checking_setup = false;
            self.error = Some(sanitize_single_line(&reason));
            return true;
        }
        false
    }

    /// Handles a daemon `CommandRejected` when a connection request is in flight.
    pub fn apply_rejection(&mut self, reason: &str) {
        if self.pending_list.is_none()
            && self.pending_setup.is_none()
            && self.pending_mutation.is_none()
            && !self.awaiting_post_save_refresh
        {
            return;
        }
        let clean = sanitize_single_line(reason);
        if self.awaiting_post_save_refresh {
            self.saved_refresh_needed = true;
            self.awaiting_post_save_refresh = false;
            self.error = Some(format!("Saved, refresh needed: {clean}"));
        } else {
            self.error = Some(clean);
        }
        self.pending_list = None;
        self.pending_setup = None;
        self.pending_mutation = None;
        self.loading = false;
        self.mutating = false;
        self.checking_setup = false;
    }

    /// Bumps the transport generation and clears pending requests on disconnect.
    pub fn apply_disconnect(&mut self) {
        self.transport_generation = self.transport_generation.wrapping_add(1);
        self.pending_list = None;
        self.pending_setup = None;
        self.pending_mutation = None;
        self.loading = false;
        self.mutating = false;
        self.checking_setup = false;
        if self.awaiting_post_save_refresh {
            self.saved_refresh_needed = true;
            self.awaiting_post_save_refresh = false;
            self.error = Some("Saved, refresh needed: disconnected before refresh.".to_string());
        }
    }

    /// Clears pending flags after a transport send failure (daemon unavailable).
    /// When a mutation already succeeded and only the follow-up refresh failed to send,
    /// surfaces `"Saved, refresh needed"` so retries remain read-only.
    pub fn apply_send_failure(&mut self) {
        self.pending_list = None;
        self.pending_setup = None;
        self.pending_mutation = None;
        self.loading = false;
        self.mutating = false;
        self.checking_setup = false;
        if self.awaiting_post_save_refresh {
            self.saved_refresh_needed = true;
            self.awaiting_post_save_refresh = false;
            self.error = Some("Saved, refresh needed: daemon is unavailable.".to_string());
        } else {
            self.error = Some("Daemon is unavailable; reconnect and retry.".to_string());
        }
    }

    /// Invalidates session-bound snapshot state on session or workspace change.
    /// Returns a refresh command if the hub is currently open.
    #[must_use]
    pub fn invalidate_for_scope_change(
        &mut self,
        new_session_id: Option<String>,
    ) -> Option<ClientCommand> {
        if self.snapshot_session_id != new_session_id {
            self.workspace_trusted = None;
            self.entries.retain(|e| e.scope != ExtensionScope::Project);
            self.snapshot_session_id = None;
            self.has_snapshot = false;
            self.revision = None;
        }
        self.pending_list = None;
        self.pending_setup = None;
        self.loading = false;
        self.checking_setup = false;
        if self
            .setup_check
            .as_ref()
            .is_some_and(|(key, _, _, _)| key.source == ConnectionSourceKind::ProjectMcp)
        {
            self.setup_check = None;
        }
        if self.open {
            Some(self.request_refresh(new_session_id))
        } else {
            None
        }
    }

    /// Marks the cached revision stale after an external settings reload without
    /// clobbering an active mutation or post-save refresh.
    #[must_use]
    pub fn invalidate_for_settings_reload(&mut self) -> Option<ClientCommand> {
        if self.awaiting_post_save_refresh || self.pending_mutation.is_some() {
            return None;
        }
        self.revision = None;
        if self.open {
            let sid = self
                .pending_list
                .as_ref()
                .and_then(|(_, _, sid)| sid.clone())
                .or_else(|| self.snapshot_session_id.clone());
            return Some(self.request_refresh(sid));
        }
        None
    }

    /// Looks up a connection entry by its stable scoped key.
    #[must_use]
    pub fn entry(&self, key: &ConnectionKey) -> Option<&ConnectionEntry> {
        self.entries.iter().find(|e| &e.key == key)
    }

    /// Returns entries filtered by `query` (case-insensitive substring match on
    /// display name, ID, mentions, and example mentions) and grouped by membership.
    #[must_use]
    pub fn filtered_groups(&self) -> HubGroups<'_> {
        let needle = self.query.trim().to_lowercase();
        let mut groups = HubGroups::default();
        for entry in &self.entries {
            if !matches_query(entry, &needle) {
                continue;
            }
            match entry.membership {
                ConnectionMembership::Connected => groups.connected.push(entry),
                ConnectionMembership::Available => groups.available.push(entry),
                ConnectionMembership::Workspace => groups.workspace.push(entry),
                ConnectionMembership::NeedsAttention => groups.needs_attention.push(entry),
            }
        }
        groups
    }

    /// Flattened keyboard-navigation order across all visible groups.
    #[must_use]
    pub fn visible_keys(&self) -> Vec<ConnectionKey> {
        let groups = self.filtered_groups();
        groups
            .connected
            .into_iter()
            .chain(groups.available)
            .chain(groups.workspace)
            .chain(groups.needs_attention)
            .map(|e| e.key.clone())
            .collect()
    }

    /// Linked global entries shown in Settings → Plugins & Connections.
    /// Excludes disabled presets, invalid manifests, and project-scoped MCP entries.
    #[must_use]
    pub fn settings_linked_entries(&self) -> Vec<&ConnectionEntry> {
        self.entries
            .iter()
            .filter(|e| {
                e.membership == ConnectionMembership::Connected
                    && e.scope != ExtensionScope::Project
            })
            .collect()
    }

    /// Moves selection to the next visible entry.
    pub fn select_next(&mut self) {
        let keys = self.visible_keys();
        if keys.is_empty() {
            self.selected_key = None;
            self.list_scroll_index = 0;
            return;
        }
        let next_idx = self
            .selected_key
            .as_ref()
            .and_then(|sel| keys.iter().position(|k| k == sel))
            .map_or(0, |idx| (idx + 1).min(keys.len() - 1));
        self.selected_key = Some(keys[next_idx].clone());
        self.list_scroll_index = next_idx;
    }

    /// Moves selection to the previous visible entry.
    pub fn select_prev(&mut self) {
        let keys = self.visible_keys();
        if keys.is_empty() {
            self.selected_key = None;
            self.list_scroll_index = 0;
            return;
        }
        let prev_idx = self
            .selected_key
            .as_ref()
            .and_then(|sel| keys.iter().position(|k| k == sel))
            .map_or(0, |idx| idx.saturating_sub(1));
        self.selected_key = Some(keys[prev_idx].clone());
        self.list_scroll_index = prev_idx;
    }

    /// Updates the search query and resets scroll position.
    pub fn set_query(&mut self, query: String) {
        self.query = query;
        self.list_scroll_index = 0;
    }

    /// Opens the in-place detail pane for `key`.
    pub fn open_detail(&mut self, key: ConnectionKey) {
        if self
            .setup_check
            .as_ref()
            .is_some_and(|(existing, _, _, _)| existing != &key)
        {
            self.setup_check = None;
        }
        self.selected_key = Some(key);
        self.detail_open = true;
        self.focus = HubFocus::Detail;
    }

    /// Closes the in-place detail pane and returns focus to the list.
    pub fn back_from_detail(&mut self) {
        self.detail_open = false;
        self.confirmation = None;
        self.focus = HubFocus::List;
    }

    /// Closes the hub popup while preserving the confirmed snapshot, query, and selection.
    pub fn close(&mut self) {
        self.open = false;
        self.detail_open = false;
        self.confirmation = None;
        self.manifest_details_open = false;
        self.focus = HubFocus::Search;
        if !self.awaiting_post_save_refresh {
            self.pending_list = None;
            self.loading = false;
        }
        self.pending_setup = None;
        self.checking_setup = false;
    }
}

fn matches_query(entry: &ConnectionEntry, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    entry.name.to_lowercase().contains(needle)
        || entry.key.id.to_lowercase().contains(needle)
        || entry
            .mentions
            .iter()
            .any(|m| m.to_lowercase().contains(needle))
        || entry
            .example_mentions
            .iter()
            .any(|m| m.to_lowercase().contains(needle))
}
