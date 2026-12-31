//! Interactive ratatui terminal frontend for Zeal.

pub mod app;
mod approval_view;
mod composer;
pub mod diff_view;
mod keys;
mod login_view;
pub mod markdown;
mod open_url;
pub mod queue_view;
pub mod settings_view;
pub mod side_view;
pub(crate) mod slash;
pub mod theme;
pub mod trust_view;

pub use app::{
    ActiveModal, ConnectionMode, HANDOFF_OPTIONS, HandoffOption, MIN_TERMINAL_HEIGHT,
    MIN_TERMINAL_WIDTH, MODEL_MODE_OPTIONS, ModelModeOption, TuiApp,
};
pub use diff_view::DiffReviewState;
pub use keys::{TuiShortcutAction, TuiShortcuts};
pub use queue_view::QueueDrawerState;
pub use settings_view::{SettingsModalState, SettingsTab};
pub use theme::{ColorMode, Theme, ThemePreset};
pub use trust_view::{TrustReview, escape_untrusted};
pub use zeal_protocol::PROTOCOL_VERSION;

use crossterm::cursor::Show;
use crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEventKind,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::{Backend, CrosstermBackend};
use std::io::{self, Write as _};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once};
use std::time::Duration;
use thiserror::Error;
use tokio::sync::mpsc;
use tracing::debug;
use zeal_core::{CoreError, InProcessClient, ZealPaths};
use zeal_daemon::{DaemonClient, DaemonError};
use zeal_protocol::{
    AutonomyMode, BackendKind, ClientCommand, ClientKind, EventEnvelope, PermissionScope,
    ServerEvent,
};

/// Poll interval for the background terminal input thread.
const INPUT_POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Number of wrapped display lines scrolled per mouse wheel notch.
const MOUSE_WHEEL_LINES: u16 = 3;

/// Number of wrapped display lines scrolled per `PgUp`/`PgDn`.
const PAGE_SCROLL_LINES: u16 = 10;

/// Options controlling how [`run_tui`] creates or attaches to a session.
#[derive(Debug, Clone)]
pub struct TuiLaunchOptions {
    pub session_id: Option<String>,
    pub workspace_root: String,
    pub backend: Option<BackendKind>,
    pub model: Option<String>,
    pub acp_agent: Option<String>,
    pub autonomy_mode: Option<AutonomyMode>,
    pub explicit_backend: bool,
    /// Account folder for new chats, or `None` for the default account.
    pub account: Option<String>,
    /// How to connect again after the daemon connection is lost. `None` ends the TUI then.
    pub reconnect: Option<TuiReconnectConfig>,
}

/// What a new daemon connection needs.
#[derive(Debug, Clone)]
pub struct TuiReconnectConfig {
    pub paths: ZealPaths,
    pub exe_path: PathBuf,
}

/// High-level action produced by [`handle_terminal_event`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiAction {
    None,
    Quit,
    SendCommand(ClientCommand),
    SwitchSession(String),
    CreateNewSession,
    /// Connect to the daemon again.
    Reconnect,
}

/// Errors returned by `zeal-tui` transport and terminal rendering operations.
#[derive(Debug, Error)]
pub enum TuiError {
    /// Terminal or standard I/O error.
    #[error("terminal I/O error: {0}")]
    Io(#[from] io::Error),

    /// Error communicating with `zeal-daemon`.
    #[error("daemon transport error: {0}")]
    Daemon(#[from] DaemonError),

    /// Error communicating with in-process `zeal-core`.
    #[error("in-process core error: {0}")]
    Core(#[from] CoreError),
}

/// Thin transport wrapper unifying daemon IPC and `--no-daemon` in-process mode.
pub enum ClientConnection {
    Daemon(DaemonClient),
    InProcess(InProcessClient),
}

impl ClientConnection {
    /// Returns the [`ConnectionMode`] corresponding to this connection.
    #[must_use]
    pub const fn mode(&self) -> ConnectionMode {
        match self {
            Self::Daemon(_) => ConnectionMode::Daemon,
            Self::InProcess(_) => ConnectionMode::InProcess,
        }
    }

    /// Sends a [`ClientCommand`] to the connected backend.
    pub async fn send_command(&self, cmd: ClientCommand) -> Result<(), TuiError> {
        match self {
            Self::Daemon(client) => client.send_command(cmd).await?,
            Self::InProcess(client) => client.send_command(cmd).await?,
        }
        Ok(())
    }

    /// Receives the next [`EventEnvelope`] from the connected backend, or `None`
    /// if the connection closed cleanly.
    pub async fn recv_event(&mut self) -> Result<Option<EventEnvelope>, TuiError> {
        match self {
            Self::Daemon(client) => Ok(client.recv_event().await?),
            Self::InProcess(client) => Ok(client.recv_event().await?),
        }
    }
}

/// Tracks whether the real interactive terminal is currently in raw/alt-screen mode
/// so the chained panic hook restores it before printing panic diagnostics.
static REAL_TUI_ACTIVE: AtomicBool = AtomicBool::new(false);
static PANIC_HOOK_ONCE: Once = Once::new();

fn install_panic_hook() {
    PANIC_HOOK_ONCE.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if REAL_TUI_ACTIVE.swap(false, Ordering::SeqCst) {
                let _ = CrosstermOps.restore_screen();
                let _ = CrosstermOps.disable_raw_mode();
            }
            prev(info);
        }));
    });
}

/// Low-level terminal lifecycle operations abstracted for deterministic unit testing.
trait TerminalOps {
    fn is_real_terminal(&self) -> bool {
        false
    }
    fn enable_raw_mode(&self) -> io::Result<()>;
    fn enter_screen(&self) -> io::Result<()>;
    fn restore_screen(&self) -> io::Result<()>;
    fn disable_raw_mode(&self) -> io::Result<()>;
}

struct CrosstermOps;

impl TerminalOps for CrosstermOps {
    fn is_real_terminal(&self) -> bool {
        true
    }

    fn enable_raw_mode(&self) -> io::Result<()> {
        enable_raw_mode()
    }

    fn enter_screen(&self) -> io::Result<()> {
        execute!(
            io::stdout(),
            EnterAlternateScreen,
            EnableMouseCapture,
            EnableBracketedPaste
        )
    }

    fn restore_screen(&self) -> io::Result<()> {
        let mut out = io::stdout();
        execute!(
            out,
            DisableBracketedPaste,
            DisableMouseCapture,
            LeaveAlternateScreen,
            Show
        )?;
        out.flush()
    }

    fn disable_raw_mode(&self) -> io::Result<()> {
        disable_raw_mode()
    }
}

/// RAII guard that enables raw mode, alternate screen, and mouse capture on
/// entry, and always restores terminal state idempotently on drop.
struct TerminalGuard<O: TerminalOps> {
    ops: O,
    restored: bool,
}

impl<O: TerminalOps> TerminalGuard<O> {
    fn enter(ops: O) -> Result<Self, TuiError> {
        if ops.is_real_terminal() {
            install_panic_hook();
        }
        ops.enable_raw_mode()?;
        if ops.is_real_terminal() {
            REAL_TUI_ACTIVE.store(true, Ordering::SeqCst);
        }
        if let Err(err) = ops.enter_screen() {
            if ops.is_real_terminal() {
                REAL_TUI_ACTIVE.store(false, Ordering::SeqCst);
            }
            let _ = ops.restore_screen();
            let _ = ops.disable_raw_mode();
            return Err(TuiError::Io(err));
        }
        Ok(Self {
            ops,
            restored: false,
        })
    }

    fn restore(&mut self) {
        if self.restored {
            return;
        }
        self.restored = true;
        if self.ops.is_real_terminal() && !REAL_TUI_ACTIVE.swap(false, Ordering::SeqCst) {
            return;
        }
        let _ = self.ops.restore_screen();
        let _ = self.ops.disable_raw_mode();
    }
}

impl<O: TerminalOps> Drop for TerminalGuard<O> {
    fn drop(&mut self) {
        self.restore();
    }
}

/// RAII guard that stops and joins the background terminal input thread when
/// dropped. Declared *after* [`TerminalGuard`] so the input thread is always
/// joined before raw mode is disabled, even on early `?` returns.
struct InputThreadGuard {
    stop_flag: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl InputThreadGuard {
    fn spawn(input_tx: mpsc::UnboundedSender<Event>) -> Self {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop_flag);
        let handle = std::thread::spawn(move || {
            while !thread_stop.load(Ordering::Relaxed) {
                match event::poll(INPUT_POLL_INTERVAL) {
                    Ok(true) => match event::read() {
                        Ok(ev) => {
                            if input_tx.send(ev).is_err() {
                                break;
                            }
                        }
                        Err(_) => break,
                    },
                    Ok(false) => {}
                    Err(_) => break,
                }
            }
        });
        Self {
            stop_flag,
            handle: Some(handle),
        }
    }
}

