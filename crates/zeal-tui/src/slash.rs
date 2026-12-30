//! Slash-command parser for the Zeal TUI composer.

use crate::settings_view::SettingsTab;
use zeal_protocol::{BackendKind, ClientCommand, MemoryScope, PinSource, ProviderLoginMethod};

/// Which section of [`zeal_protocol::ServerEvent::ExtensionList`] the user asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExtensionSection {
    Servers,
    Plugins,
    Skills,
}

/// Result of parsing the composer input as a TUI slash command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SlashInput {
    Command(ClientCommand),
    ToggleSidePanel,
    OpenSettings(SettingsTab),
    OpenHelp,
    OpenToolInspector,
    OpenModelMode,
    /// Recovery from a stopped or failed turn, or a lost connection.
    Stop,
    Retry,
    Continue,
    Handoff,
    Reconnect,
    ShowTheme,
    SetTheme(String),
    ResetTheme,
    ShowShortcuts,
    ResetShortcuts,
    SwitchBackend {
        backend: BackendKind,
        acp_agent: Option<String>,
        set_default: bool,
    },
    ProviderLogin {
        backend: BackendKind,
        method: ProviderLoginMethod,
    },
    ProviderLoginCancel,
    ProviderLogout {
        backend: BackendKind,
    },
    Usage(&'static str),
    NotACommand,
}

/// Returns which extension list section `input` requests, if it is `/mcp`, `/plugins`, or `/skills`.
pub(crate) fn extension_section(input: &str) -> Option<ExtensionSection> {
    let trimmed = input.trim();
    let (cmd, rest) = match trimmed.find(char::is_whitespace) {
        Some(idx) => (&trimmed[..idx], trimmed[idx..].trim()),
        None => (trimmed, ""),
    };
    if !rest.is_empty() {
        return None;
    }
    match cmd {
        "/mcp" => Some(ExtensionSection::Servers),
        "/plugins" => Some(ExtensionSection::Plugins),
        "/skills" => Some(ExtensionSection::Skills),
        _ => None,
    }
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
        "/side" => {
            if rest.is_empty() {
                return SlashInput::ToggleSidePanel;
            }
            let (sub, tail) = match rest.find(char::is_whitespace) {
                Some(idx) => (&rest[..idx], rest[idx..].trim()),
                None => (rest, ""),
            };
            match sub {
                "new" => {
                    if tail.is_empty() {
                        SlashInput::Usage("usage: /side new <question>")
                    } else {
                        SlashInput::Command(ClientCommand::SendSideChatMessage {
                            session_id: session_id.to_string(),
                            content: tail.to_string(),
                            fresh: true,
                            thread_id: None,
                            quote: None,
                            target: None,
                        })
                    }
                }
                "add" => {
                    if tail.is_empty() {
                        SlashInput::Command(ClientCommand::PromoteSideChatToMain {
                            session_id: session_id.to_string(),
                            question_seq: None,
                        })
                    } else {
                        match tail.parse::<u64>() {
                            Ok(seq) => SlashInput::Command(ClientCommand::PromoteSideChatToMain {
                                session_id: session_id.to_string(),
                                question_seq: Some(seq),
                            }),
                            Err(_) => SlashInput::Usage("usage: /side add [seq]"),
                        }
                    }
                }
                "stop" => {
                    if tail.is_empty() {
                        SlashInput::Command(ClientCommand::CancelSideChat {
                            session_id: session_id.to_string(),
                            question_seq: None,
                        })
                    } else {
                        SlashInput::Usage("usage: /side stop")
                    }
                }
                _ => SlashInput::Command(ClientCommand::SendSideChatMessage {
                    session_id: session_id.to_string(),
                    content: rest.to_string(),
                    fresh: false,
                    thread_id: None,
                    quote: None,
                    target: None,
                }),
            }
        }
        "/help" => {
            if rest.is_empty() {
                SlashInput::OpenHelp
            } else {
                SlashInput::Usage("usage: /help")
            }
        }
        "/stop" if rest.is_empty() => SlashInput::Stop,
        "/stop" => SlashInput::Usage("usage: /stop"),
        "/retry" if rest.is_empty() => SlashInput::Retry,
        "/retry" => SlashInput::Usage("usage: /retry"),
        "/continue" if rest.is_empty() => SlashInput::Continue,
        "/continue" => SlashInput::Usage("usage: /continue"),
        "/handoff" if rest.is_empty() => SlashInput::Handoff,
        "/handoff" => SlashInput::Usage("usage: /handoff"),
        "/reconnect" if rest.is_empty() => SlashInput::Reconnect,
        "/reconnect" => SlashInput::Usage("usage: /reconnect"),
        "/tools" => {
            if rest.is_empty() {
                SlashInput::OpenToolInspector
            } else {
                SlashInput::Usage("usage: /tools")
            }
        }
        "/settings" => {
            if rest.is_empty() {
                SlashInput::OpenSettings(SettingsTab::Config)
            } else {
                SlashInput::Usage("usage: /settings")
            }
        }
        "/profile" => {
            if rest.is_empty() {
                SlashInput::OpenSettings(SettingsTab::Profile)
            } else {
                SlashInput::Usage("usage: /profile")
            }
        }
        "/mcp" => {
            if rest.is_empty() {
                SlashInput::Command(ClientCommand::ListExtensions {
                    session_id: session_id.to_string(),
                })
            } else {
                let (sub, tail) = match rest.find(char::is_whitespace) {
                    Some(idx) => (&rest[..idx], rest[idx..].trim()),
                    None => (rest, ""),
                };
                if sub == "restart" && !tail.is_empty() && !tail.contains(char::is_whitespace) {
                    SlashInput::Command(ClientCommand::RestartMcpServer {
                        session_id: session_id.to_string(),
                        server: tail.to_string(),
                    })
                } else if sub == "restart" {
                    SlashInput::Usage("usage: /mcp restart <name>")
                } else {
                    SlashInput::Usage("usage: /mcp [restart <name>]")
                }
            }
        }
        "/plugins" => {
            if rest.is_empty() {
                SlashInput::Command(ClientCommand::ListExtensions {
                    session_id: session_id.to_string(),
                })
            } else {
                SlashInput::Usage("usage: /plugins")
            }
        }
        "/skills" => {
            if rest.is_empty() {
                SlashInput::Command(ClientCommand::ListExtensions {
                    session_id: session_id.to_string(),
                })
            } else {
                SlashInput::Usage("usage: /skills")
            }
        }
        "/theme" => {
            if rest.is_empty() {
                SlashInput::ShowTheme
            } else if rest == "reset" {
                SlashInput::ResetTheme
            } else if !rest.contains(char::is_whitespace) {
                SlashInput::SetTheme(rest.to_string())
            } else {
                SlashInput::Usage("usage: /theme [<preset>|reset]")
            }
        }
        "/keys" | "/shortcuts" => {
            if rest.is_empty() {
                SlashInput::ShowShortcuts
            } else if rest == "reset" {
                SlashInput::ResetShortcuts
            } else {
                SlashInput::Usage("usage: /keys [reset]")
            }
        }
        "/backend" => parse_backend(rest),
        "/login" => parse_login(rest),
        "/logout" => parse_logout(rest),
        _ => SlashInput::NotACommand,
    }
}

