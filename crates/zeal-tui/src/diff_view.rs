//! Interactive hunk-by-hunk worktree diff review overlay (`Ctrl+D`).

use crate::theme::Theme;
use crate::trust_view::escape_untrusted;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use std::cell::Cell;
use std::collections::HashSet;
use zeal_protocol::{
    ClientCommand, CrossReviewSummary, DiffLineKind, FileDiff, FileDiffStatus, ReviewFinding,
    ReviewSeverity,
};

/// Pure UI state for reviewing and selectively merging hunks from a worktree.
#[derive(Debug, Default, Clone)]
pub struct DiffReviewState {
    pub worktree_id: Option<String>,
    pub files: Vec<FileDiff>,
    pub selected_hunks: HashSet<String>,
    pub review: Option<CrossReviewSummary>,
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
        self.review = None;
        self.cursor = 0;
        self.loaded = false;
        self.scroll.set(0);
    }

    /// Stores a cross-agent review result to render inline on matching `(file, line)` hunks.
    pub fn set_review(&mut self, review: CrossReviewSummary) {
        if self.worktree_id.as_deref() == Some(review.worktree_id.as_str()) {
            self.review = Some(review);
        }
    }

    /// Populates the state with a fresh diff, selecting all hunks by default.
    pub fn set_diff(&mut self, worktree_id: String, files: Vec<FileDiff>) {
        if self
            .review
            .as_ref()
            .is_some_and(|r| r.worktree_id != worktree_id)
        {
            self.review = None;
        }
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

    /// Builds the `RequestCrossReview` command for the currently reviewed worktree.
    #[must_use]
    pub fn request_review_command(&self, session_id: &str) -> Option<ClientCommand> {
        Some(ClientCommand::RequestCrossReview {
            session_id: session_id.to_string(),
            worktree_id: self.worktree_id.clone()?,
            reviewer_backend: None,
            reviewer_model: None,
        })
    }

    /// Builds the `AddressReviewFindings` command for the active cross-agent review.
    #[must_use]
    pub fn address_findings_command(&self, session_id: &str) -> Option<ClientCommand> {
        let review = self.review.as_ref()?;
        Some(ClientCommand::AddressReviewFindings {
            session_id: session_id.to_string(),
            review_id: review.id.clone(),
        })
    }

    /// Renders the diff review overlay into `area`.
    pub fn render(&self, frame: &mut Frame, area: Rect) {
        self.render_with_theme(frame, area, Theme::detect());
    }

    /// Renders the diff review overlay into `area` using `theme`.
    pub fn render_with_theme(&self, frame: &mut Frame, area: Rect, theme: Theme) {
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
                    theme.accent_bold(),
                )));

                // File-level findings or findings whose line falls outside displayed hunks.
                if let Some(ref review) = self.review {
                    let hunk_new_lines: HashSet<usize> = file
                        .hunks
                        .iter()
                        .flat_map(|h| {
                            let mut n = h.new_start;
                            h.lines.iter().filter_map(move |l| {
                                if l.kind == DiffLineKind::Remove {
                                    None
                                } else {
                                    let cur = n;
                                    n += 1;
                                    Some(cur)
                                }
                            })
                        })
                        .collect();
                    for finding in review.findings.iter().filter(|f| {
                        f.file == file.path
                            && match f.line {
                                None => true,
                                Some(line) => !hunk_new_lines.contains(&(line as usize)),
                            }
                    }) {
                        lines.push(render_finding_line(finding, theme));
                    }
                }

                for hunk in &file.hunks {
                    let is_cursor = hunk_idx == self.cursor;
                    let start_line = lines.len();
                    let checked = self.selected_hunks.contains(&hunk.id);
                    let marker = if is_cursor { "▶" } else { " " };
                    let box_str = if checked { "[x]" } else { "[ ]" };
                    let header_style = if is_cursor {
                        theme.selected()
                    } else {
                        theme.warning()
                    };
                    lines.push(Line::from(Span::styled(
                        format!(
                            "{marker} {box_str} @@ -{},{} +{},{} @@",
                            hunk.old_start, hunk.old_lines, hunk.new_start, hunk.new_lines
                        ),
                        header_style,
                    )));

                    let mut new_line_no = hunk.new_start;
                    for line in &hunk.lines {
                        let (prefix, style) = match line.kind {
                            DiffLineKind::Context => (" ", theme.detail()),
                            DiffLineKind::Add => ("+", theme.success()),
                            DiffLineKind::Remove => ("-", theme.error()),
                        };
                        lines.push(Line::from(Span::styled(
                            format!("    {prefix}{}", escape_untrusted(&line.content)),
                            style,
                        )));
                        if line.kind != DiffLineKind::Remove {
                            if let Some(ref review) = self.review {
                                for finding in review.findings.iter().filter(|f| {
                                    f.file == file.path
                                        && f.line.map(|n| n as usize) == Some(new_line_no)
                                }) {
                                    lines.push(render_finding_line(finding, theme));
                                }
                            }
                            new_line_no += 1;
                        }
                    }
                    if is_cursor {
                        focus_range = Some((start_line, lines.len()));
                    }
                    hunk_idx += 1;
                }
            }
            if let Some(ref review) = self.review {
                for finding in review
                    .findings
                    .iter()
                    .filter(|f| !self.files.iter().any(|file| file.path == f.file))
                {
                    lines.push(render_finding_line(finding, theme));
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
        let title = "Diff Review (Up/Down: hunk | Space: toggle | m: merge | r: review | f: fix | x: discard | Esc: close)";
        let widget = Paragraph::new(visible).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(theme.border_focus())
                .title(title),
        );
        frame.render_widget(widget, area);
    }
}

