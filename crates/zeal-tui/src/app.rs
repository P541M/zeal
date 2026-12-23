//! Pure state reducer and ratatui renderer for the Zeal TUI.

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};
use zeal_protocol::{EventEnvelope, ServerEvent};

/// Transport mode displayed in the TUI status bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionMode {
    Daemon,
    InProcess,
}

impl ConnectionMode {
    /// Returns the human-readable status bar label for this connection mode.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Daemon => "daemon",
            Self::InProcess => "in-process",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MessageRole {
    User,
    Assistant,
    System,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TranscriptEntry {
    role: MessageRole,
    content: String,
}

/// Pure UI state for the interactive Zeal terminal shell.
#[derive(Debug)]
pub struct TuiApp {
    mode: ConnectionMode,
    session_id: Option<String>,
    agent_state: String,
    messages: Vec<TranscriptEntry>,
    streaming_assistant: bool,
    input: String,
    scroll_from_bottom: u16,
}

impl TuiApp {
    /// Creates a new [`TuiApp`] for the given connection mode and optional session ID.
    #[must_use]
    pub fn new(mode: ConnectionMode, session_id: Option<String>) -> Self {
        Self {
            mode,
            session_id,
            agent_state: "idle".to_string(),
            messages: Vec::new(),
            streaming_assistant: false,
            input: String::new(),
            scroll_from_bottom: 0,
        }
    }

    /// Returns the currently active session ID, if known.
    #[must_use]
    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    /// Applies an incoming [`EventEnvelope`] to the UI state.
    pub fn apply_event(&mut self, envelope: EventEnvelope) {
        if self.session_id.is_none() && !envelope.session_id.is_empty() {
            self.session_id = Some(envelope.session_id.clone());
        }

        match envelope.event {
            ServerEvent::SessionCreated { session_id, .. } => {
                self.session_id = Some(session_id);
            }
            ServerEvent::SessionUpdated {
                session_id,
                autonomy_mode,
                ..
            } => {
                self.session_id = Some(session_id);
                self.streaming_assistant = false;
                self.messages.push(TranscriptEntry {
                    role: MessageRole::System,
                    content: format!("autonomy mode set to {autonomy_mode:?}"),
                });
                self.scroll_from_bottom = 0;
            }
            ServerEvent::UserMessage { content } => {
                self.streaming_assistant = false;
                self.messages.push(TranscriptEntry {
                    role: MessageRole::User,
                    content,
                });
                self.scroll_from_bottom = 0;
            }
            ServerEvent::AgentStateChanged { state } => {
                self.agent_state = state;
            }
            ServerEvent::TokenDelta { text } => {
                if self.streaming_assistant
                    && let Some(last) = self.messages.last_mut()
                    && last.role == MessageRole::Assistant
                {
                    last.content.push_str(&text);
                } else {
                    self.streaming_assistant = true;
                    self.messages.push(TranscriptEntry {
                        role: MessageRole::Assistant,
                        content: text,
                    });
                }
                self.scroll_from_bottom = 0;
            }
            ServerEvent::TurnCompleted => {
                self.streaming_assistant = false;
            }
            ServerEvent::CommandRejected { reason } => {
                self.streaming_assistant = false;
                self.messages.push(TranscriptEntry {
                    role: MessageRole::System,
                    content: format!("command rejected: {reason}"),
                });
                self.scroll_from_bottom = 0;
            }
            _ => {}
        }
    }

    /// Appends a character to the prompt input buffer.
    pub fn handle_input_char(&mut self, c: char) {
        self.input.push(c);
    }

    /// Removes the last character from the prompt input buffer.
    pub fn handle_backspace(&mut self) {
        self.input.pop();
    }

    /// Takes and clears the current prompt input buffer.
    pub fn take_input(&mut self) -> String {
        std::mem::take(&mut self.input)
    }

    /// Scrolls the transcript upward by one line.
    pub fn scroll_up(&mut self) {
        self.scroll_from_bottom = self.scroll_from_bottom.saturating_add(1);
    }

    /// Scrolls the transcript downward by one line toward the latest message.
    pub fn scroll_down(&mut self) {
        self.scroll_from_bottom = self.scroll_from_bottom.saturating_sub(1);
    }

    /// Renders the 3-region TUI layout into `frame`.
    pub fn render(&self, frame: &mut Frame) {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1),
                Constraint::Min(3),
                Constraint::Length(3),
            ])
            .split(frame.area());

        // 1. Top status bar (1 line)
        let session_label = self.session_id.as_deref().unwrap_or("<creating>");
        let status_text = format!(
            "Zeal | mode: {} | session: {} | state: {}",
            self.mode.as_str(),
            session_label,
            self.agent_state
        );
        let status_bar = Paragraph::new(status_text).style(
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        );
        frame.render_widget(status_bar, chunks[0]);

