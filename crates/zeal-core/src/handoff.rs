//! Deterministic, zero-LLM mid-session backend handoff bundles (D13).

use crate::store::SessionRecord;
use std::collections::HashSet;
use zeal_protocol::{BackendKind, EventEnvelope, ServerEvent, redact_secrets};

/// Maximum serialized byte size of a generated handoff Markdown bundle (16 KiB).
pub const MAX_HANDOFF_BYTES: usize = 16 * 1024;

/// Maximum number of recent user turns included in the bundle.
const MAX_RECENT_USER_TURNS: usize = 5;

/// Maximum number of deduplicated tool/file entries included in the bundle.
const MAX_TOOLS_TOUCHED: usize = 20;

// Limits of the parts, so a long one cannot push the others out of the bundle.
const MAX_GOAL_CHARS: usize = 2_000;
const MAX_TURN_CHARS: usize = 800;
const MAX_TOOL_CHARS: usize = 200;
const MAX_DIFF_STAT_CHARS: usize = 2_000;
const MAX_REPLY_CHARS: usize = 3_000;

/// The first `max` characters of `text`.
fn start_of(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((end, _)) => format!("{} [...]", &text[..end]),
        None => text.to_string(),
    }
}

/// The last `max` characters of `text`.
fn end_of(text: &str, max: usize) -> String {
    let excess = text.chars().count().saturating_sub(max);
    match text.char_indices().nth(excess) {
        Some((start, _)) if excess > 0 => format!("[...] {}", &text[start..]),
        _ => text.to_string(),
    }
}

/// Persisted record of a mid-session backend handoff (`handoffs` table).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffRecord {
    pub id: String,
    pub session_id: String,
    pub from_backend: BackendKind,
    pub to_backend: BackendKind,
    pub reason: String,
    pub summary_md: String,
    pub created_at: i64,
}

