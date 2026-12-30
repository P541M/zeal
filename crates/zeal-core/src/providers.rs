//! Which providers the user offers for new work (`[providers] disabled`).

use crate::config::ZealConfig;
use serde::{Deserialize, Serialize};
use zeal_llm::parse_provider_and_model;
use zeal_protocol::{
    ApiKeySource, BackendAvailability, BackendKind, CliSignIn, LlmProviderKind,
    ProviderHealthEntry, ProviderKeyStatus,
};

/// One provider that can be turned off. Echo has no ID.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum ProviderId {
    Claude,
    Codex,
    Acp(String),
    Native(LlmProviderKind),
}

/// Never quotes the value, as [`ZealConfig::parse`] promises.
const INVALID_ID: &str = "[providers] disabled takes only claude, codex, acp/<agent>, \
     native/anthropic, native/openai and native/gemini";

impl TryFrom<String> for ProviderId {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        match value.as_str() {
            "claude" => Ok(Self::Claude),
            "codex" => Ok(Self::Codex),
            "native/anthropic" => Ok(Self::Native(LlmProviderKind::Anthropic)),
            "native/openai" => Ok(Self::Native(LlmProviderKind::OpenAi)),
            "native/gemini" => Ok(Self::Native(LlmProviderKind::Gemini)),
            other => other
                .strip_prefix("acp/")
                .filter(|agent| !agent.trim().is_empty())
                .map(|agent| Self::Acp(agent.to_string()))
                .ok_or(INVALID_ID),
        }
    }
}

impl From<ProviderId> for String {
    fn from(id: ProviderId) -> Self {
        id.to_string()
    }
}

impl std::fmt::Display for ProviderId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Claude => f.write_str("claude"),
            Self::Codex => f.write_str("codex"),
            Self::Acp(agent) => write!(f, "acp/{agent}"),
            Self::Native(provider) => write!(
                f,
                "native/{}",
                match provider {
                    LlmProviderKind::Anthropic => "anthropic",
                    LlmProviderKind::OpenAi => "openai",
                    LlmProviderKind::Gemini => "gemini",
                }
            ),
        }
    }
}

impl ProviderId {
    /// The provider that a turn with these choices would run on.
    #[must_use]
    pub fn for_route(
        backend: BackendKind,
        model: Option<&str>,
        acp_agent: Option<&str>,
        config: &ZealConfig,
    ) -> Option<Self> {
        let given = |value: Option<&str>| {
            value
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        };
        match backend {
            BackendKind::Claude => Some(Self::Claude),
            BackendKind::Codex => Some(Self::Codex),
            BackendKind::Acp => Some(Self::Acp(
                given(acp_agent).unwrap_or_else(|| config.acp.default_agent.clone()),
            )),
            BackendKind::Native => {
                let spec = given(model).unwrap_or_else(|| config.llm.default_model.clone());
                Some(Self::Native(parse_provider_and_model(&spec).0))
            }
            BackendKind::Echo => None,
        }
    }

    /// Name for messages and settings. Clients escape agent names before drawing them.
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::Claude => "Claude Code".to_string(),
            Self::Codex => "Codex".to_string(),
            Self::Acp(agent) => format!("ACP: {agent}"),
            Self::Native(LlmProviderKind::Anthropic) => "Anthropic API".to_string(),
            Self::Native(LlmProviderKind::OpenAi) => "OpenAI API".to_string(),
            Self::Native(LlmProviderKind::Gemini) => "Gemini API".to_string(),
        }
    }

    /// Why new work on this provider is refused.
    #[must_use]
    pub fn off_reason(&self) -> String {
        format!(
            "{} is turned off for new chats. Choose another model, or turn it on in Settings.",
            self.label()
        )
    }
}

impl ZealConfig {
    /// The turned-off provider that this route would use, if any.
    #[must_use]
    pub fn off_provider(
        &self,
        backend: BackendKind,
        model: Option<&str>,
        acp_agent: Option<&str>,
    ) -> Option<ProviderId> {
        ProviderId::for_route(backend, model, acp_agent, self)
            .filter(|id| !self.providers.is_enabled(id))
    }

    #[must_use]
    pub fn route_enabled(
        &self,
        backend: BackendKind,
        model: Option<&str>,
        acp_agent: Option<&str>,
    ) -> bool {
        self.off_provider(backend, model, acp_agent).is_none()
    }
}

/// One switch of "Available for new chats".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderRow {
    pub id: ProviderId,
    pub enabled: bool,
    /// Installed, or holding an API key.
    pub ready: bool,
    pub ready_text: &'static str,
    pub account_text: &'static str,
}

