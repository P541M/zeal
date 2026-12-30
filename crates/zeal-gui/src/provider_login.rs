//! Pure desktop state and reducer for guided Codex and Claude Code sign-in.

use zeal_protocol::{
    BackendKind, CliSignIn, ClientCommand, ProviderHealthEntry, ProviderHealthStatus,
    ProviderLoginAction, ProviderLoginFailure, ProviderLoginMethod, ProviderLoginPhase,
    ProviderLoginStatus, SecretText,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PromptAction {
    OpenUrl,
    CopyUrl,
    FetchDeviceCode,
}

/// What a key does for the keyboard focus of the sign-in buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusKey {
    Next,
    Previous,
    /// The focused button handles the key itself.
    Activate,
    /// Focus goes back to the window before Escape does its usual work.
    Release,
}

/// Routes a key. `tab_cycles` is whether the view shows sign-in buttons and has
/// no other use for Tab; `modified` is Ctrl, Alt or the platform key.
#[must_use]
pub fn focus_key(
    key: &str,
    shift: bool,
    modified: bool,
    tab_cycles: bool,
    button_focused: bool,
) -> Option<FocusKey> {
    if modified {
        return None;
    }
    match key {
        "tab" if tab_cycles && shift => Some(FocusKey::Previous),
        "tab" if tab_cycles => Some(FocusKey::Next),
        "enter" | "space" if button_focused => Some(FocusKey::Activate),
        "escape" if button_focused => Some(FocusKey::Release),
        _ => None,
    }
}

/// Per-backend desktop sign-in UI state.
#[derive(Debug, Default)]
pub struct BackendLoginState {
    pub status: Option<ProviderLoginStatus>,
    pub started_here: bool,
    pub opened_once: bool,
    pending_prompt_action: Option<PromptAction>,
    pub host: Option<String>,
    pub user_code: Option<SecretText>,
    pub confirm_sign_out: bool,
    pub expanded: bool,
}

impl BackendLoginState {
    /// The running or last finished install or update.
    #[must_use]
    pub fn setup_status(&self) -> Option<&ProviderLoginStatus> {
        self.status
            .as_ref()
            .filter(|status| status.action.is_setup())
    }

    /// Returns `true` if a login or sign-out is currently in progress.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.status
            .as_ref()
            .is_some_and(|s| is_active_phase(s.phase))
    }
}

/// Pure reducer managing Claude Code and Codex sign-in flows across onboarding,
/// Settings -> Agents, and Auth recovery cards.
#[derive(Debug, Default)]
pub struct ProviderLoginState {
    pub claude: BackendLoginState,
    pub codex: BackendLoginState,
    pending_commands: Vec<ClientCommand>,
    pending_open_url: Option<SecretText>,
    pending_copy_text: Option<SecretText>,
}

impl ProviderLoginState {
    /// Returns the state slot for `backend` (`Claude` or `Codex`).
    #[must_use]
    pub fn slot(&self, backend: BackendKind) -> Option<&BackendLoginState> {
        match backend {
            BackendKind::Claude => Some(&self.claude),
            BackendKind::Codex => Some(&self.codex),
            _ => None,
        }
    }

    /// Returns a mutable state slot for `backend` (`Claude` or `Codex`).
    pub fn slot_mut(&mut self, backend: BackendKind) -> Option<&mut BackendLoginState> {
        match backend {
            BackendKind::Claude => Some(&mut self.claude),
            BackendKind::Codex => Some(&mut self.codex),
            _ => None,
        }
    }

    /// Toggles the inline expansion for `backend` in Settings -> Agents.
    pub fn toggle_expanded(&mut self, backend: BackendKind) {
        if let Some(slot) = self.slot_mut(backend) {
            slot.expanded = !slot.expanded;
            if !slot.expanded {
                slot.confirm_sign_out = false;
            }
        }
    }

    /// Expands `backend` in Settings -> Agents without starting a login.
    pub fn expand(&mut self, backend: BackendKind) {
        if let Some(slot) = self.slot_mut(backend) {
            slot.expanded = true;
        }
    }

