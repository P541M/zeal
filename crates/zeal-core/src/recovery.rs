//! Failure classification and orphaned-turn inspection for conversation recovery.

use crate::permissions::{PermissionBroker, ToolActionKind};
use crate::turn_summary::find_unfinished_turn;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};
use zeal_protocol::{
    BackendKind, EventEnvelope, ServerEvent, ToolCallStatus, TurnFailureKind, redact_secrets,
    sanitize_single_line_text,
};

/// Maximum number of affected tool names recorded on [`ServerEvent::TurnInterrupted`].
const MAX_AFFECTED_TOOLS: usize = 8;
const MAX_REASON_CHARS: usize = 600;

/// What the tools of a turn that did not complete may have changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ToolEffects {
    pub had_side_effects: bool,
    /// A tool that can change something was still running, so its result is unknown.
    pub ambiguous: bool,
    pub affected: Vec<String>,
}

impl ToolEffects {
    /// Takes the names of tools that can change something and were not denied.
    pub(crate) fn new<'a>(
        finished: impl IntoIterator<Item = &'a str>,
        unfinished: Vec<&'a str>,
    ) -> Self {
        let ambiguous = !unfinished.is_empty();
        let mut affected: Vec<String> = Vec::new();
        // The unfinished ones matter most, so the limit never hides them.
        for name in unfinished.into_iter().chain(finished) {
            let name = sanitize_single_line_text(&redact_secrets(name));
            if affected.len() < MAX_AFFECTED_TOOLS && !affected.contains(&name) {
                affected.push(name);
            }
        }
        Self {
            had_side_effects: !affected.is_empty(),
            ambiguous,
            affected,
        }
    }
}

impl ClassifiedFailure {
    /// A turn that stopped for a reason other than an error of the provider.
    pub(crate) fn stopped(kind: TurnFailureKind, reason: &str, hint: &str) -> Self {
        Self {
            kind,
            reason: reason.to_string(),
            hint: Some(hint.to_string()),
            reset_at_unix: None,
        }
    }

    pub(crate) fn into_event(
        self,
        turn_seq: u64,
        has_partial_output: bool,
        effects: ToolEffects,
    ) -> ServerEvent {
        ServerEvent::TurnInterrupted {
            turn_seq,
            kind: self.kind,
            reason: self.reason,
            hint: self.hint,
            reset_at_unix: self.reset_at_unix,
            has_partial_output,
            had_side_effects: effects.had_side_effects,
            ambiguous_tools: effects.ambiguous,
            affected_tools: effects.affected,
        }
    }
}

fn start_of(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((end, _)) => format!("{}...", &text[..end]),
        None => text.to_string(),
    }
}

/// Structured classification of a turn failure for UI recovery guidance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ClassifiedFailure {
    pub kind: TurnFailureKind,
    pub reason: String,
    pub hint: Option<String>,
    pub reset_at_unix: Option<i64>,
}

/// Matches Gemini's `models/<id> is not found`, but not a path such as `src/models/x`.
fn reports_missing_model(lower: &str) -> bool {
    lower.match_indices("models/").any(|(start, prefix)| {
        let in_path = lower[..start]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || "/\\_-.".contains(c));
        let rest = &lower[start + prefix.len()..];
        !in_path
            && rest.find(char::is_whitespace).is_some_and(|end| {
                end > 0 && !rest[..end].contains('/') && rest[end..].starts_with(" is not found")
            })
    })
}

