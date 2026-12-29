//! Background task queue & delegated subagents drawer (`Ctrl+Q`).

use crate::theme::Theme;
use crate::trust_view::escape_untrusted;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use zeal_protocol::{ClientCommand, SubagentStatus, SubagentSummary, TaskStatus, TaskSummary};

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
    fn total_items(&self) -> usize {
        self.tasks.len() + self.subagents.len()
    }

    fn clamp_cursor(&mut self) {
        self.cursor = self.cursor.min(self.total_items().saturating_sub(1));
    }

    /// Replaces the displayed task list and clamps `cursor`.
    pub fn set_tasks(&mut self, tasks: Vec<TaskSummary>) {
        self.tasks = tasks;
        self.clamp_cursor();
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
        self.clamp_cursor();
    }

    /// Moves selection upward by one row across tasks and subagents.
    pub fn move_up(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    /// Moves selection downward by one row across tasks and subagents.
    pub fn move_down(&mut self) {
        self.cursor = (self.cursor + 1).min(self.total_items().saturating_sub(1));
    }

    /// Builds a `CancelTask` or targeted `CancelAgent` command for the selected row.
    #[must_use]
    pub fn cancel_selected_command(&self) -> Option<ClientCommand> {
        if let Some(task) = self.tasks.get(self.cursor) {
            return Some(ClientCommand::CancelTask {
                task_id: task.id.clone(),
            });
        }
        let agent_idx = self.cursor.checked_sub(self.tasks.len())?;
        let agent = self.subagents.get(agent_idx)?;
        agent
            .status
            .is_running()
            .then(|| ClientCommand::CancelAgent {
                session_id: agent.session_id.clone(),
                agent_id: agent.agent_id.clone(),
            })
    }

    /// Returns the session ID to attach to when pressing `Enter` on a task or subagent.
    #[must_use]
    pub fn selected_session_id(&self) -> Option<String> {
        if let Some(task) = self.tasks.get(self.cursor) {
            return task.session_id.clone();
        }
        let agent_idx = self.cursor.checked_sub(self.tasks.len())?;
        self.subagents.get(agent_idx).map(|a| a.session_id.clone())
    }

    /// Renders the queue drawer overlay into `area`.
    pub fn render(&self, frame: &mut Frame, area: Rect) {
        self.render_with_theme(frame, area, Theme::detect());
    }

    /// Renders the queue drawer overlay into `area` using `theme`.
    pub fn render_with_theme(&self, frame: &mut Frame, area: Rect, theme: Theme) {
        frame.render_widget(Clear, area);

        let mut lines: Vec<Line<'static>> = Vec::new();
        let mut cursor_line = 0usize;
        if self.tasks.is_empty() {
            lines.push(Line::from("No queued background tasks."));
        } else {
            lines.push(Line::from(Span::styled(
                "Background Tasks",
                theme.accent_bold(),
            )));
            for (idx, task) in self.tasks.iter().enumerate() {
                let is_cursor = idx == self.cursor;
                if is_cursor {
                    cursor_line = lines.len();
                }
                let marker = if is_cursor { "▶" } else { " " };
                let (status_label, status_style) = match task.status {
                    TaskStatus::Queued => ("queued", theme.detail()),
                    TaskStatus::Running => ("running", theme.accent()),
                    TaskStatus::Parked => ("waiting approval", theme.warning()),
                    TaskStatus::Done => ("done", theme.success()),
                    TaskStatus::Failed => ("failed", theme.error()),
                    TaskStatus::Cancelled => ("cancelled", theme.muted()),
                };
                let backend = task
                    .backend
                    .map_or("auto", zeal_protocol::BackendKind::as_str);
                let wt = task.worktree_id.as_deref().unwrap_or("local");
                let prompt = escape_untrusted(task.prompt.lines().next().unwrap_or(""));
                let err_suffix = (task.status == TaskStatus::Failed)
                    .then_some(task.error.as_deref())
                    .flatten()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|e| format!(" [err: {}]", escape_untrusted(e)))
                    .unwrap_or_default();
                let row_style = if is_cursor {
                    theme.selected()
                } else {
                    status_style
                };
                lines.push(Line::from(Span::styled(
                    format!(
                        "{marker} [{status_label}] {} ({backend}, {wt}) — {prompt}{err_suffix}",
                        escape_untrusted(&task.id)
                    ),
                    row_style,
                )));
            }
        }

        if !self.subagents.is_empty() {
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled("Subagents", theme.accent_bold())));
            for (idx, agent) in self.subagents.iter().enumerate() {
                let item_idx = self.tasks.len() + idx;
                let is_cursor = item_idx == self.cursor;
                if is_cursor {
                    cursor_line = lines.len();
                }
                let marker = if is_cursor { "▶" } else { " " };
                let (status_label, status_style) = match agent.status {
                    SubagentStatus::Running => ("running", theme.accent()),
                    SubagentStatus::Completed => ("completed", theme.success()),
                    SubagentStatus::Failed => ("failed", theme.error()),
                    SubagentStatus::Cancelled => ("cancelled", theme.muted()),
                };
                let wt = agent.worktree_id.as_deref().unwrap_or("shared");
                let task_text = if !agent.prompt.trim().is_empty() {
                    escape_untrusted(agent.prompt.lines().next().unwrap_or(""))
                } else {
                    escape_untrusted(&agent.agent_id)
                };
                let err_suffix = (agent.status == SubagentStatus::Failed)
                    .then_some(agent.error.as_deref())
                    .flatten()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|e| format!(" [err: {}]", escape_untrusted(e)))
                    .unwrap_or_default();
                let row_style = if is_cursor {
                    theme.selected()
                } else {
                    status_style
                };
                lines.push(Line::from(Span::styled(
                    format!(
                        "{marker} [{status_label}] {} ({}, {wt}) — {task_text}{err_suffix}",
                        escape_untrusted(&agent.agent_id),
                        agent.backend.as_str(),
                    ),
                    row_style,
                )));
            }
        }

        let inner_height = usize::from(area.height.saturating_sub(2));
        let max_scroll = lines.len().saturating_sub(inner_height);
        let mut scroll = self.scroll.get().min(max_scroll);
        if self.total_items() > 0 && inner_height > 0 {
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
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(theme.border_focus())
                    .title(title),
            );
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
        assert!(
            text.contains("waiting approval"),
            "missing waiting approval:\n{text}"
        );
        assert!(text.contains("done"), "missing done:\n{text}");
        assert!(
            text.contains("awaiting approval"),
            "missing prompt:\n{text}"
        );

        // Moving into subagents emits targeted CancelAgent for running subagents.
        drawer.upsert_subagent(SubagentSummary {
            agent_id: "ag-42".to_string(),
            parent_agent_id: None,
            session_id: "sess-parent".to_string(),
            backend: BackendKind::Claude,
            model: None,
            acp_agent: None,
            worktree_id: None,
            branch: None,
            autonomy_mode: AutonomyMode::Plan,
            status: SubagentStatus::Running,
            prompt: "audit auth flow".to_string(),
            summary: None,
            error: None,
            diff_stat: None,
            plan: Vec::new(),
            recent_activity: Vec::new(),
            created_at: 1_760_000_001,
            finished_at: None,
        });
        drawer.move_down();
        drawer.move_down();
        assert_eq!(
            drawer.cancel_selected_command(),
            Some(ClientCommand::CancelAgent {
                session_id: "sess-parent".to_string(),
                agent_id: "ag-42".to_string(),
            })
        );
        assert_eq!(drawer.selected_session_id().as_deref(), Some("sess-parent"));

        let mono_backend = TestBackend::new(100, 15);
        let mut mono_terminal = Terminal::new(mono_backend).expect("mono terminal");
        mono_terminal
            .draw(|f| drawer.render_with_theme(f, f.area(), Theme::monochrome()))
            .expect("mono draw");
        let mbuf = mono_terminal.backend().buffer();
        let mtext: String = (0..mbuf.area.height)
            .map(|y| {
                (0..mbuf.area.width)
                    .map(|x| mbuf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            mtext.contains("audit auth flow"),
            "missing subagent prompt:\n{mtext}"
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
