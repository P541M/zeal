//! What clients show and send after a turn that did not complete.

use crate::{ServerEvent, TurnFailureKind};
use std::collections::VecDeque;

impl TurnFailureKind {
    /// Short heading for a turn that ended this way.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Auth => "Sign-in needed",
            Self::RateLimit => "Usage limit reached",
            Self::Interrupted => "Response stopped",
            Self::DaemonRestarted => "Zeal restarted",
            Self::Other => "Response failed",
        }
    }

    /// What happened in plain words, when the reason of the provider is hard to read.
    #[must_use]
    pub const fn explanation(self) -> Option<&'static str> {
        match self {
            Self::Auth => Some("The provider did not accept your sign-in or API key."),
            Self::RateLimit => Some("The provider accepts no more requests for now."),
            Self::Interrupted | Self::DaemonRestarted | Self::Other => None,
        }
    }
}

/// The prompt that continues a turn that did not complete.
#[must_use]
pub fn continue_prompt(ambiguous_tools: bool, affected_tools: &[String]) -> String {
    let mut prompt =
        "Continue from where you stopped. Do not repeat work that is already done.".to_string();
    if ambiguous_tools {
        prompt.push_str(&format!(
            " Some tools may not have finished (used: {}). Check the current state before you \
             run them again.",
            affected_tools.join(", ")
        ));
    }
    prompt
}

/// When a usage limit ends, relative to `now_unix`.
#[must_use]
pub fn reset_text(reset_at_unix: i64, now_unix: i64) -> String {
    let left = reset_at_unix.saturating_sub(now_unix);
    if left <= 0 {
        return "The limit should have reset by now".to_string();
    }
    let (days, hours, minutes, seconds) = (
        left / 86_400,
        left % 86_400 / 3_600,
        left % 3_600 / 60,
        left % 60,
    );
    let time = if days > 0 {
        format!("{days}d {hours}h")
    } else if hours > 0 {
        format!("{hours}h {minutes}m")
    } else if minutes > 0 {
        format!("{minutes}m {seconds}s")
    } else {
        format!("{seconds}s")
    };
    format!("Resets in {time}")
}

/// The messages of a session that wait for the running turn, as its events tell.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QueuedMessages {
    waiting: VecDeque<u64>,
    /// Earlier work has ended since the first message began to wait.
    next_may_start: bool,
}

impl QueuedMessages {
    /// Applies the next event of the session.
    pub fn apply(&mut self, event: &ServerEvent) {
        match event {
            ServerEvent::TurnQueued { user_seq, .. } => {
                if self.waiting.is_empty() {
                    self.next_may_start = false;
                }
                if !self.waiting.contains(user_seq) {
                    self.waiting.push_back(*user_seq);
                }
            }
            ServerEvent::AgentStateChanged { state } if state == "idle" => {
                self.next_may_start = true;
            }
            ServerEvent::AgentStateChanged { state } if state == "streaming" => {
                if std::mem::take(&mut self.next_may_start) {
                    self.waiting.pop_front();
                }
            }
            ServerEvent::TurnInterrupted { turn_seq, .. } => {
                self.waiting.retain(|seq| seq != turn_seq);
            }
            ServerEvent::TurnSummary { summary } => {
                self.waiting.retain(|seq| *seq > summary.turn_seq);
            }
            _ => {}
        }
    }

    #[must_use]
    pub fn contains(&self, user_seq: u64) -> bool {
        self.waiting.contains(&user_seq)
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.waiting.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.waiting.is_empty()
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(state: &str) -> ServerEvent {
        ServerEvent::AgentStateChanged {
            state: state.to_string(),
        }
    }

    #[test]
    fn a_message_waits_until_its_own_turn_starts() {
        let mut queue = QueuedMessages::default();
        for user_seq in [5, 6] {
            queue.apply(&ServerEvent::TurnQueued {
                user_seq,
                position: 1,
            });
        }
        // The turn that was already running can report its start late.
        queue.apply(&state("streaming"));
        assert_eq!(queue.len(), 2);

        queue.apply(&state("idle"));
        queue.apply(&state("streaming"));
        assert!(!queue.contains(5) && queue.contains(6));

        // Stopped before it ran.
        queue.apply(&ServerEvent::TurnInterrupted {
            turn_seq: 6,
            kind: TurnFailureKind::Interrupted,
            reason: String::new(),
            hint: None,
            reset_at_unix: None,
            has_partial_output: false,
            had_side_effects: false,
            ambiguous_tools: false,
            affected_tools: Vec::new(),
        });
        assert!(queue.is_empty());
    }

    #[test]
    fn a_reset_time_is_relative() {
        assert_eq!(reset_text(1_102, 1_000), "Resets in 1m 42s");
        assert_eq!(reset_text(8_200, 1_000), "Resets in 2h 0m");
        assert!(reset_text(999, 1_000).contains("by now"));
    }
}
