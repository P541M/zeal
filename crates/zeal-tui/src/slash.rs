//! Slash-command parser for the Zeal TUI composer.

use zeal_protocol::{BackendKind, ClientCommand, MemoryScope, PinSource};

/// Result of parsing the composer input as a TUI slash command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SlashInput {
    Command(ClientCommand),
    Usage(&'static str),
    NotACommand,
}

/// Parses `input` into a protocol command when it starts with a known slash command.
///
/// Unknown slash commands (and `/compact` on external backends) return
/// [`SlashInput::NotACommand`] so they are forwarded as normal user messages.
pub(crate) fn parse(input: &str, session_id: &str, backend: BackendKind) -> SlashInput {
    let trimmed = input.trim();
    if !trimmed.starts_with('/') {
        return SlashInput::NotACommand;
    }

    let (cmd, rest) = match trimmed.find(char::is_whitespace) {
        Some(idx) => (&trimmed[..idx], trimmed[idx..].trim()),
        None => (trimmed, ""),
    };

    match cmd {
        "/compact" => {
            if backend != BackendKind::Native {
                SlashInput::NotACommand
            } else if rest.is_empty() {
                SlashInput::Command(ClientCommand::CompactSession {
                    session_id: session_id.to_string(),
                })
            } else {
                SlashInput::Usage("usage: /compact")
            }
        }
        "/pin" => {
            if rest.is_empty() {
                SlashInput::Usage("usage: /pin <path>")
            } else {
                SlashInput::Command(ClientCommand::PinContext {
                    session_id: session_id.to_string(),
                    source: PinSource::File {
                        path: rest.to_string(),
                    },
                })
            }
        }
        "/pin-text" => {
            if rest.is_empty() {
                SlashInput::Usage("usage: /pin-text <text>")
            } else {
                SlashInput::Command(ClientCommand::PinContext {
                    session_id: session_id.to_string(),
                    source: PinSource::Text {
                        content: rest.to_string(),
                    },
                })
            }
        }
        "/pins" => {
            if rest.is_empty() {
                SlashInput::Command(ClientCommand::ListPins {
                    session_id: session_id.to_string(),
                })
            } else {
                SlashInput::Usage("usage: /pins")
            }
        }
        "/unpin" => {
            if rest.is_empty() {
                SlashInput::Usage("usage: /unpin <id>")
            } else {
                SlashInput::Command(ClientCommand::UnpinContext {
                    session_id: session_id.to_string(),
                    pin_id: rest.to_string(),
                })
            }
        }
        "/remember" => {
            let (first, after_first) = match rest.find(char::is_whitespace) {
                Some(idx) => (&rest[..idx], rest[idx..].trim()),
                None => (rest, ""),
            };
            let (scope, content) = if first == "--global" {
                (MemoryScope::Global, after_first)
            } else {
                (MemoryScope::Workspace, rest)
            };
            if content.is_empty() {
                SlashInput::Usage("usage: /remember [--global] <text>")
            } else {
                SlashInput::Command(ClientCommand::SaveMemory {
                    session_id: session_id.to_string(),
                    scope,
                    content: content.to_string(),
                })
            }
        }
        "/memory" => SlashInput::Command(ClientCommand::ListMemories {
            session_id: session_id.to_string(),
            query: if rest.is_empty() {
                None
            } else {
                Some(rest.to_string())
            },
        }),
        "/keep" => {
            if rest.is_empty() {
                SlashInput::Usage("usage: /keep <id>")
            } else {
                SlashInput::Command(ClientCommand::ApproveMemory {
                    session_id: session_id.to_string(),
                    memory_id: rest.to_string(),
                })
            }
        }
        "/forget" => {
            if rest.is_empty() {
                SlashInput::Usage("usage: /forget <id>")
            } else {
                SlashInput::Command(ClientCommand::DeleteMemory {
                    session_id: session_id.to_string(),
                    memory_id: rest.to_string(),
                })
            }
        }
        "/usage" => {
            if rest.is_empty() {
                SlashInput::Command(ClientCommand::GetUsage {
                    session_id: None,
                    days: 30,
                })
            } else {
                match rest.parse::<u32>() {
                    Ok(days) if days > 0 => SlashInput::Command(ClientCommand::GetUsage {
                        session_id: None,
                        days,
                    }),
                    _ => SlashInput::Usage("usage: /usage [days]"),
                }
            }
        }
        _ => SlashInput::NotACommand,
    }
}