impl Drop for InputThreadGuard {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// Pure event dispatcher mapping terminal keyboard and mouse events to state
/// transitions and [`UiAction`]s.
pub fn handle_terminal_event(app: &mut TuiApp, event: Event) -> UiAction {
    match event {
        Event::Paste(text) => {
            if matches!(app.active_modal(), ActiveModal::None) {
                app.handle_paste(&text);
            }
            UiAction::None
        }

        Event::Resize(_, _) => {
            app.on_terminal_resize();
            UiAction::None
        }

        Event::Mouse(mouse) => match mouse.kind {
            MouseEventKind::ScrollUp => {
                if matches!(
                    app.active_modal(),
                    ActiveModal::PermissionReview { .. }
                        | ActiveModal::Trust { .. }
                        | ActiveModal::Help { .. }
                ) {
                    (0..MOUSE_WHEEL_LINES).for_each(|_| app.modal_move_up());
                } else {
                    app.scroll_up_by(MOUSE_WHEEL_LINES);
                }
                UiAction::None
            }
            MouseEventKind::ScrollDown => {
                if matches!(
                    app.active_modal(),
                    ActiveModal::PermissionReview { .. }
                        | ActiveModal::Trust { .. }
                        | ActiveModal::Help { .. }
                ) {
                    (0..MOUSE_WHEEL_LINES).for_each(|_| app.modal_move_down());
                } else {
                    app.scroll_down_by(MOUSE_WHEEL_LINES);
                }
                UiAction::None
            }
            _ => UiAction::None,
        },

        Event::Key(key) if key.kind == KeyEventKind::Press => {
            // Ctrl+C always detaches cleanly without killing the daemon.
            if matches!(key.code, KeyCode::Char('c'))
                && key.modifiers.contains(KeyModifiers::CONTROL)
            {
                return UiAction::Quit;
            }

            // An open list gets the movement keys of the preset before the global ones.
            if app.move_in_list(key) {
                return UiAction::None;
            }

            if matches!(app.active_modal(), ActiveModal::Settings) {
                if (!app.settings_takes_text()
                    || !app.shortcuts().is_customized(TuiShortcutAction::Settings))
                    && app.shortcuts().matches(TuiShortcutAction::Settings, &key)
                {
                    // Like Esc, so that no edited text gets lost.
                    app.settings_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
                } else {
                    app.settings_key(key);
                }
                return UiAction::None;
            }

            // Ctrl+X always denies a pending permission request outside Settings text entry,
            // including when another non-text modal or the small-terminal fallback is active.
            if matches!(key.code, KeyCode::Char('x' | 'X'))
                && key.modifiers.contains(KeyModifiers::CONTROL)
                && let Some(pending) = app.pending_approval()
            {
                return UiAction::SendCommand(ClientCommand::DenyPermission {
                    request_id: pending.request_id.clone(),
                    reason: Some("denied in TUI".to_string()),
                });
            }

            if matches!(key.code, KeyCode::Char('o')) && key.modifiers.contains(KeyModifiers::ALT) {
                if matches!(app.active_modal(), ActiveModal::ToolInspector { .. }) {
                    app.close_modal();
                } else {
                    app.open_tool_inspector();
                }
                return UiAction::None;
            }

            // Global customizable shortcuts (Ctrl+C and list movement run earlier).
            if let Some(action) = app.shortcuts().action_for(&key) {
                return match action {
                    TuiShortcutAction::Settings => {
                        app.open_settings_modal(SettingsTab::Config);
                        UiAction::None
                    }
                    TuiShortcutAction::Help => {
                        if matches!(app.active_modal(), ActiveModal::Help { .. }) {
                            app.close_modal();
                        } else {
                            app.open_help_modal();
                        }
                        UiAction::None
                    }
                    TuiShortcutAction::ToolTree => {
                        app.toggle_tool_tree();
                        UiAction::None
                    }
                    TuiShortcutAction::Sessions => {
                        if matches!(app.active_modal(), ActiveModal::Sessions { .. }) {
                            app.close_modal();
                            UiAction::None
                        } else {
                            app.open_sessions_modal();
                            UiAction::SendCommand(ClientCommand::ListSessions)
                        }
                    }
                    TuiShortcutAction::ModelMode => {
                        if matches!(app.active_modal(), ActiveModal::ModelMode { .. }) {
                            app.dismiss_model_mode_modal();
                        } else {
                            app.open_model_mode_modal();
                        }
                        UiAction::None
                    }
                    TuiShortcutAction::Handoff => {
                        if matches!(app.active_modal(), ActiveModal::Handoff { .. }) {
                            app.close_modal();
                        } else {
                            app.open_handoff_modal();
                        }
                        UiAction::None
                    }
                    TuiShortcutAction::Rewind => {
                        if matches!(app.active_modal(), ActiveModal::Rewind { .. }) {
                            app.close_modal();
                        } else {
                            app.open_rewind_modal();
                        }
                        UiAction::None
                    }
                    TuiShortcutAction::Trust => {
                        app.request_trust_review();
                        UiAction::None
                    }
                    TuiShortcutAction::Queue => {
                        if matches!(app.active_modal(), ActiveModal::Queue) {
                            app.close_modal();
                            UiAction::None
                        } else {
                            app.open_queue_modal();
                            UiAction::SendCommand(ClientCommand::ListTasks)
                        }
                    }
                    TuiShortcutAction::DiffReview => {
                        if matches!(app.active_modal(), ActiveModal::DiffReview) {
                            app.close_modal();
                            UiAction::None
                        } else {
                            app.open_diff_review_modal();
                            if let Some(sid) = app.session_id().map(str::to_string) {
                                UiAction::SendCommand(ClientCommand::ListWorktrees {
                                    session_id: sid,
                                })
                            } else {
                                UiAction::None
                            }
                        }
                    }
                };
            }

            // Modal-active navigation precedence.
            match *app.active_modal() {
                ActiveModal::Sessions { selected } => match key.code {
                    KeyCode::Esc => {
                        app.close_modal();
                        return UiAction::None;
                    }
                    KeyCode::Up => {
                        app.modal_move_up();
                        return UiAction::None;
                    }
                    KeyCode::Down => {
                        app.modal_move_down();
                        return UiAction::None;
                    }
                    KeyCode::PageUp => {
                        (0..PAGE_SCROLL_LINES).for_each(|_| app.modal_move_up());
                        return UiAction::None;
                    }
                    KeyCode::PageDown => {
                        (0..PAGE_SCROLL_LINES).for_each(|_| app.modal_move_down());
                        return UiAction::None;
                    }
                    KeyCode::Enter => {
                        app.close_modal();
                        if let Some(sess) = app.sessions().get(selected) {
                            return UiAction::SwitchSession(sess.session_id.clone());
                        }
                        return UiAction::CreateNewSession;
                    }
                    _ => return UiAction::None,
                },
                ActiveModal::ModelMode { selected } => match key.code {
                    KeyCode::Esc => {
                        app.dismiss_model_mode_modal();
                        return UiAction::None;
                    }
                    KeyCode::Up => {
                        app.modal_move_up();
                        return UiAction::None;
                    }
                    KeyCode::Down => {
                        app.modal_move_down();
                        return UiAction::None;
                    }
                    KeyCode::PageUp => {
                        (0..PAGE_SCROLL_LINES).for_each(|_| app.modal_move_up());
                        return UiAction::None;
                    }
                    KeyCode::PageDown => {
                        (0..PAGE_SCROLL_LINES).for_each(|_| app.modal_move_down());
                        return UiAction::None;
                    }
                    KeyCode::Enter => {
                        if let Some(cmd) = app.apply_model_mode_choice(selected, false) {
                            return UiAction::SendCommand(cmd);
                        }
                        return UiAction::None;
                    }
                    KeyCode::Char('d')
                        if !key.modifiers.contains(KeyModifiers::CONTROL)
                            && !key.modifiers.contains(KeyModifiers::ALT) =>
                    {
                        if let Some(cmd) = app.apply_model_mode_choice(selected, true) {
                            return UiAction::SendCommand(cmd);
                        }
                        return UiAction::None;
                    }
                    _ => return UiAction::None,
                },
                ActiveModal::Rewind { .. } => {
                    match key.code {
                        KeyCode::Esc => app.back_from_rewind(),
                        KeyCode::Up => app.modal_move_up(),
                        KeyCode::Down => app.modal_move_down(),
                        KeyCode::PageUp => {
                            (0..PAGE_SCROLL_LINES).for_each(|_| app.modal_move_up());
                        }
                        KeyCode::PageDown => {
                            (0..PAGE_SCROLL_LINES).for_each(|_| app.modal_move_down());
                        }
                        KeyCode::Enter => {
                            if let Some(command) = app.accept_rewind() {
                                return UiAction::SendCommand(command);
                            }
                        }
                        _ => {}
                    }
                    return UiAction::None;
                }
                ActiveModal::Trust { .. } => {
                    match key.code {
                        KeyCode::Esc => app.dismiss_trust_review(),
                        KeyCode::Up => app.modal_move_up(),
                        KeyCode::Down => app.modal_move_down(),
                        KeyCode::PageUp => {
                            (0..PAGE_SCROLL_LINES).for_each(|_| app.modal_move_up());
                        }
                        KeyCode::PageDown => {
                            (0..PAGE_SCROLL_LINES).for_each(|_| app.modal_move_down());
                        }
                        // Needs Ctrl, because the review can open while the user types.
                        KeyCode::Char('y') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                            if let Some(command) = app.grant_command() {
                                return UiAction::SendCommand(command);
                            }
                        }
                        _ => {}
                    }
                    return UiAction::None;
                }
                ActiveModal::PermissionReview { .. } => {
                    if let Some(pending) = app.pending_approval() {
                        let request_id = pending.request_id.clone();
                        match key.code {
                            KeyCode::Esc => app.close_permission_review_modal(),
                            KeyCode::Char('e' | 'E')
                                if key.modifiers.contains(KeyModifiers::CONTROL) =>
                            {
                                app.close_permission_review_modal();
                            }
                            KeyCode::Up => app.modal_move_up(),
                            KeyCode::Down => app.modal_move_down(),
                            KeyCode::PageUp => {
                                (0..PAGE_SCROLL_LINES).for_each(|_| app.modal_move_up());
                            }
                            KeyCode::PageDown => {
                                (0..PAGE_SCROLL_LINES).for_each(|_| app.modal_move_down());
                            }
                            KeyCode::Home => app.modal_move_first(),
                            KeyCode::End => app.modal_move_last(),
                            KeyCode::Tab if app.pending_approval_count() > 1 => {
                                app.select_next_approval();
                            }
                            KeyCode::BackTab if app.pending_approval_count() > 1 => {
                                app.select_prev_approval();
                            }
                            KeyCode::Char('y' | 'Y')
                                if key.modifiers.contains(KeyModifiers::CONTROL) =>
                            {
                                if app.can_approve_pending() {
                                    return UiAction::SendCommand(
                                        ClientCommand::ApprovePermission {
                                            request_id,
                                            scope: PermissionScope::Once,
                                        },
                                    );
                                }
                            }
                            KeyCode::Char('a' | 'A')
                                if key.modifiers.contains(KeyModifiers::CONTROL) =>
                            {
                                if app.can_approve_session() {
                                    return UiAction::SendCommand(
                                        ClientCommand::ApprovePermission {
                                            request_id,
                                            scope: PermissionScope::Session,
                                        },
                                    );
                                }
                            }
                            KeyCode::Char('x' | 'X')
                                if key.modifiers.contains(KeyModifiers::CONTROL) =>
                            {
                                return UiAction::SendCommand(ClientCommand::DenyPermission {
                                    request_id,
                                    reason: Some("denied in TUI".to_string()),
                                });
                            }
                            _ => {}
                        }
                    } else {
                        app.close_permission_review_modal();
                    }
                    return UiAction::None;
                }
                ActiveModal::DiffReview => {
                    match key.code {
                        KeyCode::Esc => app.close_modal(),
                        KeyCode::Up => app.modal_move_up(),
                        KeyCode::Down => app.modal_move_down(),
                        KeyCode::Char(' ') => app.diff_toggle_current(),
                        KeyCode::Char('m') => {
                            if let Some(cmd) = app.diff_apply_command() {
                                app.close_modal();
                                return UiAction::SendCommand(cmd);
                            }
                        }
                        KeyCode::Char('x') => {
                            if let Some(cmd) = app.diff_remove_command() {
                                app.close_modal();
                                return UiAction::SendCommand(cmd);
                            }
                        }
                        KeyCode::Char('r') => {
                            if let Some(cmd) = app.diff_request_review_command() {
                                return UiAction::SendCommand(cmd);
                            }
                        }
                        KeyCode::Char('f') => {
                            if let Some(cmd) = app.diff_address_findings_command() {
                                app.close_modal();
                                return UiAction::SendCommand(cmd);
                            }
                        }
                        _ => {}
                    }
                    return UiAction::None;
                }
                ActiveModal::Queue => {
                    match key.code {
                        KeyCode::Esc => app.close_modal(),
                        KeyCode::Up => app.modal_move_up(),
                        KeyCode::Down => app.modal_move_down(),
                        KeyCode::Char('c') => {
                            if let Some(cmd) = app.queue_cancel_command() {
                                return UiAction::SendCommand(cmd);
                            }
                        }
                        KeyCode::Enter => {
                            if let Some(sid) = app.queue_selected_session_id() {
                                app.close_modal();
                                return UiAction::SwitchSession(sid);
                            }
                        }
                        _ => {}
                    }
                    return UiAction::None;
                }
                ActiveModal::Handoff { selected } => match key.code {
                    KeyCode::Esc => {
                        app.close_modal();
                        return UiAction::None;
                    }
                    KeyCode::Up => {
                        app.modal_move_up();
                        return UiAction::None;
                    }
                    KeyCode::Down => {
                        app.modal_move_down();
                        return UiAction::None;
                    }
                    KeyCode::PageUp => {
                        (0..PAGE_SCROLL_LINES).for_each(|_| app.modal_move_up());
                        return UiAction::None;
                    }
                    KeyCode::PageDown => {
                        (0..PAGE_SCROLL_LINES).for_each(|_| app.modal_move_down());
                        return UiAction::None;
                    }
                    KeyCode::Enter => {
                        app.close_modal();
                        if let (Some(sid), Some(opt)) = (
                            app.session_id().map(str::to_string),
                            HANDOFF_OPTIONS.get(selected),
                        ) {
                            let target_account = app.account_for(opt.backend);
                            return UiAction::SendCommand(ClientCommand::SwitchBackend {
                                target_account,
                                session_id: sid,
                                target_backend: opt.backend,
                                target_model: None,
                                target_acp_agent: opt.acp_agent.map(str::to_string),
                                target_reasoning_effort: app.effort_for(
                                    opt.backend,
                                    None,
                                    opt.acp_agent,
                                ),
                                reason: Some("manual handoff".to_string()),
                            });
                        }
                        return UiAction::None;
                    }
                    _ => return UiAction::None,
                },
                ActiveModal::Help { .. } => {
                    match key.code {
                        KeyCode::Esc | KeyCode::Char('q') => app.close_modal(),
                        KeyCode::Up => app.modal_move_up(),
                        KeyCode::Down => app.modal_move_down(),
                        KeyCode::PageUp => {
                            (0..PAGE_SCROLL_LINES).for_each(|_| app.modal_move_up());
                        }
                        KeyCode::PageDown => {
                            (0..PAGE_SCROLL_LINES).for_each(|_| app.modal_move_down());
                        }
                        _ => {}
                    }
                    return UiAction::None;
                }
                ActiveModal::ToolInspector { .. } => {
                    match key.code {
                        KeyCode::Esc | KeyCode::Char('q') => app.close_modal(),
                        KeyCode::Up => app.modal_move_up(),
                        KeyCode::Down => app.modal_move_down(),
                        KeyCode::PageUp => {
                            (0..PAGE_SCROLL_LINES).for_each(|_| app.modal_move_up());
                        }
                        KeyCode::PageDown => {
                            (0..PAGE_SCROLL_LINES).for_each(|_| app.modal_move_down());
                        }
                        KeyCode::Char('[') => app.tool_inspector_scroll_detail(-4),
                        KeyCode::Char(']') => app.tool_inspector_scroll_detail(4),
                        KeyCode::Char('m') => {
                            if let Some(cmd) = app.request_more_selected_tool_output() {
                                return UiAction::SendCommand(cmd);
                            }
                        }
                        _ => {}
                    }
                    return UiAction::None;
                }
                ActiveModal::ConfirmRetry => {
                    let command = match key.code {
                        KeyCode::Esc => {
                            app.close_modal();
                            None
                        }
                        KeyCode::Char('c') => app.continue_turn(),
                        KeyCode::Char('r') => app.confirm_retry_turn(),
                        _ => None,
                    };
                    return command.map_or(UiAction::None, UiAction::SendCommand);
                }
                // A pending approval hides this modal, so it takes no keys then.
                ActiveModal::ProviderLogin if app.pending_approval().is_none() => {
                    if app.is_confirming_provider_logout() {
                        let command = match key.code {
                            KeyCode::Char('y') | KeyCode::Char('Y')
                                if !key
                                    .modifiers
                                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                            {
                                app.confirm_provider_logout()
                            }
                            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                                app.cancel_provider_logout_confirm();
                                None
                            }
                            _ => None,
                        };
                        return command.map_or(UiAction::None, UiAction::SendCommand);
                    }
                    let command = match key.code {
                        KeyCode::Esc => {
                            app.close_modal();
                            None
                        }
                        KeyCode::Char('o') => app.request_provider_login_open(),
                        KeyCode::Char('c') => app.cancel_provider_login(),
                        KeyCode::Char('r') => app.retry_provider_login(),
                        _ => None,
                    };
                    return command.map_or(UiAction::None, UiAction::SendCommand);
                }
                ActiveModal::ProviderLogin | ActiveModal::None | ActiveModal::Settings => {}
            }

            // Esc cancels an active turn when no modal is open.
            if key.code == KeyCode::Esc {
                return app
                    .stop_turn()
                    .map_or(UiAction::None, UiAction::SendCommand);
            }

            // Nothing can be sent, so Enter connects again and the draft stays.
            if app.is_disconnected() && key.code == KeyCode::Enter && key.modifiers.is_empty() {
                if app.input().trim() == "/reconnect" {
                    app.take_input();
                }
                return UiAction::Reconnect;
            }

            // Permission approval controls require Ctrl (or Tab/BackTab for cycling),
            // so typing or pasting into the composer can never approve or deny a request.
            if let Some(pending) = app.pending_approval() {
                let request_id = pending.request_id.clone();
                if key.modifiers.contains(KeyModifiers::CONTROL) {
                    match key.code {
                        KeyCode::Char('e' | 'E') => {
                            app.open_permission_review_modal();
                            return UiAction::None;
                        }
                        KeyCode::Char('y' | 'Y') => {
                            if app.can_approve_pending() {
                                return UiAction::SendCommand(ClientCommand::ApprovePermission {
                                    request_id,
                                    scope: PermissionScope::Once,
                                });
                            }
                            return UiAction::None;
                        }
                        KeyCode::Char('a' | 'A') => {
                            if app.can_approve_session() {
                                return UiAction::SendCommand(ClientCommand::ApprovePermission {
                                    request_id,
                                    scope: PermissionScope::Session,
                                });
                            }
                            return UiAction::None;
                        }
                        KeyCode::Char('x' | 'X') => {
                            return UiAction::SendCommand(ClientCommand::DenyPermission {
                                request_id,
                                reason: Some("denied in TUI".to_string()),
                            });
                        }
                        _ => {}
                    }
                } else if !key.modifiers.contains(KeyModifiers::ALT) {
                    match key.code {
                        KeyCode::Tab if app.pending_approval_count() > 1 => {
                            app.select_next_approval();
                            return UiAction::None;
                        }
                        KeyCode::BackTab if app.pending_approval_count() > 1 => {
                            app.select_prev_approval();
                            return UiAction::None;
                        }
                        _ => {}
                    }
                }
            }

            match key.code {
                KeyCode::Enter
                    if key.modifiers.contains(KeyModifiers::SHIFT)
                        || key.modifiers.contains(KeyModifiers::ALT) =>
                {
                    app.insert_newline();
                    UiAction::None
                }
                KeyCode::Enter => {
                    if let Some(sid) = app.session_id().map(str::to_string) {
                        let section = slash::extension_section(app.input());
                        match slash::parse(app.input(), &sid, app.active_backend()) {
                            slash::SlashInput::Command(cmd) => {
                                if let Some(sec) = section {
                                    app.expect_extension_list(sec);
                                }
                                app.take_input();
                                return UiAction::SendCommand(cmd);
                            }
                            slash::SlashInput::ToggleSidePanel => {
                                app.take_input();
                                app.toggle_side_panel();
                                return UiAction::None;
                            }
                            slash::SlashInput::OpenSettings(tab) => {
                                app.take_input();
                                app.open_settings_modal(tab);
                                return UiAction::None;
                            }
                            slash::SlashInput::OpenHelp => {
                                app.take_input();
                                app.open_help_modal();
                                return UiAction::None;
                            }
                            slash::SlashInput::OpenToolInspector => {
                                app.take_input();
                                app.open_tool_inspector();
                                return UiAction::None;
                            }
                            slash::SlashInput::Stop => {
                                app.take_input();
                                let command = app.stop_turn();
                                if command.is_none() {
                                    app.show_notice("Nothing is running.");
                                }
                                return command.map_or(UiAction::None, UiAction::SendCommand);
                            }
                            slash::SlashInput::Retry => {
                                app.take_input();
                                return app
                                    .retry_turn()
                                    .map_or(UiAction::None, UiAction::SendCommand);
                            }
                            slash::SlashInput::Continue => {
                                app.take_input();
                                return app
                                    .continue_turn()
                                    .map_or(UiAction::None, UiAction::SendCommand);
                            }
                            slash::SlashInput::Handoff => {
                                app.take_input();
                                app.open_handoff_modal();
                                return UiAction::None;
                            }
                            slash::SlashInput::Reconnect => {
                                app.take_input();
                                app.show_notice("Already connected.");
                                return UiAction::None;
                            }
                            slash::SlashInput::OpenModelMode => {
                                app.take_input();
                                app.open_model_mode_modal();
                                return UiAction::None;
                            }
                            slash::SlashInput::ShowTheme => {
                                app.take_input();
                                app.show_theme_status();
                                return UiAction::None;
                            }
                            slash::SlashInput::SetTheme(name) => {
                                app.take_input();
                                app.set_tui_theme(&name);
                                return UiAction::None;
                            }
                            slash::SlashInput::ResetTheme => {
                                app.take_input();
                                app.set_tui_theme("default");
                                return UiAction::None;
                            }
                            slash::SlashInput::ShowShortcuts => {
                                app.take_input();
                                app.show_shortcuts_status();
                                return UiAction::None;
                            }
                            slash::SlashInput::ResetShortcuts => {
                                app.take_input();
                                app.reset_tui_shortcuts();
                                return UiAction::None;
                            }
                            slash::SlashInput::SwitchBackend {
                                backend,
                                acp_agent,
                                set_default,
                            } => {
                                app.take_input();
                                let model = app.model_kept_by(backend, acp_agent.as_deref());
                                if let Some(cmd) = app.switch_backend_command(
                                    backend,
                                    model,
                                    acp_agent,
                                    set_default,
                                ) {
                                    return UiAction::SendCommand(cmd);
                                }
                                return UiAction::None;
                            }
                            slash::SlashInput::ProviderLogin {
                                backend,
                                method,
                                account,
                            } => {
                                app.take_input();
                                let Ok(account) = app.account_named(backend, account.as_deref())
                                else {
                                    return UiAction::None;
                                };
                                if app.login_runs_for_another_account(backend, account.as_ref()) {
                                    app.show_notice(
                                        "Another account is signing in or out. Finish it or run /login cancel first.",
                                    );
                                    return UiAction::None;
                                }
                                return UiAction::SendCommand(
                                    app.start_provider_login(backend, method, account),
                                );
                            }
                            slash::SlashInput::Account(command) => {
                                app.take_input();
                                return app
                                    .run_account_command(command)
                                    .map_or(UiAction::None, UiAction::SendCommand);
                            }
                            slash::SlashInput::ProviderLoginCancel => {
                                app.take_input();
                                if let Some(cmd) = app.cancel_provider_login() {
                                    return UiAction::SendCommand(cmd);
                                }
                                app.show_notice("No provider sign-in is active.");
                                return UiAction::None;
                            }
                            slash::SlashInput::ProviderLogout { backend, account } => {
                                app.take_input();
                                if let Ok(account) = app.account_named(backend, account.as_deref())
                                {
                                    app.open_provider_logout_confirm(backend, account);
                                }
                                return UiAction::None;
                            }
                            slash::SlashInput::Usage(usage) => {
                                app.show_notice(usage);
                                return UiAction::None;
                            }
                            slash::SlashInput::NotACommand => {
                                let content = app.take_input();
                                let trimmed = content.trim();
                                if !trimmed.is_empty() {
                                    app.track_submission(&sid, trimmed);
                                    return UiAction::SendCommand(ClientCommand::SendPrompt {
                                        session_id: sid,
                                        content: trimmed.to_string(),
                                    });
                                }
                            }
                        }
                    }
                    UiAction::None
                }
                KeyCode::Backspace => {
                    app.handle_backspace();
                    UiAction::None
                }
                KeyCode::Delete => {
                    app.handle_delete();
                    UiAction::None
                }
                KeyCode::Left => {
                    app.move_cursor_left();
                    UiAction::None
                }
                KeyCode::Right => {
                    app.move_cursor_right();
                    UiAction::None
                }
                KeyCode::Home => {
                    app.move_cursor_home();
                    UiAction::None
                }
                KeyCode::End => {
                    if app.input().is_empty() || key.modifiers.contains(KeyModifiers::CONTROL) {
                        app.jump_to_bottom();
                    } else {
                        app.move_cursor_end();
                    }
                    UiAction::None
                }
                KeyCode::Up => {
                    app.scroll_up();
                    UiAction::None
                }
                KeyCode::Down => {
                    app.scroll_down();
                    UiAction::None
                }
                KeyCode::PageUp => {
                    app.page_up_by(PAGE_SCROLL_LINES);
                    UiAction::None
                }
                KeyCode::PageDown => {
                    app.page_down_by(PAGE_SCROLL_LINES);
                    UiAction::None
                }
                KeyCode::Char(c)
                    if !key.modifiers.contains(KeyModifiers::CONTROL)
                        && !key.modifiers.contains(KeyModifiers::ALT) =>
                {
                    app.handle_input_char(c);
                    UiAction::None
                }
                _ => UiAction::None,
            }
        }

        _ => UiAction::None,
    }
}

trait TuiTransport {
    fn mode(&self) -> ConnectionMode;
    fn send_command(
        &self,
        cmd: ClientCommand,
    ) -> impl std::future::Future<Output = Result<(), TuiError>>;
    fn recv_event(
        &mut self,
    ) -> impl std::future::Future<Output = Result<Option<EventEnvelope>, TuiError>>;
    /// Whether [`Self::reconnect`] can replace a lost connection.
    fn can_reconnect(&self) -> bool {
        false
    }
    /// Replaces a lost connection. The new one is subscribed to nothing.
    fn reconnect(&mut self) -> impl std::future::Future<Output = Result<(), TuiError>> {
        async { Ok(()) }
    }
}

/// The connection of the TUI and what it takes to open it again.
struct Transport {
    conn: ClientConnection,
    reconnect: Option<TuiReconnectConfig>,
}

