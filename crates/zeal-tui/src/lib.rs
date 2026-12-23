//! Interactive ratatui terminal frontend for Zeal.

pub mod app;
pub mod markdown;

pub use app::{ConnectionMode, TuiApp};
pub use zeal_protocol::PROTOCOL_VERSION;

use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use thiserror::Error;
use tokio::sync::mpsc;
use tracing::debug;
use zeal_core::{CoreError, InProcessClient};
use zeal_daemon::{DaemonClient, DaemonError};
use zeal_protocol::{ClientCommand, EventEnvelope, ServerEvent};

/// Poll interval for the background terminal input thread.
const INPUT_POLL_INTERVAL: Duration = Duration::from_millis(50);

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

/// RAII guard that restores terminal raw mode and exits the alternate screen
/// when dropped, even on error or early return.
struct TerminalGuard;

impl TerminalGuard {
    fn enter() -> Result<Self, TuiError> {
        enable_raw_mode()?;
        if let Err(err) = execute!(io::stdout(), EnterAlternateScreen) {
            let _ = disable_raw_mode();
            return Err(TuiError::Io(err));
        }
        Ok(Self)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen);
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

/// Runs the interactive ratatui shell over `conn` until the user detaches
/// (`Esc` or `Ctrl+C`) or the backend connection closes.
pub async fn run_tui(
    mut conn: ClientConnection,
    session_id: Option<String>,
    workspace_root: String,
) -> Result<(), TuiError> {
    let _terminal_guard = TerminalGuard::enter()?;
    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = Terminal::new(backend)?;
    terminal.clear()?;

    let mut app = TuiApp::new(conn.mode(), session_id.clone());
    let mut subscribed_session: Option<String> = None;

    if let Some(sid) = session_id {
        conn.send_command(ClientCommand::SubscribeSession {
            session_id: sid.clone(),
            last_seen_seq: 0,
        })
        .await?;
        subscribed_session = Some(sid);
    } else {
        conn.send_command(ClientCommand::CreateSession {
            workspace_root,
            title: None,
            backend: None,
            model: None,
            autonomy_mode: None,
        })
        .await?;
    }

    let (input_tx, mut input_rx) = mpsc::unbounded_channel::<Event>();
    let _input_guard = InputThreadGuard::spawn(input_tx);

    loop {
        terminal.draw(|frame| app.render(frame))?;

        tokio::select! {
            recv_res = conn.recv_event() => {
                match recv_res {
                    Ok(Some(envelope)) => {
                        if let ServerEvent::SessionCreated {
                            session_id: ref created_sid,
                            ..
                        } = envelope.event
                            && subscribed_session.is_none()
                        {
                            let sid = created_sid.clone();
                            conn.send_command(ClientCommand::SubscribeSession {
                                session_id: sid.clone(),
                                last_seen_seq: envelope.seq,
                            })
                            .await?;
                            subscribed_session = Some(sid);
                        }
                        app.apply_event(envelope);
                    }
                    Ok(None) => {
                        debug!("backend event stream closed");
                        return Ok(());
                    }
                    Err(err) => return Err(err),
                }
            }

            maybe_ev = input_rx.recv() => {
                let Some(ev) = maybe_ev else {
                    return Ok(());
                };

                if let Event::Key(key) = ev
                    && key.kind == KeyEventKind::Press
                {
                    match key.code {
                        KeyCode::Esc => return Ok(()),
                        KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                            return Ok(());
                        }
                        KeyCode::Enter => {
                            if let Some(sid) = app.session_id().map(str::to_string) {
                                let content = app.take_input();
                                let trimmed = content.trim();
                                if !trimmed.is_empty() {
                                    conn.send_command(ClientCommand::SendMessage {
                                        session_id: sid,
                                        content: trimmed.to_string(),
                                    })
                                    .await?;
                                }
                            }
                        }
                        KeyCode::Backspace => app.handle_backspace(),
                        KeyCode::Up => app.scroll_up(),
                        KeyCode::Down => app.scroll_down(),
                        KeyCode::Char(c)
                            if !key.modifiers.contains(KeyModifiers::CONTROL)
                                && !key.modifiers.contains(KeyModifiers::ALT) =>
                        {
                            app.handle_input_char(c);
                        }
                        _ => {}
                    }
                }
            }
        }
    }
}
