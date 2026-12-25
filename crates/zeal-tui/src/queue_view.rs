//! Background task queue & delegated subagents drawer (`Ctrl+Q`).

use crate::trust_view::escape_untrusted;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use zeal_protocol::{ClientCommand, SubagentSummary, TaskStatus, TaskSummary};

use std::cell::Cell;

/// Pure UI state for the `Ctrl+Q` Task Queue & Subagents drawer.
#[derive(Debug, Default, Clone)]
pub struct QueueDrawerState {
    pub tasks: Vec<TaskSummary>,
    pub subagents: Vec<SubagentSummary>,
    pub cursor: usize,
    pub scroll: Cell<usize>,
}

impl QueueDrawerState {
    /// Replaces the displayed task list and clamps `cursor`.
    pub fn set_tasks(&mut self, tasks: Vec<TaskSummary>) {
        self.tasks = tasks;
        self.cursor = self.cursor.min(self.tasks.len().saturating_sub(1));
    }

    /// Inserts or updates a delegated subagent entry.
    pub fn upsert_subagent(&mut self, agent: SubagentSummary) {
        if let Some(existing) = self
            .subagents
            .iter_mut()
            .find(|a| a.agent_id == agent.agent_id)
        {
            *existing = agent;
        } else {
            self.subagents.push(agent);
        }
    }

