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

    for env in active_events {
        match &env.event {
            ServerEvent::UserMessage { content } => {
                user_turns.push(content.as_str());
                last_assistant.clear();
            }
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
                last_assistant.push_str(text);
            }
            _ => {}
        }
    }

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
        md.push_str(goal.trim());
        md.push('\n');
    }

    if !user_turns.is_empty() {
        let start = user_turns.len().saturating_sub(MAX_RECENT_USER_TURNS);
        md.push_str("\n### Recent User Turns\n\n");
        for turn in &user_turns[start..] {
            let line = turn.trim().replace('\n', " ");
            md.push_str(&format!("- {line}\n"));
        }
    }

    if !tools_touched.is_empty() {
        let start = tools_touched.len().saturating_sub(MAX_TOOLS_TOUCHED);
        md.push_str("\n### Recent Tools & Files Touched\n\n");
        for item in &tools_touched[start..] {
            md.push_str(&format!("- `{item}`\n"));
        }
    }

    if let Some(stat) = git_diff_stat.map(str::trim).filter(|s| !s.is_empty()) {
        md.push_str("\n### Git Diff Stat\n\n```text\n");
        md.push_str(stat);
        md.push_str("\n```\n");
    }

    let assistant_trimmed = last_assistant.trim();
    if !assistant_trimmed.is_empty() {
        md.push_str("\n### Last Assistant Summary\n\n");
        md.push_str(assistant_trimmed);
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