        // 2. Center transcript panel
        let lines: Vec<Line<'_>> = self
            .messages
            .iter()
            .map(|entry| {
                let (prefix, style) = match entry.role {
                    MessageRole::User => (
                        "You: ",
                        Style::default()
                            .fg(Color::Green)
                            .add_modifier(Modifier::BOLD),
                    ),
                    MessageRole::Assistant => (
                        "Zeal: ",
                        Style::default()
                            .fg(Color::Cyan)
                            .add_modifier(Modifier::BOLD),
                    ),
                    MessageRole::System => (
                        "System: ",
                        Style::default()
                            .fg(Color::Yellow)
                            .add_modifier(Modifier::BOLD),
                    ),
                };
                Line::from(vec![
                    Span::styled(prefix, style),
                    Span::raw(entry.content.as_str()),
                ])
            })
            .collect();

        let inner_height = chunks[1].height.saturating_sub(2);
        let total_lines = u16::try_from(lines.len()).unwrap_or(u16::MAX);
        let max_scroll = total_lines.saturating_sub(inner_height);
        let effective_scroll = max_scroll.saturating_sub(self.scroll_from_bottom);

        let transcript = Paragraph::new(lines)
            .block(Block::default().borders(Borders::ALL).title("Transcript"))
            .wrap(Wrap { trim: false })
            .scroll((effective_scroll, 0));
        frame.render_widget(transcript, chunks[1]);

        // 3. Bottom input box (3 lines)
        let input_widget = Paragraph::new(format!("> {}", self.input)).block(
            Block::default()
                .borders(Borders::ALL)
                .title("Prompt (Enter: send | Esc/Ctrl+C: detach)"),
        );
        frame.render_widget(input_widget, chunks[2]);

        let cursor_offset = u16::try_from(self.input.chars().count()).unwrap_or(u16::MAX);
        let cursor_x = chunks[2]
            .x
            .saturating_add(3)
            .saturating_add(cursor_offset)
            .min(
                chunks[2]
                    .x
                    .saturating_add(chunks[2].width.saturating_sub(2)),
            );
        let cursor_y = chunks[2].y.saturating_add(1);
        frame.set_cursor_position((cursor_x, cursor_y));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use zeal_protocol::ServerEvent;

    fn render_to_string(app: &TuiApp, width: u16, height: u16) -> String {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).expect("create test terminal");
        terminal
            .draw(|frame| app.render(frame))
            .expect("draw frame");

        let buffer = terminal.backend().buffer();
        let mut out = String::new();
        for y in 0..height {
            for x in 0..width {
                out.push_str(buffer[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn tui_app_renders_streamed_echo_events() {
        let mut app = TuiApp::new(ConnectionMode::Daemon, None);
        let sid = "sess-1234".to_string();

        let events = vec![
            EventEnvelope {
                session_id: sid.clone(),
                seq: 1,
                event: ServerEvent::SessionCreated {
                    session_id: sid.clone(),
                    title: "Test Session".to_string(),
                },
            },
            EventEnvelope {
                session_id: sid.clone(),
                seq: 2,
                event: ServerEvent::UserMessage {
                    content: "hi".to_string(),
                },
            },
            EventEnvelope {
                session_id: sid.clone(),
                seq: 3,
                event: ServerEvent::AgentStateChanged {
                    state: "streaming".to_string(),
                },
            },
            EventEnvelope {
                session_id: sid.clone(),
                seq: 4,
                event: ServerEvent::TokenDelta {
                    text: "echo: ".to_string(),
                },
            },
            EventEnvelope {
                session_id: sid.clone(),
                seq: 5,
                event: ServerEvent::TokenDelta {
                    text: "hi".to_string(),
                },
            },
            EventEnvelope {
                session_id: sid.clone(),
                seq: 6,
                event: ServerEvent::TurnCompleted,
            },
            EventEnvelope {
                session_id: sid.clone(),
                seq: 7,
                event: ServerEvent::AgentStateChanged {
                    state: "idle".to_string(),
                },
            },
        ];

        for env in events {
            app.apply_event(env);
        }

        let rendered = render_to_string(&app, 80, 24);
        assert!(
            rendered.contains("echo: hi"),
            "rendered buffer missing streamed echo reply:\n{rendered}"
        );
        assert!(
            rendered.contains("hi"),
            "rendered buffer missing user message:\n{rendered}"
        );
        assert!(
            rendered.contains("daemon"),
            "rendered buffer missing connection mode:\n{rendered}"
        );
        assert!(
            rendered.contains(&sid),
            "rendered buffer missing session ID:\n{rendered}"
        );
        assert!(
            rendered.contains("idle"),
            "rendered buffer missing agent state:\n{rendered}"
        );
    }

    #[test]
    fn tui_app_input_editing_and_in_process_mode() {
        let mut app = TuiApp::new(ConnectionMode::InProcess, Some("local-1".to_string()));
        for c in "helx".chars() {
            app.handle_input_char(c);
        }
        app.handle_backspace();
        app.handle_input_char('l');
        app.handle_input_char('o');

        let rendered = render_to_string(&app, 80, 24);
        assert!(rendered.contains("in-process"));
        assert!(rendered.contains("local-1"));
        assert!(rendered.contains("> hello"));

        assert_eq!(app.take_input(), "hello");
        assert_eq!(app.take_input(), "");
    }
}