/// Classifies a raw backend/engine error string into a redacted, actionable
/// [`ClassifiedFailure`] without leaking secrets. `rate_limit` is set, with the reset time if
/// the provider gave one, when it reported a limit and sent nothing since.
#[must_use]
pub(crate) fn classify_turn_failure(
    backend: BackendKind,
    raw_error: &str,
    rate_limit: Option<Option<i64>>,
    has_partial_output: bool,
) -> ClassifiedFailure {
    let redacted = start_of(redact_secrets(raw_error).trim(), MAX_REASON_CHARS);
    let lower = redacted.to_ascii_lowercase();

    let is_rejected_model = rate_limit.is_none()
        && ([
            "model_not_found",
            "issue with the selected model",
            "model is not supported when using codex",
            "does not have access to model",
            "do not have access to the model",
            "unknown model",
            "invalid model",
        ]
        .iter()
        .any(|needle| lower.contains(needle))
            || (lower.contains("not_found_error") && lower.contains("model:"))
            || reports_missing_model(&lower));

    if is_rejected_model {
        return ClassifiedFailure {
            kind: TurnFailureKind::Other,
            reason: if redacted.is_empty() {
                "The selected model was rejected by the provider.".to_string()
            } else {
                redacted
            },
            hint: Some(
                "Zeal kept your selection and did not switch models. Choose another model or the provider default, then retry."
                    .to_string(),
            ),
            reset_at_unix: None,
        };
    }

    let is_auth = [
        "missing api key",
        "http 401",
        "http 403",
        "401 unauthorized",
        "403 forbidden",
        "invalid_api_key",
        "invalid api key",
        "authentication_error",
        "authentication failed",
        "unauthorized",
        "not logged in",
        "login required",
        "token expired",
        "invalid credentials",
        "api key not valid",
        "api_key_invalid",
    ]
    .iter()
    .any(|needle| lower.contains(needle));

    if is_auth {
        let hint = match backend {
            BackendKind::Native => {
                "Check or update your API key in Settings > Models & Providers, or hand off to another provider."
            }
            BackendKind::Claude | BackendKind::Codex | BackendKind::Acp => {
                "Sign in with the provider CLI (for example `claude auth login` or `codex login`), or hand off to another provider."
            }
            BackendKind::Echo => "Check the backend configuration or hand off to another provider.",
        };
        return ClassifiedFailure {
            kind: TurnFailureKind::Auth,
            reason: if redacted.is_empty() {
                "Authentication failed for this provider.".to_string()
            } else {
                redacted
            },
            hint: Some(hint.to_string()),
            reset_at_unix: None,
        };
    }

    let is_rate_limit = rate_limit.is_some()
        || [
            "http 429",
            "http 529",
            "status 429",
            "rate limit",
            "rate_limit",
            "too many requests",
            "quota exceeded",
            "usage limit",
            "limit reached",
            "hit your limit",
            "overloaded",
        ]
        .iter()
        .any(|needle| lower.contains(needle));

    if is_rate_limit {
        let reset_at_unix = rate_limit
            .flatten()
            .or_else(|| parse_retry_after_unix(&lower));
        return ClassifiedFailure {
            kind: TurnFailureKind::RateLimit,
            reason: if redacted.is_empty() {
                "Provider rate limit reached.".to_string()
            } else {
                redacted
            },
            hint: Some(
                "Wait for the limit to reset and retry, or hand off to another provider."
                    .to_string(),
            ),
            reset_at_unix,
        };
    }

    let is_stream_drop = [
        "provider response incomplete",
        "provider stream timed out",
        "sse stream parse error",
        "unexpected eof",
        "connection reset",
        "broken pipe",
        "stream closed",
        "connection closed",
    ]
    .iter()
    .any(|needle| lower.contains(needle));

    if is_stream_drop {
        let kind = if has_partial_output {
            TurnFailureKind::Interrupted
        } else {
            TurnFailureKind::Other
        };
        return ClassifiedFailure {
            kind,
            reason: if redacted.is_empty() {
                "The response stream was interrupted.".to_string()
            } else {
                redacted
            },
            hint: Some("Check your connection and retry or continue.".to_string()),
            reset_at_unix: None,
        };
    }

    ClassifiedFailure {
        kind: TurnFailureKind::Other,
        reason: if redacted.is_empty() {
            "The turn failed unexpectedly.".to_string()
        } else {
            redacted
        },
        hint: Some(if has_partial_output {
            "Continue from where it stopped, retry, or hand off to another provider.".to_string()
        } else {
            "Review the details and retry, or hand off to another provider.".to_string()
        }),
        reset_at_unix: None,
    }
}

