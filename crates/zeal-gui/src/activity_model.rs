//! Pure headless view-model helpers for structured task plans, delegated
//! subagent progress, and background task display labels.

use zeal_protocol::{BackendKind, PlanEntry, PlanEntryStatus, SubagentStatus, TaskStatus};

/// High-level outcome of the active session's latest turn.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum SessionTurnOutcome {
    #[default]
    Idle,
    Working,
    WaitingApproval {
        count: usize,
    },
    Completed,
    Failed {
        message: String,
    },
    Interrupted,
    Cancelled,
}

/// Discrete step counts for a [`SessionPlanState`]. Never computes percentages.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PlanCounts {
    pub completed: usize,
    pub in_progress: usize,
    pub pending: usize,
    pub failed: usize,
    pub cancelled: usize,
    pub total: usize,
}

/// Structured step-by-step plan state for a session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionPlanState {
    pub explanation: Option<String>,
    pub entries: Vec<PlanEntry>,
    pub expanded: bool,
}

impl SessionPlanState {
    /// Returns `true` when no structured plan entries have been reported.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Clears all plan entries and collapses the strip.
    pub fn clear(&mut self) {
        self.explanation = None;
        self.entries.clear();
        self.expanded = false;
    }

    /// Computes discrete step counts by status.
    #[must_use]
    pub fn counts(&self) -> PlanCounts {
        let mut counts = PlanCounts {
            total: self.entries.len(),
            ..PlanCounts::default()
        };
        for entry in &self.entries {
            match entry.status {
                PlanEntryStatus::Completed => counts.completed += 1,
                PlanEntryStatus::InProgress => counts.in_progress += 1,
                PlanEntryStatus::Pending => counts.pending += 1,
                PlanEntryStatus::Failed => counts.failed += 1,
                PlanEntryStatus::Cancelled => counts.cancelled += 1,
            }
        }
        counts
    }

    /// Returns the label of the first in-progress step (`active_form` if set, else `content`).
    #[must_use]
    pub fn active_step_label(&self) -> Option<&str> {
        self.entries
            .iter()
            .find(|e| e.status == PlanEntryStatus::InProgress)
            .map(|e| {
                e.active_form
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(e.content.as_str())
            })
    }

    /// Formats a concise discrete summary without inventing percentages.
    /// Returns `None` when no plan entries exist.
    #[must_use]
    pub fn summary_label(&self) -> Option<String> {
        if self.entries.is_empty() {
            return None;
        }
        let c = self.counts();
        let mut parts = Vec::new();
        if c.completed == c.total {
            parts.push(format!("{} of {} completed", c.completed, c.total));
        } else {
            let noun = if c.total == 1 { "step" } else { "steps" };
            parts.push(format!("{} of {} {noun}", c.completed, c.total));
        }
        if c.failed > 0 {
            parts.push(format!("{} failed", c.failed));
        } else if let Some(active) = self.active_step_label() {
            parts.push(first_line_preview(active, 60));
        }
        Some(parts.join(" · "))
    }
}

/// Human-readable backend label (e.g. `"Codex"`, `"Claude"`, `"Native"`, `"ACP: gemini"`).
#[must_use]
pub fn backend_display_label(backend: BackendKind, acp_agent: Option<&str>) -> String {
    match backend {
        BackendKind::Native => "Native".to_string(),
        BackendKind::Claude => "Claude".to_string(),
        BackendKind::Codex => "Codex".to_string(),
        BackendKind::Echo => "Echo".to_string(),
        BackendKind::Acp => match acp_agent.map(str::trim).filter(|s| !s.is_empty()) {
            Some(agent) => format!("ACP: {agent}"),
            None => "ACP".to_string(),
        },
    }
}

/// Plain-language status label for a delegated subagent.
#[must_use]
pub const fn subagent_status_label(status: SubagentStatus) -> &'static str {
    match status {
        SubagentStatus::Running => "Running",
        SubagentStatus::Completed => "Completed",
        SubagentStatus::Failed => "Failed",
        SubagentStatus::Cancelled => "Cancelled",
    }
}

/// Plain-language status label for a background queue task.
#[must_use]
pub const fn task_status_label(status: TaskStatus) -> &'static str {
    match status {
        TaskStatus::Queued => "Queued",
        TaskStatus::Running => "Running",
        TaskStatus::Parked => "Waiting approval",
        TaskStatus::Done => "Done",
        TaskStatus::Failed => "Failed",
        TaskStatus::Cancelled => "Cancelled",
    }
}

/// Plain-language status label for a structured plan entry.
#[must_use]
pub const fn plan_status_label(status: PlanEntryStatus) -> &'static str {
    match status {
        PlanEntryStatus::Pending => "Pending",
        PlanEntryStatus::InProgress => "In progress",
        PlanEntryStatus::Completed => "Done",
        PlanEntryStatus::Failed => "Failed",
        PlanEntryStatus::Cancelled => "Cancelled",
    }
}

/// Extracts a trimmed single-line preview capped at `max_chars` Unicode scalar values.
#[must_use]
pub fn first_line_preview(text: &str, max_chars: usize) -> String {
    let first = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    if first.chars().count() <= max_chars {
        return first.to_string();
    }
    let keep = max_chars.saturating_sub(1);
    let mut out: String = first.chars().take(keep).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_summary_never_invents_percentages_and_hides_when_empty() {
        let mut plan = SessionPlanState::default();
        assert_eq!(plan.summary_label(), None);

        plan.entries = vec![
            PlanEntry {
                content: "Audit store".to_string(),
                status: PlanEntryStatus::Completed,
                active_form: None,
            },
            PlanEntry {
                content: "Wire daemon replay".to_string(),
                status: PlanEntryStatus::InProgress,
                active_form: Some("Wiring daemon replay".to_string()),
            },
            PlanEntry {
                content: "Verify tests".to_string(),
                status: PlanEntryStatus::Pending,
                active_form: None,
            },
        ];
        let summary = plan.summary_label().expect("summary");
        assert_eq!(summary, "1 of 3 steps · Wiring daemon replay");
        assert!(!summary.contains('%'));
    }

    #[test]
    fn task_and_subagent_labels_use_plain_language() {
        assert_eq!(task_status_label(TaskStatus::Parked), "Waiting approval");
        assert_eq!(
            subagent_status_label(SubagentStatus::Cancelled),
            "Cancelled"
        );
        assert_eq!(
            backend_display_label(BackendKind::Acp, Some("gemini")),
            "ACP: gemini"
        );
    }
}
