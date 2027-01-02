//! Pure desktop state and reducer for guided Codex and Claude Code sign-in.

use zeal_core::{ProviderId, ZealConfig};
use zeal_protocol::{
    BackendKind, CliAuthMethod, CliSignIn, ClientCommand, ModelCatalog, ProviderAccountInfo,
    ProviderHealthEntry, ProviderHealthStatus, ProviderLoginAction, ProviderLoginFailure,
    ProviderLoginMethod, ProviderLoginPhase, ProviderLoginStatus, ProviderModels,
    ProviderQuotaStatus, ProviderQuotaWindow, SecretText,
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
    /// Account folder the open sign-out confirmation is about. `None` is the default.
    pub confirm_account: Option<String>,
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

    /// The flow that a panel for the default account alone shows. A named account's
    /// finished flow must not replace the default account's sign-in buttons there.
    #[must_use]
    pub fn default_panel_status(&self) -> Option<&ProviderLoginStatus> {
        self.status
            .as_ref()
            .filter(|status| status.account.is_none() || is_active_phase(status.phase))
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

    /// Starts a sign-in flow for `account` of `backend` and queues `StartProviderLogin`.
    pub fn start_login(
        &mut self,
        backend: BackendKind,
        method: ProviderLoginMethod,
        session_id: Option<String>,
        account: Option<String>,
    ) {
        let Some(slot) = self.slot_mut(backend) else {
            return;
        };
        // One sign-in runs per CLI. Another account must not take over its panel.
        if slot.is_active()
            && slot
                .status
                .as_ref()
                .is_some_and(|status| status.account != account)
        {
            return;
        }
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
                account,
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
    pub fn request_sign_out_confirm(&mut self, backend: BackendKind, account: Option<String>) {
        if let Some(slot) = self.slot_mut(backend) {
            slot.confirm_sign_out = true;
            slot.confirm_account = account;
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
        let account = slot.confirm_account.take();
        self.pending_commands.push(ClientCommand::SignOutProvider {
            backend,
            session_id,
            account,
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

/// An action button shown in the desktop sign-in panel once a flow is idle or finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelAction {
    /// Retries the failed or cancelled sign-in with its original method.
    TryAgain(ProviderLoginMethod),
    /// Starts a browser sign-in (`"Sign in"` or `"Sign in again"`).
    SignIn { again: bool },
    /// Starts a Codex device-code sign-in (`"Use a device code"`).
    UseDeviceCode,
    /// Re-runs `CheckProviderHealth` (`"Check again"`).
    CheckAgain,
    /// Starts a browser reconnect while already signed in (`"Reconnect"`).
    Reconnect,
    /// Opens the inline sign-out confirmation (`"Sign out"`).
    SignOut,
}

impl PanelAction {
    /// Button text rendered in the desktop sign-in panel.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::TryAgain(_) => "Try again",
            Self::SignIn { again: true } => "Sign in again",
            Self::SignIn { again: false } => "Sign in",
            Self::UseDeviceCode => "Use a device code",
            Self::CheckAgain => "Check again",
            Self::Reconnect => "Reconnect",
            Self::SignOut => "Sign out",
        }
    }
}

/// Returns the non-active action buttons `(action, is_primary)` for the desktop sign-in panel.
///
/// Guarantees no duplicate buttons and at most one primary button per state.
#[must_use]
pub fn settled_panel_actions(
    backend: BackendKind,
    sign_in: Option<CliSignIn>,
    status: Option<&ProviderLoginStatus>,
) -> Vec<(PanelAction, bool)> {
    let is_codex = backend == BackendKind::Codex;
    let is_signed_in = matches!(sign_in, Some(CliSignIn::SignedIn { .. }));

    if let Some(status) = status
        && status.action == ProviderLoginAction::SignIn
    {
        match status.phase {
            ProviderLoginPhase::Unconfirmed => {
                let mut actions = vec![(PanelAction::CheckAgain, true)];
                if is_signed_in {
                    actions.push((PanelAction::SignOut, false));
                } else {
                    actions.push((PanelAction::SignIn { again: false }, false));
                }
                return actions;
            }
            ProviderLoginPhase::Cancelled | ProviderLoginPhase::Failed { .. } => {
                let mut actions = vec![(PanelAction::TryAgain(status.method), true)];
                if is_signed_in {
                    actions.push((PanelAction::SignOut, false));
                } else if is_codex && status.method == ProviderLoginMethod::Browser {
                    actions.push((PanelAction::UseDeviceCode, false));
                } else if is_codex && status.method == ProviderLoginMethod::DeviceCode {
                    actions.push((PanelAction::SignIn { again: false }, false));
                }
                return actions;
            }
            _ => {}
        }
    }

    match sign_in {
        Some(CliSignIn::SignedIn { .. }) => vec![
            (PanelAction::Reconnect, false),
            (PanelAction::SignOut, false),
        ],
        Some(CliSignIn::Expired) => vec![(PanelAction::SignIn { again: true }, true)],
        Some(CliSignIn::SignedOut) => {
            let mut actions = vec![(PanelAction::SignIn { again: false }, true)];
            if is_codex {
                actions.push((PanelAction::UseDeviceCode, false));
            }
            actions
        }
        Some(CliSignIn::Unknown) | None => vec![
            (PanelAction::SignIn { again: false }, true),
            (PanelAction::CheckAgain, false),
        ],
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
pub fn sign_out_confirmation_text(backend: BackendKind, account: Option<&str>) -> String {
    let name = provider_display_name(backend);
    if let Some(account) = account {
        return format!(
            "Sign {name} account \"{account}\" out on this computer? Apps that use its folder will be signed out too, and running work on it may fail. Other accounts and your Zeal chats stay."
        );
    }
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

/// Concise label for the authentication method reported for an external CLI account.
#[must_use]
pub const fn auth_method_label(method: CliAuthMethod) -> &'static str {
    match method {
        CliAuthMethod::Subscription => "Subscription",
        CliAuthMethod::ApiKey => "CLI API key",
        CliAuthMethod::Other => "Signed in",
    }
}

/// Secondary line for a reported provider account: actual auth method and known plan.
#[must_use]
pub fn account_subtitle(account: &ProviderAccountInfo) -> String {
    let method = auth_method_label(account.auth_method);
    match account
        .plan
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        Some(plan) => format!("{method} · {plan}"),
        None if account.auth_method == CliAuthMethod::ApiKey => {
            format!("{method} · Billed separately")
        }
        None => method.to_string(),
    }
}

/// Plain-language billing note shared by Settings -> Providers and onboarding.
#[must_use]
pub const fn cli_billing_note(sign_in: Option<CliSignIn>) -> &'static str {
    match sign_in {
        Some(CliSignIn::SignedIn {
            method: CliAuthMethod::ApiKey,
        }) => "CLI is using an API key, which may incur separate API charges.",
        Some(CliSignIn::SignedIn {
            method: CliAuthMethod::Subscription,
        }) => "Uses your agent subscription. Billing is managed by the provider.",
        _ => "Your CLI manages sign-in and billing.",
    }
}

/// Concise recovery message and primary action label when a CLI has no active account.
#[must_use]
pub const fn cli_recovery_copy(
    sign_in: Option<CliSignIn>,
    checking: bool,
) -> (&'static str, &'static str) {
    if checking {
        return ("Checking sign-in status…", "Manage");
    }
    match sign_in {
        Some(CliSignIn::SignedOut) => ("Installed · Sign in to discover models", "Sign in"),
        Some(CliSignIn::Expired) => (
            "Sign-in expired — sign in again to continue.",
            "Sign in again",
        ),
        Some(CliSignIn::SignedIn { .. }) => {
            ("Signed in — account details not reported.", "Reconnect")
        }
        Some(CliSignIn::Unknown) | None => {
            ("Sign-in not verified — check status or sign in.", "Sign in")
        }
    }
}

/// Human-readable relative freshness label for a Unix timestamp.
#[must_use]
pub fn format_relative_age(unix_secs: i64, now_unix: i64) -> String {
    if unix_secs <= 0 {
        return "Not checked".to_string();
    }
    let diff = (now_unix - unix_secs).max(0);
    if diff < 45 {
        "just now".to_string()
    } else if diff < 3_600 {
        format!("{}m ago", diff / 60)
    } else if diff < 86_400 {
        format!("{}h ago", diff / 3_600)
    } else {
        format!("{}d ago", diff / 86_400)
    }
}

/// Human-readable reset countdown for a quota window reset timestamp.
#[must_use]
pub fn format_reset_time(resets_at_unix: i64, now_unix: i64) -> String {
    let diff = resets_at_unix - now_unix;
    if diff <= 0 {
        "Resets soon".to_string()
    } else if diff < 3_600 {
        format!("Resets in {}m", (diff / 60).max(1))
    } else if diff < 86_400 {
        format!("Resets in {}h", diff / 3_600)
    } else {
        format!("Resets in {}d", diff / 86_400)
    }
}

/// Accessible summary for one quota meter, labeling used vs remaining and reset time.
#[must_use]
pub fn quota_window_accessible_text(window: &ProviderQuotaWindow, now_unix: i64) -> String {
    let used = window.used_percent.min(100);
    let remaining = 100u8.saturating_sub(used);
    match window.resets_at_unix {
        Some(resets_at) => format!(
            "{}: {used}% used ({remaining}% remaining) · {}",
            window.label,
            format_reset_time(resets_at, now_unix)
        ),
        None => format!("{}: {used}% used ({remaining}% remaining)", window.label),
    }
}

/// Secondary detail line for account quota freshness, reset time, or unavailability.
///
/// Clearly separates provider-reported account limits from local token counts and API spend.
#[must_use]
pub fn account_quota_detail(account: &ProviderAccountInfo, now_unix: i64) -> Option<String> {
    if !account.quota_windows.is_empty() {
        let mut parts = Vec::new();
        if account.quota_status == ProviderQuotaStatus::Stale {
            parts.push("Limits stale".to_string());
        } else if let Some(earliest_reset) = account
            .quota_windows
            .iter()
            .filter_map(|w| w.resets_at_unix)
            .min()
        {
            parts.push(format_reset_time(earliest_reset, now_unix));
        }
        if let Some(updated) = account.quota_updated_at_unix {
            parts.push(format!(
                "Updated {}",
                format_relative_age(updated, now_unix)
            ));
        }
        if !parts.is_empty() {
            return Some(parts.join(" · "));
        }
    }
    match account.quota_status {
        ProviderQuotaStatus::Stale => Some("Account limits stale".to_string()),
        ProviderQuotaStatus::Unavailable if account.auth_method == CliAuthMethod::ApiKey => {
            Some("Billed via API key · Separate from subscription limits".to_string())
        }
        ProviderQuotaStatus::Unavailable => Some("Account limits unavailable".to_string()),
        ProviderQuotaStatus::Reported => None,
    }
}

/// Summarizes the default model and discovered model count for a provider card header.
#[must_use]
pub fn provider_model_summary(
    id: &ProviderId,
    config: &ZealConfig,
    provider_models: &[ProviderModels],
) -> Option<String> {
    let entry = provider_models.iter().find(|p| match id {
        ProviderId::Claude => p.backend == BackendKind::Claude && p.llm_provider.is_none(),
        ProviderId::Codex => p.backend == BackendKind::Codex && p.llm_provider.is_none(),
        ProviderId::Native(provider) => {
            p.backend == BackendKind::Native && p.llm_provider == Some(*provider)
        }
        ProviderId::Acp(agent) => agent == "agy" && p.backend == BackendKind::Acp,
    });

    let configured_default = match id {
        ProviderId::Native(provider) => {
            let matches_provider = ProviderId::for_route(
                BackendKind::Native,
                Some(&config.llm.default_model),
                None,
                config,
            ) == Some(ProviderId::Native(*provider));
            let trimmed = config.llm.default_model.trim();
            let model_name = trimmed
                .split_once('/')
                .map_or(trimmed, |(_, rest)| rest.trim());
            (matches_provider && !model_name.is_empty()).then(|| model_name.to_string())
        }
        ProviderId::Claude | ProviderId::Codex | ProviderId::Acp(_) => None,
    };

    match entry.map(|p| &p.catalog) {
        Some(ModelCatalog::Live { models } | ModelCatalog::Stale { models }) => {
            let stale = matches!(entry.map(|p| &p.catalog), Some(ModelCatalog::Stale { .. }));
            let default_name = configured_default
                .or_else(|| {
                    models
                        .iter()
                        .find(|m| m.is_default)
                        .map(|m| m.display_name.clone())
                })
                .unwrap_or_else(|| match id {
                    ProviderId::Native(_) => "Configured".to_string(),
                    _ => "Agent default".to_string(),
                });
            let count = models.len();
            let noun = if count == 1 { "model" } else { "models" };
            if stale {
                Some(format!("{default_name} · {count} {noun} · Stale"))
            } else {
                Some(format!("{default_name} · {count} {noun}"))
            }
        }
        Some(ModelCatalog::Empty) => Some("No models reported".to_string()),
        Some(ModelCatalog::Failed) => Some("Model discovery failed".to_string()),
        Some(ModelCatalog::Unsupported) | None => configured_default,
    }
}