    /// Starts a sign-in flow for `backend` and queues `StartProviderLogin`.
    pub fn start_login(
        &mut self,
        backend: BackendKind,
        method: ProviderLoginMethod,
        session_id: Option<String>,
    ) {
        let Some(slot) = self.slot_mut(backend) else {
            return;
        };
        slot.started_here = true;
        slot.opened_once = false;
        slot.pending_prompt_action = None;
        slot.host = None;
        slot.user_code = None;
        slot.confirm_sign_out = false;
        slot.expanded = true;
        self.pending_commands
            .push(ClientCommand::StartProviderLogin {
                backend,
                method,
                session_id,
                account: None,
            });
    }

    /// Asks core to install or update `backend`. `command` is the proposed
    /// action the user saw, which core compares with its own.
    pub fn start_setup(&mut self, backend: BackendKind, command: String) {
        if self.slot(backend).is_some_and(|slot| !slot.is_active()) {
            self.pending_commands
                .push(ClientCommand::StartProviderSetup { backend, command });
        }
    }

    /// Opens the inline sign-out confirmation for `backend`.
    pub fn request_sign_out_confirm(&mut self, backend: BackendKind) {
        if let Some(slot) = self.slot_mut(backend) {
            slot.confirm_sign_out = true;
            slot.expanded = true;
        }
    }

    /// Closes the inline sign-out confirmation for `backend`.
    pub fn cancel_sign_out_confirm(&mut self, backend: BackendKind) {
        if let Some(slot) = self.slot_mut(backend) {
            slot.confirm_sign_out = false;
        }
    }

    /// Dismisses any open sign-out confirmation (for Escape). Returns `true` if one was open.
    pub fn dismiss_sign_out_confirmation(&mut self) -> bool {
        let mut dismissed = false;
        if self.claude.confirm_sign_out {
            self.claude.confirm_sign_out = false;
            dismissed = true;
        }
        if self.codex.confirm_sign_out {
            self.codex.confirm_sign_out = false;
            dismissed = true;
        }
        dismissed
    }

    /// Confirms sign-out for `backend` and queues `SignOutProvider`.
    pub fn confirm_sign_out(&mut self, backend: BackendKind, session_id: Option<String>) {
        let Some(slot) = self.slot_mut(backend) else {
            return;
        };
        if !slot.confirm_sign_out {
            return;
        }
        slot.confirm_sign_out = false;
        slot.started_here = true;
        slot.user_code = None;
        slot.host = None;
        self.pending_commands.push(ClientCommand::SignOutProvider {
            backend,
            session_id,
            account: None,
        });
    }

    /// Fetches the sign-in URL again to open it in the browser.
    pub fn request_open_again(&mut self, backend: BackendKind) {
        let Some(slot) = self.slot_mut(backend) else {
            return;
        };
        if !slot.started_here {
            return;
        }
        let Some(status) = &slot.status else {
            return;
        };
        if matches!(
            status.phase,
            ProviderLoginPhase::WaitingForBrowser { prompt_ready: true }
                | ProviderLoginPhase::WaitingForDeviceCode
        ) {
            let login_id = status.login_id.clone();
            slot.pending_prompt_action = Some(PromptAction::OpenUrl);
            self.pending_commands
                .push(ClientCommand::GetProviderLoginPrompt { login_id });
        }
    }

    /// Fetches the sign-in URL again to copy it to the clipboard.
    pub fn request_copy_link(&mut self, backend: BackendKind) {
        let Some(slot) = self.slot_mut(backend) else {
            return;
        };
        if !slot.started_here {
            return;
        }
        let Some(status) = &slot.status else {
            return;
        };
        if matches!(
            status.phase,
            ProviderLoginPhase::WaitingForBrowser { prompt_ready: true }
                | ProviderLoginPhase::WaitingForDeviceCode
        ) {
            let login_id = status.login_id.clone();
            slot.pending_prompt_action = Some(PromptAction::CopyUrl);
            self.pending_commands
                .push(ClientCommand::GetProviderLoginPrompt { login_id });
        }
    }

    /// Queues copying the active device code to the clipboard.
    pub fn request_copy_code(&mut self, backend: BackendKind) {
        if let Some(code) = self
            .slot(backend)
            .and_then(|slot| slot.user_code.as_ref())
            .cloned()
        {
            self.pending_copy_text = Some(code);
        }
    }