impl TuiTransport for Transport {
    fn mode(&self) -> ConnectionMode {
        self.conn.mode()
    }

    async fn send_command(&self, cmd: ClientCommand) -> Result<(), TuiError> {
        self.conn.send_command(cmd).await
    }

    async fn recv_event(&mut self) -> Result<Option<EventEnvelope>, TuiError> {
        self.conn.recv_event().await
    }

    fn can_reconnect(&self) -> bool {
        self.reconnect.is_some()
    }

    async fn reconnect(&mut self) -> Result<(), TuiError> {
        if let Some(config) = &self.reconnect {
            let client =
                DaemonClient::connect_or_spawn(&config.paths, &config.exe_path, ClientKind::Tui)
                    .await?;
            self.conn = ClientConnection::Daemon(client);
        }
        Ok(())
    }
}

/// Keeps the TUI open after a connection failure that the user can repair.
fn connection_lost<T: TuiTransport>(
    conn: &T,
    app: &mut TuiApp,
    err: TuiError,
) -> Result<(), TuiError> {
    let guidance = match &err {
        TuiError::Daemon(daemon) if daemon.can_reconnect() => daemon.recovery_guidance(),
        _ => return Err(err),
    };
    if !conn.can_reconnect() {
        return Err(err);
    }
    app.set_disconnected(guidance);
    Ok(())
}

async fn send_or_disconnect<T: TuiTransport>(
    conn: &T,
    app: &mut TuiApp,
    cmd: ClientCommand,
) -> Result<(), TuiError> {
    if app.is_disconnected() {
        app.show_notice("Not connected. Press Enter to reconnect first.");
        return Ok(());
    }
    match conn.send_command(cmd).await {
        Ok(()) => Ok(()),
        Err(err) => connection_lost(conn, app, err),
    }
}

fn draw<B>(terminal: &mut Terminal<B>, app: &TuiApp) -> Result<(), TuiError>
where
    B: Backend,
    B::Error: std::fmt::Display,
{
    terminal
        .draw(|frame| app.render(frame))
        .map(|_| ())
        .map_err(|err| TuiError::Io(io::Error::other(err.to_string())))
}

/// Runs the interactive ratatui shell over `conn` until the user detaches
/// (`Ctrl+C`) or a connection that cannot be opened again closes.
pub async fn run_tui(conn: ClientConnection, opts: TuiLaunchOptions) -> Result<(), TuiError> {
    let mut conn = Transport {
        conn,
        reconnect: opts.reconnect.clone(),
    };
    let backend = CrosstermBackend::new(io::stdout());
    run_tui_with(CrosstermOps, backend, &mut conn, opts, || {
        let (input_tx, input_rx) = mpsc::unbounded_channel::<Event>();
        (Some(InputThreadGuard::spawn(input_tx)), input_rx)
    })
    .await
}

async fn run_tui_with<O, B, T, F>(
    ops: O,
    backend: B,
    conn: &mut T,
    opts: TuiLaunchOptions,
    start_input: F,
) -> Result<(), TuiError>
where
    O: TerminalOps,
    B: Backend,
    B::Error: std::fmt::Display,
    T: TuiTransport,
    F: FnOnce() -> (Option<InputThreadGuard>, mpsc::UnboundedReceiver<Event>),
{
    let _terminal_guard = TerminalGuard::enter(ops)?;
    let mut terminal =
        Terminal::new(backend).map_err(|err| TuiError::Io(io::Error::other(err.to_string())))?;
    terminal
        .clear()
        .map_err(|err| TuiError::Io(io::Error::other(err.to_string())))?;

    let mut app = TuiApp::new(conn.mode(), opts.session_id.clone());
    app.set_explicit_backend(opts.explicit_backend);
    if opts.session_id.is_none() {
        app.set_initial_session_backend(opts.backend, opts.model.clone(), opts.acp_agent.clone());
    }
    let mut subscribed_session: Option<String> = None;

    if let Some(sid) = opts.session_id.clone() {
        conn.send_command(ClientCommand::SubscribeSession {
            session_id: sid.clone(),
            last_seen_seq: 0,
        })
        .await?;
        conn.send_command(ClientCommand::ListSessions).await?;
        subscribed_session = Some(sid);
    } else {
        conn.send_command(create_session_command(&opts)).await?;
    }
    conn.send_command(ClientCommand::CheckProviderHealth)
        .await?;
    // For the keybinding preset.
    conn.send_command(ClientCommand::GetSettings).await?;

    let (_input_guard, mut input_rx) = start_input();

    loop {
        for command in app.take_commands() {
            // Follow-up requests of a lost connection have no use.
            if !app.is_disconnected() {
                send_or_disconnect(conn, &mut app, command).await?;
            }
        }
        if let Some(url) = app.take_pending_open_url()
            && open_url::open_url(url.expose()).is_err()
        {
            app.note_provider_login_open_failed();
        }
        draw(&mut terminal, &app)?;

        let action = tokio::select! {
            recv_res = conn.recv_event(), if !app.is_disconnected() => {
                match recv_res {
                    Ok(Some(envelope)) => {
                        let created = match &envelope.event {
                            ServerEvent::SessionCreated { session_id, .. }
                                if subscribed_session.is_none() =>
                            {
                                Some((session_id.clone(), envelope.seq))
                            }
                            _ => None,
                        };
                        app.apply_event(envelope);
                        if let Some((sid, seq)) = created {
                            subscribed_session = Some(sid.clone());
                            send_or_disconnect(
                                conn,
                                &mut app,
                                ClientCommand::SubscribeSession {
                                    session_id: sid,
                                    last_seen_seq: seq,
                                },
                            )
                            .await?;
                        }
                    }
                    Ok(None) if conn.can_reconnect() => {
                        connection_lost(conn, &mut app, DaemonError::Closed.into())?;
                    }
                    Ok(None) => {
                        debug!("backend event stream closed");
                        return Ok(());
                    }
                    Err(err) => connection_lost(conn, &mut app, err)?,
                }
                UiAction::None
            }

            maybe_ev = input_rx.recv() => {
                let Some(ev) = maybe_ev else {
                    return Ok(());
                };
                handle_terminal_event(&mut app, ev)
            }

            // The time until a usage limit resets counts down.
            () = tokio::time::sleep(Duration::from_secs(1)), if app.shows_countdown() => {
                UiAction::None
            }
        };

        match action {
            UiAction::None => {}
            UiAction::Quit => return Ok(()),
            UiAction::SendCommand(cmd) => {
                send_or_disconnect(conn, &mut app, cmd).await?;
            }
            UiAction::SwitchSession(sid) => {
                app.reset_for_session(Some(sid.clone()));
                subscribed_session = Some(sid.clone());
                // Not `SubscribeSession`, which sends nothing again that this
                // connection has already received.
                send_or_disconnect(
                    conn,
                    &mut app,
                    ClientCommand::ResyncSession { session_id: sid },
                )
                .await?;
            }
            UiAction::CreateNewSession => {
                app.reset_for_session(None);
                app.set_initial_session_backend(
                    opts.backend,
                    opts.model.clone(),
                    opts.acp_agent.clone(),
                );
                subscribed_session = None;
                send_or_disconnect(conn, &mut app, create_session_command(&opts)).await?;
            }
            UiAction::Reconnect => {
                app.set_reconnecting();
                draw(&mut terminal, &app)?;
                let connected = {
                    // Starting a daemon takes seconds, in which the user can still leave.
                    let reconnect = conn.reconnect();
                    tokio::pin!(reconnect);
                    loop {
                        tokio::select! {
                            connected = &mut reconnect => break connected,
                            maybe_ev = input_rx.recv() => {
                                let Some(ev) = maybe_ev else {
                                    return Ok(());
                                };
                                if handle_terminal_event(&mut app, ev) == UiAction::Quit {
                                    return Ok(());
                                }
                                draw(&mut terminal, &app)?;
                            }
                        }
                    }
                };
                if let Err(err) = connected {
                    connection_lost(conn, &mut app, err)?;
                    continue;
                }
                app.connection_restored();
                subscribed_session = app.session_id().map(str::to_string);
                let resuming = subscribed_session.is_some();
                let open_session = match subscribed_session.clone() {
                    // The new connection has received nothing, so the history comes again.
                    Some(session_id) => ClientCommand::SubscribeSession {
                        session_id,
                        last_seen_seq: 0,
                    },
                    None => create_session_command(&opts),
                };
                let mut commands = vec![
                    open_session,
                    ClientCommand::CheckProviderHealth,
                    ClientCommand::GetSettings,
                ];
                if resuming {
                    commands.insert(1, ClientCommand::ListSessions);
                }
                for command in commands {
                    if !app.is_disconnected() {
                        send_or_disconnect(conn, &mut app, command).await?;
                    }
                }
            }
        }
    }
}

