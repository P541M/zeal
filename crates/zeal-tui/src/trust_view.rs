//! Workspace-trust review shown before repo-local configuration takes effect (D19).

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use zeal_protocol::{ProjectConfigFile, WorkspaceTrustState};

/// Latest trust status of the session's workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustReview {
    pub workspace_root: String,
    pub state: WorkspaceTrustState,
    pub bundle_sha256: Option<String>,
    pub files: Vec<ProjectConfigFile>,
    pub notices: Vec<String>,
}

impl TrustReview {
    /// Hash the user can grant trust for, if there is anything to grant.
    #[must_use]
    pub fn grantable_sha256(&self) -> Option<&str> {
        self.bundle_sha256
            .as_deref()
            .filter(|_| self.state.is_restricted())
    }

    /// Lines of the review, each at most `width` columns wide. Wrapping happens here
    /// so that the number of lines is exact and none can stay off screen unnoticed.
    pub(crate) fn lines(&self, width: usize) -> Vec<Line<'static>> {
        let headline = match self.state {
            WorkspaceTrustState::Untrusted => {
                "Project configuration found (.zeal, .claude, .codex, .agent, .agents, .gemini, \
                 .opencode, .mcp.json, opencode.json, bunfig.toml). It can run programs and approve tool calls without \
                 asking. It stays inactive, and agents stay read-only, until you trust it."
            }
            WorkspaceTrustState::Changed => {
                "Project configuration changed (.zeal, .claude, .codex, .agent, .agents, .gemini, \
                 .opencode, .mcp.json, opencode.json, bunfig.toml). It can run programs and approve tool calls \
                 without asking. Agents are read-only until you review it again."
            }
            WorkspaceTrustState::Invalid => {
                "The project configuration of this repository cannot be used. Agents are \
                 read-only until it is fixed."
            }
            WorkspaceTrustState::Trusted => "You trust this project configuration.",
            WorkspaceTrustState::NotRequired => "This repository has no project configuration.",
        };
        let bold = Style::default().add_modifier(Modifier::BOLD);
        let mut lines = Vec::new();
        let mut push = |text: &str, style: Style| {
            for part in wrap(&escape_untrusted(text), width) {
                lines.push(Line::from(Span::styled(part, style)));
            }
        };
        push(headline, bold);
        push(&self.workspace_root, Style::default());
        for notice in &self.notices {
            push(&format!("! {notice}"), Style::default().fg(Color::Yellow));
        }
        for file in &self.files {
            push("", Style::default());
            push(&format!("--- {}", file.path), bold.fg(Color::Cyan));
            for line in file.content.split('\n') {
                push(line.trim_end_matches('\r'), Style::default());
            }
        }
        lines
    }
}

/// Splits `text` into pieces of at most `width` columns.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut parts = vec![String::new()];
    let mut used = 0;
    for c in text.chars() {
        let columns = Span::raw(c.to_string()).width();
        if used + columns > width.max(1) && used > 0 {
            parts.push(String::new());
            used = 0;
        }
        used += columns;
        if let Some(part) = parts.last_mut() {
            part.push(c);
        }
    }
    parts
}

/// Makes every character of repository-controlled text visible: control, invisible,
/// and text-direction characters appear as `\u{…}`, so a file cannot look different
/// from what it does.
#[must_use]
pub fn escape_untrusted(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        let hidden = matches!(
            c,
            '\u{ad}'
                | '\u{61c}'
                | '\u{180e}'
                | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}'
                | '\u{fe00}'..='\u{fe0f}'
                | '\u{feff}'
                | '\u{e0000}'..='\u{e0fff}'
        );
        if c == '\t' {
            out.push_str("    ");
        } else if hidden || c.is_control() {
            out.extend(c.escape_unicode());
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_lines_are_split_by_column_width() {
        assert_eq!(wrap("", 4), [""]);
        assert_eq!(wrap("abcdef", 4), ["abcd", "ef"]);
        assert_eq!(wrap("漢字漢", 4), ["漢字", "漢"]);
    }

    #[test]
    fn hidden_and_control_characters_become_visible() {
        assert_eq!(escape_untrusted("a\tb"), "a    b");
        assert_eq!(escape_untrusted("é漢"), "é漢");
        assert_eq!(
            escape_untrusted("x\u{1b}[2K\u{202e}y\u{200b}"),
            "x\\u{1b}[2K\\u{202e}y\\u{200b}"
        );
    }

    #[test]
    fn review_text_names_external_files_and_warns_about_execution_and_approvals() {
        let render = |state| {
            let review = TrustReview {
                workspace_root: "/repo".to_string(),
                state,
                bundle_sha256: Some("ab".repeat(32)),
                files: vec![ProjectConfigFile {
                    path: ".claude/settings.json".to_string(),
                    content: "{}".to_string(),
                }],
                notices: Vec::new(),
            };
            review
                .lines(200)
                .into_iter()
                .map(|line| line.to_string())
                .collect::<Vec<_>>()
                .join("\n")
        };

        for state in [WorkspaceTrustState::Untrusted, WorkspaceTrustState::Changed] {
            let text = render(state);
            for expected in [
                ".claude",
                ".codex",
                ".agent,",
                ".agents",
                ".gemini",
                ".opencode",
                "bunfig.toml",
                ".mcp.json",
                "run programs",
                "approve tool calls without asking",
            ] {
                assert!(
                    text.contains(expected),
                    "{state:?} missing {expected:?}:\n{text}"
                );
            }
        }

        let none = render(WorkspaceTrustState::NotRequired);
        assert!(none.contains("no project configuration"), "{none}");
        assert!(!none.contains("no Zeal configuration"), "{none}");
    }
}