    /// Cancels an active login for `backend`.
    pub fn request_cancel(&mut self, backend: BackendKind) {
        let Some(login_id) = self
            .slot(backend)
            .and_then(|slot| slot.status.as_ref())
            .filter(|s| is_active_phase(s.phase))
            .map(|s| s.login_id.clone())
        else {
            return;
        };
        self.pending_commands
            .push(ClientCommand::CancelProviderLogin { login_id });
    }

    /// Applies an incoming `ServerEvent::ProviderLoginUpdated`.
    pub fn apply_status(&mut self, status: ProviderLoginStatus) {
        let backend = status.backend;
        let Some(slot) = self.slot_mut(backend) else {
            return;
        };

        // The end of an earlier login can arrive after the next one started.
        if !is_active_phase(status.phase)
            && slot.status.as_ref().is_some_and(|current| {
                is_active_phase(current.phase) && current.login_id != status.login_id
            })
        {
            return;
        }

        let mut fetch_cmd = None;
        if !is_active_phase(status.phase) {
            slot.user_code = None;
            slot.pending_prompt_action = None;
            slot.started_here = false;
        } else if slot.started_here {
            match status.phase {
                ProviderLoginPhase::WaitingForBrowser { prompt_ready: true }
                    if !slot.opened_once =>
                {
                    slot.opened_once = true;
                    slot.pending_prompt_action = Some(PromptAction::OpenUrl);
                    fetch_cmd = Some(ClientCommand::GetProviderLoginPrompt {
                        login_id: status.login_id.clone(),
                    });
                }
                ProviderLoginPhase::WaitingForDeviceCode if slot.user_code.is_none() => {
                    slot.pending_prompt_action = Some(PromptAction::FetchDeviceCode);
                    fetch_cmd = Some(ClientCommand::GetProviderLoginPrompt {
                        login_id: status.login_id.clone(),
                    });
                }
                _ => {}
            }
        }
        slot.status = Some(status);
        if let Some(cmd) = fetch_cmd {
            self.pending_commands.push(cmd);
        }
    }

    /// Applies an incoming `ServerEvent::ProviderLoginPrompt`.
    pub fn apply_prompt(&mut self, login_id: &str, url: SecretText, user_code: Option<SecretText>) {
        let target = if self
            .claude
            .status
            .as_ref()
            .is_some_and(|s| s.login_id == login_id && is_active_phase(s.phase))
        {
            Some(&mut self.claude)
        } else if self
            .codex
            .status
            .as_ref()
            .is_some_and(|s| s.login_id == login_id && is_active_phase(s.phase))
        {
            Some(&mut self.codex)
        } else {
            None
        };
        let Some(slot) = target else {
            return;
        };

        slot.host = extract_https_host(url.expose());
        if let Some(code) = user_code {
            slot.user_code = Some(code);
        }
        match slot.pending_prompt_action.take() {
            Some(PromptAction::OpenUrl) => {
                self.pending_open_url = Some(url);
            }
            Some(PromptAction::CopyUrl) => {
                self.pending_copy_text = Some(url);
            }
            Some(PromptAction::FetchDeviceCode) | None => {
                // Device login does not open the browser automatically; drop URL now.
            }
        }
    }

    /// Drains commands to send to the daemon.
    pub fn take_commands(&mut self) -> Vec<ClientCommand> {
        std::mem::take(&mut self.pending_commands)
    }

    /// Takes a queued URL to open via `cx.open_url`, dropping it from state.
    pub fn take_open_url(&mut self) -> Option<SecretText> {
        self.pending_open_url.take()
    }

    /// Takes a queued text value to copy to the clipboard, dropping it from state.
    pub fn take_copy_text(&mut self) -> Option<SecretText> {
        self.pending_copy_text.take()
    }
}

/// Returns `true` if `phase` is still in progress.
#[must_use]
pub const fn is_active_phase(phase: ProviderLoginPhase) -> bool {
    matches!(
        phase,
        ProviderLoginPhase::Starting
            | ProviderLoginPhase::WaitingForBrowser { .. }
            | ProviderLoginPhase::WaitingForDeviceCode
            | ProviderLoginPhase::Checking
    )
}

/// Human-readable sign-in status label for a Claude Code or Codex health entry.
#[must_use]
pub fn cli_sign_in_label(entry: &ProviderHealthEntry) -> &'static str {
    if matches!(entry.status, ProviderHealthStatus::Unavailable { .. }) {
        return "Not installed";
    }
    entry.sign_in.unwrap_or(CliSignIn::Unknown).label()
}

