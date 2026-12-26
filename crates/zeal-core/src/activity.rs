//! Local activity counters for the profile (§10.4).
//!
//! Recording is best effort: a failure is logged and never fails a turn.

use crate::store::EventStore;
use std::sync::Arc;
use tracing::warn;
use zeal_agents::BackendEvent;
use zeal_protocol::{ActivityKind, BackendKind, redact_secrets};

/// Name under which external agents see Zeal's own MCP bridge.
const BRIDGE_SERVER: &str = "zeal";

const MAX_TARGET_CHARS: usize = 64;

/// Records one call of `target` in `session_id`.
pub(crate) async fn record(
    store: &Arc<EventStore>,
    session_id: &str,
    kind: ActivityKind,
    target: &str,
    backend: BackendKind,
) {
    let store = Arc::clone(store);
    let session_id = session_id.to_string();
    let target = clean_target(target);
    let written = tokio::task::spawn_blocking(move || {
        store.record_activity(&session_id, kind, &target, backend)
    })
    .await;
    let failure = match written {
        Ok(Ok(())) => return,
        Ok(Err(err)) => err.to_string(),
        Err(err) => err.to_string(),
    };
    warn!(kind = kind.as_str(), error = %failure, "failed to record activity");
}

/// Records the MCP or skill call that `event` starts, if it starts one.
pub(crate) async fn record_event(
    store: &Arc<EventStore>,
    session_id: &str,
    backend: BackendKind,
    event: &BackendEvent,
) {
    if let BackendEvent::ToolCallStarted {
        tool_name,
        input_summary,
        ..
    } = event
        && let Some((kind, target)) = classify(tool_name, input_summary, backend)
    {
        record(store, session_id, kind, &target, backend).await;
    }
}

/// Which counter a started tool call belongs to.
///
/// Calls of Zeal's own bridge are left out: the bridge records plugin calls itself, and
/// the orchestrator records subagents. The native agent records the skills it loads.
fn classify(
    tool_name: &str,
    input_summary: &str,
    backend: BackendKind,
) -> Option<(ActivityKind, String)> {
    if let Some(rest) = tool_name.strip_prefix("mcp__") {
        let server = rest.split("__").next().unwrap_or_default();
        return (!server.is_empty() && server != BRIDGE_SERVER)
            .then(|| (ActivityKind::McpCall, server.to_string()));
    }
    if backend != BackendKind::Native && tool_name.eq_ignore_ascii_case("skill") {
        return Some((ActivityKind::SkillCall, skill_name(input_summary)));
    }
    None
}

/// The skill that the summary of a `Skill` call names.
fn skill_name(input_summary: &str) -> String {
    input_summary
        .split_whitespace()
        .next()
        .filter(|name| {
            name.chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | ':' | '.'))
        })
        .unwrap_or("unknown")
        .to_string()
}

/// Names come from agents and servers, so they are cleaned before they are stored.
fn clean_target(target: &str) -> String {
    let cleaned: String = redact_secrets(target)
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_TARGET_CHARS)
        .collect();
    if cleaned.trim().is_empty() {
        "unknown".to_string()
    } else {
        cleaned
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_and_skill_calls_are_told_apart_from_other_tools() {
        let cases = [
            (
                "mcp__github__list",
                "{}",
                BackendKind::Claude,
                Some("github"),
            ),
            (
                "mcp__github__list",
                "{}",
                BackendKind::Native,
                Some("github"),
            ),
            (
                "mcp__zeal__zeal_spawn_agent",
                "{}",
                BackendKind::Claude,
                None,
            ),
            ("mcp____x", "{}", BackendKind::Codex, None),
            ("Bash", "ls", BackendKind::Claude, None),
        ];
        for (tool, input, backend, expected) in cases {
            let found = classify(tool, input, backend);
            let expected = expected.map(|name| (ActivityKind::McpCall, name.to_string()));
            assert_eq!(found, expected, "{tool}");
        }

        let skill = |input| classify("Skill", input, BackendKind::Claude);
        let named = |name: &str| Some((ActivityKind::SkillCall, name.to_string()));
        assert_eq!(skill("review"), named("review"));
        assert_eq!(skill("team:review"), named("team:review"));
        assert_eq!(skill("{\"args\":\"x\"}"), named("unknown"));
        assert_eq!(skill(""), named("unknown"));
        // The native agent records the skill when it has loaded it.
        assert_eq!(classify("load_skill", "review", BackendKind::Native), None);
    }

    #[test]
    fn stored_names_are_short_and_hold_no_secret_or_control_character() {
        assert_eq!(clean_target("a\u{1b}[31mb"), "a[31mb");
        assert_eq!(clean_target("  "), "unknown");
        assert_eq!(clean_target(&"x".repeat(500)).len(), MAX_TARGET_CHARS);
        let key = format!("sk-ant-{}", "x9".repeat(10));
        assert!(!clean_target(&key).contains(&key));
    }
}