/// The switches: both CLIs, every ACP agent and the three direct APIs.
///
/// Built from what the daemon can offer, not from health checks, which may not have run.
#[must_use]
pub fn provider_rows(
    available_backends: &[BackendAvailability],
    provider_keys: &[ProviderKeyStatus],
    config: &ZealConfig,
    health: &[ProviderHealthEntry],
) -> Vec<ProviderRow> {
    let signed_in_as = |backend| {
        health
            .iter()
            .find(|e| e.backend == backend && e.acp_agent.is_none() && e.llm_provider.is_none())
            .and_then(|e| e.sign_in)
            .unwrap_or(CliSignIn::Unknown)
            .label()
    };
    let installed = |backend, agent: Option<&str>| {
        available_backends.iter().any(|b| {
            b.available
                && b.backend == backend
                && (agent.is_none() || b.acp_agent.as_deref() == agent)
        })
    };
    let mut ids = vec![ProviderId::Claude, ProviderId::Codex];
    let agents = available_backends
        .iter()
        .filter(|b| b.backend == BackendKind::Acp)
        .filter_map(|b| b.acp_agent.clone().map(ProviderId::Acp));
    // An agent that was removed keeps its switch while it is off.
    let removed = config
        .providers
        .disabled
        .iter()
        .filter(|id| matches!(id, ProviderId::Acp(_)))
        .cloned();
    for id in agents.chain(removed) {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    ids.extend(
        [
            LlmProviderKind::Anthropic,
            LlmProviderKind::OpenAi,
            LlmProviderKind::Gemini,
        ]
        .map(ProviderId::Native),
    );

    ids.into_iter()
        .map(|id| {
            let (ready, ready_text, account_text) = match &id {
                ProviderId::Native(provider) => {
                    let ready = provider_keys
                        .iter()
                        .any(|k| k.provider == *provider && k.source != ApiKeySource::None);
                    let text = if ready { "API key set" } else { "No API key" };
                    (ready, text, "Direct API, billed separately")
                }
                cli => {
                    let ready = match cli {
                        ProviderId::Claude => installed(BackendKind::Claude, None),
                        ProviderId::Codex => installed(BackendKind::Codex, None),
                        ProviderId::Acp(agent) => installed(BackendKind::Acp, Some(agent)),
                        ProviderId::Native(_) => false,
                    };
                    let text = if ready { "Installed" } else { "Not installed" };
                    let account = match cli {
                        ProviderId::Claude if ready => signed_in_as(BackendKind::Claude),
                        ProviderId::Codex if ready => signed_in_as(BackendKind::Codex),
                        _ => CliSignIn::Unknown.label(),
                    };
                    (ready, text, account)
                }
            };
            ProviderRow {
                enabled: config.providers.is_enabled(&id),
                id,
                ready,
                ready_text,
                account_text,
            }
        })
        .collect()
}

/// What turning `provider` off affects beyond new work, one sentence each.
///
/// Sentences stay short enough for one terminal line.
#[must_use]
pub fn disable_notes(
    provider: &ProviderId,
    rows: &[ProviderRow],
    config: &ZealConfig,
) -> Vec<String> {
    let mut notes = Vec::new();
    let default = config.routing.default_backend.unwrap_or_default();
    if ProviderId::for_route(default, None, None, config).as_ref() == Some(provider) {
        notes.push(format!(
            "{} is your default. New chats ask for a model until you change it.",
            provider.label()
        ));
    }
    let side = config.side_chat.model.as_deref();
    if ProviderId::for_route(BackendKind::Native, side, None, config).as_ref() == Some(provider) {
        notes.push("Side chats use it and will stop working in other chats.".to_string());
    }
    if !rows
        .iter()
        .any(|row| row.ready && row.enabled && row.id != *provider)
    {
        notes.push("No other connected provider is on.".to_string());
    }
    notes
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn parse(raw: &str) -> Result<ZealConfig, crate::CoreError> {
        ZealConfig::parse(Path::new("config.toml"), raw)
    }

    #[test]
    fn a_missing_section_enables_all_and_ids_round_trip() {
        assert!(parse("").expect("parse").providers.disabled.is_empty());
        let raw = "[providers]\ndisabled = [\"codex\", \"acp/x\", \"native/openai\"]\n";
        let ids = parse(raw).expect("parse").providers.disabled;
        let names: Vec<String> = ids.iter().map(ToString::to_string).collect();
        assert_eq!(names, ["codex", "acp/x", "native/openai"]);
        let err = parse("[providers]\ndisabled = [\"sk-secret\"]\n")
            .expect_err("invalid id")
            .to_string();
        assert!(!err.contains("sk-secret"), "{err}");
    }

    #[test]
    fn routes_resolve_default_model_and_agent() {
        let config = parse("[llm]\ndefault_model = \"openai/gpt-5.4\"\n").expect("parse");
        let route = |backend, model| ProviderId::for_route(backend, model, None, &config);
        let openai = Some(ProviderId::Native(LlmProviderKind::OpenAi));
        assert_eq!(route(BackendKind::Native, None), openai);
        assert_eq!(
            route(BackendKind::Native, Some("claude-sonnet-4-6")),
            Some(ProviderId::Native(LlmProviderKind::Anthropic))
        );
        assert_eq!(
            route(BackendKind::Acp, None),
            Some(ProviderId::Acp(config.acp.default_agent.clone()))
        );
        assert_eq!(route(BackendKind::Echo, None), None);
    }
}