    /// Moves selection upward by one task row.
    pub fn move_up(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    /// Moves selection downward by one task row.
    pub fn move_down(&mut self) {
        self.cursor = (self.cursor + 1).min(self.tasks.len().saturating_sub(1));
    }

    /// Builds a `CancelTask` command for the currently selected task.
    #[must_use]
    pub fn cancel_selected_command(&self) -> Option<ClientCommand> {
        let task = self.tasks.get(self.cursor)?;
        Some(ClientCommand::CancelTask {
            task_id: task.id.clone(),
        })
    }

    /// Returns the session ID to attach to when pressing `Enter` on a task.
    #[must_use]
    pub fn selected_session_id(&self) -> Option<String> {
        self.tasks.get(self.cursor)?.session_id.clone()
    }

    /// Renders the queue drawer overlay into `area`.
    pub fn render(&self, frame: &mut Frame, area: Rect) {
        frame.render_widget(Clear, area);

        let mut lines: Vec<Line<'static>> = Vec::new();
        if self.tasks.is_empty() {
            lines.push(Line::from("No queued background tasks."));
        } else {
            lines.push(Line::from(Span::styled(
                "Background Tasks",
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            )));
            for (idx, task) in self.tasks.iter().enumerate() {
                let is_cursor = idx == self.cursor;
                let marker = if is_cursor { "▶" } else { " " };
                let (status_label, status_color) = match task.status {
                    TaskStatus::Queued => ("queued", Color::Gray),
                    TaskStatus::Running => ("running", Color::Cyan),
                    TaskStatus::Parked => ("parked", Color::Yellow),
                    TaskStatus::Done => ("done", Color::Green),
                    TaskStatus::Failed => ("failed", Color::Red),
                    TaskStatus::Cancelled => ("cancelled", Color::DarkGray),
                };
                let backend = task
                    .backend
                    .map_or("auto", zeal_protocol::BackendKind::as_str);
                let wt = task.worktree_id.as_deref().unwrap_or("local");
                let prompt = escape_untrusted(task.prompt.lines().next().unwrap_or(""));
                let row_style = if is_cursor {
                    Style::default()
                        .fg(Color::Black)
                        .bg(Color::Cyan)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(status_color)
                };
                lines.push(Line::from(Span::styled(
                    format!(
                        "{marker} [{status_label:<9}] {} ({backend}, {wt}) — {prompt}",
                        escape_untrusted(&task.id)
                    ),
                    row_style,
                )));
            }
        }

        if !self.subagents.is_empty() {
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "Subagents",
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            )));
            for agent in &self.subagents {
                let wt = agent.worktree_id.as_deref().unwrap_or("shared");
                lines.push(Line::from(Span::styled(
                    format!(
                        "  [{}] {} ({}, {wt})",
                        escape_untrusted(&agent.status),
                        escape_untrusted(&agent.agent_id),
                        agent.backend.as_str(),
                    ),
                    Style::default().fg(Color::Gray),
                )));
            }
        }

        let inner_height = usize::from(area.height.saturating_sub(2));
        let max_scroll = lines.len().saturating_sub(inner_height);
        let mut scroll = self.scroll.get().min(max_scroll);
        if !self.tasks.is_empty() && inner_height > 0 {
            let cursor_line = 1 + self.cursor;
            if cursor_line < scroll {
                scroll = cursor_line;
            } else if cursor_line >= scroll + inner_height {
                scroll = cursor_line + 1 - inner_height;
            }
            scroll = scroll.min(max_scroll);
        }
        self.scroll.set(scroll);

        let title = "Task Queue (Up/Down: select | c: cancel | Enter: attach | Esc: close)";
        let widget = Paragraph::new(lines)
            .scroll((u16::try_from(scroll).unwrap_or(u16::MAX), 0))
            .block(Block::default().borders(Borders::ALL).title(title));
        frame.render_widget(widget, area);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use zeal_protocol::{AutonomyMode, BackendKind, TaskIsolation};

    fn sample_task(id: &str, status: TaskStatus, prompt: &str) -> TaskSummary {
        TaskSummary {
            id: id.to_string(),
            workspace_root: ".".to_string(),
            prompt: prompt.to_string(),
            backend: Some(BackendKind::Codex),
            acp_agent: None,
            isolation: TaskIsolation::Worktree,
            autonomy_mode: AutonomyMode::AutoWorkspace,
            status,
            session_id: Some(format!("sess-{id}")),
            worktree_id: Some(format!("wt-{id}")),
            error: None,
            created_at: 1_760_000_000,
            finished_at: None,
        }
    }

    #[test]
    fn queue_drawer_renders_task_statuses_and_emits_cancel() {
        let mut drawer = QueueDrawerState::default();
        drawer.set_tasks(vec![
            sample_task("t1", TaskStatus::Running, "refactor parser"),
            sample_task("t2", TaskStatus::Parked, "awaiting approval"),
            sample_task("t3", TaskStatus::Done, "shipped feature"),
        ]);
        drawer.move_down();

        assert_eq!(
            drawer.cancel_selected_command(),
            Some(ClientCommand::CancelTask {
                task_id: "t2".to_string(),
            })
        );
        assert_eq!(drawer.selected_session_id().as_deref(), Some("sess-t2"));

        let backend = TestBackend::new(100, 15);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal.draw(|f| drawer.render(f, f.area())).expect("draw");
        let buf = terminal.backend().buffer();
        let text: String = (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");

        assert!(text.contains("running"), "missing running:\n{text}");
        assert!(text.contains("parked"), "missing parked:\n{text}");
        assert!(text.contains("done"), "missing done:\n{text}");
        assert!(
            text.contains("awaiting approval"),
            "missing prompt:\n{text}"
        );
    }

    #[test]
    fn queue_drawer_scrolls_long_task_list_to_keep_cursor_visible() {
        let mut drawer = QueueDrawerState::default();
        let tasks: Vec<TaskSummary> = (0..30)
            .map(|i| {
                sample_task(
                    &format!("t-{i:02}"),
                    TaskStatus::Queued,
                    &format!("job {i:02}"),
                )
            })
            .collect();
        drawer.set_tasks(tasks);
        for _ in 0..25 {
            drawer.move_down();
        }

        let render_text = |d: &QueueDrawerState| -> String {
            let backend = TestBackend::new(100, 10);
            let mut terminal = Terminal::new(backend).expect("terminal");
            terminal.draw(|f| d.render(f, f.area())).expect("draw");
            let buf = terminal.backend().buffer();
            (0..buf.area.height)
                .map(|y| {
                    (0..buf.area.width)
                        .map(|x| buf[(x, y)].symbol())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };

        let bottom = render_text(&drawer);
        assert!(
            bottom.contains("job 25"),
            "expected selected task 25 visible:\n{bottom}"
        );
        assert!(
            !bottom.contains("job 00"),
            "expected task 00 scrolled out of view:\n{bottom}"
        );

        for _ in 0..25 {
            drawer.move_up();
        }
        let top = render_text(&drawer);
        assert!(
            top.contains("job 00"),
            "expected task 00 visible after scrolling up:\n{top}"
        );
    }
}
