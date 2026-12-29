//! Session model selection, provider-reported model identity, and matching helpers.

use serde::{Deserialize, Serialize};

use crate::BackendKind;

/// Model that a provider reported for a turn, paired with the selection it answered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelReport {
    /// Sequence number of the `UserMessage` that started the turn.
    pub turn_seq: u64,
    pub backend: BackendKind,
    /// Model the turn asked for. `None` if the provider chose its default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested: Option<String>,
    /// Model ID exactly as the provider reported it (sanitized).
    pub model: String,
}

/// What a client can truthfully say about the model of a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelIdentity<'a> {
    /// Provider default, effective ID unknown.
    Default,
    /// Provider default that last ran as `model`.
    DefaultConfirmed { model: &'a str },
    /// Explicit choice, nothing reported for it yet.
    Requested { model: &'a str },
    /// Explicit choice, and the provider reported the same model.
    Confirmed { model: &'a str },
    /// Explicit choice, and the provider reported another ID (alias, fallback, or reroute).
    AnsweredBy { requested: &'a str, model: &'a str },
}

/// Trims an optional model ID and maps empty/whitespace-only strings to `None`.
#[must_use]
pub fn explicit_model(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}

fn strip_provider_prefix(s: &str) -> &str {
    for prefix in ["anthropic/", "openai/", "gemini/", "models/"] {
        if let Some(head) = s.get(..prefix.len())
            && head.eq_ignore_ascii_case(prefix)
        {
            return &s[prefix.len()..];
        }
    }
    s
}

fn strip_bracket_suffix(s: &str) -> &str {
    if let Some(without_close) = s.strip_suffix(']')
        && let Some(idx) = without_close.rfind('[')
        && idx > 0
    {
        return &without_close[..idx];
    }
    s
}

fn is_date_suffix(suffix: &str) -> bool {
    let bytes = suffix.as_bytes();
    // -YYYYMMDD (9 bytes)
    if bytes.len() == 9 && bytes[0] == b'-' && bytes[1..].iter().all(u8::is_ascii_digit) {
        return true;
    }
    // -YYYY-MM-DD (11 bytes)
    if bytes.len() == 11
        && bytes[0] == b'-'
        && bytes[1..5].iter().all(u8::is_ascii_digit)
        && bytes[5] == b'-'
        && bytes[6..8].iter().all(u8::is_ascii_digit)
        && bytes[8] == b'-'
        && bytes[9..11].iter().all(u8::is_ascii_digit)
    {
        return true;
    }
    false
}

/// Returns `true` when `reported` is the same model as `requested`.
///
/// Compares case-insensitively after stripping one leading provider prefix
/// (`anthropic/`, `openai/`, `gemini/`, `models/`) from each side and one trailing
/// `[...]` variant tag from `requested` (e.g. `claude-opus-4-6[1m]`). A reported ID
/// that adds a trailing `-YYYYMMDD` or `-YYYY-MM-DD` date stamp also matches.
#[must_use]
pub fn same_model(requested: &str, reported: &str) -> bool {
    let req = strip_bracket_suffix(strip_provider_prefix(requested.trim()));
    let rep = strip_provider_prefix(reported.trim());
    if req.is_empty() || rep.is_empty() {
        return false;
    }
    if req.eq_ignore_ascii_case(rep) {
        return true;
    }
    if let Some(head) = rep.get(..req.len())
        && head.eq_ignore_ascii_case(req)
    {
        return is_date_suffix(&rep[req.len()..]);
    }
    false
}

/// Resolves what a client can truthfully say about the active session's model.
///
/// A `report` confirms a selection only when `report.backend == backend` and
/// `explicit_model(report.requested.as_deref()) == explicit_model(selection)`.
#[must_use]
pub fn identify_model<'a>(
    backend: BackendKind,
    selection: Option<&'a str>,
    report: Option<&'a ModelReport>,
) -> ModelIdentity<'a> {
    let sel = explicit_model(selection);
    let matching_reported = report.and_then(|r| {
        if r.backend == backend && explicit_model(r.requested.as_deref()) == sel {
            explicit_model(Some(r.model.as_str()))
        } else {
            None
        }
    });

    match (sel, matching_reported) {
        (None, None) => ModelIdentity::Default,
        (None, Some(model)) => ModelIdentity::DefaultConfirmed { model },
        (Some(model), None) => ModelIdentity::Requested { model },
        (Some(requested), Some(model)) => {
            if same_model(requested, model) {
                ModelIdentity::Confirmed { model }
            } else {
                ModelIdentity::AnsweredBy { requested, model }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(backend: BackendKind, requested: Option<&str>, model: &str) -> ModelReport {
        ModelReport {
            turn_seq: 1,
            backend,
            requested: requested.map(ToString::to_string),
            model: model.to_string(),
        }
    }

    #[test]
    fn a_report_confirms_only_the_selection_it_answered() {
        // No report
        assert_eq!(
            identify_model(BackendKind::Claude, None, None),
            ModelIdentity::Default
        );
        assert_eq!(
            identify_model(BackendKind::Claude, Some("claude-sonnet-4-6"), None),
            ModelIdentity::Requested {
                model: "claude-sonnet-4-6"
            }
        );

        // Blank selection normalizes to Default
        assert_eq!(
            identify_model(BackendKind::Claude, Some("   "), None),
            ModelIdentity::Default
        );
        let default_rep = report(BackendKind::Claude, None, "claude-sonnet-4-6");
        assert_eq!(
            identify_model(BackendKind::Claude, None, Some(&default_rep)),
            ModelIdentity::DefaultConfirmed {
                model: "claude-sonnet-4-6"
            }
        );
        assert_eq!(
            identify_model(BackendKind::Claude, Some("  "), Some(&default_rep)),
            ModelIdentity::DefaultConfirmed {
                model: "claude-sonnet-4-6"
            }
        );

        // Exact match
        let exact = report(
            BackendKind::Claude,
            Some("claude-sonnet-4-6"),
            "claude-sonnet-4-6",
        );
        assert_eq!(
            identify_model(BackendKind::Claude, Some("claude-sonnet-4-6"), Some(&exact)),
            ModelIdentity::Confirmed {
                model: "claude-sonnet-4-6"
            }
        );

        // Dated match (-YYYYMMDD and -YYYY-MM-DD)
        let dated_compact = report(
            BackendKind::Claude,
            Some("claude-opus-4-6"),
            "claude-opus-4-6-20260514",
        );
        assert_eq!(
            identify_model(
                BackendKind::Claude,
                Some("claude-opus-4-6"),
                Some(&dated_compact)
            ),
            ModelIdentity::Confirmed {
                model: "claude-opus-4-6-20260514"
            }
        );
        let dated_iso = report(
            BackendKind::Codex,
            Some("gpt-5.4"),
            "gpt-5.4-2026-03-01",
        );
        assert_eq!(
            identify_model(BackendKind::Codex, Some("gpt-5.4"), Some(&dated_iso)),
            ModelIdentity::Confirmed {
                model: "gpt-5.4-2026-03-01"
            }
        );

        // Bracket suffix [1m]
        let bracket = report(
            BackendKind::Claude,
            Some("claude-opus-4-6[1m]"),
            "claude-opus-4-6",
        );
        assert_eq!(
            identify_model(
                BackendKind::Claude,
                Some("claude-opus-4-6[1m]"),
                Some(&bracket)
            ),
            ModelIdentity::Confirmed {
                model: "claude-opus-4-6"
            }
        );

        // Provider prefixes stripped on both sides
        let prefixed = report(
            BackendKind::Native,
            Some("anthropic/claude-opus-4-6"),
            "claude-opus-4-6-20260514",
        );
        assert_eq!(
            identify_model(
                BackendKind::Native,
                Some("anthropic/claude-opus-4-6"),
                Some(&prefixed)
            ),
            ModelIdentity::Confirmed {
                model: "claude-opus-4-6-20260514"
            }
        );
        let gemini_prefixed = report(
            BackendKind::Native,
            Some("gemini/gemini-2.5-pro"),
            "models/gemini-2.5-pro",
        );
        assert_eq!(
            identify_model(
                BackendKind::Native,
                Some("gemini/gemini-2.5-pro"),
                Some(&gemini_prefixed)
            ),
            ModelIdentity::Confirmed {
                model: "models/gemini-2.5-pro"
            }
        );

        // Alias reports as AnsweredBy
        let alias = report(BackendKind::Claude, Some("opus"), "claude-opus-4-6");
        assert_eq!(
            identify_model(BackendKind::Claude, Some("opus"), Some(&alias)),
            ModelIdentity::AnsweredBy {
                requested: "opus",
                model: "claude-opus-4-6"
            }
        );

        // gpt-5.4 vs gpt-5.4-mini must NOT match
        let mini = report(BackendKind::Codex, Some("gpt-5.4"), "gpt-5.4-mini");
        assert_eq!(
            identify_model(BackendKind::Codex, Some("gpt-5.4"), Some(&mini)),
            ModelIdentity::AnsweredBy {
                requested: "gpt-5.4",
                model: "gpt-5.4-mini"
            }
        );

        // Other backend does not confirm
        assert_eq!(
            identify_model(BackendKind::Codex, None, Some(&default_rep)),
            ModelIdentity::Default
        );

        // Changed selection does not reuse old report
        assert_eq!(
            identify_model(
                BackendKind::Claude,
                Some("claude-opus-4-6"),
                Some(&exact)
            ),
            ModelIdentity::Requested {
                model: "claude-opus-4-6"
            }
        );
        assert_eq!(
            identify_model(BackendKind::Claude, None, Some(&exact)),
            ModelIdentity::Default
        );
    }
}