fn render_finding_line(finding: &ReviewFinding, theme: Theme) -> Line<'static> {
    let (label, style) = match finding.severity {
        ReviewSeverity::Critical => ("CRITICAL", theme.error_italic()),
        ReviewSeverity::Warning => ("WARN", theme.warning_italic()),
        ReviewSeverity::Info => ("INFO", theme.accent_italic()),
    };
    Line::from(Span::styled(
        format!("      ↳ [{label}] {}", escape_untrusted(&finding.comment)),
        style,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use zeal_protocol::{
        BackendKind, CrossReviewSummary, DiffHunk, DiffLine, ReviewFinding, ReviewSeverity,
    };

    #[test]
    fn diff_view_renders_inline_review_findings_and_emits_address_findings() {
        let mut state = DiffReviewState::default();
        state.set_diff(
            "wt-1".to_string(),
            vec![FileDiff {
                path: "src/lib.rs".to_string(),
                status: FileDiffStatus::Modified,
                hunks: vec![DiffHunk {
                    id: "h1".to_string(),
                    old_start: 10,
                    old_lines: 1,
                    new_start: 10,
                    new_lines: 2,
                    lines: vec![
                        DiffLine {
                            kind: DiffLineKind::Context,
                            content: "fn run() {".to_string(),
                        },
                        DiffLine {
                            kind: DiffLineKind::Add,
                            content: "    let x = 1;".to_string(),
                        },
                    ],
                }],
            }],
        );
        state.set_review(CrossReviewSummary {
            id: "rev-1".to_string(),
            session_id: "sess-1".to_string(),
            worktree_id: "wt-1".to_string(),
            author_backend: BackendKind::Claude,
            reviewer_backend: BackendKind::Codex,
            status: "completed".to_string(),
            findings: vec![ReviewFinding {
                file: "src/lib.rs".to_string(),
                line: Some(11),
                severity: ReviewSeverity::Warning,
                comment: "unused variable x".to_string(),
            }],
            created_at: 1_760_000_000,
        });

        let backend = TestBackend::new(100, 20);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal.draw(|f| state.render(f, f.area())).expect("draw");
        let buf = terminal.backend().buffer();
        let text: String = (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            text.contains("WARN") && text.contains("unused variable x"),
            "expected inline review finding in diff view:\n{text}"
        );

        assert_eq!(
            state.address_findings_command("sess-1"),
            Some(ClientCommand::AddressReviewFindings {
                session_id: "sess-1".to_string(),
                review_id: "rev-1".to_string(),
            })
        );
        assert_eq!(
            state.request_review_command("sess-1"),
            Some(ClientCommand::RequestCrossReview {
                session_id: "sess-1".to_string(),
                worktree_id: "wt-1".to_string(),
                reviewer_backend: None,
                reviewer_model: None,
            })
        );
    }

    #[test]
    fn diff_view_clears_stale_review_and_shows_out_of_hunk_findings() {
        let mut state = DiffReviewState::default();
        state.set_diff(
            "wt-1".to_string(),
            vec![FileDiff {
                path: "src/lib.rs".to_string(),
                status: FileDiffStatus::Modified,
                hunks: vec![DiffHunk {
                    id: "h1".to_string(),
                    old_start: 1,
                    old_lines: 1,
                    new_start: 1,
                    new_lines: 1,
                    lines: vec![DiffLine {
                        kind: DiffLineKind::Add,
                        content: "fn a() {}".to_string(),
                    }],
                }],
            }],
        );
        state.set_review(CrossReviewSummary {
            id: "rev-1".to_string(),
            session_id: "sess-1".to_string(),
            worktree_id: "wt-1".to_string(),
            author_backend: BackendKind::Claude,
            reviewer_backend: BackendKind::Codex,
            status: "completed".to_string(),
            findings: vec![ReviewFinding {
                file: "src/lib.rs".to_string(),
                line: Some(999),
                severity: ReviewSeverity::Critical,
                comment: "out of hunk note".to_string(),
            }],
            created_at: 1_760_000_000,
        });

        let backend = TestBackend::new(100, 20);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal.draw(|f| state.render(f, f.area())).expect("draw");
        let buf = terminal.backend().buffer();
        let text: String = (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            text.contains("out of hunk note"),
            "out-of-hunk finding must still render:\n{text}"
        );

        // Switching to wt-2 must clear wt-1's review.
        state.set_diff("wt-2".to_string(), vec![]);
        assert!(state.review.is_none());
    }
}