/// Short display name for a CLI provider.
#[must_use]
pub const fn provider_display_name(backend: BackendKind) -> &'static str {
    match backend {
        BackendKind::Claude => "Claude Code",
        BackendKind::Codex => "Codex",
        _ => "Provider",
    }
}

/// One-sentence description for a login failure reason.
#[must_use]
pub const fn failure_sentence(reason: ProviderLoginFailure, backend: BackendKind) -> &'static str {
    match reason {
        ProviderLoginFailure::NotInstalled => match backend {
            BackendKind::Claude => "Claude Code CLI was not found on PATH.",
            BackendKind::Codex => "Codex CLI was not found on PATH.",
            _ => "Provider CLI was not found.",
        },
        ProviderLoginFailure::Unsupported => {
            "This sign-in method is not supported by the installed CLI."
        }
        ProviderLoginFailure::TimedOut => "Sign-in timed out before completion.",
        ProviderLoginFailure::CliFailed => "The CLI sign-in did not complete.",
    }
}

/// Sign-out confirmation body copy explaining machine-wide impact.
#[must_use]
pub fn sign_out_confirmation_text(backend: BackendKind) -> String {
    let name = provider_display_name(backend);
    format!(
        "Sign out of {name} on this computer? Terminals, editors and other apps that use this {name} account will be signed out too. Running {name} work may fail. Your Zeal chats stay."
    )
}

/// Status summary line for an active or recently finished login.
#[must_use]
pub fn phase_summary_text(status: &ProviderLoginStatus) -> &'static str {
    if status.action.is_setup() {
        return setup_summary_text(status.action, status.phase);
    }
    let is_sign_out = status.action == ProviderLoginAction::SignOut;
    match status.phase {
        ProviderLoginPhase::Starting => {
            if is_sign_out {
                "Signing out…"
            } else {
                "Starting sign-in…"
            }
        }
        ProviderLoginPhase::WaitingForBrowser { .. } => "Finish signing in in your browser.",
        ProviderLoginPhase::WaitingForDeviceCode => {
            "Enter this code only if you started this sign-in."
        }
        ProviderLoginPhase::Checking => "Checking sign-in…",
        ProviderLoginPhase::Succeeded => {
            if is_sign_out {
                "Signed out."
            } else {
                "Signed in. No restart needed."
            }
        }
        ProviderLoginPhase::Unconfirmed => {
            "The CLI finished, but Zeal could not confirm the sign-in."
        }
        ProviderLoginPhase::Cancelled => "Sign-in cancelled.",
        ProviderLoginPhase::Failed { reason } => failure_sentence(reason, status.backend),
    }
}

/// Status line for an install or update.
fn setup_summary_text(action: ProviderLoginAction, phase: ProviderLoginPhase) -> &'static str {
    let install = action == ProviderLoginAction::Install;
    match phase {
        ProviderLoginPhase::Succeeded if install => "Installed. No restart needed.",
        ProviderLoginPhase::Succeeded => "Updated. No restart needed.",
        ProviderLoginPhase::Checking => "Checking the installed version…",
        ProviderLoginPhase::Unconfirmed if install => {
            "The command finished, but Zeal cannot find the CLI yet."
        }
        ProviderLoginPhase::Unconfirmed => {
            "The version did not change. Another copy may come first on PATH, or the package manager may be behind."
        }
        ProviderLoginPhase::Cancelled => "Stopped before it finished.",
        ProviderLoginPhase::Failed {
            reason: ProviderLoginFailure::TimedOut,
        } => "It took too long and was stopped. Run the command in a terminal.",
        ProviderLoginPhase::Failed { .. } => {
            "It did not finish. Run the command in a terminal to see why."
        }
        _ if install => "Installing…",
        _ => "Updating…",
    }
}

fn extract_https_host(raw: &str) -> Option<String> {
    if !raw.get(..8)?.eq_ignore_ascii_case("https://") {
        return None;
    }
    let rest = raw.get(8..)?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let host = if let Some(bracketed) = authority.strip_prefix('[') {
        bracketed.split(']').next()?
    } else {
        authority.split(':').next()?
    };
    (!host.is_empty()).then(|| host.to_string())
}