fn create_session_command(opts: &TuiLaunchOptions) -> ClientCommand {
    ClientCommand::CreateSession {
        workspace_root: opts.workspace_root.clone(),
        title: None,
        backend: opts.backend,
        model: opts.model.clone(),
        autonomy_mode: opts.autonomy_mode,
        acp_agent: opts.acp_agent.clone(),
        reasoning_effort: None,
        account: opts.account.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{MouseEvent, MouseEventKind};
    use zeal_protocol::PermissionScope;

    fn press(code: KeyCode, modifiers: KeyModifiers) -> Event {
        Event::Key(KeyEvent::new_with_kind(
            code,
            modifiers,
            KeyEventKind::Press,
        ))
    }

    fn wheel(kind: MouseEventKind) -> Event {
        Event::Mouse(MouseEvent {
            kind,
            column: 10,
            row: 10,
            modifiers: KeyModifiers::NONE,
        })
    }

    #[test]
    fn mouse_wheel_scrolls_transcript_and_ctrl_o_toggles_tool_tree() {
        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        app.apply_event(EventEnvelope {
            session_id: "s1".to_string(),
            seq: 1,
            event: ServerEvent::ToolCallStarted {
                call_id: "c1".to_string(),
                tool_name: "Bash".to_string(),
                input_summary: "cargo test".to_string(),
                target: Some("cargo test".to_string()),
                detail: None,
            },
        });

        assert_eq!(app.scroll_from_bottom(), 0);
        assert_eq!(
            handle_terminal_event(&mut app, wheel(MouseEventKind::ScrollUp)),
            UiAction::None
        );
        assert_eq!(app.scroll_from_bottom(), MOUSE_WHEEL_LINES);
        assert_eq!(
            handle_terminal_event(&mut app, wheel(MouseEventKind::ScrollDown)),
            UiAction::None
        );
        assert_eq!(app.scroll_from_bottom(), 0);

        assert!(!app.is_tool_tree_expanded());
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Char('o'), KeyModifiers::CONTROL)),
            UiAction::None
        );
        assert!(app.is_tool_tree_expanded());
    }

    #[test]
    fn approval_hotkeys_emit_approve_or_deny_commands_when_card_active() {
        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));

        // Without pending approval, y/a/n type normally.
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Char('y'), KeyModifiers::NONE)),
            UiAction::None
        );
        assert_eq!(app.take_input(), "y");

        // With pending approval, plain typing/pasting stays in the composer and never
        // approves or denies; Ctrl+Y / Ctrl+A / Ctrl+X emit privileged commands.
        app.apply_event(EventEnvelope {
            session_id: "s1".to_string(),
            seq: 1,
            event: ServerEvent::PermissionRequested {
                request_id: "req-42".to_string(),
                session_id: "s1".to_string(),
                tool_name: "Bash".to_string(),
                summary: "Run cargo test".to_string(),
                detail: "{}".to_string(),
                details: None,
            },
        });

        // Typing plain y/a/n and pasting go to the composer and never decide the request.
        for ch in ['y', 'a', 'n'] {
            assert_eq!(
                handle_terminal_event(&mut app, press(KeyCode::Char(ch), KeyModifiers::NONE)),
                UiAction::None
            );
        }
        assert_eq!(
            handle_terminal_event(&mut app, Event::Paste("y\na\n".to_string())),
            UiAction::None
        );
        assert_eq!(app.take_input(), "yany\na\n");

        // Before rendering, Ctrl+Y and Ctrl+A are blocked; Ctrl+X always denies.
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Char('y'), KeyModifiers::CONTROL)),
            UiAction::None
        );
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Char('a'), KeyModifiers::CONTROL)),
            UiAction::None
        );
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Char('x'), KeyModifiers::CONTROL)),
            UiAction::SendCommand(ClientCommand::DenyPermission {
                request_id: "req-42".to_string(),
                reason: Some("denied in TUI".to_string()),
            })
        );

        // Once fully rendered inline, Ctrl+Y and Ctrl+A are enabled.
        let _ = draw_app(&app, 80, 24);
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Char('y'), KeyModifiers::CONTROL)),
            UiAction::SendCommand(ClientCommand::ApprovePermission {
                request_id: "req-42".to_string(),
                scope: PermissionScope::Once,
            })
        );
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Char('a'), KeyModifiers::CONTROL)),
            UiAction::SendCommand(ClientCommand::ApprovePermission {
                request_id: "req-42".to_string(),
                scope: PermissionScope::Session,
            })
        );
    }

    #[test]
    fn modals_and_esc_precedence() {
        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));

        // Ctrl+B opens Sessions modal and emits ListSessions.
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Char('b'), KeyModifiers::CONTROL)),
            UiAction::SendCommand(ClientCommand::ListSessions)
        );
        assert!(matches!(app.active_modal(), ActiveModal::Sessions { .. }));

        // Esc closes modal without quitting or cancelling.
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Esc, KeyModifiers::NONE)),
            UiAction::None
        );
        assert!(matches!(app.active_modal(), ActiveModal::None));

        // Esc while streaming cancels active turn without quitting.
        app.apply_event(EventEnvelope {
            session_id: "s1".to_string(),
            seq: 1,
            event: ServerEvent::AgentStateChanged {
                state: "streaming".to_string(),
            },
        });
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Esc, KeyModifiers::NONE)),
            UiAction::SendCommand(ClientCommand::CancelTurn {
                session_id: "s1".to_string(),
            })
        );

        // Ctrl+C always detaches/quits.
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Char('c'), KeyModifiers::CONTROL)),
            UiAction::Quit
        );
    }

    #[test]
    fn shift_enter_and_alt_enter_insert_newline_while_enter_sends() {
        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        handle_terminal_event(&mut app, press(KeyCode::Char('a'), KeyModifiers::NONE));
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Enter, KeyModifiers::SHIFT)),
            UiAction::None
        );
        handle_terminal_event(&mut app, press(KeyCode::Char('b'), KeyModifiers::NONE));
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Enter, KeyModifiers::ALT)),
            UiAction::None
        );
        handle_terminal_event(&mut app, press(KeyCode::Char('c'), KeyModifiers::NONE));

        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Enter, KeyModifiers::NONE)),
            UiAction::SendCommand(ClientCommand::SendPrompt {
                session_id: "s1".to_string(),
                content: "a\nb\nc".to_string(),
            })
        );
    }

    #[test]
    fn typing_never_grants_trust() {
        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        app.apply_event(EventEnvelope {
            session_id: String::new(),
            seq: 0,
            event: ServerEvent::WorkspaceTrustStatus {
                workspace_root: "/repo".to_string(),
                state: zeal_protocol::WorkspaceTrustState::Untrusted,
                bundle_sha256: Some("ab".repeat(32)),
                files: Vec::new(),
                notices: Vec::new(),
            },
        });
        let backend = ratatui::backend::TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal.draw(|frame| app.render(frame)).expect("draw");
        assert!(app.grant_command().is_some());

        for key in "yes trust y"
            .chars()
            .map(KeyCode::Char)
            .chain([KeyCode::Enter])
        {
            let action = handle_terminal_event(&mut app, press(key, KeyModifiers::NONE));
            assert_eq!(action, UiAction::None);
        }
        let action =
            handle_terminal_event(&mut app, press(KeyCode::Char('y'), KeyModifiers::CONTROL));
        assert!(matches!(
            action,
            UiAction::SendCommand(ClientCommand::TrustWorkspace { .. })
        ));
    }

    #[test]
    fn diff_review_ctrl_d_toggles_selection_and_emits_apply_command() {
        use zeal_protocol::{DiffHunk, DiffLine, DiffLineKind, FileDiff, FileDiffStatus};

        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        let action =
            handle_terminal_event(&mut app, press(KeyCode::Char('d'), KeyModifiers::CONTROL));
        assert_eq!(
            action,
            UiAction::SendCommand(ClientCommand::ListWorktrees {
                session_id: "s1".to_string(),
            })
        );
        assert!(matches!(app.active_modal(), ActiveModal::DiffReview));

        app.apply_event(EventEnvelope {
            session_id: String::new(),
            seq: 0,
            event: ServerEvent::DiffUpdated {
                worktree_id: "wt-1".to_string(),
                files: vec![FileDiff {
                    path: "src/lib.rs".to_string(),
                    status: FileDiffStatus::Modified,
                    hunks: vec![
                        DiffHunk {
                            id: "h1".to_string(),
                            old_start: 1,
                            old_lines: 1,
                            new_start: 1,
                            new_lines: 1,
                            lines: vec![
                                DiffLine {
                                    kind: DiffLineKind::Remove,
                                    content: "old_one".to_string(),
                                },
                                DiffLine {
                                    kind: DiffLineKind::Add,
                                    content: "new_one".to_string(),
                                },
                            ],
                        },
                        DiffHunk {
                            id: "h2".to_string(),
                            old_start: 20,
                            old_lines: 1,
                            new_start: 20,
                            new_lines: 1,
                            lines: vec![DiffLine {
                                kind: DiffLineKind::Add,
                                content: "new_two".to_string(),
                            }],
                        },
                    ],
                }],
            },
        });

        // Move down to hunk 2 and toggle it off with Space.
        handle_terminal_event(&mut app, press(KeyCode::Down, KeyModifiers::NONE));
        handle_terminal_event(&mut app, press(KeyCode::Char(' '), KeyModifiers::NONE));

        let backend = ratatui::backend::TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal.draw(|frame| app.render(frame)).expect("draw");
        let buf = terminal.backend().buffer();
        let mut rendered = String::new();
        for y in 0..30 {
            for x in 0..100 {
                rendered.push_str(buf[(x, y)].symbol());
            }
            rendered.push('\n');
        }
        assert!(rendered.contains("[x]"), "{rendered}");
        assert!(rendered.contains("[ ]"), "{rendered}");
        assert!(rendered.contains("-old_one"), "{rendered}");
        assert!(rendered.contains("+new_one"), "{rendered}");

        // Press 'm' -> emits ApplyWorktreeHunks with ONLY h1.
        let apply = handle_terminal_event(&mut app, press(KeyCode::Char('m'), KeyModifiers::NONE));
        assert_eq!(
            apply,
            UiAction::SendCommand(ClientCommand::ApplyWorktreeHunks {
                worktree_id: "wt-1".to_string(),
                selected_hunk_ids: vec!["h1".to_string()],
            })
        );

        // Re-open, receive diff again, and press 'x' -> emits RemoveWorktree.
        handle_terminal_event(&mut app, press(KeyCode::Char('d'), KeyModifiers::CONTROL));
        app.apply_event(EventEnvelope {
            session_id: String::new(),
            seq: 0,
            event: ServerEvent::DiffUpdated {
                worktree_id: "wt-1".to_string(),
                files: Vec::new(),
            },
        });
        let rm = handle_terminal_event(&mut app, press(KeyCode::Char('x'), KeyModifiers::NONE));
        assert_eq!(
            rm,
            UiAction::SendCommand(ClientCommand::RemoveWorktree {
                worktree_id: "wt-1".to_string(),
                force: true,
            })
        );
    }

    #[test]
    fn diff_review_scrolls_to_keep_focused_hunk_visible() {
        use zeal_protocol::{DiffHunk, DiffLine, DiffLineKind, FileDiff, FileDiffStatus};

        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        handle_terminal_event(&mut app, press(KeyCode::Char('d'), KeyModifiers::CONTROL));
        let hunks: Vec<DiffHunk> = (1..=4)
            .map(|i| DiffHunk {
                id: format!("h{i}"),
                old_start: i * 10,
                old_lines: 4,
                new_start: i * 10,
                new_lines: 4,
                lines: (0..4)
                    .map(|j| DiffLine {
                        kind: if j == 3 {
                            DiffLineKind::Add
                        } else {
                            DiffLineKind::Context
                        },
                        content: format!("hunk_{i}_line_{j}"),
                    })
                    .collect(),
            })
            .collect();
        app.apply_event(EventEnvelope {
            session_id: String::new(),
            seq: 0,
            event: ServerEvent::DiffUpdated {
                worktree_id: "wt-scroll".to_string(),
                files: vec![FileDiff {
                    path: "src/tall.rs".to_string(),
                    status: FileDiffStatus::Modified,
                    hunks,
                }],
            },
        });

        for _ in 0..3 {
            handle_terminal_event(&mut app, press(KeyCode::Down, KeyModifiers::NONE));
        }

        let backend = ratatui::backend::TestBackend::new(100, 14);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal.draw(|frame| app.render(frame)).expect("draw");
        let buf = terminal.backend().buffer();
        let mut rendered = String::new();
        for y in 0..14 {
            for x in 0..100 {
                rendered.push_str(buf[(x, y)].symbol());
            }
            rendered.push('\n');
        }
        assert!(
            rendered.contains("hunk_4_line_3"),
            "diff review must scroll so focused hunk 4 is visible:\n{rendered}"
        );
    }

    #[test]
    fn ctrl_h_opens_handoff_modal_and_enter_emits_switch_backend() {
        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));

        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Char('h'), KeyModifiers::CONTROL)),
            UiAction::None
        );
        assert!(matches!(app.active_modal(), ActiveModal::Handoff { .. }));

        // Move down from Claude (0) to Codex (1) and press Enter.
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Down, KeyModifiers::NONE)),
            UiAction::None
        );
        let action = handle_terminal_event(&mut app, press(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(
            action,
            UiAction::SendCommand(ClientCommand::SwitchBackend {
                target_account: None,
                session_id: "s1".to_string(),
                target_backend: BackendKind::Codex,
                target_model: None,
                target_acp_agent: None,
                target_reasoning_effort: None,
                reason: Some("manual handoff".to_string()),
            })
        );
        assert_eq!(app.active_modal(), &ActiveModal::None);
    }

    fn type_and_enter(app: &mut TuiApp, text: &str) -> UiAction {
        for c in text.chars() {
            handle_terminal_event(app, press(KeyCode::Char(c), KeyModifiers::NONE));
        }
        handle_terminal_event(app, press(KeyCode::Enter, KeyModifiers::NONE))
    }

    fn draw_app(app: &TuiApp, width: u16, height: u16) -> String {
        let backend = ratatui::backend::TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal.draw(|frame| app.render(frame)).expect("draw");
        let buf = terminal.backend().buffer();
        let mut out = String::new();
        for y in 0..height {
            for x in 0..width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn slash_commands_map_to_protocol_commands() {
        use crate::slash::{SlashInput, parse};
        use zeal_protocol::{MemoryScope, PinSource};

        assert_eq!(
            parse("/compact", "s1", BackendKind::Native),
            SlashInput::Command(ClientCommand::CompactSession {
                session_id: "s1".to_string(),
            })
        );
        assert_eq!(
            parse("/pin src/lib.rs", "s1", BackendKind::Native),
            SlashInput::Command(ClientCommand::PinContext {
                session_id: "s1".to_string(),
                source: PinSource::File {
                    path: "src/lib.rs".to_string(),
                },
            })
        );
        assert_eq!(
            parse("/pin-text keep this invariant", "s1", BackendKind::Native),
            SlashInput::Command(ClientCommand::PinContext {
                session_id: "s1".to_string(),
                source: PinSource::Text {
                    content: "keep this invariant".to_string(),
                },
            })
        );
        assert_eq!(
            parse("/pins", "s1", BackendKind::Native),
            SlashInput::Command(ClientCommand::ListPins {
                session_id: "s1".to_string(),
            })
        );
        assert_eq!(
            parse("/unpin abcd1234", "s1", BackendKind::Native),
            SlashInput::Command(ClientCommand::UnpinContext {
                session_id: "s1".to_string(),
                pin_id: "abcd1234".to_string(),
            })
        );
        assert_eq!(
            parse("/remember use cargo test -j 2", "s1", BackendKind::Native),
            SlashInput::Command(ClientCommand::SaveMemory {
                session_id: "s1".to_string(),
                scope: MemoryScope::Workspace,
                content: "use cargo test -j 2".to_string(),
            })
        );
        assert_eq!(
            parse(
                "/remember --global prefer pure rust",
                "s1",
                BackendKind::Native
            ),
            SlashInput::Command(ClientCommand::SaveMemory {
                session_id: "s1".to_string(),
                scope: MemoryScope::Global,
                content: "prefer pure rust".to_string(),
            })
        );
        assert_eq!(
            parse("/memory", "s1", BackendKind::Native),
            SlashInput::Command(ClientCommand::ListMemories {
                session_id: "s1".to_string(),
                query: None,
            })
        );
        assert_eq!(
            parse("/memory sqlite fts", "s1", BackendKind::Native),
            SlashInput::Command(ClientCommand::ListMemories {
                session_id: "s1".to_string(),
                query: Some("sqlite fts".to_string()),
            })
        );
        assert_eq!(
            parse("/keep 12345678", "s1", BackendKind::Native),
            SlashInput::Command(ClientCommand::ApproveMemory {
                session_id: "s1".to_string(),
                memory_id: "12345678".to_string(),
            })
        );
        assert_eq!(
            parse("/forget 12345678", "s1", BackendKind::Native),
            SlashInput::Command(ClientCommand::DeleteMemory {
                session_id: "s1".to_string(),
                memory_id: "12345678".to_string(),
            })
        );
        assert_eq!(
            parse("/usage", "s1", BackendKind::Native),
            SlashInput::Command(ClientCommand::GetUsage {
                session_id: None,
                days: 30,
            })
        );
        assert_eq!(
            parse("/usage 7", "s1", BackendKind::Native),
            SlashInput::Command(ClientCommand::GetUsage {
                session_id: None,
                days: 7,
            })
        );
        assert_eq!(
            parse("/side what does foo do?", "s1", BackendKind::Native),
            SlashInput::Command(ClientCommand::SendSideChatMessage {
                session_id: "s1".to_string(),
                content: "what does foo do?".to_string(),
                fresh: false,
                thread_id: None,
                quote: None,
                target: None,
            })
        );
        assert_eq!(
            parse("/side new start fresh", "s1", BackendKind::Native),
            SlashInput::Command(ClientCommand::SendSideChatMessage {
                session_id: "s1".to_string(),
                content: "start fresh".to_string(),
                fresh: true,
                thread_id: None,
                quote: None,
                target: None,
            })
        );
        assert!(matches!(
            parse("/side new", "s1", BackendKind::Native),
            SlashInput::Usage(_)
        ));
        assert_eq!(
            parse("/side add", "s1", BackendKind::Native),
            SlashInput::Command(ClientCommand::PromoteSideChatToMain {
                session_id: "s1".to_string(),
                question_seq: None,
            })
        );
        assert_eq!(
            parse("/side add 42", "s1", BackendKind::Native),
            SlashInput::Command(ClientCommand::PromoteSideChatToMain {
                session_id: "s1".to_string(),
                question_seq: Some(42),
            })
        );
        assert_eq!(
            parse("/side stop", "s1", BackendKind::Native),
            SlashInput::Command(ClientCommand::CancelSideChat {
                session_id: "s1".to_string(),
                question_seq: None,
            })
        );
        assert_eq!(
            parse("/side", "s1", BackendKind::Native),
            SlashInput::ToggleSidePanel
        );
        assert_eq!(
            parse("/mcp", "s1", BackendKind::Native),
            SlashInput::Command(ClientCommand::ListExtensions {
                session_id: "s1".to_string(),
            })
        );
        assert_eq!(
            parse("/plugins", "s1", BackendKind::Native),
            SlashInput::Command(ClientCommand::ListExtensions {
                session_id: "s1".to_string(),
            })
        );
        assert_eq!(
            parse("/skills", "s1", BackendKind::Native),
            SlashInput::Command(ClientCommand::ListExtensions {
                session_id: "s1".to_string(),
            })
        );
        assert_eq!(
            parse("/mcp restart docs", "s1", BackendKind::Native),
            SlashInput::Command(ClientCommand::RestartMcpServer {
                session_id: "s1".to_string(),
                server: "docs".to_string(),
            })
        );
        assert!(matches!(
            parse("/mcp restart", "s1", BackendKind::Native),
            SlashInput::Usage(_)
        ));
    }

    #[test]
    fn a_long_side_answer_can_be_scrolled() {
        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        let answer = (1..=40)
            .map(|n| format!("line{n:02} {}", "wide words ".repeat(12)))
            .collect::<Vec<_>>()
            .join("\n");
        for (seq, event) in [
            (
                0,
                ServerEvent::ReplayComplete {
                    session_id: "s1".to_string(),
                    last_seq: 0,
                },
            ),
            (
                1,
                ServerEvent::SideChatQuestion {
                    content: "why?".to_string(),
                    fresh: false,
                    thread_id: None,
                    quote: None,
                    target: None,
                },
            ),
            (
                2,
                ServerEvent::SideChatAnswer {
                    question_seq: 1,
                    content: format!("{answer}\nTHE_END"),
                    error: None,
                },
            ),
        ] {
            app.apply_event(EventEnvelope {
                session_id: "s1".to_string(),
                seq,
                event,
            });
        }
        let end = draw_app(&app, 80, 24);
        assert!(end.contains("THE_END"), "{end}");
        assert!(!end.contains("Q: why?"), "{end}");

        for _ in 0..40 {
            handle_terminal_event(&mut app, press(KeyCode::PageUp, KeyModifiers::NONE));
        }
        let start = draw_app(&app, 80, 24);
        assert!(start.contains("Q: why?"), "{start}");
        assert!(!start.contains("THE_END"), "{start}");

        for _ in 0..40 {
            handle_terminal_event(&mut app, press(KeyCode::PageDown, KeyModifiers::NONE));
        }
        let end = draw_app(&app, 80, 24);
        assert!(end.contains("THE_END"), "{end}");
    }

    #[test]
    fn messages_are_sent_as_prompts() {
        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        assert_eq!(
            type_and_enter(&mut app, "check @src/lib.rs"),
            UiAction::SendCommand(ClientCommand::SendPrompt {
                session_id: "s1".to_string(),
                content: "check @src/lib.rs".to_string(),
            })
        );
        // `/side` alone toggles the side panel without sending any command.
        assert!(!app.is_side_panel_open());
        assert_eq!(type_and_enter(&mut app, "/side"), UiAction::None);
        assert!(app.is_side_panel_open());
        assert_eq!(type_and_enter(&mut app, "/side"), UiAction::None);
        assert!(!app.is_side_panel_open());

        // `/mcp restart` without a name keeps input and shows usage.
        assert_eq!(type_and_enter(&mut app, "/mcp restart"), UiAction::None);
        assert_eq!(app.input(), "/mcp restart");
        let rendered = draw_app(&app, 80, 24);
        assert!(
            rendered.contains("usage: /mcp restart <name>"),
            "{rendered}"
        );
    }

    #[test]
    fn unknown_slash_text_is_sent_as_a_message() {
        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        assert_eq!(
            type_and_enter(&mut app, "/unknown arg"),
            UiAction::SendCommand(ClientCommand::SendPrompt {
                session_id: "s1".to_string(),
                content: "/unknown arg".to_string(),
            })
        );
    }

    #[test]
    fn compact_is_passed_to_external_agents() {
        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        // Default backend is Claude (external).
        assert_eq!(
            type_and_enter(&mut app, "/compact"),
            UiAction::SendCommand(ClientCommand::SendPrompt {
                session_id: "s1".to_string(),
                content: "/compact".to_string(),
            })
        );

        // Switching to Native turns /compact into CompactSession.
        app.apply_event(EventEnvelope {
            session_id: "s1".to_string(),
            seq: 1,
            event: ServerEvent::SessionUpdated {
                account: None,
                session_id: "s1".to_string(),
                autonomy_mode: AutonomyMode::Supervised,
                active_backend: BackendKind::Native,
                model: None,
                acp_agent: None,
                reasoning_effort: None,
            },
        });
        assert_eq!(
            type_and_enter(&mut app, "/compact"),
            UiAction::SendCommand(ClientCommand::CompactSession {
                session_id: "s1".to_string(),
            })
        );
    }

    #[test]
    fn missing_argument_keeps_the_input() {
        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        assert_eq!(type_and_enter(&mut app, "/pin"), UiAction::None);
        assert_eq!(app.input(), "/pin");
        let rendered = draw_app(&app, 80, 24);
        assert!(rendered.contains("usage: /pin <path>"), "{rendered}");

        app.take_input();
        assert_eq!(
            type_and_enter(&mut app, "/remember --global"),
            UiAction::None
        );
        assert_eq!(app.input(), "/remember --global");
    }

    #[test]
    fn memory_approval_shows_the_full_text() {
        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        let words: Vec<String> = (1..=30).map(|i| format!("token{i:02}xy")).collect();
        let detail = words.join(" ");
        assert_eq!(detail.chars().count(), 299);

        app.apply_event(EventEnvelope {
            session_id: "s1".to_string(),
            seq: 1,
            event: ServerEvent::PermissionRequested {
                request_id: "req-mem-1".to_string(),
                session_id: "s1".to_string(),
                tool_name: "save_memory".to_string(),
                summary: "Save global memory".to_string(),
                detail: detail.clone(),
                details: None,
            },
        });

        // Before the card is rendered, Ctrl+Y and Ctrl+A must do nothing.
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Char('y'), KeyModifiers::CONTROL)),
            UiAction::None
        );

        let rendered = draw_app(&app, 80, 24);
        let unwrapped: String = rendered
            .lines()
            .map(|l| l.trim_matches(|c| c == '│' || c == ' '))
            .collect();
        for word in &words {
            assert!(
                unwrapped.contains(word.as_str()),
                "word {word} missing from 80x24 approval card:\n{rendered}"
            );
        }
        assert!(rendered.contains("[Ctrl+Y] Allow once"), "{rendered}");
        assert!(!rendered.contains("[Ctrl+A]"), "{rendered}");

        // `Ctrl+A` must do nothing for save_memory even when fully shown.
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Char('a'), KeyModifiers::CONTROL)),
            UiAction::None
        );

        // `Ctrl+Y` emits ApprovePermission { scope: Once }.
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Char('y'), KeyModifiers::CONTROL)),
            UiAction::SendCommand(ClientCommand::ApprovePermission {
                request_id: "req-mem-1".to_string(),
                scope: PermissionScope::Once,
            })
        );
    }

    #[test]
    fn memory_approval_is_blocked_while_text_is_hidden() {
        let words: Vec<String> = (1..=30).map(|i| format!("token{i:02}xy")).collect();
        let detail = words.join(" ");

        for (width, height) in [(40, 12), (80, 8), (35, 16), (25, 16), (30, 10), (20, 6)] {
            let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
            app.apply_event(EventEnvelope {
                session_id: "s1".to_string(),
                seq: 1,
                event: ServerEvent::PermissionRequested {
                    request_id: "req-mem-small".to_string(),
                    session_id: "s1".to_string(),
                    tool_name: "save_memory".to_string(),
                    summary: "Save global memory".to_string(),
                    detail: detail.clone(),
                    details: None,
                },
            });

            let rendered = draw_app(&app, width, height);
            if width < MIN_TERMINAL_WIDTH || height < MIN_TERMINAL_HEIGHT {
                assert!(
                    rendered.contains("Deny"),
                    "expected Deny hint in small fallback at {width}x{height}:\n{rendered}"
                );
            } else {
                assert!(
                    (rendered.contains("Ctrl+E") || rendered.contains("^E"))
                        && rendered.contains("Deny"),
                    "expected inspect + Deny hints at {width}x{height}:\n{rendered}"
                );
            }
            assert_eq!(
                handle_terminal_event(&mut app, press(KeyCode::Char('y'), KeyModifiers::CONTROL)),
                UiAction::None,
                "Ctrl+Y must do nothing at {width}x{height}"
            );
            assert_eq!(
                handle_terminal_event(&mut app, press(KeyCode::Char('a'), KeyModifiers::CONTROL)),
                UiAction::None,
                "Ctrl+A must do nothing at {width}x{height}"
            );
            assert_eq!(
                handle_terminal_event(&mut app, press(KeyCode::Char('x'), KeyModifiers::CONTROL)),
                UiAction::SendCommand(ClientCommand::DenyPermission {
                    request_id: "req-mem-small".to_string(),
                    reason: Some("denied in TUI".to_string()),
                }),
                "Ctrl+X must always deny at {width}x{height}"
            );
        }

        // Shrinking the terminal after a full render must block approval again.
        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        app.apply_event(EventEnvelope {
            session_id: "s1".to_string(),
            seq: 1,
            event: ServerEvent::PermissionRequested {
                request_id: "req-mem-resize".to_string(),
                session_id: "s1".to_string(),
                tool_name: "save_memory".to_string(),
                summary: "Save global memory".to_string(),
                detail,
                details: None,
            },
        });
        let _ = draw_app(&app, 80, 24);
        assert!(app.can_approve_pending());
        let _ = draw_app(&app, 40, 12);
        assert!(!app.can_approve_pending());
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Char('y'), KeyModifiers::CONTROL)),
            UiAction::None
        );
    }

    #[test]
    fn permission_review_long_multiline_mcp_resize_and_skill_scope() {
        // 1. Long 300-char shell command + 25-line multiline edit clips inline, blocks Ctrl+Y/Ctrl+A,
        //    opens scrollable PermissionReview via Ctrl+E, unlocks at bottom, re-locks on Esc/Resize.
        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        let multiline_new = (1..=25)
            .map(|i| format!("let line_{i:02} = \"value_{i:02}\";"))
            .collect::<Vec<_>>()
            .join("\n");
        let detail = serde_json::json!({
            "file_path": "src/main.rs",
            "old_str": "fn main() {}",
            "new_str": multiline_new,
        })
        .to_string();
        app.apply_event(EventEnvelope {
            session_id: "s1".to_string(),
            seq: 1,
            event: ServerEvent::PermissionRequested {
                request_id: "req-edit".to_string(),
                session_id: "s1".to_string(),
                tool_name: "edit_file".to_string(),
                summary: "Edit src/main.rs".to_string(),
                detail,
                details: None,
            },
        });

        let inline = draw_app(&app, 80, 24);
        assert!(inline.contains("Ctrl+E"), "{inline}");
        assert!(!app.can_approve_pending());
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Char('y'), KeyModifiers::CONTROL)),
            UiAction::None
        );
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Char('a'), KeyModifiers::CONTROL)),
            UiAction::None
        );

        // Open PermissionReview modal via Ctrl+E.
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Char('e'), KeyModifiers::CONTROL)),
            UiAction::None
        );
        assert!(matches!(
            app.active_modal(),
            ActiveModal::PermissionReview { scroll: 0 }
        ));
        let top = draw_app(&app, 80, 24);
        assert!(top.contains("let line_01"), "{top}");
        assert!(
            !app.can_approve_pending(),
            "must stay blocked before scrolling to end"
        );

        // Scroll to the end with End key, then render: unlocks Once and Session.
        handle_terminal_event(&mut app, press(KeyCode::End, KeyModifiers::NONE));
        let bottom = draw_app(&app, 80, 24);
        assert!(bottom.contains("let line_25"), "{bottom}");
        assert!(app.can_approve_pending());
        assert!(app.can_approve_session());
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Char('a'), KeyModifiers::CONTROL)),
            UiAction::SendCommand(ClientCommand::ApprovePermission {
                request_id: "req-edit".to_string(),
                scope: PermissionScope::Session,
            })
        );

        // Event::Resize immediately re-locks approval while Ctrl+X still denies.
        handle_terminal_event(&mut app, Event::Resize(45, 12));
        assert!(!app.can_approve_pending());
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Char('y'), KeyModifiers::CONTROL)),
            UiAction::None
        );
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Char('x'), KeyModifiers::CONTROL)),
            UiAction::SendCommand(ClientCommand::DenyPermission {
                request_id: "req-edit".to_string(),
                reason: Some("denied in TUI".to_string()),
            })
        );

        // Esc closes modal back to clipped inline card, keeping approval blocked.
        handle_terminal_event(&mut app, press(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(app.active_modal(), &ActiveModal::None);
        let _ = draw_app(&app, 80, 24);
        assert!(!app.can_approve_pending());

        // 2. MCP project server request: badge appears before tool name, long args block inline.
        let mut mcp_app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        let long_mcp_args = serde_json::json!({
            "query": "x".repeat(420),
            "path": "/outside/secret.txt"
        })
        .to_string();
        mcp_app.apply_event(EventEnvelope {
            session_id: "s1".to_string(),
            seq: 1,
            event: ServerEvent::PermissionRequested {
                request_id: "req-mcp".to_string(),
                session_id: "s1".to_string(),
                tool_name: "mcp__project-docs__very_long_tool_name".to_string(),
                summary: "Run MCP tool".to_string(),
                detail: long_mcp_args,
                details: None,
            },
        });
        let mcp_inline = draw_app(&mcp_app, 80, 24);
        let badge_pos = mcp_inline
            .find("[server: project-docs, project server]")
            .expect("project server badge must be rendered");
        let tool_pos = mcp_inline
            .find("mcp__project-docs__very_long_tool_name")
            .expect("tool name must be rendered");
        assert!(badge_pos < tool_pos, "badge must appear before tool name");
        assert!(!mcp_app.can_approve_pending());

        // 3. `skill` tool never permits Ctrl+A even when fully visible.
        let mut skill_app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        skill_app.apply_event(EventEnvelope {
            session_id: "s1".to_string(),
            seq: 1,
            event: ServerEvent::PermissionRequested {
                request_id: "req-skill".to_string(),
                session_id: "s1".to_string(),
                tool_name: "skill".to_string(),
                summary: "Run deploy skill".to_string(),
                detail: "{\"name\":\"deploy\"}".to_string(),
                details: None,
            },
        });
        let _ = draw_app(&skill_app, 80, 24);
        assert!(skill_app.can_approve_pending());
        assert!(!skill_app.can_approve_session());
        assert_eq!(
            handle_terminal_event(
                &mut skill_app,
                press(KeyCode::Char('a'), KeyModifiers::CONTROL)
            ),
            UiAction::None
        );

        // 4. Narrow 40x12 terminal keeps Deny visible in both inline card and PermissionReview
        //    modal, and Ctrl+X denies even while another non-text modal (e.g. Help) is open.
        let narrow_inline = draw_app(&app, 40, 12);
        assert!(
            narrow_inline.contains("Deny"),
            "Deny must stay visible in clipped inline card at 40x12:\n{narrow_inline}"
        );
        handle_terminal_event(&mut app, press(KeyCode::Char('E'), KeyModifiers::CONTROL));
        let narrow_modal_top = draw_app(&app, 40, 12);
        assert!(
            narrow_modal_top.contains("Deny"),
            "Deny must stay visible in PermissionReview modal at 40x12:\n{narrow_modal_top}"
        );
        handle_terminal_event(&mut app, press(KeyCode::End, KeyModifiers::NONE));
        let narrow_modal_bottom = draw_app(&app, 40, 12);
        assert!(
            narrow_modal_bottom.contains("Deny"),
            "Deny must stay visible in PermissionReview modal footer after scrolling at 40x12:\n{narrow_modal_bottom}"
        );
        app.open_help_modal();
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Char('X'), KeyModifiers::CONTROL)),
            UiAction::SendCommand(ClientCommand::DenyPermission {
                request_id: "req-edit".to_string(),
                reason: Some("denied in TUI".to_string()),
            })
        );
    }

    #[test]
    fn settings_modal_opens_by_key_and_by_slash_command() {
        use crate::slash::{SlashInput, parse};

        for (text, tab) in [
            ("/settings", SettingsTab::Config),
            ("/profile", SettingsTab::Profile),
        ] {
            assert_eq!(
                parse(text, "s1", BackendKind::Native),
                SlashInput::OpenSettings(tab)
            );
            assert!(matches!(
                parse(&format!("{text} now"), "s1", BackendKind::Native),
                SlashInput::Usage(_)
            ));
        }

        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        assert_eq!(type_and_enter(&mut app, "/profile"), UiAction::None);
        assert_eq!(app.active_modal(), &ActiveModal::Settings);
        assert_eq!(
            app.take_commands(),
            vec![ClientCommand::GetProfileStats { days: 90 }]
        );
        let toggle = || press(KeyCode::Char(','), KeyModifiers::CONTROL);
        handle_terminal_event(&mut app, toggle());
        assert_eq!(app.active_modal(), &ActiveModal::None);
        handle_terminal_event(&mut app, toggle());
        assert_eq!(app.active_modal(), &ActiveModal::Settings);
        assert_eq!(app.take_commands(), vec![ClientCommand::GetSettings]);
        assert_eq!(app.take_input(), "");
    }

    #[test]
    fn settings_modal_takes_every_key_and_keeps_a_typed_secret_to_itself() {
        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        app.open_settings_modal(SettingsTab::Config);
        app.take_commands();
        for c in "asecretvalue".chars() {
            handle_terminal_event(&mut app, press(KeyCode::Char(c), KeyModifiers::NONE));
        }
        // A shortcut must not swap the modal below a half-typed key.
        handle_terminal_event(&mut app, press(KeyCode::Char('b'), KeyModifiers::CONTROL));
        assert_eq!(app.active_modal(), &ActiveModal::Settings);
        assert!(!draw_app(&app, 80, 24).contains("secret"));
        assert!(!format!("{app:?}").contains("secretvalue"));
        // The toggle first leaves the key entry, then the modal.
        let toggle = || press(KeyCode::Char(','), KeyModifiers::CONTROL);
        handle_terminal_event(&mut app, toggle());
        assert_eq!(app.active_modal(), &ActiveModal::Settings);
        handle_terminal_event(&mut app, toggle());
        assert_eq!(app.active_modal(), &ActiveModal::None);
        assert_eq!(app.take_input(), "");
        assert_eq!(app.take_commands(), Vec::new());
    }

    #[test]
    fn settings_reload_updates_the_modal_and_does_not_break_a_streaming_answer() {
        use zeal_protocol::SecretText;

        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        let event = |event| EventEnvelope {
            session_id: String::new(),
            seq: 0,
            event,
        };
        let delta = |text: &str| ServerEvent::TokenDelta {
            text: text.to_string(),
        };
        app.apply_event(event(delta("one ")));
        app.open_settings_modal(SettingsTab::Config);
        app.apply_event(event(ServerEvent::SettingsReloaded {
            raw_toml: SecretText::new("# from another client".to_string()),
            sha256: "hash".to_string(),
            provider_keys: Vec::new(),
            available_backends: Vec::new(),
            restart_required: Vec::new(),
            problem: None,
            sandbox_support: None,
            setup_status: None,
            has_prior_sessions: false,
            provider_health: Vec::new(),
        }));
        let screen = draw_app(&app, 80, 24);
        assert!(screen.contains("# from another client"), "{screen}");
        app.apply_event(event(ServerEvent::CommandRejected {
            reason: "the file changed in the meantime".to_string(),
        }));
        let screen = draw_app(&app, 80, 24);
        assert!(screen.contains("Refused: the file changed"), "{screen}");
        app.apply_event(event(delta("two")));
        app.close_modal();
        assert!(draw_app(&app, 80, 24).contains("one two"));
    }

    #[test]
    fn esc_dismisses_active_selector_menus_and_page_keys_navigate_long_session_list() {
        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s-000".to_string()));
        let sessions: Vec<_> = (0..105)
            .map(|i| zeal_protocol::SessionSummary {
                account: None,
                session_id: format!("s-{i:03}"),
                title: format!("session-{i:03}"),
                workspace_root: ".".to_string(),
                autonomy_mode: zeal_protocol::AutonomyMode::Supervised,
                active_backend: zeal_protocol::BackendKind::Claude,
                model: None,
                acp_agent: None,
                reasoning_effort: None,
                pinned: false,
                archived: false,
                last_message_at: 1,
                created_at: 1,
                activity: zeal_protocol::SessionActivity::default(),
            })
            .collect();
        app.apply_event(EventEnvelope {
            session_id: String::new(),
            seq: 0,
            event: ServerEvent::SessionList { sessions },
        });

        // PageDown / PageUp move through long session lists, and Esc dismisses cleanly.
        app.open_sessions_modal();
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::PageDown, KeyModifiers::NONE)),
            UiAction::None
        );
        assert_eq!(
            app.active_modal(),
            &ActiveModal::Sessions {
                selected: PAGE_SCROLL_LINES as usize
            }
        );
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::PageUp, KeyModifiers::NONE)),
            UiAction::None
        );
        assert_eq!(app.active_modal(), &ActiveModal::Sessions { selected: 0 });
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Esc, KeyModifiers::NONE)),
            UiAction::None
        );
        assert_eq!(app.active_modal(), &ActiveModal::None);

        // Esc dismisses ModelMode, Handoff, and Rewind modals without emitting CancelTurn.
        app.open_model_mode_modal();
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Esc, KeyModifiers::NONE)),
            UiAction::None
        );
        assert_eq!(app.active_modal(), &ActiveModal::None);

        app.open_handoff_modal();
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Esc, KeyModifiers::NONE)),
            UiAction::None
        );
        assert_eq!(app.active_modal(), &ActiveModal::None);

        app.open_rewind_modal();
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Esc, KeyModifiers::NONE)),
            UiAction::None
        );
        assert_eq!(app.active_modal(), &ActiveModal::None);
    }

    #[test]
    fn approval_selection_keys_cycle_and_resolve_only_selected_request() {
        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        for (seq, id, tool) in [
            (1, "req-1", "Bash"),
            (2, "req-2", "Write"),
            (3, "req-3", "save_memory"),
        ] {
            app.apply_event(EventEnvelope {
                session_id: "s1".to_string(),
                seq,
                event: ServerEvent::PermissionRequested {
                    request_id: id.to_string(),
                    session_id: "s1".to_string(),
                    tool_name: tool.to_string(),
                    summary: format!("Summary {id}"),
                    detail: format!("Detail {id}"),
                    details: None,
                },
            });
        }

        assert_eq!(
            app.pending_approval().map(|p| p.request_id.as_str()),
            Some("req-1")
        );

        // Tab cycles forward; BackTab cycles backward with wrap-around.
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Tab, KeyModifiers::NONE)),
            UiAction::None
        );
        assert_eq!(
            app.pending_approval().map(|p| p.request_id.as_str()),
            Some("req-2")
        );
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Tab, KeyModifiers::NONE)),
            UiAction::None
        );
        assert_eq!(
            app.pending_approval().map(|p| p.request_id.as_str()),
            Some("req-3")
        );
        // save_memory requires a full render before Ctrl+Y is accepted, and never accepts Ctrl+A.
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Char('y'), KeyModifiers::CONTROL)),
            UiAction::None
        );
        let _ = draw_app(&app, 80, 24);
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Char('a'), KeyModifiers::CONTROL)),
            UiAction::None
        );
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Char('y'), KeyModifiers::CONTROL)),
            UiAction::SendCommand(ClientCommand::ApprovePermission {
                request_id: "req-3".to_string(),
                scope: PermissionScope::Once,
            })
        );

        // Wrap forward to req-1, then backward to req-3 and req-2.
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Tab, KeyModifiers::NONE)),
            UiAction::None
        );
        assert_eq!(
            app.pending_approval().map(|p| p.request_id.as_str()),
            Some("req-1")
        );
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::BackTab, KeyModifiers::NONE)),
            UiAction::None
        );
        assert_eq!(
            app.pending_approval().map(|p| p.request_id.as_str()),
            Some("req-3")
        );
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::BackTab, KeyModifiers::NONE)),
            UiAction::None
        );
        assert_eq!(
            app.pending_approval().map(|p| p.request_id.as_str()),
            Some("req-2")
        );

        // Switching reset review state; render req-2 before Ctrl+Y / Ctrl+A.
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Char('y'), KeyModifiers::CONTROL)),
            UiAction::None
        );
        let _ = draw_app(&app, 80, 24);
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Char('y'), KeyModifiers::CONTROL)),
            UiAction::SendCommand(ClientCommand::ApprovePermission {
                request_id: "req-2".to_string(),
                scope: PermissionScope::Once,
            })
        );
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Char('a'), KeyModifiers::CONTROL)),
            UiAction::SendCommand(ClientCommand::ApprovePermission {
                request_id: "req-2".to_string(),
                scope: PermissionScope::Session,
            })
        );
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Char('x'), KeyModifiers::CONTROL)),
            UiAction::SendCommand(ClientCommand::DenyPermission {
                request_id: "req-2".to_string(),
                reason: Some("denied in TUI".to_string()),
            })
        );
    }

    #[tokio::test]
    async fn reconnect_to_daemon_restores_multiple_outstanding_approvals_and_resolves_out_of_order()
    {
        use std::future::Future;
        use std::pin::Pin;
        use std::sync::Mutex;
        use tempfile::TempDir;
        use tokio::time::timeout;
        use tokio_util::sync::CancellationToken;
        use uuid::Uuid;
        use zeal_agents::{
            AgentBackend, AgentError, BackendEvent, BackendPermissionQuery, BackendPermissionReply,
            BackendTurnRequest, ChildPidCallback, PermissionCallback,
        };
        use zeal_core::{BackendRegistry, CoreEngine, EventStore, ZealConfig, ZealPaths};
        use zeal_daemon::DaemonServer;
        use zeal_protocol::ClientKind;

        struct OverlappingPermissionBackend {
            replies: Arc<Mutex<Vec<(String, BackendPermissionReply)>>>,
        }

        impl AgentBackend for OverlappingPermissionBackend {
            fn kind(&self) -> BackendKind {
                BackendKind::Echo
            }

            fn run_turn<'a>(
                &'a self,
                _req: BackendTurnRequest,
                event_tx: mpsc::Sender<BackendEvent>,
                on_permission: PermissionCallback,
                _on_spawn: Option<ChildPidCallback>,
                _cancel: CancellationToken,
            ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>> {
                Box::pin(async move {
                    let q1 = on_permission(BackendPermissionQuery {
                        request_id: "req-live-1".to_string(),
                        tool_name: "Bash".to_string(),
                        input: serde_json::json!({ "command": "echo first" }),
                    });
                    let q2 = on_permission(BackendPermissionQuery {
                        request_id: "req-live-2".to_string(),
                        tool_name: "Write".to_string(),
                        input: serde_json::json!({ "path": "notes.txt", "content": "hi" }),
                    });
                    let (r1, r2) = tokio::join!(q1, q2);
                    {
                        let mut guard = self.replies.lock().expect("lock replies");
                        guard.push(("req-live-1".to_string(), r1));
                        guard.push(("req-live-2".to_string(), r2));
                    }
                    let _ = event_tx.send(BackendEvent::TurnCompleted).await;
                    Ok(())
                })
            }
        }

        async fn recv_event(client: &mut DaemonClient) -> EventEnvelope {
            timeout(Duration::from_secs(5), client.recv_event())
                .await
                .expect("timed out waiting for daemon event")
                .expect("daemon recv_event error")
                .expect("unexpected daemon EOF")
        }

        let dir = TempDir::new().expect("tempdir");
        let endpoint = if cfg!(windows) {
            format!(r"\\.\pipe\zeal-tui-test-{}", Uuid::new_v4())
        } else {
            dir.path()
                .join("daemon.sock")
                .to_string_lossy()
                .into_owned()
        };
        let paths = ZealPaths::from_dirs(
            dir.path().join("config"),
            dir.path().join("state"),
            endpoint,
        );
        paths.ensure_dirs().expect("ensure dirs");

        let replies = Arc::new(Mutex::new(Vec::new()));
        let mut backends = BackendRegistry::new();
        backends.register(Arc::new(OverlappingPermissionBackend {
            replies: Arc::clone(&replies),
        }));
        let store = EventStore::open(&paths.db_file).expect("open event store");
        let engine = Arc::new(CoreEngine::with_backends(
            store,
            ZealConfig::default(),
            paths.state_dir.clone(),
            backends,
            BackendKind::Echo,
        ));
        let server = DaemonServer::bind(paths.clone(), Arc::clone(&engine)).expect("bind server");
        let shutdown = CancellationToken::new();
        let server_task = tokio::spawn(server.serve(shutdown.clone()));

        // Client 1 creates the session and triggers two overlapping permission requests.
        let mut client1 = DaemonClient::connect(&paths, ClientKind::Tui)
            .await
            .expect("connect client1");
        client1
            .send_command(ClientCommand::CreateSession {
                account: None,
                workspace_root: dir.path().to_string_lossy().into_owned(),
                title: Some("Overlapping approvals".to_string()),
                backend: Some(BackendKind::Echo),
                model: None,
                autonomy_mode: Some(AutonomyMode::Supervised),
                acp_agent: None,
                reasoning_effort: None,
            })
            .await
            .expect("create session");

        let created = recv_event(&mut client1).await;
        let session_id = match created.event {
            ServerEvent::SessionCreated { session_id, .. } => session_id,
            other => panic!("expected SessionCreated, got {other:?}"),
        };
        client1
            .send_command(ClientCommand::SubscribeSession {
                session_id: session_id.clone(),
                last_seen_seq: 0,
            })
            .await
            .expect("subscribe client1");

        let mut app1 = TuiApp::new(ConnectionMode::Daemon, Some(session_id.clone()));
        loop {
            let env = recv_event(&mut client1).await;
            let done = matches!(env.event, ServerEvent::ReplayComplete { .. });
            app1.apply_event(env);
            if done {
                break;
            }
        }

        client1
            .send_command(ClientCommand::SendPrompt {
                session_id: session_id.clone(),
                content: "run two gated tools".to_string(),
            })
            .await
            .expect("send prompt");

        while app1.pending_approval_count() < 2 {
            let env = recv_event(&mut client1).await;
            app1.apply_event(env);
        }
        assert_eq!(app1.pending_approval_count(), 2);

        // Disconnect Client 1 while both permissions are still pending.
        drop(client1);

        // Client 2 reconnects and replays the session into a fresh TuiApp.
        let mut client2 = DaemonClient::connect(&paths, ClientKind::Tui)
            .await
            .expect("connect client2");
        client2
            .send_command(ClientCommand::SubscribeSession {
                session_id: session_id.clone(),
                last_seen_seq: 0,
            })
            .await
            .expect("subscribe client2");

        let mut app2 = TuiApp::new(ConnectionMode::Daemon, Some(session_id.clone()));
        loop {
            let env = recv_event(&mut client2).await;
            let done = matches!(env.event, ServerEvent::ReplayComplete { .. });
            app2.apply_event(env);
            if done {
                break;
            }
        }

        assert_eq!(app2.pending_approval_count(), 2);
        let first_pending = app2.pending_approval().expect("first pending approval");
        let first_id = first_pending.request_id.clone();
        let first_is_bash = first_pending.tool_name == "Bash";
        let second_id = app2.pending_approvals()[1].request_id.clone();
        assert_ne!(first_id, second_id);

        // Cycle to the second request via Tab and deny it with 'n'.
        assert_eq!(
            handle_terminal_event(&mut app2, press(KeyCode::Tab, KeyModifiers::NONE)),
            UiAction::None
        );
        assert_eq!(
            app2.pending_approval().map(|p| p.request_id.as_str()),
            Some(second_id.as_str())
        );
        match handle_terminal_event(&mut app2, press(KeyCode::Char('x'), KeyModifiers::CONTROL)) {
            UiAction::SendCommand(cmd) => {
                client2.send_command(cmd).await.expect("send deny");
            }
            other => panic!("expected DenyPermission command, got {other:?}"),
        }

        while app2.pending_approval_count() > 1 {
            let env = recv_event(&mut client2).await;
            app2.apply_event(env);
        }
        assert_eq!(
            app2.pending_approval().map(|p| p.request_id.as_str()),
            Some(first_id.as_str())
        );

        // Render so the full request is visible, then approve with Ctrl+Y.
        let _ = draw_app(&app2, 80, 24);
        match handle_terminal_event(&mut app2, press(KeyCode::Char('y'), KeyModifiers::CONTROL)) {
            UiAction::SendCommand(cmd) => {
                client2.send_command(cmd).await.expect("send approve");
            }
            other => panic!("expected ApprovePermission command, got {other:?}"),
        }

        loop {
            let env = recv_event(&mut client2).await;
            let is_idle = matches!(
                &env.event,
                ServerEvent::AgentStateChanged { state } if state == "idle"
            );
            app2.apply_event(env);
            if is_idle {
                break;
            }
        }
        assert_eq!(app2.pending_approval_count(), 0);

        let recorded = replies.lock().expect("lock replies").clone();
        assert_eq!(recorded.len(), 2);
        // Check by tool arrival order: the selected-second request was denied, the first allowed.
        let (first_reply, second_reply) = if first_is_bash {
            (&recorded[0].1, &recorded[1].1)
        } else {
            (&recorded[1].1, &recorded[0].1)
        };
        assert!(
            matches!(first_reply, BackendPermissionReply::Allow { .. }),
            "expected first request to be allowed, got {first_reply:?}"
        );
        assert!(
            matches!(second_reply, BackendPermissionReply::Deny { .. }),
            "expected second request to be denied, got {second_reply:?}"
        );

        drop(client2);
        shutdown.cancel();
        let _ = server_task.await;
    }

    #[test]
    fn help_command_and_f1_toggle_overlay_without_hijacking_q_or_question_mark() {
        use crate::slash::{SlashInput, parse};

        assert_eq!(
            parse("/help", "s1", BackendKind::Native),
            SlashInput::OpenHelp
        );
        assert!(matches!(
            parse("/help extra", "s1", BackendKind::Native),
            SlashInput::Usage(_)
        ));

        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));

        // Typing `q` and `?` in the composer must insert characters normally.
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Char('q'), KeyModifiers::NONE)),
            UiAction::None
        );
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Char('?'), KeyModifiers::NONE)),
            UiAction::None
        );
        assert_eq!(app.input(), "q?");
        assert_eq!(app.active_modal(), &ActiveModal::None);
        app.take_input();

        // `/help` opens the dedicated help overlay and clears the composer.
        assert_eq!(type_and_enter(&mut app, "/help"), UiAction::None);
        assert_eq!(app.active_modal(), &ActiveModal::Help { scroll: 0 });
        assert_eq!(app.input(), "");

        // Render at 40x10 so help_max_scroll is populated, then scroll and close with Esc.
        let _ = draw_app(&app, 40, 10);
        handle_terminal_event(&mut app, press(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(app.active_modal(), &ActiveModal::Help { scroll: 1 });
        handle_terminal_event(&mut app, press(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(app.active_modal(), &ActiveModal::None);

        // `F1` toggles help open and closed, and `q` closes the read-only help overlay.
        handle_terminal_event(&mut app, press(KeyCode::F(1), KeyModifiers::NONE));
        assert_eq!(app.active_modal(), &ActiveModal::Help { scroll: 0 });
        handle_terminal_event(&mut app, press(KeyCode::F(1), KeyModifiers::NONE));
        assert_eq!(app.active_modal(), &ActiveModal::None);
        handle_terminal_event(&mut app, press(KeyCode::F(1), KeyModifiers::NONE));
        assert_eq!(app.active_modal(), &ActiveModal::Help { scroll: 0 });
        handle_terminal_event(&mut app, press(KeyCode::Char('q'), KeyModifiers::NONE));
        assert_eq!(app.active_modal(), &ActiveModal::None);

        // Composer still accepts `q` and `?` after closing help.
        handle_terminal_event(&mut app, press(KeyCode::Char('q'), KeyModifiers::NONE));
        handle_terminal_event(&mut app, press(KeyCode::Char('?'), KeyModifiers::NONE));
        assert_eq!(app.input(), "q?");

        // Settings key entry also accepts `q` and `?` without hijacking.
        app.open_settings_modal(SettingsTab::Config);
        app.take_commands();
        handle_terminal_event(&mut app, press(KeyCode::Char('a'), KeyModifiers::NONE));
        handle_terminal_event(&mut app, press(KeyCode::Char('q'), KeyModifiers::NONE));
        handle_terminal_event(&mut app, press(KeyCode::Char('?'), KeyModifiers::NONE));
        handle_terminal_event(&mut app, press(KeyCode::Enter, KeyModifiers::NONE));
        let commands = app.take_commands();
        assert!(
            matches!(
                commands.first(),
                Some(ClientCommand::SetProviderApiKey { api_key, .. }) if api_key.expose() == "q?"
            ),
            "expected q? in settings key entry, got {commands:?}"
        );
    }

    #[test]
    fn no_focus_traps_and_ctrl_c_detaches_across_all_modal_states() {
        use zeal_protocol::{
            CheckpointKind, CheckpointSummary, ProjectConfigFile, WorkspaceTrustState,
        };

        let setup_app = || {
            let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
            app.apply_event(EventEnvelope {
                session_id: "s1".to_string(),
                seq: 1,
                event: ServerEvent::ReplayComplete {
                    session_id: "s1".to_string(),
                    last_seq: 1,
                },
            });
            app.apply_event(EventEnvelope {
                session_id: "s1".to_string(),
                seq: 2,
                event: ServerEvent::CheckpointList {
                    session_id: "s1".to_string(),
                    checkpoints: vec![CheckpointSummary {
                        checkpoint_id: "cp-1".to_string(),
                        kind: CheckpointKind::Turn,
                        summary: "initial".to_string(),
                        created_at: 0,
                        skipped_files: 0,
                    }],
                },
            });
            app.take_commands();
            app
        };

        type ModalSetup = (&'static str, fn(&mut TuiApp));
        let modal_setups: [ModalSetup; 12] = [
            ("none", |_| {}),
            ("help", |app| app.open_help_modal()),
            ("sessions", |app| app.open_sessions_modal()),
            ("model_mode", |app| app.open_model_mode_modal()),
            ("handoff", |app| app.open_handoff_modal()),
            ("rewind", |app| {
                app.open_rewind_modal();
                app.apply_event(EventEnvelope {
                    session_id: "s1".to_string(),
                    seq: 3,
                    event: ServerEvent::CheckpointList {
                        session_id: "s1".to_string(),
                        checkpoints: vec![CheckpointSummary {
                            checkpoint_id: "cp-1".to_string(),
                            kind: CheckpointKind::Turn,
                            summary: "step".to_string(),
                            created_at: 0,
                            skipped_files: 0,
                        }],
                    },
                });
            }),
            ("rewind_confirm", |app| {
                app.open_rewind_modal();
                app.apply_event(EventEnvelope {
                    session_id: "s1".to_string(),
                    seq: 3,
                    event: ServerEvent::CheckpointList {
                        session_id: "s1".to_string(),
                        checkpoints: vec![CheckpointSummary {
                            checkpoint_id: "cp-1".to_string(),
                            kind: CheckpointKind::Turn,
                            summary: "step".to_string(),
                            created_at: 0,
                            skipped_files: 0,
                        }],
                    },
                });
                let _ = app.accept_rewind();
            }),
            ("trust", |app| {
                app.request_trust_review();
                app.apply_event(EventEnvelope {
                    session_id: String::new(),
                    seq: 0,
                    event: ServerEvent::WorkspaceTrustStatus {
                        workspace_root: "/repo".to_string(),
                        state: WorkspaceTrustState::Untrusted,
                        bundle_sha256: Some("ab".repeat(32)),
                        files: vec![ProjectConfigFile {
                            path: ".zeal/hooks.toml".to_string(),
                            content: "hook = true\n".to_string(),
                        }],
                        notices: Vec::new(),
                    },
                });
            }),
            ("diff_review", |app| app.open_diff_review_modal()),
            ("queue", |app| app.open_queue_modal()),
            ("settings", |app| {
                app.open_settings_modal(SettingsTab::Config)
            }),
            ("settings_key_entry", |app| {
                app.open_settings_modal(SettingsTab::Config);
                handle_terminal_event(app, press(KeyCode::Char('a'), KeyModifiers::NONE));
            }),
        ];

        for (name, open) in modal_setups {
            let mut app = setup_app();
            open(&mut app);

            // Resize event never traps focus or breaks state.
            assert_eq!(
                handle_terminal_event(&mut app, Event::Resize(40, 10)),
                UiAction::None,
                "resize failed in {name}"
            );
            assert_eq!(
                handle_terminal_event(&mut app, Event::Resize(20, 5)),
                UiAction::None,
                "tiny resize failed in {name}"
            );
            assert_eq!(
                handle_terminal_event(&mut app, Event::Resize(120, 30)),
                UiAction::None,
                "large resize failed in {name}"
            );

            // Ctrl+C always detaches cleanly in every modal state.
            assert_eq!(
                handle_terminal_event(&mut app, press(KeyCode::Char('c'), KeyModifiers::CONTROL)),
                UiAction::Quit,
                "Ctrl+C must detach in modal state `{name}`"
            );

            // Repeated Esc (at most 2 presses) always returns focus to the composer.
            for _ in 0..2 {
                if app.active_modal() != &ActiveModal::None {
                    handle_terminal_event(&mut app, press(KeyCode::Esc, KeyModifiers::NONE));
                }
            }
            assert_eq!(
                app.active_modal(),
                &ActiveModal::None,
                "focus trap detected in modal state `{name}`"
            );

            // Typing into composer works immediately after exiting the modal.
            handle_terminal_event(&mut app, press(KeyCode::Char('x'), KeyModifiers::NONE));
            assert_eq!(app.input(), "x", "composer unreachable after `{name}`");
        }
    }

    #[test]
    fn paste_inserts_editable_multiline_draft_without_submitting() {
        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        assert_eq!(
            handle_terminal_event(&mut app, Event::Paste("line1\r\nline2".to_string())),
            UiAction::None
        );
        assert_eq!(app.input(), "line1\nline2");

        // Edit pasted content with cursor keys, backspace, and typing before submitting.
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Left, KeyModifiers::NONE)),
            UiAction::None
        );
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Backspace, KeyModifiers::NONE)),
            UiAction::None
        );
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Char('X'), KeyModifiers::NONE)),
            UiAction::None
        );
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::End, KeyModifiers::NONE)),
            UiAction::None
        );
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Char('!'), KeyModifiers::NONE)),
            UiAction::None
        );
        assert_eq!(
            handle_terminal_event(&mut app, Event::Resize(30, 12)),
            UiAction::None
        );
        assert_eq!(app.input(), "line1\nlinX2!");

        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Enter, KeyModifiers::NONE)),
            UiAction::SendCommand(ClientCommand::SendPrompt {
                session_id: "s1".to_string(),
                content: "line1\nlinX2!".to_string(),
            })
        );
        assert_eq!(app.input(), "");
        assert_eq!(app.input_cursor(), 0);
    }

    #[test]
    fn paste_is_ignored_while_modal_is_open() {
        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        app.open_settings_modal(SettingsTab::Config);
        assert_eq!(
            handle_terminal_event(&mut app, Event::Paste("secret".to_string())),
            UiAction::None
        );
        assert_eq!(app.input(), "");
    }

    #[test]
    fn backend_slash_command_switches_and_persists_default() {
        use zeal_protocol::SecretText;

        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        app.apply_event(EventEnvelope {
            session_id: String::new(),
            seq: 0,
            event: ServerEvent::SettingsSnapshot {
                raw_toml: SecretText::new(String::new()),
                sha256: "sha-0".to_string(),
                provider_keys: Vec::new(),
                available_backends: Vec::new(),
                restart_required: Vec::new(),
                problem: None,
                sandbox_support: None,
                setup_status: None,
                has_prior_sessions: false,
                provider_health: Vec::new(),
            },
        });

        assert_eq!(
            type_and_enter(&mut app, "/backend codex --default"),
            UiAction::SendCommand(ClientCommand::SetSessionBackend {
                session_id: "s1".to_string(),
                backend: BackendKind::Codex,
                model: None,
                acp_agent: None,
                reasoning_effort: None,
            })
        );
        let outbox = app.take_commands();
        assert_eq!(outbox.len(), 1);
        assert!(matches!(
            &outbox[0],
            ClientCommand::UpdateSettings { raw_toml, expected_sha256 }
                if raw_toml.expose().contains("default_backend = \"codex\"")
                    && expected_sha256.as_deref() == Some("sha-0")
        ));

        // `/backend` alone opens the backend selector modal.
        assert_eq!(type_and_enter(&mut app, "/backend"), UiAction::None);
        assert!(matches!(app.active_modal(), ActiveModal::ModelMode { .. }));
        app.dismiss_model_mode_modal();

        // Naming the active backend keeps its custom model, with or without `--default`.
        app.apply_event(EventEnvelope {
            session_id: "s1".to_string(),
            seq: 1,
            event: ServerEvent::SessionUpdated {
                account: None,
                session_id: "s1".to_string(),
                autonomy_mode: AutonomyMode::Supervised,
                active_backend: BackendKind::Codex,
                model: Some("my-custom-codex".to_string()),
                acp_agent: None,
                reasoning_effort: None,
            },
        });
        for line in ["/backend codex", "/backend codex --default"] {
            assert_eq!(
                type_and_enter(&mut app, line),
                UiAction::SendCommand(ClientCommand::SetSessionBackend {
                    session_id: "s1".to_string(),
                    backend: BackendKind::Codex,
                    model: Some("my-custom-codex".to_string()),
                    acp_agent: None,
                    reasoning_effort: None,
                }),
                "{line}"
            );
        }
        app.take_commands();

        // Unknown backend shows usage and keeps input.
        assert_eq!(type_and_enter(&mut app, "/backend nope"), UiAction::None);
        assert_eq!(app.input(), "/backend nope");
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum OpCall {
        EnableRaw,
        EnterScreen,
        RestoreScreen,
        DisableRaw,
    }

    struct FakeOps {
        log: Arc<std::sync::Mutex<Vec<OpCall>>>,
        fail_enter: bool,
    }

    impl FakeOps {
        fn new(fail_enter: bool) -> (Self, Arc<std::sync::Mutex<Vec<OpCall>>>) {
            let log = Arc::new(std::sync::Mutex::new(Vec::new()));
            (
                Self {
                    log: Arc::clone(&log),
                    fail_enter,
                },
                log,
            )
        }
    }

    impl TerminalOps for FakeOps {
        fn enable_raw_mode(&self) -> io::Result<()> {
            self.log.lock().expect("log").push(OpCall::EnableRaw);
            Ok(())
        }

        fn enter_screen(&self) -> io::Result<()> {
            self.log.lock().expect("log").push(OpCall::EnterScreen);
            if self.fail_enter {
                Err(io::Error::other("enter screen failed"))
            } else {
                Ok(())
            }
        }

        fn restore_screen(&self) -> io::Result<()> {
            self.log.lock().expect("log").push(OpCall::RestoreScreen);
            Ok(())
        }

        fn disable_raw_mode(&self) -> io::Result<()> {
            self.log.lock().expect("log").push(OpCall::DisableRaw);
            Ok(())
        }
    }

    struct FakeTransport {
        fail_send: bool,
        panic_on_recv: bool,
        events: mpsc::UnboundedReceiver<Option<EventEnvelope>>,
    }

    impl TuiTransport for FakeTransport {
        fn mode(&self) -> ConnectionMode {
            ConnectionMode::InProcess
        }

        async fn send_command(&self, _cmd: ClientCommand) -> Result<(), TuiError> {
            if self.fail_send {
                Err(TuiError::Io(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "transport send failed",
                )))
            } else {
                Ok(())
            }
        }

        async fn recv_event(&mut self) -> Result<Option<EventEnvelope>, TuiError> {
            if self.panic_on_recv {
                panic!("simulated TUI panic");
            }
            match self.events.recv().await {
                Some(ev) => Ok(ev),
                None => Ok(None),
            }
        }
    }

    fn default_launch_opts() -> TuiLaunchOptions {
        TuiLaunchOptions {
            account: None,
            session_id: Some("s1".to_string()),
            workspace_root: ".".to_string(),
            backend: None,
            model: None,
            acp_agent: None,
            autonomy_mode: None,
            explicit_backend: false,
            reconnect: None,
        }
    }

    #[tokio::test]
    async fn terminal_restores_on_normal_quit() {
        let (ops, log) = FakeOps::new(false);
        let backend = ratatui::backend::TestBackend::new(80, 24);
        let (_ev_tx, ev_rx) = mpsc::unbounded_channel();
        let mut transport = FakeTransport {
            fail_send: false,
            panic_on_recv: false,
            events: ev_rx,
        };
        let result = run_tui_with(ops, backend, &mut transport, default_launch_opts(), || {
            let (tx, rx) = mpsc::unbounded_channel();
            let _ = tx.send(press(KeyCode::Char('c'), KeyModifiers::CONTROL));
            (None, rx)
        })
        .await;
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(
            *log.lock().expect("log"),
            vec![
                OpCall::EnableRaw,
                OpCall::EnterScreen,
                OpCall::RestoreScreen,
                OpCall::DisableRaw,
            ]
        );
    }

    #[tokio::test]
    async fn terminal_restores_on_init_failure() {
        let (ops, log) = FakeOps::new(true);
        let backend = ratatui::backend::TestBackend::new(80, 24);
        let (_ev_tx, ev_rx) = mpsc::unbounded_channel();
        let mut transport = FakeTransport {
            fail_send: false,
            panic_on_recv: false,
            events: ev_rx,
        };
        let result = run_tui_with(ops, backend, &mut transport, default_launch_opts(), || {
            let (_tx, rx) = mpsc::unbounded_channel();
            (None, rx)
        })
        .await;
        assert!(result.is_err());
        assert_eq!(
            *log.lock().expect("log"),
            vec![
                OpCall::EnableRaw,
                OpCall::EnterScreen,
                OpCall::RestoreScreen,
                OpCall::DisableRaw,
            ]
        );

        // Also verify restoration when initial command send fails after enter succeeds.
        let (ops2, log2) = FakeOps::new(false);
        let backend2 = ratatui::backend::TestBackend::new(80, 24);
        let (_ev_tx2, ev_rx2) = mpsc::unbounded_channel();
        let mut transport2 = FakeTransport {
            fail_send: true,
            panic_on_recv: false,
            events: ev_rx2,
        };
        let result2 = run_tui_with(
            ops2,
            backend2,
            &mut transport2,
            default_launch_opts(),
            || {
                let (_tx, rx) = mpsc::unbounded_channel();
                (None, rx)
            },
        )
        .await;
        assert!(result2.is_err());
        assert_eq!(
            *log2.lock().expect("log"),
            vec![
                OpCall::EnableRaw,
                OpCall::EnterScreen,
                OpCall::RestoreScreen,
                OpCall::DisableRaw,
            ]
        );
    }

    #[tokio::test]
    async fn terminal_restores_on_backend_disconnect() {
        let (ops, log) = FakeOps::new(false);
        let backend = ratatui::backend::TestBackend::new(80, 24);
        let (ev_tx, ev_rx) = mpsc::unbounded_channel();
        drop(ev_tx);
        let mut transport = FakeTransport {
            fail_send: false,
            panic_on_recv: false,
            events: ev_rx,
        };
        let (_input_tx, input_rx) = mpsc::unbounded_channel();
        let result = run_tui_with(
            ops,
            backend,
            &mut transport,
            default_launch_opts(),
            move || (None, input_rx),
        )
        .await;
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(
            *log.lock().expect("log"),
            vec![
                OpCall::EnableRaw,
                OpCall::EnterScreen,
                OpCall::RestoreScreen,
                OpCall::DisableRaw,
            ]
        );
    }

    #[tokio::test]
    async fn terminal_restores_on_panic_unwind() {
        let (ops, log) = FakeOps::new(false);
        let handle = tokio::spawn(async move {
            let backend = ratatui::backend::TestBackend::new(80, 24);
            let (_ev_tx, ev_rx) = mpsc::unbounded_channel();
            let mut transport = FakeTransport {
                fail_send: false,
                panic_on_recv: true,
                events: ev_rx,
            };
            let (_input_tx, input_rx) = mpsc::unbounded_channel();
            let _ = run_tui_with(
                ops,
                backend,
                &mut transport,
                default_launch_opts(),
                move || (None, input_rx),
            )
            .await;
        });
        let join_err = handle.await.expect_err("task should panic");
        assert!(join_err.is_panic());
        assert_eq!(
            *log.lock().expect("log"),
            vec![
                OpCall::EnableRaw,
                OpCall::EnterScreen,
                OpCall::RestoreScreen,
                OpCall::DisableRaw,
            ]
        );
    }

    /// Loses its first connection when `events` ends and continues with `after_reconnect`.
    struct FlakyTransport {
        events: mpsc::UnboundedReceiver<EventEnvelope>,
        after_reconnect: Option<mpsc::UnboundedReceiver<EventEnvelope>>,
        sent: mpsc::UnboundedSender<ClientCommand>,
    }

    impl TuiTransport for FlakyTransport {
        fn mode(&self) -> ConnectionMode {
            ConnectionMode::Daemon
        }

        async fn send_command(&self, cmd: ClientCommand) -> Result<(), TuiError> {
            let _ = self.sent.send(cmd);
            Ok(())
        }

        async fn recv_event(&mut self) -> Result<Option<EventEnvelope>, TuiError> {
            Ok(self.events.recv().await)
        }

        fn can_reconnect(&self) -> bool {
            true
        }

        async fn reconnect(&mut self) -> Result<(), TuiError> {
            self.events = self.after_reconnect.take().expect("reconnects once");
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_lost_connection_keeps_the_tui_open_and_enter_restores_the_session() {
        let (ops, _log) = FakeOps::new(false);
        let backend = ratatui::backend::TestBackend::new(80, 24);
        let (first_tx, first_rx) = mpsc::unbounded_channel();
        let (_second_tx, second_rx) = mpsc::unbounded_channel();
        let (sent_tx, mut sent_rx) = mpsc::unbounded_channel();
        let (input_tx, input_rx) = mpsc::unbounded_channel();
        let mut transport = FlakyTransport {
            events: first_rx,
            after_reconnect: Some(second_rx),
            sent: sent_tx,
        };
        drop(first_tx);
        let run = run_tui_with(
            ops,
            backend,
            &mut transport,
            default_launch_opts(),
            move || (None, input_rx),
        );
        let drive = async {
            // Subscribe, list sessions, health and settings of the first connection.
            for _ in 0..4 {
                sent_rx.recv().await.expect("startup command");
            }
            // The loop reads the closed connection before the key, or connects on a later one.
            let subscribe = loop {
                let _ = input_tx.send(press(KeyCode::Enter, KeyModifiers::NONE));
                tokio::task::yield_now().await;
                if let Ok(cmd) = sent_rx.try_recv() {
                    break cmd;
                }
            };
            let _ = input_tx.send(press(KeyCode::Char('c'), KeyModifiers::CONTROL));
            subscribe
        };
        let (result, subscribe) = tokio::join!(run, drive);
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(
            subscribe,
            ClientCommand::SubscribeSession {
                session_id: "s1".to_string(),
                last_seen_seq: 0,
            }
        );
    }

    fn failed_turn(turn_seq: u64, had_side_effects: bool) -> ServerEvent {
        ServerEvent::TurnInterrupted {
            turn_seq,
            kind: zeal_protocol::TurnFailureKind::RateLimit,
            reason: "429 too many requests".to_string(),
            hint: None,
            reset_at_unix: None,
            has_partial_output: true,
            had_side_effects,
            ambiguous_tools: had_side_effects,
            affected_tools: if had_side_effects {
                vec!["Bash".to_string()]
            } else {
                Vec::new()
            },
        }
    }

    fn feed(app: &mut TuiApp, events: impl IntoIterator<Item = (u64, ServerEvent)>) {
        for (seq, event) in events {
            app.apply_event(EventEnvelope {
                session_id: "s1".to_string(),
                seq,
                event,
            });
        }
    }

    fn state_event(state: &str) -> ServerEvent {
        ServerEvent::AgentStateChanged {
            state: state.to_string(),
        }
    }

    #[test]
    fn failed_turns_can_be_retried_once_and_warn_about_side_effects() {
        let mut app = TuiApp::with_theme(
            ConnectionMode::Daemon,
            Some("s1".to_string()),
            crate::Theme::monochrome(),
        );
        let retry = |turn_seq| {
            UiAction::SendCommand(ClientCommand::RetryTurn {
                session_id: "s1".to_string(),
                turn_seq,
            })
        };
        feed(
            &mut app,
            [
                (
                    0,
                    ServerEvent::ReplayComplete {
                        session_id: "s1".to_string(),
                        last_seq: 0,
                    },
                ),
                (
                    1,
                    ServerEvent::UserMessage {
                        content: "first".to_string(),
                    },
                ),
                (2, state_event("streaming")),
                (
                    3,
                    ServerEvent::Error {
                        message: "429 too many requests".to_string(),
                    },
                ),
                (4, failed_turn(1, false)),
                (5, state_event("idle")),
            ],
        );
        let shown = draw_app(&app, 110, 24);
        assert!(shown.contains("[!] Usage limit reached"), "{shown}");
        assert!(shown.contains("/continue") && shown.contains("/retry"));
        // The raw error is not shown a second time.
        assert_eq!(shown.matches("429 too many requests").count(), 1);

        assert_eq!(type_and_enter(&mut app, "/retry"), retry(1));
        assert_eq!(type_and_enter(&mut app, "/retry"), UiAction::None);

        // Tools ran in the second attempt, so a retry asks first.
        feed(
            &mut app,
            [
                (6, state_event("streaming")),
                (7, failed_turn(1, true)),
                (8, state_event("idle")),
            ],
        );
        assert_eq!(type_and_enter(&mut app, "/retry"), UiAction::None);
        assert_eq!(*app.active_modal(), ActiveModal::ConfirmRetry);
        assert!(draw_app(&app, 110, 24).contains("not all finished: Bash"));
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::Char('r'), KeyModifiers::NONE)),
            retry(1)
        );
        assert_eq!(*app.active_modal(), ActiveModal::None);
    }

    #[test]
    fn a_prompt_sent_during_a_turn_is_labelled_until_it_runs() {
        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        let message = |content: &str| ServerEvent::UserMessage {
            content: content.to_string(),
        };
        feed(
            &mut app,
            [
                (1, message("first")),
                (2, state_event("streaming")),
                (3, message("second")),
                (
                    4,
                    ServerEvent::TurnQueued {
                        user_seq: 3,
                        position: 1,
                    },
                ),
            ],
        );
        let shown = draw_app(&app, 100, 24);
        assert!(shown.contains("You [queued]: second"), "{shown}");
        assert!(shown.contains("queued after the current turn"), "{shown}");
        feed(
            &mut app,
            [(5, state_event("idle")), (6, state_event("streaming"))],
        );
        assert!(draw_app(&app, 100, 24).contains("You: second"));
    }

    #[test]
    fn a_prompt_that_did_not_arrive_returns_to_the_composer() {
        let mut app = TuiApp::new(ConnectionMode::Daemon, Some("s1".to_string()));
        feed(
            &mut app,
            [(
                1,
                ServerEvent::SessionCreated {
                    session_id: "s1".to_string(),
                    title: "t".to_string(),
                },
            )],
        );
        let history = |app: &mut TuiApp, prompt: Option<&str>| {
            app.connection_restored();
            let created = ServerEvent::SessionCreated {
                session_id: "s1".to_string(),
                title: "t".to_string(),
            };
            feed(app, [(1, created)]);
            if let Some(content) = prompt {
                let content = content.to_string();
                feed(app, [(2, ServerEvent::UserMessage { content })]);
            }
            feed(
                app,
                [(
                    0,
                    ServerEvent::ReplayComplete {
                        session_id: "s1".to_string(),
                        last_seq: 2,
                    },
                )],
            );
        };

        // It arrived just before the connection was lost.
        assert!(matches!(
            type_and_enter(&mut app, "ship it"),
            UiAction::SendCommand(ClientCommand::SendPrompt { .. })
        ));
        app.set_disconnected("lost".to_string());
        assert_eq!(app.input(), "ship it");
        assert!(draw_app(&app, 80, 24).contains("[DISCONNECTED] lost"));
        history(&mut app, Some("ship it"));
        assert_eq!(app.input(), "");

        // It did not arrive.
        type_and_enter(&mut app, "and test it");
        app.set_disconnected("lost".to_string());
        history(&mut app, Some("ship it"));
        assert_eq!(app.input(), "and test it");
        // It is not sent by itself, and Enter sends it now.
        assert!(matches!(
            handle_terminal_event(&mut app, press(KeyCode::Enter, KeyModifiers::NONE)),
            UiAction::SendCommand(ClientCommand::SendPrompt { .. })
        ));
    }

    #[test]
    fn tui_scroll_stays_pinned_when_scrolled_up_during_streaming_and_end_re_pins() {
        let mut app = TuiApp::with_theme(
            ConnectionMode::Daemon,
            Some("s1".to_string()),
            crate::Theme::monochrome(),
        );
        // Seed enough lines so the transcript overflows a 24-row viewport.
        for i in 0..30 {
            app.apply_event(EventEnvelope {
                session_id: "s1".to_string(),
                seq: i + 1,
                event: ServerEvent::UserMessage {
                    content: format!("prompt line {i}"),
                },
            });
        }
        let _ = draw_app(&app, 80, 24);
        assert_eq!(app.scroll_from_bottom(), 0);

        // User scrolls up 10 lines to read earlier context.
        app.scroll_up_by(10);
        let before = draw_app(&app, 80, 24);
        assert!(
            before.contains("[scrolled · End for latest]"),
            "expected scrolled indicator:\n{before}"
        );
        let saved_top_line = before.lines().nth(2).unwrap_or("").to_string();

        // Stream 15 deltas + tool activity while scrolled up.
        let mut seq = 100u64;
        for i in 0..15 {
            seq += 1;
            app.apply_event(EventEnvelope {
                session_id: "s1".to_string(),
                seq,
                event: ServerEvent::TokenDelta {
                    text: format!("streamed line {i}\n"),
                },
            });
            let _ = draw_app(&app, 80, 24);
        }
        seq += 1;
        app.apply_event(EventEnvelope {
            session_id: "s1".to_string(),
            seq,
            event: ServerEvent::ToolCallStarted {
                call_id: "c1".to_string(),
                tool_name: "Bash".to_string(),
                input_summary: "cargo test".to_string(),
                target: Some("cargo test".to_string()),
                detail: None,
            },
        });
        let after = draw_app(&app, 80, 24);
        assert!(
            app.scroll_from_bottom() > 0,
            "viewport must not jump back to bottom while streaming"
        );
        assert_eq!(
            after.lines().nth(2).unwrap_or(""),
            saved_top_line,
            "reading position must stay anchored while streaming below"
        );

        // Pressing End with an empty composer jumps back to latest.
        assert_eq!(
            handle_terminal_event(&mut app, press(KeyCode::End, KeyModifiers::NONE)),
            UiAction::None
        );
        assert_eq!(app.scroll_from_bottom(), 0);
        let repinned = draw_app(&app, 80, 24);
        assert!(!repinned.contains("[scrolled · End for latest]"));
    }

    #[test]
    fn tui_tool_inspector_shows_sanitized_output_statuses_and_loads_more_pages() {
        let mut app = TuiApp::with_theme(
            ConnectionMode::Daemon,
            Some("s1".to_string()),
            crate::Theme::monochrome(),
        );
        app.apply_event(EventEnvelope {
            session_id: "s1".to_string(),
            seq: 1,
            event: ServerEvent::ToolCallStarted {
                call_id: "c-deny".to_string(),
                tool_name: "Bash".to_string(),
                input_summary: "rm -rf /".to_string(),
                target: Some("rm -rf /".to_string()),
                detail: None,
            },
        });
        app.apply_event(EventEnvelope {
            session_id: "s1".to_string(),
            seq: 2,
            event: ServerEvent::ToolCallCompleted {
                call_id: "c-deny".to_string(),
                is_error: true,
                summary: "Permission denied: blocked".to_string(),
                status: Some(zeal_protocol::ToolCallStatus::Denied),
                duration_ms: Some(4),
                output_preview: Some("\x1b[31mPermission denied\x1b[0m".to_string()),
                total_output_bytes: Some(128),
                truncated: true,
                has_more_output: true,
            },
        });

        // Collapsed transcript keeps the denied call visible with monochrome [DENIED] token.
        let collapsed = draw_app(&app, 100, 24);
        assert!(collapsed.contains("[DENIED]"), "{collapsed}");
        assert!(collapsed.contains("rm -rf /"), "{collapsed}");

        // `/tools` opens the ToolInspector modal and renders ANSI-stripped output.
        assert_eq!(type_and_enter(&mut app, "/tools"), UiAction::None);
        assert!(matches!(
            app.active_modal(),
            ActiveModal::ToolInspector { .. }
        ));
        let modal_view = draw_app(&app, 100, 28);
        assert!(modal_view.contains("Permission denied"), "{modal_view}");
        assert!(
            !modal_view.contains("\x1b["),
            "ANSI must be stripped: {modal_view}"
        );
        assert!(
            modal_view.contains("press 'm' to load more"),
            "{modal_view}"
        );

        // Pressing `m` emits GetToolCallOutput.
        let action = handle_terminal_event(&mut app, press(KeyCode::Char('m'), KeyModifiers::NONE));
        assert!(matches!(
            action,
            UiAction::SendCommand(ClientCommand::GetToolCallOutput {
                ref session_id,
                ref call_id,
                ..
            }) if session_id == "s1" && call_id == "c-deny"
        ));

        // Finding 4: CommandRejected clears loading_more so `m` can retry.
        app.apply_event(EventEnvelope {
            session_id: "s1".to_string(),
            seq: 0,
            event: ServerEvent::CommandRejected {
                reason: "temporary error".to_string(),
            },
        });
        let retry_action =
            handle_terminal_event(&mut app, press(KeyCode::Char('m'), KeyModifiers::NONE));
        assert!(matches!(
            retry_action,
            UiAction::SendCommand(ClientCommand::GetToolCallOutput { .. })
        ));

        // Receiving ToolCallOutputPage appends content cleanly.
        app.apply_event(EventEnvelope {
            session_id: "s1".to_string(),
            seq: 0,
            event: ServerEvent::ToolCallOutputPage {
                session_id: "s1".to_string(),
                call_id: "c-deny".to_string(),
                content: "\nsecond page detail".to_string(),
                offset_bytes: 17,
                next_offset_bytes: 35,
                retained_bytes: 35,
                total_bytes: 35,
                truncated_at_capture: false,
                has_more: false,
            },
        });
        let updated = draw_app(&app, 100, 28);
        assert!(updated.contains("second page detail"), "{updated}");

        // Finding 1 & 3: stderr chunk does not flip Running to Failed, and tool-level
        // truncation (truncated: true, has_more_output: false) renders the truncation note.
        app.apply_event(EventEnvelope {
            session_id: "s1".to_string(),
            seq: 3,
            event: ServerEvent::ToolCallStarted {
                call_id: "c-trunc".to_string(),
                tool_name: "read_file".to_string(),
                input_summary: "big.txt".to_string(),
                target: Some("big.txt".to_string()),
                detail: None,
            },
        });
        app.apply_event(EventEnvelope {
            session_id: "s1".to_string(),
            seq: 4,
            event: ServerEvent::ToolCallOutput {
                call_id: "c-trunc".to_string(),
                chunk: "stderr warning".to_string(),
                is_error: true,
            },
        });
        app.apply_event(EventEnvelope {
            session_id: "s1".to_string(),
            seq: 5,
            event: ServerEvent::ToolCallCompleted {
                call_id: "c-trunc".to_string(),
                is_error: false,
                summary: "Read lines 1–100 of 500".to_string(),
                status: Some(zeal_protocol::ToolCallStatus::Completed),
                duration_ms: Some(9),
                output_preview: None,
                total_output_bytes: Some(14),
                truncated: true,
                has_more_output: false,
            },
        });
        app.modal_move_down();
        let trunc_view = draw_app(&app, 100, 28);
        assert!(trunc_view.contains("✓ [OK]"), "{trunc_view}");
        assert!(
            trunc_view.contains("[output truncated (configured limit)]"),
            "{trunc_view}"
        );

        // Esc closes the inspector.
        handle_terminal_event(&mut app, press(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(app.active_modal(), &ActiveModal::None);
    }

    #[test]
    fn approval_keys_pass_a_hidden_provider_modal_and_never_sign_out() {
        let mut app = TuiApp::with_theme(
            ConnectionMode::Daemon,
            Some("s1".to_string()),
            Theme::monochrome(),
        );
        app.open_provider_logout_confirm(BackendKind::Codex, None);
        // Ctrl or Alt with `y` is not the answer to the question.
        for modifiers in [KeyModifiers::CONTROL, KeyModifiers::ALT] {
            let action = handle_terminal_event(&mut app, press(KeyCode::Char('y'), modifiers));
            assert!(matches!(action, UiAction::None), "{action:?}");
        }

        app.apply_event(EventEnvelope {
            session_id: "s1".to_string(),
            seq: 1,
            event: ServerEvent::PermissionRequested {
                request_id: "req-1".to_string(),
                session_id: "s1".to_string(),
                tool_name: "Bash".to_string(),
                summary: "Run cargo test".to_string(),
                detail: "{}".to_string(),
                details: None,
            },
        });
        assert!(!app.is_confirming_provider_logout());

        // A modal opened while the request waits stays hidden and takes no keys.
        let _ = app.start_provider_login(
            BackendKind::Codex,
            zeal_protocol::ProviderLoginMethod::Browser,
            None,
        );
        app.open_provider_logout_confirm(BackendKind::Codex, None);
        assert!(!app.is_confirming_provider_logout());
        let _ = draw_app(&app, 100, 30);
        let action =
            handle_terminal_event(&mut app, press(KeyCode::Char('y'), KeyModifiers::CONTROL));
        assert!(
            matches!(
                action,
                UiAction::SendCommand(ClientCommand::ApprovePermission { .. })
            ),
            "{action:?}"
        );
    }

    #[test]
    fn another_providers_login_does_not_replace_the_one_on_screen() {
        use zeal_protocol::{
            ProviderLoginAction, ProviderLoginMethod, ProviderLoginPhase, ProviderLoginStatus,
        };

        let mut app = TuiApp::with_theme(
            ConnectionMode::Daemon,
            Some("s1".to_string()),
            Theme::monochrome(),
        );
        let _ = app.start_provider_login(BackendKind::Codex, ProviderLoginMethod::Browser, None);
        for (backend, login_id, phase) in [
            (BackendKind::Codex, "a", ProviderLoginPhase::Starting),
            (BackendKind::Claude, "b", ProviderLoginPhase::Starting),
        ] {
            app.apply_event(EventEnvelope {
                session_id: String::new(),
                seq: 0,
                event: ServerEvent::ProviderLoginUpdated {
                    status: ProviderLoginStatus {
                        login_id: login_id.to_string(),
                        backend,
                        account: None,
                        action: ProviderLoginAction::SignIn,
                        method: ProviderLoginMethod::Browser,
                        phase,
                        terminal_command: String::new(),
                    },
                },
            });
        }
        assert_eq!(
            app.cancel_provider_login(),
            Some(ClientCommand::CancelProviderLogin {
                login_id: "a".to_string()
            })
        );
    }

    #[test]
    fn provider_login_slash_commands_modal_render_and_no_transcript_leak() {
        use crate::slash::{SlashInput, parse};
        use zeal_protocol::{
            ProviderLoginAction, ProviderLoginMethod, ProviderLoginPhase, ProviderLoginStatus,
            SecretText,
        };

        // Slash parser intercepts /login and /logout instead of forwarding as messages.
        assert_eq!(
            parse("/login claude", "s1", BackendKind::Claude),
            SlashInput::ProviderLogin {
                backend: BackendKind::Claude,
                method: ProviderLoginMethod::Browser,
                account: None,
            }
        );
        assert_eq!(
            parse("/login codex device", "s1", BackendKind::Codex),
            SlashInput::ProviderLogin {
                backend: BackendKind::Codex,
                method: ProviderLoginMethod::DeviceCode,
                account: None,
            }
        );
        assert_eq!(
            parse("/login cancel", "s1", BackendKind::Codex),
            SlashInput::ProviderLoginCancel
        );
        assert_eq!(
            parse("/logout codex", "s1", BackendKind::Codex),
            SlashInput::ProviderLogout {
                backend: BackendKind::Codex,
                account: None,
            }
        );

        let mut app = TuiApp::with_theme(
            ConnectionMode::Daemon,
            Some("s1".to_string()),
            Theme::monochrome(),
        );
        let cmd =
            app.start_provider_login(BackendKind::Codex, ProviderLoginMethod::DeviceCode, None);
        assert!(matches!(
            cmd,
            ClientCommand::StartProviderLogin {
                backend: BackendKind::Codex,
                method: ProviderLoginMethod::DeviceCode,
                ..
            }
        ));
        assert_eq!(app.active_modal(), &ActiveModal::ProviderLogin);

        app.apply_event(EventEnvelope {
            session_id: String::new(),
            seq: 0,
            event: ServerEvent::ProviderLoginUpdated {
                status: ProviderLoginStatus {
                    login_id: "lid-1".to_string(),
                    backend: BackendKind::Codex,
                    account: None,
                    action: ProviderLoginAction::SignIn,
                    method: ProviderLoginMethod::DeviceCode,
                    phase: ProviderLoginPhase::WaitingForDeviceCode,
                    terminal_command: "codex login --device-auth".to_string(),
                },
            },
        });
        assert!(
            app.take_commands()
                .contains(&ClientCommand::GetProviderLoginPrompt {
                    login_id: "lid-1".to_string(),
                })
        );
        app.apply_event(EventEnvelope {
            session_id: String::new(),
            seq: 0,
            event: ServerEvent::ProviderLoginPrompt {
                login_id: "lid-1".to_string(),
                url: SecretText::from("https://auth.example.test/device?secret=never-show"),
                user_code: Some(SecretText::from("FAKE-9182")),
            },
        });

        // Device code login does not auto-open browser.
        assert!(app.take_pending_open_url().is_none());

        // Renders cleanly at 80x24 and small size without color, showing host + code only.
        let normal = draw_app(&app, 80, 24);
        assert!(normal.contains("auth.example.test"), "{normal}");
        assert!(normal.contains("FAKE-9182"), "{normal}");
        assert!(!normal.contains("never-show"), "{normal}");

        let small = draw_app(&app, 48, 14);
        assert!(small.contains("FAKE-9182"), "{small}");

        // Closing the modal with Esc leaves the transcript free of the device code and URL.
        handle_terminal_event(&mut app, press(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(app.active_modal(), &ActiveModal::None);
        let after_close = draw_app(&app, 80, 24);
        assert!(!after_close.contains("FAKE-9182"), "{after_close}");
        assert!(!after_close.contains("never-show"), "{after_close}");
        assert!(!after_close.contains("auth.example.test"), "{after_close}");

        // /logout opens confirmation defaulting to cancel on Esc / 'n'.
        app.open_provider_logout_confirm(BackendKind::Claude, None);
        let confirm = draw_app(&app, 80, 24);
        assert!(confirm.contains("Sign out of Claude Code"), "{confirm}");
        assert!(confirm.contains("Your Zeal chats stay"), "{confirm}");
        let action = handle_terminal_event(&mut app, press(KeyCode::Char('n'), KeyModifiers::NONE));
        assert_eq!(action, UiAction::None);
        assert_eq!(app.active_modal(), &ActiveModal::None);
    }

    #[test]
    fn provider_login_footer_matches_dialog_available_keys_across_phases() {
        use zeal_protocol::{
            ProviderLoginAction, ProviderLoginFailure, ProviderLoginMethod, ProviderLoginPhase,
            ProviderLoginStatus,
        };

        let mut app = TuiApp::with_theme(
            ConnectionMode::Daemon,
            Some("s1".to_string()),
            Theme::monochrome(),
        );
        let _ = app.start_provider_login(BackendKind::Claude, ProviderLoginMethod::Browser, None);

        let push_status =
            |app: &mut TuiApp, action: ProviderLoginAction, phase: ProviderLoginPhase| {
                app.apply_event(EventEnvelope {
                    session_id: String::new(),
                    seq: 0,
                    event: ServerEvent::ProviderLoginUpdated {
                        status: ProviderLoginStatus {
                            login_id: "lid-keys".to_string(),
                            backend: BackendKind::Claude,
                            account: None,
                            action,
                            method: ProviderLoginMethod::Browser,
                            phase,
                            terminal_command: String::new(),
                        },
                    },
                });
                let _ = app.take_commands();
            };

        let footer_line = |rendered: &str| -> String {
            rendered
                .lines()
                .last()
                .unwrap_or_default()
                .trim()
                .to_string()
        };

        // WaitingForBrowser with prompt ready: open + cancel + hide, no retry.
        push_status(
            &mut app,
            ProviderLoginAction::SignIn,
            ProviderLoginPhase::WaitingForBrowser { prompt_ready: true },
        );
        let waiting = draw_app(&app, 80, 24);
        assert!(
            waiting.contains("o: open browser | c: cancel login | Esc: hide"),
            "{waiting}"
        );
        assert_eq!(
            footer_line(&waiting),
            "o: open browser | c: cancel login | Esc: hide | Ctrl+C: detach"
        );
        let waiting_compact = draw_app(&app, 48, 14);
        assert_eq!(
            footer_line(&waiting_compact),
            "o:open | c:cancel | Esc:hide | ^C:detach"
        );

        // WaitingForBrowser before prompt is ready: no open, no retry.
        push_status(
            &mut app,
            ProviderLoginAction::SignIn,
            ProviderLoginPhase::WaitingForBrowser {
                prompt_ready: false,
            },
        );
        let waiting_unready = draw_app(&app, 80, 24);
        assert!(
            waiting_unready.contains("c: cancel login | Esc: hide"),
            "{waiting_unready}"
        );
        assert_eq!(
            footer_line(&waiting_unready),
            "c: cancel login | Esc: hide | Ctrl+C: detach"
        );

        // After successful sign-in: both dialog and footer offer only Esc: close (plus detach in footer).
        push_status(
            &mut app,
            ProviderLoginAction::SignIn,
            ProviderLoginPhase::Succeeded,
        );
        for (w, h) in [(80, 24), (48, 14)] {
            let rendered = draw_app(&app, w, h);
            let footer = footer_line(&rendered);
            assert!(
                rendered.contains("Signed in. No restart needed."),
                "{w}x{h}:\n{rendered}"
            );
            assert!(rendered.contains("Esc: close"), "{w}x{h}:\n{rendered}");
            assert_eq!(footer, "Esc: close | Ctrl+C: detach", "{w}x{h}");
        }
        // Pressing o, c, or r after success does nothing.
        for key in ['o', 'c', 'r'] {
            assert_eq!(
                handle_terminal_event(&mut app, press(KeyCode::Char(key), KeyModifiers::NONE)),
                UiAction::None,
                "key `{key}` should be a no-op after sign-in succeeded"
            );
        }

        // Failed sign-in: offers retry + Esc: close, no open or cancel.
        push_status(
            &mut app,
            ProviderLoginAction::SignIn,
            ProviderLoginPhase::Failed {
                reason: ProviderLoginFailure::TimedOut,
            },
        );
        let failed = draw_app(&app, 80, 24);
        assert!(failed.contains("r: try again | Esc: close"), "{failed}");
        assert_eq!(
            footer_line(&failed),
            "r: try again | Esc: close | Ctrl+C: detach"
        );

        // Failed sign-out: no retry, no open, no cancel.
        push_status(
            &mut app,
            ProviderLoginAction::SignOut,
            ProviderLoginPhase::Failed {
                reason: ProviderLoginFailure::CliFailed,
            },
        );
        let signout_failed = draw_app(&app, 80, 24);
        assert!(signout_failed.contains("Esc: close"), "{signout_failed}");
        assert!(!signout_failed.contains("r: try again"), "{signout_failed}");
        assert_eq!(footer_line(&signout_failed), "Esc: close | Ctrl+C: detach");

        // Sign-out confirmation footer matches the confirmation keys.
        app.open_provider_logout_confirm(BackendKind::Claude, None);
        assert_eq!(
            footer_line(&draw_app(&app, 80, 24)),
            "y: sign out | n/Esc: cancel | Ctrl+C: detach"
        );
    }
}
