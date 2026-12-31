//! TUI modal state and renderer for guided Codex and Claude Code sign-in / sign-out.

use crate::theme::Theme;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use zeal_protocol::permission::escape_untrusted;
use zeal_protocol::{
    BackendKind, ClientCommand, ProviderLoginAction, ProviderLoginFailure, ProviderLoginMethod,
    ProviderLoginPhase, ProviderLoginStatus, SecretText,
};

/// State for the TUI provider sign-in / sign-out modal.
#[derive(Debug, Default)]
pub(crate) struct ProviderLoginModalState {
    pub backend: Option<BackendKind>,
    pub method: ProviderLoginMethodFallback,
    pub status: Option<ProviderLoginStatus>,
    pub started_here: bool,
    pub opened_once: bool,
    pub open_requested: bool,
    pub open_failed: bool,
    pub host: Option<String>,
    pub user_code: Option<SecretText>,
    pub confirm_sign_out: Option<BackendKind>,
    /// Folder and name of the account of the flow on screen. `None` is the default.
    pub account: Option<(String, String)>,
    pub pending_open_url: Option<SecretText>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct KeyHint {
    wide: &'static str,
    compact: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum ProviderLoginMethodFallback {
    #[default]
    Browser,
    DeviceCode,
}

impl From<ProviderLoginMethod> for ProviderLoginMethodFallback {
    fn from(m: ProviderLoginMethod) -> Self {
        match m {
            ProviderLoginMethod::Browser => Self::Browser,
            ProviderLoginMethod::DeviceCode => Self::DeviceCode,
        }
    }
}

impl From<ProviderLoginMethodFallback> for ProviderLoginMethod {
    fn from(m: ProviderLoginMethodFallback) -> Self {
        match m {
            ProviderLoginMethodFallback::Browser => Self::Browser,
            ProviderLoginMethodFallback::DeviceCode => Self::DeviceCode,
        }
    }
}

impl ProviderLoginModalState {
    pub(crate) fn begin_login(
        &mut self,
        backend: BackendKind,
        method: ProviderLoginMethod,
        session_id: Option<String>,
        account: Option<(String, String)>,
    ) -> ClientCommand {
        let folder = account.as_ref().map(|(dir, _)| dir.clone());
        self.account = account;
        self.backend = Some(backend);
        self.method = method.into();
        self.status = None;
        self.started_here = true;
        self.opened_once = false;
        self.open_requested = false;
        self.open_failed = false;
        self.host = None;
        self.user_code = None;
        self.confirm_sign_out = None;
        self.pending_open_url = None;
        ClientCommand::StartProviderLogin {
            backend,
            method,
            session_id,
            account: folder,
        }
    }

    pub(crate) fn begin_sign_out_confirm(
        &mut self,
        backend: BackendKind,
        account: Option<(String, String)>,
    ) {
        self.account = account;
        self.confirm_sign_out = Some(backend);
        self.open_failed = false;
        self.pending_open_url = None;
    }

    pub(crate) fn confirm_sign_out(&mut self, session_id: Option<String>) -> Option<ClientCommand> {
        let backend = self.confirm_sign_out.take()?;
        self.backend = Some(backend);
        self.status = None;
        self.started_here = true;
        self.host = None;
        self.user_code = None;
        self.pending_open_url = None;
        Some(ClientCommand::SignOutProvider {
            backend,
            session_id,
            account: self.account.as_ref().map(|(dir, _)| dir.clone()),
        })
    }

    pub(crate) fn cancel_sign_out_confirm(&mut self) {
        self.confirm_sign_out = None;
    }

    pub(crate) fn active_login_id(&self) -> Option<&str> {
        let status = self.status.as_ref()?;
        if is_active_phase(status.phase) {
            Some(status.login_id.as_str())
        } else {
            None
        }
    }

    pub(crate) fn apply_status(
        &mut self,
        status: ProviderLoginStatus,
        outbox: &mut Vec<ClientCommand>,
    ) {
        // Another client's install or update is not a sign-in to show.
        if status.action.is_setup() {
            return;
        }
        let current_active = self.active_login_id().is_some();
        if self.backend.is_some_and(|b| b != status.backend) {
            // Another provider's login must not replace the one on screen.
            if self.started_here || current_active {
                return;
            }
            self.host = None;
            self.user_code = None;
        } else if current_active
            && !is_active_phase(status.phase)
            && self.active_login_id() != Some(status.login_id.as_str())
        {
            // The end of an earlier login arrived after the next one started.
            return;
        }
        self.backend = Some(status.backend);
        self.method = status.method.into();
        if !is_active_phase(status.phase) {
            self.user_code = None;
            self.pending_open_url = None;
            self.open_requested = false;
        } else if self.started_here {
            match status.phase {
                ProviderLoginPhase::WaitingForBrowser { prompt_ready: true }
                    if !self.opened_once =>
                {
                    self.opened_once = true;
                    self.open_requested = true;
                    outbox.push(ClientCommand::GetProviderLoginPrompt {
                        login_id: status.login_id.clone(),
                    });
                }
                ProviderLoginPhase::WaitingForDeviceCode if self.user_code.is_none() => {
                    outbox.push(ClientCommand::GetProviderLoginPrompt {
                        login_id: status.login_id.clone(),
                    });
                }
                _ => {}
            }
        }
        self.status = Some(status);
    }

    pub(crate) fn apply_prompt(
        &mut self,
        login_id: &str,
        url: SecretText,
        user_code: Option<SecretText>,
    ) {
        let Some(status) = &self.status else {
            return;
        };
        if status.login_id != login_id || !is_active_phase(status.phase) {
            return;
        }
        self.host = extract_https_host(url.expose());
        if let Some(code) = user_code {
            self.user_code = Some(code);
        }
        if self.open_requested {
            self.open_requested = false;
            self.pending_open_url = Some(url);
        }
    }

    fn open_key_label(&self) -> Option<&'static str> {
        if !self.started_here {
            return None;
        }
        match self.status.as_ref()?.phase {
            ProviderLoginPhase::WaitingForBrowser { prompt_ready: true } => Some("o: open browser"),
            ProviderLoginPhase::WaitingForDeviceCode => Some("o: open page"),
            _ => None,
        }
    }

    fn can_retry(&self) -> bool {
        self.status.as_ref().is_some_and(|status| {
            status.action == ProviderLoginAction::SignIn
                && matches!(
                    status.phase,
                    ProviderLoginPhase::Unconfirmed
                        | ProviderLoginPhase::Cancelled
                        | ProviderLoginPhase::Failed { .. }
                )
        })
    }

    fn key_hints(&self) -> Vec<KeyHint> {
        if self.confirm_sign_out.is_some() {
            return vec![
                KeyHint {
                    wide: "y: sign out",
                    compact: "y:sign out",
                },
                KeyHint {
                    wide: "n/Esc: cancel",
                    compact: "n/Esc:cancel",
                },
            ];
        }

        let mut hints = Vec::new();
        if let Some(open_label) = self.open_key_label() {
            hints.push(KeyHint {
                wide: open_label,
                compact: "o:open",
            });
        }

        let Some(status) = &self.status else {
            hints.push(KeyHint {
                wide: "Esc: hide",
                compact: "Esc:hide",
            });
            return hints;
        };

        let is_sign_out = status.action == ProviderLoginAction::SignOut;
        match status.phase {
            ProviderLoginPhase::Starting => {
                if !is_sign_out {
                    hints.push(KeyHint {
                        wide: "c: cancel",
                        compact: "c:cancel",
                    });
                }
                hints.push(KeyHint {
                    wide: "Esc: hide",
                    compact: "Esc:hide",
                });
            }
            ProviderLoginPhase::WaitingForBrowser { .. }
            | ProviderLoginPhase::WaitingForDeviceCode => {
                hints.push(KeyHint {
                    wide: "c: cancel login",
                    compact: "c:cancel",
                });
                hints.push(KeyHint {
                    wide: "Esc: hide",
                    compact: "Esc:hide",
                });
            }
            ProviderLoginPhase::Checking => {
                hints.push(KeyHint {
                    wide: "Esc: hide",
                    compact: "Esc:hide",
                });
            }
            ProviderLoginPhase::Succeeded
            | ProviderLoginPhase::Unconfirmed
            | ProviderLoginPhase::Cancelled
            | ProviderLoginPhase::Failed { .. } => {
                if self.can_retry() {
                    hints.push(KeyHint {
                        wide: "r: try again",
                        compact: "r:retry",
                    });
                }
                hints.push(KeyHint {
                    wide: "Esc: close",
                    compact: "Esc:close",
                });
            }
        }
        hints
    }

    pub(crate) fn controls_bar_text(&self, width: u16) -> String {
        let hints = self.key_hints();
        let wide = format!(
            "{} | Ctrl+C: detach",
            hints
                .iter()
                .map(|hint| hint.wide)
                .collect::<Vec<_>>()
                .join(" | ")
        );
        if wide.len() <= usize::from(width) {
            wide
        } else {
            format!(
                "{} | ^C:detach",
                hints
                    .iter()
                    .map(|hint| hint.compact)
                    .collect::<Vec<_>>()
                    .join(" | ")
            )
        }
    }

    pub(crate) fn request_open(&mut self) -> Option<ClientCommand> {
        self.open_key_label()?;
        let login_id = self.status.as_ref()?.login_id.clone();
        self.open_requested = true;
        self.open_failed = false;
        Some(ClientCommand::GetProviderLoginPrompt { login_id })
    }

    pub(crate) fn request_cancel(&mut self) -> Option<ClientCommand> {
        let login_id = self.active_login_id()?.to_string();
        Some(ClientCommand::CancelProviderLogin { login_id })
    }

    pub(crate) fn request_retry(&mut self, session_id: Option<String>) -> Option<ClientCommand> {
        if !self.can_retry() {
            return None;
        }
        let status = self.status.as_ref()?;
        let backend = status.backend;
        let method = status.method;
        let account = status.account.as_ref().map(|dir| {
            let name = self.account_name(dir);
            (dir.clone(), name)
        });
        Some(self.begin_login(backend, method, session_id, account))
    }

    /// The name of the account folder `dir`, or the folder if this view does not know it.
    fn account_name(&self, dir: &str) -> String {
        match &self.account {
            Some((known, name)) if known == dir => name.clone(),
            _ => escape_untrusted(dir).to_string(),
        }
    }

    pub(crate) fn take_pending_open_url(&mut self) -> Option<SecretText> {
        self.pending_open_url.take()
    }

    pub(crate) fn render(&self, frame: &mut Frame, area: Rect, theme: Theme) {
        if area.width < 12 || area.height < 5 {
            return;
        }
        frame.render_widget(Clear, area);

        let provider = self
            .confirm_sign_out
            .or(self.backend)
            .map(provider_name)
            .unwrap_or("Provider");

        if let Some(backend) = self.confirm_sign_out {
            let name = provider_name(backend);
            let mut lines = vec![
                Line::from(Span::styled(
                    format!("Sign out of {name} on this computer?"),
                    theme.warning_bold(),
                )),
                Line::from(""),
                Line::from(format!(
                    "Terminals, editors and other apps that use this {name} account will be signed out too."
                )),
                Line::from(format!(
                    "Running {name} work may fail. Your Zeal chats stay."
                )),
                Line::from(""),
                Line::from(Span::styled(
                    "[n / Esc] Cancel (default)    [y] Sign out",
                    theme.accent_bold(),
                )),
            ];
            if let Some((_, account)) = &self.account {
                lines[2] = Line::from(format!(
                    "Account \"{account}\" only. Apps that use its folder are signed out too."
                ));
            }
            let modal = Paragraph::new(lines)
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .border_style(theme.border_focus())
                        .title(format!("{name} Sign-out")),
                )
                .wrap(Wrap { trim: false });
            frame.render_widget(modal, area);
            return;
        }

        let mut lines: Vec<Line<'static>> = Vec::new();
        let folder = match &self.status {
            Some(status) => status.account.as_deref(),
            None => self.account.as_ref().map(|(dir, _)| dir.as_str()),
        };
        if let Some(folder) = folder {
            lines.push(Line::from(format!(
                "Account: {}",
                self.account_name(folder)
            )));
        }

        match &self.status {
            None => {
                lines.push(Line::from("Starting sign-in..."));
            }
            Some(status) => {
                let is_sign_out = status.action == ProviderLoginAction::SignOut;
                match status.phase {
                    ProviderLoginPhase::Starting => {
                        lines.push(Line::from(if is_sign_out {
                            "Signing out..."
                        } else {
                            "Starting sign-in..."
                        }));
                    }
                    ProviderLoginPhase::WaitingForBrowser { .. } => {
                        lines.push(Line::from("Finish signing in in your browser."));
                        if let Some(host) = &self.host {
                            lines.push(Line::from(format!("Sign-in host: {host}")));
                        }
                        if self.open_failed {
                            lines.push(Line::from(""));
                            lines.push(Line::from(Span::styled(
                                "Could not open the browser automatically.",
                                theme.warning_bold(),
                            )));
                            if !status.terminal_command.is_empty() {
                                lines.push(Line::from(format!(
                                    "Terminal fallback: {}",
                                    status.terminal_command
                                )));
                                if status.backend == BackendKind::Codex {
                                    lines.push(Line::from(
                                        "Note: This signs out the current account before it starts.",
                                    ));
                                }
                            }
                        }
                    }
                    ProviderLoginPhase::WaitingForDeviceCode => {
                        if let Some(host) = &self.host {
                            lines.push(Line::from(format!("Verification host: {host}")));
                        }
                        if let Some(code) = &self.user_code {
                            lines.push(Line::from(""));
                            lines.push(Line::from(Span::styled(
                                format!("Code: {}", code.expose()),
                                theme.accent_bold(),
                            )));
                        }
                        lines.push(Line::from(""));
                        lines.push(Line::from(
                            "Enter this code only if you started this sign-in.",
                        ));
                        if self.open_failed && !status.terminal_command.is_empty() {
                            lines.push(Line::from(format!(
                                "Terminal fallback: {}",
                                status.terminal_command
                            )));
                        }
                    }
                    ProviderLoginPhase::Checking => {
                        lines.push(Line::from("Checking sign-in..."));
                    }
                    ProviderLoginPhase::Succeeded => {
                        lines.push(Line::from(Span::styled(
                            if is_sign_out {
                                "Signed out."
                            } else {
                                "Signed in. No restart needed."
                            },
                            theme.success_bold(),
                        )));
                    }
                    ProviderLoginPhase::Unconfirmed => {
                        lines.push(Line::from(Span::styled(
                            "The CLI finished, but Zeal could not confirm the sign-in.",
                            theme.warning_bold(),
                        )));
                    }
                    ProviderLoginPhase::Cancelled => {
                        lines.push(Line::from("Sign-in cancelled."));
                    }
                    ProviderLoginPhase::Failed { reason } => {
                        lines.push(Line::from(Span::styled(
                            failure_sentence(reason, status.backend),
                            theme.error(),
                        )));
                        if !status.terminal_command.is_empty() {
                            lines.push(Line::from(""));
                            lines.push(Line::from(format!(
                                "Run in a terminal: {}",
                                status.terminal_command
                            )));
                            if status.backend == BackendKind::Codex && !is_sign_out {
                                lines.push(Line::from(
                                    "This signs out the current account before it starts.",
                                ));
                            }
                        }
                    }
                }
            }
        }

        let keys: Vec<&'static str> = self.key_hints().into_iter().map(|hint| hint.wide).collect();
        if !keys.is_empty() {
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(keys.join(" | "), theme.muted())));
        }

        let modal = Paragraph::new(lines)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(theme.border_focus())
                    .title(format!("{provider} Sign-in")),
            )
            .wrap(Wrap { trim: false });
        frame.render_widget(modal, area);
    }
}

