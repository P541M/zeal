//! Lossless, column-wrapped permission request formatter for the TUI inline card
//! and full-screen permission review modal.

use crate::app::PendingApproval;
use crate::theme::Theme;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use zeal_protocol::permission::build_permission_view;

/// Builds every line of a permission request wrapped to at most `width` terminal columns.
/// Wrapping happens here so the exact line count is known and no character can be clipped
/// off screen unnoticed.
pub(crate) fn approval_lines(
    pending: &PendingApproval,
    width: usize,
    theme: Theme,
) -> Vec<Line<'static>> {
    let view = build_permission_view(
        &pending.tool_name,
        &pending.summary,
        &pending.detail,
        pending.details.as_ref(),
    );
    let mut lines = Vec::new();
    let mut push = |text: &str, style: Style| {
        for part in wrap_columns(text, width) {
            lines.push(Line::from(Span::styled(part, style)));
        }
    };

    // MCP server badge comes first so server-chosen tool names can never push it off screen.
    if let Some(badge) = &view.mcp_badge {
        push(&format!("{badge} {}", view.tool_label), theme.accent_bold());
    } else {
        push(&view.tool_label, theme.warning_bold());
    }

    for line in &view.summary_lines {
        if !line.is_empty() {
            push(line, theme.text());
        }
    }

    if let Some(warning) = &view.warning {
        push(warning, theme.warning_bold());
    }

    for line in &view.scope_lines {
        push(line, theme.muted());
    }

    if !view.paths.is_empty() {
        push("Paths:", theme.bold());
        for path in &view.paths {
            push(&format!("  {path}"), theme.detail());
        }
    }

    if !view.command_lines.is_empty() {
        push("Command:", theme.bold());
        for line in &view.command_lines {
            push(&format!("  {line}"), theme.detail());
        }
    }

    if !view.argument_lines.is_empty() {
        let heading = if pending.is_memory_save() {
            "Content:"
        } else {
            "Arguments:"
        };
        push(heading, theme.bold());
        for line in &view.argument_lines {
            push(&format!("  {line}"), theme.detail());
        }
    }

    lines
}

/// Returns `true` when `width > 0` and every rendered line fits within `width` columns.
pub(crate) fn all_lines_fit_width(lines: &[Line<'_>], width: usize) -> bool {
    width > 0 && lines.iter().all(|line| line.width() <= width)
}

/// Splits `text` into pieces of at most `width` terminal columns.
fn wrap_columns(text: &str, width: usize) -> Vec<String> {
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