/// Builds a deterministic, secret-redacted, byte-bounded Markdown handoff bundle
/// from a session's **non-superseded** events (`superseded_by_checkpoint_id IS NULL`)
/// without making any LLM API call.
#[must_use]
pub fn build_handoff_bundle(
    session: &SessionRecord,
    active_events: &[EventEnvelope],
    git_diff_stat: Option<&str>,
    reason: &str,
) -> String {
    let mut user_turns: Vec<&str> = Vec::new();
    let mut tools_seen: HashSet<String> = HashSet::new();
    let mut tools_touched: Vec<String> = Vec::new();
    let mut last_assistant = String::new();
    let mut reply_ended = false;
    let mut interrupted = None;

    for env in active_events {
        match &env.event {
            ServerEvent::UserMessage { content } => {
                user_turns.push(content.as_str());
                // Kept until there is a new reply: a turn that hits a limit has none.
                reply_ended = true;
            }
            ServerEvent::TurnInterrupted {
                reason,
                ambiguous_tools,
                affected_tools,
                ..
            } => interrupted = Some((reason, *ambiguous_tools, affected_tools)),
            ServerEvent::TurnCompleted => interrupted = None,
            ServerEvent::ToolCallStarted {
                tool_name,
                input_summary,
                ..
            } => {
                let entry = if input_summary.trim().is_empty() {
                    tool_name.clone()
                } else {
                    format!("{tool_name}: {}", input_summary.trim())
                };
                if tools_seen.insert(entry.clone()) {
                    tools_touched.push(entry);
                }
            }
            ServerEvent::TokenDelta { text } => {
                if std::mem::take(&mut reply_ended) {
                    last_assistant.clear();
                }
                last_assistant.push_str(text);
            }
            _ => {}
        }
    }

    // Secrets are removed before anything is cut, so no part of one can remain.
    let part = |text: &str| redact_secrets(text.trim());
    let mut md = String::new();
    md.push_str("## Session Handoff\n\n");
    md.push_str(&format!("- **Session:** {}\n", session.title.trim()));
    md.push_str(&format!(
        "- **Workspace:** `{}`\n",
        session.workspace_root.trim()
    ));
    md.push_str(&format!(
        "- **From backend:** `{}`\n",
        session.active_backend.as_str()
    ));
    md.push_str(&format!("- **Reason:** {}\n", reason.trim()));

    if let Some(goal) = user_turns.first() {
        md.push_str("\n### Goal\n\n");
        md.push_str(&start_of(&part(goal), MAX_GOAL_CHARS));
        md.push('\n');
    }

    if !user_turns.is_empty() {
        let start = user_turns.len().saturating_sub(MAX_RECENT_USER_TURNS);
        md.push_str("\n### Recent User Turns\n\n");
        for turn in &user_turns[start..] {
            let line = start_of(&part(turn), MAX_TURN_CHARS).replace('\n', " ");
            md.push_str(&format!("- {line}\n"));
        }
    }

    if let Some((reason, ambiguous, tools)) = interrupted {
        md.push_str("\n### Last Turn Status\n\n");
        md.push_str("The last turn did not complete: ");
        md.push_str(&start_of(&part(reason), MAX_TURN_CHARS).replace('\n', " "));
        md.push('\n');
        if !tools.is_empty() {
            let result = if ambiguous {
                "Some may not have finished, so their result is unknown."
            } else {
                "They finished."
            };
            md.push_str(&format!(
                "Tools that can change something ran: {}. {result} Check the current state \
                 before you repeat any of them.\n",
                part(&tools.join(", "))
            ));
        }
    }

    if !tools_touched.is_empty() {
        let start = tools_touched.len().saturating_sub(MAX_TOOLS_TOUCHED);
        md.push_str("\n### Recent Tools & Files Touched\n\n");
        for item in &tools_touched[start..] {
            md.push_str(&format!("- `{}`\n", start_of(&part(item), MAX_TOOL_CHARS)));
        }
    }

    if let Some(stat) = git_diff_stat.map(str::trim).filter(|s| !s.is_empty()) {
        md.push_str("\n### Git Diff Stat\n\n```text\n");
        // The totals are on the last line.
        md.push_str(&end_of(&part(stat), MAX_DIFF_STAT_CHARS));
        md.push_str("\n```\n");
    }

    let assistant_trimmed = last_assistant.trim();
    if !assistant_trimmed.is_empty() {
        md.push_str("\n### Last Assistant Summary\n\n");
        md.push_str(&end_of(&part(assistant_trimmed), MAX_REPLY_CHARS));
        md.push('\n');
    }

    // Redact BEFORE truncating and once more after truncating so no secret
    // crossing the 16 KiB boundary can ever leak.
    let redacted = redact_secrets(&md);
    if redacted.len() <= MAX_HANDOFF_BYTES {
        return redacted;
    }

    let suffix = "\n\n[handoff truncated]\n";
    let budget = MAX_HANDOFF_BYTES.saturating_sub(suffix.len());
    let mut end = budget;
    while end > 0 && !redacted.is_char_boundary(end) {
        end -= 1;
    }
    let mut bounded = redacted[..end].to_string();
    bounded.push_str(suffix);
    redact_secrets(&bounded)
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeal_protocol::{AutonomyMode, TurnFailureKind};

    fn bundle(events: Vec<ServerEvent>, stat: Option<&str>) -> String {
        let session = SessionRecord {
            account: None,
            id: "s1".to_string(),
            workspace_id: "w1".to_string(),
            workspace_root: "repo".to_string(),
            title: "Test".to_string(),
            title_custom: true,
            autonomy_mode: AutonomyMode::Supervised,
            active_backend: BackendKind::Claude,
            model: None,
            acp_agent: None,
            reasoning_effort: None,
            external_session_id: None,
            rewind_seed_pending: false,
            handoff_seed_md: None,
            pinned: false,
            archived: false,
            last_message_at: 0,
            created_at: 0,
        };
        let events: Vec<EventEnvelope> = (1..)
            .zip(events)
            .map(|(seq, event)| EventEnvelope {
                session_id: "s1".to_string(),
                seq,
                event,
            })
            .collect();
        build_handoff_bundle(&session, &events, stat, "rate limit")
    }

    fn user(content: &str) -> ServerEvent {
        ServerEvent::UserMessage {
            content: content.to_string(),
        }
    }

    fn reply(text: &str) -> ServerEvent {
        ServerEvent::TokenDelta {
            text: text.to_string(),
        }
    }

    #[test]
    fn a_turn_without_a_reply_keeps_the_last_reply() {
        let events = vec![user("one"), reply("first "), reply("answer"), user("two")];
        let md = bundle(events.clone(), None);
        assert!(md.contains("first answer"), "{md}");

        let md = bundle([events, vec![reply("second answer")]].concat(), None);
        assert!(!md.contains("first answer"), "{md}");
        assert!(md.contains("second answer"), "{md}");
    }

    #[test]
    fn an_unfinished_last_turn_is_described_until_a_turn_completes() {
        let mut events = vec![
            user("one"),
            ServerEvent::TurnInterrupted {
                turn_seq: 1,
                kind: TurnFailureKind::RateLimit,
                reason: "usage limit reached".to_string(),
                hint: None,
                reset_at_unix: None,
                has_partial_output: false,
                had_side_effects: true,
                ambiguous_tools: true,
                affected_tools: vec!["run_shell".to_string()],
            },
        ];
        let md = bundle(events.clone(), None);
        assert!(md.contains("### Last Turn Status"), "{md}");
        assert!(md.contains("usage limit reached"), "{md}");
        assert!(md.contains("run_shell") && md.contains("unknown"), "{md}");

        events.push(ServerEvent::TurnCompleted);
        assert!(!bundle(events, None).contains("### Last Turn Status"));
    }

    #[test]
    fn a_long_message_does_not_push_out_the_other_parts() {
        let long = "word ".repeat(10_000);
        let events = vec![user(&long), reply(&long), reply("THE_END")];
        let stat = format!("{long}\n 3 files changed");
        let md = bundle(events, Some(&stat));
        assert!(md.len() <= MAX_HANDOFF_BYTES, "{}", md.len());
        assert!(md.contains("3 files changed"), "{md}");
        assert!(md.contains("THE_END"), "{md}");
    }
}