fn is_active_phase(phase: ProviderLoginPhase) -> bool {
    matches!(
        phase,
        ProviderLoginPhase::Starting
            | ProviderLoginPhase::WaitingForBrowser { .. }
            | ProviderLoginPhase::WaitingForDeviceCode
            | ProviderLoginPhase::Checking
    )
}

fn provider_name(backend: BackendKind) -> &'static str {
    match backend {
        BackendKind::Claude => "Claude Code",
        BackendKind::Codex => "Codex",
        _ => "Provider",
    }
}

fn failure_sentence(reason: ProviderLoginFailure, backend: BackendKind) -> &'static str {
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

pub(crate) fn extract_https_host(raw: &str) -> Option<String> {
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

#[cfg(test)]
mod tests {
    use super::{ProviderLoginModalState, extract_https_host};
    use zeal_protocol::{
        BackendKind, ProviderLoginAction, ProviderLoginMethod, ProviderLoginPhase,
        ProviderLoginStatus,
    };

    #[test]
    fn an_install_from_another_client_opens_nothing() {
        let mut view = ProviderLoginModalState::default();
        let mut outbox = Vec::new();
        view.apply_status(
            ProviderLoginStatus {
                login_id: "setup-1".to_string(),
                backend: BackendKind::Claude,
                account: None,
                action: ProviderLoginAction::Install,
                method: ProviderLoginMethod::Browser,
                phase: ProviderLoginPhase::Starting,
                terminal_command: String::new(),
            },
            &mut outbox,
        );
        assert!(view.backend.is_none() && outbox.is_empty());
    }

    #[test]
    fn malformed_url_has_no_host_and_does_not_panic() {
        assert_eq!(extract_https_host("https:/é.test"), None);
    }
}
