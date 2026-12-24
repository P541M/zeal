//! Mention syntax types and parser for user prompts.

/// Maximum number of mentions returned by [`find_mentions`].
///
/// The prompt limit is 20 mentions; stopping at 21 lets the caller detect and
/// report when the limit was exceeded without scanning arbitrarily many tokens.
const MAX_MENTIONS_RETURNED: usize = 21;

/// A parsed `@` mention reference from a user prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mention {
    /// A file path (with optional 1-based inclusive line range) or directory path.
    Path {
        path: String,
        lines: Option<(u32, u32)>,
        quoted: bool,
    },
    /// A symbol name (`@symbol:Name`).
    Symbol(String),
    /// Working-tree diff (`@git-diff`).
    GitDiff,
    /// Staged diff (`@git-staged`).
    GitStaged,
    /// Branch diff against base (`@git-branch`).
    GitBranch,
    /// Single commit diff (`@commit:<sha>`).
    Commit(String),
    /// Plugin-provided mention (`@<plugin>:<item>`).
    Plugin { id: String, item: String },
}

/// A mention found in user text together with its display label as typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub label: String,
    pub mention: Mention,
}

/// Finds mentions in text the user typed.
///
/// Pure, keeps the order of first appearance, drops duplicates, and stops at 21
/// items so the caller can report when the 20-mention limit is exceeded.
#[must_use]
pub fn find_mentions(text: &str, plugin_ids: &[&str]) -> Vec<Found> {
    let mut found = Vec::new();
    let mut cursor = 0usize;

    while cursor < text.len() && found.len() < MAX_MENTIONS_RETURNED {
        let Some(rel) = text[cursor..].find('@') else {
            break;
        };
        let at_idx = cursor + rel;

        if !is_valid_boundary(text, at_idx) {
            cursor = at_idx + 1;
            continue;
        }

        let after_at = &text[at_idx + 1..];
        if after_at.starts_with('"') {
            if let Some((item, consumed)) = parse_quoted(after_at) {
                push_unique(&mut found, item);
                cursor = at_idx + 1 + consumed;
            } else {
                cursor = at_idx + 1;
            }
            continue;
        }

        let token_len = after_at.find(char::is_whitespace).unwrap_or(after_at.len());
        let raw_token = &after_at[..token_len];
        cursor = at_idx + 1 + token_len;

        let token = strip_trailing_punctuation(raw_token);
        if token.is_empty() {
            continue;
        }

        if let Some(mention) = classify_unquoted(token, plugin_ids) {
            push_unique(
                &mut found,
                Found {
                    label: token.to_string(),
                    mention,
                },
            );
        }
    }

    found
}

fn is_valid_boundary(text: &str, at_idx: usize) -> bool {
    if at_idx == 0 {
        return true;
    }
    text[..at_idx]
        .chars()
        .next_back()
        .is_some_and(|c| c.is_whitespace() || matches!(c, '(' | '[' | '{' | '"' | '\'' | '`'))
}

fn strip_trailing_punctuation(token: &str) -> &str {
    token.trim_end_matches(|c| {
        matches!(
            c,
            '.' | ',' | ';' | ':' | '!' | '?' | ')' | ']' | '}' | '\'' | '"' | '`'
        )
    })
}

fn parse_quoted(after_at: &str) -> Option<(Found, usize)> {
    let rest = after_at.strip_prefix('"')?;
    let close_rel = rest.find(['"', '\n', '\r'])?;
    if !rest[close_rel..].starts_with('"') {
        return None;
    }

    let path = &rest[..close_rel];
    let after_close_idx = 1 + close_rel + 1;
    if path.is_empty() {
        return None;
    }

    let tail = &after_at[after_close_idx..];
    if let Some(after_colon) = tail.strip_prefix(':') {
        let suffix_len = after_colon
            .find(char::is_whitespace)
            .unwrap_or(after_colon.len());
        let range_part = strip_trailing_punctuation(&after_colon[..suffix_len]);
        if let Some(lines) = parse_line_range(range_part) {
            let label = format!("{path}:{range_part}");
            return Some((
                Found {
                    label,
                    mention: Mention::Path {
                        path: path.to_string(),
                        lines: Some(lines),
                        quoted: true,
                    },
                },
                after_close_idx + 1 + suffix_len,
            ));
        }
    }

    Some((
        Found {
            label: path.to_string(),
            mention: Mention::Path {
                path: path.to_string(),
                lines: None,
                quoted: true,
            },
        },
        after_close_idx,
    ))
}

fn classify_unquoted(token: &str, plugin_ids: &[&str]) -> Option<Mention> {
    match token {
        "git-diff" => return Some(Mention::GitDiff),
        "git-staged" => return Some(Mention::GitStaged),
        "git-branch" => return Some(Mention::GitBranch),
        "symbol" | "commit" => return None,
        _ => {}
    }

    if plugin_ids.contains(&token) {
        return None;
    }

    if is_drive_prefix(token) {
        if let Some(rel) = token[2..].rfind(':') {
            let colon = 2 + rel;
            let path_part = &token[..colon];
            let range_part = &token[colon + 1..];
            if !path_part.is_empty()
                && let Some(lines) = parse_line_range(range_part)
            {
                return Some(Mention::Path {
                    path: path_part.to_string(),
                    lines: Some(lines),
                    quoted: false,
                });
            }
        }
        return Some(Mention::Path {
            path: token.to_string(),
            lines: None,
            quoted: false,
        });
    }

    if let Some((prefix, rest)) = token.split_once(':') {
        if prefix == "symbol" {
            return (!rest.is_empty()).then(|| Mention::Symbol(rest.to_string()));
        }
        if prefix == "commit" {
            return (!rest.is_empty()).then(|| Mention::Commit(rest.to_string()));
        }
        if plugin_ids.contains(&prefix) {
            return (!rest.is_empty()).then(|| Mention::Plugin {
                id: prefix.to_string(),
                item: rest.to_string(),
            });
        }
        if let Some((path_part, range_part)) = token.rsplit_once(':')
            && !path_part.is_empty()
            && let Some(lines) = parse_line_range(range_part)
        {
            return Some(Mention::Path {
                path: path_part.to_string(),
                lines: Some(lines),
                quoted: false,
            });
        }
        return None;
    }

    Some(Mention::Path {
        path: token.to_string(),
        lines: None,
        quoted: false,
    })
}

fn is_drive_prefix(token: &str) -> bool {
    let bytes = token.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn parse_line_range(raw: &str) -> Option<(u32, u32)> {
    if let Some((start_raw, end_raw)) = raw.split_once('-') {
        let start = parse_line_number(start_raw)?;
        let end = parse_line_number(end_raw)?;
        Some((start, end))
    } else {
        let line = parse_line_number(raw)?;
        Some((line, line))
    }
}

fn parse_line_number(raw: &str) -> Option<u32> {
    let digits = raw
        .strip_prefix('L')
        .or_else(|| raw.strip_prefix('l'))
        .unwrap_or(raw);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u32>().ok()
}

fn push_unique(found: &mut Vec<Found>, item: Found) {
    if !found
        .iter()
        .any(|existing| existing.mention == item.mention)
    {
        found.push(item);
    }
}