fn parse_login(rest: &str) -> SlashInput {
    const USAGE: &str = "usage: /login <claude|codex> [device] | /login cancel";
    let tokens: Vec<&str> = rest.split_whitespace().collect();
    match tokens.as_slice() {
        [single] if single.eq_ignore_ascii_case("cancel") => SlashInput::ProviderLoginCancel,
        [provider] => match parse_login_backend(provider) {
            Some(backend) => SlashInput::ProviderLogin {
                backend,
                method: ProviderLoginMethod::Browser,
            },
            None => SlashInput::Usage(USAGE),
        },
        [provider, mode] if mode.eq_ignore_ascii_case("device") => {
            match parse_login_backend(provider) {
                Some(backend) => SlashInput::ProviderLogin {
                    backend,
                    method: ProviderLoginMethod::DeviceCode,
                },
                None => SlashInput::Usage(USAGE),
            }
        }
        _ => SlashInput::Usage(USAGE),
    }
}

fn parse_logout(rest: &str) -> SlashInput {
    const USAGE: &str = "usage: /logout <claude|codex>";
    let tokens: Vec<&str> = rest.split_whitespace().collect();
    match tokens.as_slice() {
        [provider] => match parse_login_backend(provider) {
            Some(backend) => SlashInput::ProviderLogout { backend },
            None => SlashInput::Usage(USAGE),
        },
        _ => SlashInput::Usage(USAGE),
    }
}

fn parse_login_backend(name: &str) -> Option<BackendKind> {
    match name.to_ascii_lowercase().as_str() {
        "claude" => Some(BackendKind::Claude),
        "codex" => Some(BackendKind::Codex),
        _ => None,
    }
}

fn parse_backend(rest: &str) -> SlashInput {
    const USAGE: &str = "usage: /backend <claude|codex|native|acp|echo> [agent] [--default]";
    if rest.is_empty() {
        return SlashInput::OpenModelMode;
    }
    let mut set_default = false;
    let mut positional: Vec<&str> = Vec::new();
    for tok in rest.split_whitespace() {
        if tok == "--default" {
            set_default = true;
        } else {
            positional.push(tok);
        }
    }
    let Some(name) = positional.first().copied() else {
        return SlashInput::Usage(USAGE);
    };
    let backend = match name.to_ascii_lowercase().as_str() {
        "claude" => BackendKind::Claude,
        "codex" => BackendKind::Codex,
        "native" => BackendKind::Native,
        "acp" => BackendKind::Acp,
        "echo" => BackendKind::Echo,
        _ => return SlashInput::Usage(USAGE),
    };
    let acp_agent = if backend == BackendKind::Acp {
        if positional.len() > 2 {
            return SlashInput::Usage(USAGE);
        }
        positional.get(1).map(|s| (*s).to_string())
    } else {
        if positional.len() > 1 {
            return SlashInput::Usage(USAGE);
        }
        None
    };
    SlashInput::SwitchBackend {
        backend,
        acp_agent,
        set_default,
    }
}
