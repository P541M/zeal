//! Interactive hunk-by-hunk worktree diff review overlay (`Ctrl+D`).

use crate::trust_view::escape_untrusted;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use std::cell::Cell;
use std::collections::HashSet;
use zeal_protocol::{ClientCommand, DiffLineKind, FileDiff, FileDiffStatus};

/// Pure UI state for reviewing and selectively merging hunks from a worktree.
#[derive(Debug, Default, Clone)]
pub struct DiffReviewState {
    pub worktree_id: Option<String>,
    pub files: Vec<FileDiff>,
    pub selected_hunks: HashSet<String>,
    pub cursor: usize,
    pub loaded: bool,
    scroll: Cell<usize>,
}

impl DiffReviewState {
    /// Resets the review state before a fresh `ListWorktrees` / `GetWorktreeDiff`.
    pub fn reset(&mut self) {
        self.worktree_id = None;
        self.files.clear();
        self.selected_hunks.clear();
        self.cursor = 0;
        self.loaded = false;
        self.scroll.set(0);
    }

    /// Populates the state with a fresh diff, selecting all hunks by default.
    pub fn set_diff(&mut self, worktree_id: String, files: Vec<FileDiff>) {
        self.worktree_id = Some(worktree_id);
        self.selected_hunks = files
            .iter()
            .flat_map(|f| f.hunks.iter().map(|h| h.id.clone()))
            .collect();
        self.files = files;
        self.cursor = 0;
        self.loaded = true;
        self.scroll.set(0);
    }

    /// Total number of selectable hunks across all files.
    #[must_use]
    pub fn hunk_count(&self) -> usize {
        self.files.iter().map(|f| f.hunks.len()).sum()
    }

    /// Moves the hunk selection cursor upward.
    pub fn move_up(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    /// Moves the hunk selection cursor downward.
    pub fn move_down(&mut self) {
        let count = self.hunk_count();
        self.cursor = (self.cursor + 1).min(count.saturating_sub(1));
    }

    /// Toggles accept/reject for the currently focused hunk.
    pub fn toggle_current(&mut self) {
        let Some(id) = self.current_hunk_id().map(str::to_string) else {
            return;
        };
        if !self.selected_hunks.remove(&id) {
            self.selected_hunks.insert(id);
        }
    }

    fn current_hunk_id(&self) -> Option<&str> {
        let mut idx = 0usize;
        for file in &self.files {
            for hunk in &file.hunks {
                if idx == self.cursor {
                    return Some(hunk.id.as_str());
                }
                idx += 1;
            }
        }
        None
    }

    /// Builds the `ApplyWorktreeHunks` command for the currently selected hunks.
    #[must_use]
    pub fn apply_command(&self) -> Option<ClientCommand> {
        let worktree_id = self.worktree_id.clone()?;
        let selected_hunk_ids: Vec<String> = self
            .files
            .iter()
            .flat_map(|f| f.hunks.iter())
            .filter(|h| self.selected_hunks.contains(&h.id))
            .map(|h| h.id.clone())
            .collect();
        if selected_hunk_ids.is_empty() {
            return None;
        }
        Some(ClientCommand::ApplyWorktreeHunks {
            worktree_id,
            selected_hunk_ids,
        })
    }

    /// Builds the `RemoveWorktree` command discarding the reviewed worktree.
    #[must_use]
    pub fn remove_command(&self) -> Option<ClientCommand> {
        Some(ClientCommand::RemoveWorktree {
            worktree_id: self.worktree_id.clone()?,
            force: true,
        })
    }

    /// Renders the diff review overlay into `area`.
    pub fn render(&self, frame: &mut Frame, area: Rect) {
        frame.render_widget(Clear, area);

        let mut lines: Vec<Line<'static>> = Vec::new();
        let mut focus_range: Option<(usize, usize)> = None;
        if !self.loaded {
            lines.push(Line::from("loading worktree diff…"));
        } else if self.worktree_id.is_none() {
            lines.push(Line::from("no active worktree for this session"));
        } else if self.files.is_empty() {
            lines.push(Line::from(format!(
                "worktree {}: no changes",
                escape_untrusted(self.worktree_id.as_deref().unwrap_or(""))
            )));
        } else {
            let mut hunk_idx = 0usize;
            for file in &self.files {
                let status_tag = match file.status {
                    FileDiffStatus::Added => "A",
                    FileDiffStatus::Modified => "M",
                    FileDiffStatus::Deleted => "D",
                };
                lines.push(Line::from(Span::styled(
                    format!("[{status_tag}] {}", escape_untrusted(&file.path)),
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                )));

                for hunk in &file.hunks {
                    let is_cursor = hunk_idx == self.cursor;
                    let start_line = lines.len();
                    let checked = self.selected_hunks.contains(&hunk.id);
                    let marker = if is_cursor { "▶" } else { " " };
                    let box_str = if checked { "[x]" } else { "[ ]" };
                    let header_style = if is_cursor {
                        Style::default()
                            .fg(Color::Black)
                            .bg(Color::Cyan)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(Color::Yellow)
                    };
                    lines.push(Line::from(Span::styled(
                        format!(
                            "{marker} {box_str} @@ -{},{} +{},{} @@",
                            hunk.old_start, hunk.old_lines, hunk.new_start, hunk.new_lines
                        ),
                        header_style,
                    )));

                    for line in &hunk.lines {
                        let (prefix, color) = match line.kind {
                            DiffLineKind::Context => (" ", Color::Gray),
                            DiffLineKind::Add => ("+", Color::Green),
                            DiffLineKind::Remove => ("-", Color::Red),
                        };
                        lines.push(Line::from(Span::styled(
                            format!("    {prefix}{}", escape_untrusted(&line.content)),
                            Style::default().fg(color),
                        )));
                    }
                    if is_cursor {
                        focus_range = Some((start_line, lines.len()));
                    }
                    hunk_idx += 1;
                }
            }
        }

        let max_lines = usize::from(area.height.saturating_sub(2)).max(1);
        let max_scroll = lines.len().saturating_sub(max_lines);
        let mut scroll = self.scroll.get().min(max_scroll);
        if let Some((start, end)) = focus_range {
            if start < scroll {
                scroll = start;
            } else if end > scroll + max_lines {
                scroll = end.saturating_sub(max_lines).min(start);
            }
        }
        scroll = scroll.min(max_scroll);
        self.scroll.set(scroll);
        let visible: Vec<Line<'static>> = lines.into_iter().skip(scroll).take(max_lines).collect();
        let title =
            "Diff Review (Up/Down: hunk | Space: toggle | m: merge | x: discard | Esc: close)";
        let widget =
            Paragraph::new(visible).block(Block::default().borders(Borders::ALL).title(title));
        frame.render_widget(widget, area);
    }
}
