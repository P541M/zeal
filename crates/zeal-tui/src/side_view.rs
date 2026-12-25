//! Side Chat panel state and renderer for the Zeal TUI.

use crate::app::wrapped_line_count;
use crate::trust_view::escape_untrusted;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};
use std::cell::Cell;

#[derive(Debug, Clone, PartialEq, Eq)]
struct SideChatEntry {
    question_seq: u64,
    question: String,
    answer: Option<Result<String, String>>,
    promoted: bool,
}

/// State for the optional Side Chat panel rendered below the main transcript.
#[derive(Debug, Default)]
pub struct SideChatView {
    open: bool,
    entries: Vec<SideChatEntry>,
    /// Distance in display lines from the end. Clamped while rendering.
    scroll_from_bottom: Cell<u16>,
}

impl SideChatView {
    /// Returns `true` when the side panel is currently visible.
    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.open
    }

    /// Toggles visibility of the side panel.
    pub fn toggle(&mut self) {
        self.open = !self.open;
    }

    /// Scrolls toward older text.
    pub fn scroll_up_by(&mut self, lines: u16) {
        let current = self.scroll_from_bottom.get();
        self.scroll_from_bottom.set(current.saturating_add(lines));
    }

    /// Scrolls toward the latest text.
    pub fn scroll_down_by(&mut self, lines: u16) {
        let current = self.scroll_from_bottom.get();
        self.scroll_from_bottom.set(current.saturating_sub(lines));
    }

    /// Clears all side chat entries. The panel stays as it is.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Hides the panel.
    pub fn close(&mut self) {
        self.open = false;
    }

    /// Records a side chat question. Opens the panel for a new one, not for one from the log.
    pub fn push_question(&mut self, seq: u64, content: String, fresh: bool, replayed: bool) {
        if fresh {
            self.entries.clear();
        }
        self.entries.push(SideChatEntry {
            question_seq: seq,
            question: content,
            answer: None,
            promoted: false,
        });
        self.open |= !replayed;
        self.scroll_from_bottom.set(0);
    }

    /// Records an answer or error for an earlier side chat question.
    pub fn apply_answer(&mut self, question_seq: u64, content: String, error: Option<String>) {
        let result = match error {
            Some(err) => Err(err),
            None => Ok(content),
        };
        if let Some(entry) = self
            .entries
            .iter_mut()
            .rev()
            .find(|e| e.question_seq == question_seq)
        {
            entry.answer = Some(result);
        } else {
            self.entries.push(SideChatEntry {
                question_seq,
                question: String::new(),
                answer: Some(result),
                promoted: false,
            });
        }
    }

    /// Marks the given side chat exchange as promoted to the next main turn.
    pub fn mark_promoted(&mut self, question_seq: u64) {
        if let Some(entry) = self
            .entries
            .iter_mut()
            .rev()
            .find(|e| e.question_seq == question_seq)
        {
            entry.promoted = true;
        }
    }

    /// Renders the side chat panel into `area`, at the latest entry unless the user scrolled.
    pub fn render(&self, frame: &mut Frame, area: Rect) {
        if area.height < 3 || area.width < 4 {
            return;
        }

        // Only one question runs at a time. An older one without an answer was interrupted.
        let waiting = self.entries.last().is_some_and(|e| e.answer.is_none());
        let title = if waiting {
            "Side Chat [thinking…] (/side: hide | /side add | /side stop)"
        } else {
            "Side Chat (PgUp/PgDn | /side: hide | /side add: promote | /side new <q>)"
        };

        let mut lines: Vec<Line<'static>> = Vec::new();
        if self.entries.is_empty() {
            lines.push(Line::from(Span::styled(
                "No side questions yet. Use /side <question>.",
                Style::default().fg(Color::DarkGray),
            )));
        } else {
            for entry in &self.entries {
                if !entry.question.is_empty() {
                    for (idx, part) in entry.question.split('\n').enumerate() {
                        let cleaned = escape_untrusted(part.trim_end_matches('\r'));
                        if idx == 0 {
                            lines.push(Line::from(vec![
                                Span::styled(
                                    "Q: ".to_string(),
                                    Style::default()
                                        .fg(Color::Green)
                                        .add_modifier(Modifier::BOLD),
                                ),
                                Span::raw(cleaned),
                            ]));
                        } else {
                            lines.push(Line::from(Span::raw(format!("   {cleaned}"))));
                        }
                    }
                }

                match &entry.answer {
                    None => {
                        lines.push(Line::from(Span::styled(
                            "  (waiting for answer…)",
                            Style::default().fg(Color::DarkGray),
                        )));
                    }
                    Some(Ok(ans)) => {
                        let promoted_suffix = if entry.promoted { " [promoted]" } else { "" };
                        for (idx, part) in ans.split('\n').enumerate() {
                            let cleaned = escape_untrusted(part.trim_end_matches('\r'));
                            if idx == 0 {
                                lines.push(Line::from(vec![
                                    Span::styled(
                                        "A: ".to_string(),
                                        Style::default()
                                            .fg(Color::Magenta)
                                            .add_modifier(Modifier::BOLD),
                                    ),
                                    Span::raw(cleaned),
                                    Span::styled(
                                        promoted_suffix.to_string(),
                                        Style::default().fg(Color::Cyan),
                                    ),
                                ]));
                            } else {
                                lines.push(Line::from(Span::raw(format!("   {cleaned}"))));
                            }
                        }
                    }
                    Some(Err(err)) => {
                        let cleaned = escape_untrusted(err.trim_end_matches('\r'));
                        lines.push(Line::from(Span::styled(
                            format!("Error: {cleaned}"),
                            Style::default().fg(Color::Red),
                        )));
                    }
                }
            }
        }

        let inner_height = area.height.saturating_sub(2);
        let inner_width = area.width.saturating_sub(2).max(1);
        let max_scroll = wrapped_line_count(&lines, inner_width).saturating_sub(inner_height);
        let from_bottom = self.scroll_from_bottom.get().min(max_scroll);
        self.scroll_from_bottom.set(from_bottom);
        let scroll = max_scroll.saturating_sub(from_bottom);

        let widget = Paragraph::new(lines)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(Color::Magenta))
                    .title(title),
            )
            .wrap(Wrap { trim: false })
            .scroll((scroll, 0));

        frame.render_widget(widget, area);
    }
}