fn parse_retry_after_unix(lower: &str) -> Option<i64> {
    for marker in ["retry_after=", "retry-after:", "retry after "] {
        if let Some(idx) = lower.find(marker) {
            let rest = lower[idx + marker.len()..].trim_start();
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(secs) = digits.parse::<i64>()
                && secs > 0
            {
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs() as i64)
                    .unwrap_or(0);
                return Some(now.saturating_add(secs));
            }
        }
    }
    None
}

/// An interactive turn that the daemon left unfinished when it died.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OrphanedTurn {
    pub turn_seq: u64,
    pub unresolved_permission_ids: Vec<String>,
    pub has_partial_output: bool,
    pub effects: ToolEffects,
    /// Prompts that waited behind the turn and never ran.
    pub never_run: Vec<u64>,
}

/// Inspects the non-superseded events of a session whose turn no process is running.
#[must_use]
pub(crate) fn inspect_orphaned_turn(events: &[EventEnvelope]) -> Option<OrphanedTurn> {
    let (turn_seq, tail) = find_unfinished_turn(events)?;
    let mut has_partial_output = false;
    let mut permissions: Vec<String> = Vec::new();
    let mut in_flight: Vec<(&str, &str)> = Vec::new();
    let mut finished: Vec<&str> = Vec::new();
    for env in tail {
        match &env.event {
            ServerEvent::TokenDelta { text } if !text.is_empty() => has_partial_output = true,
            ServerEvent::PermissionRequested { request_id, .. } => {
                permissions.push(request_id.clone());
            }
            ServerEvent::PermissionResolved { request_id, .. } => {
                permissions.retain(|id| id != request_id);
            }
            ServerEvent::ToolCallStarted {
                call_id, tool_name, ..
            } => {
                let (action, _, _) = PermissionBroker::classify_tool(
                    tool_name,
                    &serde_json::Value::Null,
                    Path::new(""),
                );
                if !matches!(action, ToolActionKind::Read | ToolActionKind::Search) {
                    in_flight.push((call_id, tool_name));
                }
            }
            ServerEvent::ToolCallCompleted {
                call_id, status, ..
            } => {
                if let Some(pos) = in_flight.iter().position(|(id, _)| id == call_id) {
                    let (_, name) = in_flight.remove(pos);
                    if *status != Some(ToolCallStatus::Denied) {
                        finished.push(name);
                    }
                }
            }
            _ => {}
        }
    }
    let unfinished = in_flight.into_iter().map(|(_, name)| name).collect();
    Some(OrphanedTurn {
        turn_seq,
        unresolved_permission_ids: permissions,
        has_partial_output,
        effects: ToolEffects::new(finished, unfinished),
        never_run: events
            .iter()
            .filter(|env| env.seq > turn_seq)
            .filter(|env| matches!(env.event, ServerEvent::UserMessage { .. }))
            .map(|env| env.seq)
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeal_protocol::PermissionDecision;

    fn env(seq: u64, event: ServerEvent) -> EventEnvelope {
        EventEnvelope {
            session_id: "s1".to_string(),
            seq,
            event,
        }
    }

    #[test]
    fn classify_auth_and_rate_limit_errors_with_redaction() {
        let auth = classify_turn_failure(
            BackendKind::Native,
            "HTTP 401 unauthorized with key sk-ant-secret123456789012345678",
            None,
            false,
        );
        assert_eq!(auth.kind, TurnFailureKind::Auth);
        assert!(!auth.reason.contains("sk-ant-secret"));
        assert!(auth.hint.as_deref().unwrap_or("").contains("Settings"));

        let rl = classify_turn_failure(
            BackendKind::Claude,
            "HTTP 429 Too Many Requests retry_after=45s",
            None,
            false,
        );
        assert_eq!(rl.kind, TurnFailureKind::RateLimit);
        assert!(rl.reset_at_unix.is_some());

        let drop = classify_turn_failure(
            BackendKind::Native,
            "provider response incomplete: unexpected EOF",
            None,
            true,
        );
        assert_eq!(drop.kind, TurnFailureKind::Interrupted);
    }

    #[test]
    fn a_rejected_model_is_not_a_sign_in_problem() {
        let rejected_cases = [
            (
                BackendKind::Claude,
                "There's an issue with the selected model (claude-bad-id).",
            ),
            (
                BackendKind::Codex,
                "The 'gpt-99' model is not supported when using Codex with a ChatGPT account.",
            ),
            (
                BackendKind::Native,
                "HTTP 403 Forbidden: Project does not have access to model `o3-pro` (model_not_found)",
            ),
            (
                BackendKind::Native,
                "HTTP 404: not_found_error: model: claude-nonexistent",
            ),
            (
                BackendKind::Native,
                "HTTP 404: models/gemini-99-ultra is not found for API version v1beta",
            ),
        ];
        for (backend, msg) in rejected_cases {
            let classified = classify_turn_failure(backend, msg, None, false);
            assert_eq!(
                classified.kind,
                TurnFailureKind::Other,
                "rejected model must not classify as Auth: {msg}"
            );
            assert!(
                classified
                    .hint
                    .as_deref()
                    .is_some_and(|h| h.contains("Zeal kept your selection")),
                "missing actionable hint for: {msg}"
            );
        }

        // A missing file under a `models` folder is not a rejected model.
        let unrelated = classify_turn_failure(
            BackendKind::Native,
            "HTTP 401 Unauthorized: src/models/user.rs is not found",
            None,
            false,
        );
        assert_eq!(unrelated.kind, TurnFailureKind::Auth);

        // Plain auth and rate-limit errors must still classify as before.
        let auth = classify_turn_failure(
            BackendKind::Native,
            "HTTP 401 Unauthorized: invalid_api_key",
            None,
            false,
        );
        assert_eq!(auth.kind, TurnFailureKind::Auth);

        let rl = classify_turn_failure(
            BackendKind::Native,
            "HTTP 429 Too Many Requests: model_not_found should not override active rate_limit",
            Some(Some(1_800_000_000)),
            false,
        );
        assert_eq!(rl.kind, TurnFailureKind::RateLimit);
    }

    #[test]
    fn inspect_orphaned_turn_detects_unfinished_tools_and_permissions() {
        let events = vec![
            env(
                1,
                ServerEvent::UserMessage {
                    content: "run tests".to_string(),
                },
            ),
            env(
                2,
                ServerEvent::AgentStateChanged {
                    state: "streaming".to_string(),
                },
            ),
            env(
                3,
                ServerEvent::TokenDelta {
                    text: "Running...".to_string(),
                },
            ),
            env(
                4,
                ServerEvent::ToolCallStarted {
                    call_id: "c1".to_string(),
                    tool_name: "run_shell".to_string(),
                    input_summary: "cargo test".to_string(),
                    target: None,
                    detail: None,
                },
            ),
            env(
                5,
                ServerEvent::PermissionRequested {
                    request_id: "p1".to_string(),
                    session_id: "s1".to_string(),
                    tool_name: "run_shell".to_string(),
                    summary: "run cargo test".to_string(),
                    detail: String::new(),
                    details: None,
                },
            ),
        ];

        let scan = inspect_orphaned_turn(&events).expect("should detect orphaned turn");
        assert_eq!(scan.turn_seq, 1);
        assert_eq!(scan.unresolved_permission_ids, vec!["p1"]);
        assert!(scan.has_partial_output);
        assert!(scan.effects.had_side_effects);
        assert!(scan.effects.ambiguous);
        assert_eq!(scan.effects.affected, vec!["run_shell"]);
        assert!(scan.never_run.is_empty());

        // Once resolved and idle, no orphaned turn should be reported.
        let mut completed = events;
        completed.push(env(
            6,
            ServerEvent::PermissionResolved {
                request_id: "p1".to_string(),
                decision: PermissionDecision::Deny,
                decided_by: "daemon_restarted".to_string(),
            },
        ));
        completed.push(env(
            7,
            ServerEvent::AgentStateChanged {
                state: "idle".to_string(),
            },
        ));
        assert!(inspect_orphaned_turn(&completed).is_none());
    }
}
