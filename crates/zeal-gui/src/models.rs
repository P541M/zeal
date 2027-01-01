//! Curated model catalog, connected-provider filtering, and adaptive reasoning-level clamping.

use zeal_protocol::{
    AdvertisedModel, ApiKeySource, BackendAvailability, BackendKind, LlmProviderKind, ModelCatalog,
    ProviderKeyStatus, ProviderModels, same_model,
};

/// Visual provider brand shown in the chat-pane pill and model selector headers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProviderBrand {
    Anthropic,
    Gemini,
    OpenAi,
    ClaudeCode,
    Codex,
    Acp,
}

impl ProviderBrand {
    /// Human-readable provider display name.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Anthropic => "Anthropic",
            Self::Gemini => "Gemini",
            Self::OpenAi => "OpenAI",
            Self::ClaudeCode => "Claude Code",
            Self::Codex => "Codex",
            Self::Acp => "CLI",
        }
    }

    /// How Zeal reaches the provider.
    #[must_use]
    pub const fn connection_label(self) -> &'static str {
        match self {
            Self::Anthropic | Self::Gemini | Self::OpenAi => "API",
            Self::ClaudeCode | Self::Codex | Self::Acp => "CLI",
        }
    }

    /// Returns `true` for CLI-backed providers rendered under the single `CLI` heading.
    #[must_use]
    pub const fn is_cli(self) -> bool {
        matches!(self, Self::ClaudeCode | Self::Codex | Self::Acp)
    }

    /// Uppercase section header title inside the model selector popup.
    #[must_use]
    pub const fn section_title(self) -> &'static str {
        match self {
            Self::Anthropic => "ANTHROPIC",
            Self::Gemini => "GEMINI",
            Self::OpenAi => "OPENAI",
            Self::ClaudeCode | Self::Codex | Self::Acp => "CLI",
        }
    }

    /// Embedded SVG asset path served by [`crate::icons::LucideAssets`].
    #[must_use]
    pub const fn logo_asset_path(self) -> &'static str {
        match self {
            Self::Anthropic => "providers/anthropic.svg",
            Self::Gemini => "providers/gemini.svg",
            Self::OpenAi => "providers/openai.svg",
            Self::ClaudeCode => "providers/claude.svg",
            Self::Codex => "providers/codex.svg",
            Self::Acp => "providers/acp.svg",
        }
    }

    /// Canonical display order for provider groups in the model selector popup.
    pub const ORDER: [Self; 6] = [
        Self::Anthropic,
        Self::Gemini,
        Self::OpenAi,
        Self::ClaudeCode,
        Self::Codex,
        Self::Acp,
    ];
}

/// Ordered reasoning effort stops supported by models in the selector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ReasoningLevel {
    Off = 0,
    Low = 1,
    Medium = 2,
    High = 3,
    XHigh = 4,
    Max = 5,
    Ultra = 6,
}

impl ReasoningLevel {
    /// Canonical lowercase wire string persisted in SQLite and sent to backends.
    #[must_use]
    pub const fn as_wire_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::XHigh => "xhigh",
            Self::Max => "max",
            Self::Ultra => "ultra",
        }
    }

    /// Parses a wire string (`"off"`, `"low"`, `"medium"`, `"high"`, `"xhigh"`, `"max"`, `"ultra"`).
    #[must_use]
    pub fn from_wire_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" | "none" => Some(Self::Off),
            "low" => Some(Self::Low),
            "medium" | "med" => Some(Self::Medium),
            "high" => Some(Self::High),
            "xhigh" | "extra_high" | "extra-high" => Some(Self::XHigh),
            "max" => Some(Self::Max),
            "ultra" => Some(Self::Ultra),
            _ => None,
        }
    }

    /// Clean display label shown on the right of the reasoning slider header.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Low => "Low",
            Self::Medium => "Medium",
            Self::High => "High",
            Self::XHigh => "Extra High",
            Self::Max => "Max",
            Self::Ultra => "Ultra",
        }
    }

    /// Compact label shown under each detent stop and in the chat-pane pill.
    #[must_use]
    pub const fn tick_label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Low => "Low",
            Self::Medium => "Med",
            Self::High => "High",
            Self::XHigh => "XHigh",
            Self::Max => "Max",
            Self::Ultra => "Ultra",
        }
    }

    /// Normalized thermal intensity in `0.0..=1.0` driving slider color & glow.
    #[must_use]
    pub const fn thermal_intensity(self) -> f32 {
        match self {
            Self::Off => 0.0,
            Self::Low => 0.25,
            Self::Medium => 0.50,
            Self::High => 0.78,
            Self::XHigh | Self::Max | Self::Ultra => 1.0,
        }
    }
}

/// Metadata for a single selectable model entry in the popup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelSpec {
    pub id: String,
    pub display_name: String,
    pub description: String,
    pub provider: ProviderBrand,
    pub backend: BackendKind,
    pub acp_agent: Option<String>,
    pub supported_reasoning: Vec<ReasoningLevel>,
    /// Eagerly sent on the wire when a user picks this model without a compatible active level.
    pub default_reasoning: Option<ReasoningLevel>,
    /// Accurately reflects provider behavior when a session arrives with `reasoning_effort == None`.
    pub unset_display_reasoning: Option<ReasoningLevel>,
    pub context_window_tokens: u64,
    /// Short mark on the row, such as "Default" or "Recommended".
    pub tag: Option<&'static str>,
    /// True when the provider explicitly advertised this model as its default.
    pub is_default: bool,
}

impl ModelSpec {
    /// Returns `true` when this row represents the provider's own default model
    /// (empty ID on a non-ACP backend).
    #[must_use]
    pub fn is_provider_default(&self) -> bool {
        self.id.is_empty() && self.backend != BackendKind::Acp
    }

    /// Compact human-readable context window label (e.g. `"1M"`, `"200K"`, `"128K"`),
    /// or empty when the context window is unknown (`0`).
    #[must_use]
    pub fn context_window_label(&self) -> String {
        if self.context_window_tokens == 0 {
            String::new()
        } else if self.context_window_tokens >= 1_000_000 {
            format!("{}M", self.context_window_tokens / 1_000_000)
        } else if self.context_window_tokens >= 1_000 {
            format!("{}K", self.context_window_tokens / 1_000)
        } else {
            self.context_window_tokens.to_string()
        }
    }
}

/// Returns the provider-default selectable row for a CLI backend (`Claude` or `Codex`).
///
/// When the catalog includes an advertised default model (`is_default == true`),
/// this row inherits its exact `supported_reasoning` stops (never inventing levels
/// when the default model has zero or one stop). Otherwise, it intersects non-empty
/// stops across catalog entries of that backend. `default_reasoning` and
/// `unset_display_reasoning` stay `None` so provider defaults are preserved until
/// the user explicitly chooses an effort.
#[must_use]
pub fn provider_default_spec(backend: BackendKind, catalog: &[ModelSpec]) -> ModelSpec {
    let supported_reasoning = if let Some(advertised_default) = catalog
        .iter()
        .find(|m| m.backend == backend && m.is_default)
    {
        advertised_default.supported_reasoning.clone()
    } else {
        let mut common_reasoning: Option<Vec<ReasoningLevel>> = None;
        for entry in catalog.iter().filter(|m| m.backend == backend) {
            if entry.supported_reasoning.is_empty() {
                continue;
            }
            match &mut common_reasoning {
                None => common_reasoning = Some(entry.supported_reasoning.clone()),
                Some(stops) => stops.retain(|lvl| entry.supported_reasoning.contains(lvl)),
            }
        }
        common_reasoning.unwrap_or_default()
    };
    let (provider, display_name) = match backend {
        BackendKind::Claude => (ProviderBrand::ClaudeCode, "Claude (default)"),
        BackendKind::Codex => (ProviderBrand::Codex, "Codex (default)"),
        BackendKind::Native => (ProviderBrand::Anthropic, "Default model"),
        BackendKind::Acp | BackendKind::Echo => (ProviderBrand::Acp, "Default"),
    };
    ModelSpec {
        id: String::new(),
        display_name: display_name.to_string(),
        description: "The model your CLI is set to use.".to_string(),
        provider,
        backend,
        acp_agent: None,
        supported_reasoning,
        default_reasoning: None,
        unset_display_reasoning: None,
        context_window_tokens: 0,
        tag: None,
        is_default: false,
    }
}

/// Group of selectable models belonging to a single provider brand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderGroup {
    pub brand: ProviderBrand,
    pub models: Vec<ModelSpec>,
}

fn exact_wire_level(s: &str) -> Option<ReasoningLevel> {
    [
        ReasoningLevel::Off,
        ReasoningLevel::Low,
        ReasoningLevel::Medium,
        ReasoningLevel::High,
        ReasoningLevel::XHigh,
        ReasoningLevel::Max,
        ReasoningLevel::Ultra,
    ]
    .into_iter()
    .find(|lvl| lvl.as_wire_str() == s)
}

fn advertised_to_spec(backend: BackendKind, m: &AdvertisedModel) -> ModelSpec {
    let provider = match backend {
        BackendKind::Codex => ProviderBrand::Codex,
        BackendKind::Claude => ProviderBrand::ClaudeCode,
        BackendKind::Native => ProviderBrand::Anthropic,
        BackendKind::Acp | BackendKind::Echo => ProviderBrand::Acp,
    };
    let (supported_reasoning, default_reasoning, unset_display_reasoning) =
        match m.default_reasoning_effort.as_deref() {
            Some(raw) => match exact_wire_level(raw) {
                Some(default_lvl) => {
                    let mut supported: Vec<ReasoningLevel> = m
                        .reasoning_efforts
                        .iter()
                        .filter_map(|s| exact_wire_level(s))
                        .collect();
                    supported.sort();
                    supported.dedup();
                    let default_in_supported =
                        supported.contains(&default_lvl).then_some(default_lvl);
                    (supported, default_in_supported, Some(default_lvl))
                }
                // Unknown default effort: hide the slider and send no effort, so
                // `clamp_reasoning_for_switch` never fabricates an unchosen level.
                None => (Vec::new(), None, None),
            },
            None => {
                let mut supported: Vec<ReasoningLevel> = m
                    .reasoning_efforts
                    .iter()
                    .filter_map(|s| exact_wire_level(s))
                    .collect();
                supported.sort();
                supported.dedup();
                (supported, None, None)
            }
        };
    ModelSpec {
        id: m.id.clone(),
        display_name: m.display_name.clone(),
        description: m.description.clone(),
        provider,
        backend,
        acp_agent: None,
        supported_reasoning,
        default_reasoning,
        unset_display_reasoning,
        context_window_tokens: m.context_window_tokens.unwrap_or(0),
        // Claude's own entry is already named "Default (recommended)".
        tag: (backend == BackendKind::Codex && m.is_default).then_some("Recommended"),
        is_default: m.is_default,
    }
}

/// The API providers with the picker group of each.
pub(crate) const API_BRANDS: [(LlmProviderKind, ProviderBrand); 3] = [
    (LlmProviderKind::Anthropic, ProviderBrand::Anthropic),
    (LlmProviderKind::Gemini, ProviderBrand::Gemini),
    (LlmProviderKind::OpenAi, ProviderBrand::OpenAi),
];

/// What the API connection of `provider` reported, if anything.
pub(crate) fn api_catalog(
    provider_models: &[ProviderModels],
    provider: LlmProviderKind,
) -> Option<&ModelCatalog> {
    provider_models
        .iter()
        .find(|p| p.llm_provider == Some(provider))
        .map(|p| &p.catalog)
}

/// The row of a model that an API listed. What Zeal knows about the same model is kept.
fn api_spec(brand: ProviderBrand, curated: &[ModelSpec], m: &AdvertisedModel) -> ModelSpec {
    if let Some(known) = curated.iter().find(|c| c.id == m.id) {
        let mut spec = known.clone();
        if let Some(limit) = m.context_window_tokens {
            spec.context_window_tokens = limit;
        }
        return spec;
    }
    let mut spec = advertised_to_spec(BackendKind::Native, m);
    spec.provider = brand;
    // A dated ID keeps its own name, or it would look like the undated one.
    if let Some(known) = curated.iter().find(|c| same_model(&c.id, &m.id)) {
        spec.supported_reasoning = known.supported_reasoning.clone();
        spec.default_reasoning = known.default_reasoning;
        spec.unset_display_reasoning = known.unset_display_reasoning;
        if spec.context_window_tokens == 0 {
            spec.context_window_tokens = known.context_window_tokens;
        }
    }
    spec
}

/// Returns the full curated model catalog including any available ACP agents and
/// live/stale/empty discovered provider catalogs.
#[must_use]
pub fn curated_catalog(
    available_backends: &[BackendAvailability],
    provider_models: &[ProviderModels],
) -> Vec<ModelSpec> {
    use ReasoningLevel as R;

    let mut models = vec![
        // Anthropic (Direct API — BackendKind::Native)
        ModelSpec {
            id: "anthropic/claude-opus-4-6".to_string(),
            display_name: "Claude Opus 4.6".to_string(),
            description: "Flagship reasoning and deep architecture work.".to_string(),
            provider: ProviderBrand::Anthropic,
            backend: BackendKind::Native,
            acp_agent: None,
            supported_reasoning: vec![R::Off, R::Low, R::Medium, R::High, R::XHigh],
            default_reasoning: Some(R::Medium),
            unset_display_reasoning: Some(R::Off),
            context_window_tokens: 200_000,
            tag: None,
            is_default: false,
        },
        ModelSpec {
            id: "anthropic/claude-sonnet-4-6".to_string(),
            display_name: "Claude Sonnet 4.6".to_string(),
            description: "Balanced speed and precision for daily coding.".to_string(),
            provider: ProviderBrand::Anthropic,
            backend: BackendKind::Native,
            acp_agent: None,
            supported_reasoning: vec![R::Off, R::Low, R::Medium, R::High],
            default_reasoning: Some(R::Medium),
            unset_display_reasoning: Some(R::Off),
            context_window_tokens: 200_000,
            tag: None,
            is_default: false,
        },
        ModelSpec {
            id: "anthropic/claude-haiku-4-5".to_string(),
            display_name: "Claude Haiku 4.5".to_string(),
            description: "Ultra-fast responses for quick edits and lookups.".to_string(),
            provider: ProviderBrand::Anthropic,
            backend: BackendKind::Native,
            acp_agent: None,
            supported_reasoning: vec![R::Off, R::Low, R::Medium, R::High],
            default_reasoning: Some(R::Off),
            unset_display_reasoning: Some(R::Off),
            context_window_tokens: 200_000,
            tag: None,
            is_default: false,
        },
        // Gemini (Direct API — BackendKind::Native)
        ModelSpec {
            id: "gemini/gemini-3.1-pro-preview".to_string(),
            display_name: "Gemini 3.1 Pro".to_string(),
            description: "Next-gen multimodal reasoning with 1M context.".to_string(),
            provider: ProviderBrand::Gemini,
            backend: BackendKind::Native,
            acp_agent: None,
            supported_reasoning: vec![R::Low, R::Medium, R::High],
            default_reasoning: Some(R::Medium),
            unset_display_reasoning: Some(R::Medium),
            context_window_tokens: 1_000_000,
            tag: None,
            is_default: false,
        },
        ModelSpec {
            id: "gemini/gemini-2.5-pro".to_string(),
            display_name: "Gemini 2.5 Pro".to_string(),
            description: "Deep thinking model with full 1M token window.".to_string(),
            provider: ProviderBrand::Gemini,
            backend: BackendKind::Native,
            acp_agent: None,
            supported_reasoning: vec![R::Low, R::Medium, R::High, R::XHigh],
            default_reasoning: Some(R::Medium),
            unset_display_reasoning: Some(R::Medium),
            context_window_tokens: 1_000_000,
            tag: None,
            is_default: false,
        },
        ModelSpec {
            id: "gemini/gemini-2.5-flash".to_string(),
            display_name: "Gemini 2.5 Flash".to_string(),
            description: "Fast, low-latency thinking model with 1M window.".to_string(),
            provider: ProviderBrand::Gemini,
            backend: BackendKind::Native,
            acp_agent: None,
            supported_reasoning: vec![R::Off, R::Low, R::Medium, R::High],
            default_reasoning: Some(R::Low),
            unset_display_reasoning: Some(R::Low),
            context_window_tokens: 1_000_000,
            tag: None,
            is_default: false,
        },
        // OpenAI (Direct API — BackendKind::Native)
        ModelSpec {
            id: "openai/gpt-5.4".to_string(),
            display_name: "GPT-5.4".to_string(),
            description: "Frontier general and software engineering model.".to_string(),
            provider: ProviderBrand::OpenAi,
            backend: BackendKind::Native,
            acp_agent: None,
            supported_reasoning: Vec::new(),
            default_reasoning: None,
            unset_display_reasoning: None,
            context_window_tokens: 200_000,
            tag: None,
            is_default: false,
        },
        ModelSpec {
            id: "openai/gpt-5.3-codex".to_string(),
            display_name: "GPT-5.3 Codex".to_string(),
            description: "Agentic coding model tuned for long-horizon tasks.".to_string(),
            provider: ProviderBrand::OpenAi,
            backend: BackendKind::Native,
            acp_agent: None,
            supported_reasoning: vec![R::Low, R::Medium, R::High, R::XHigh],
            default_reasoning: Some(R::Medium),
            unset_display_reasoning: Some(R::Medium),
            context_window_tokens: 200_000,
            tag: None,
            is_default: false,
        },
        ModelSpec {
            id: "openai/o4-mini".to_string(),
            display_name: "o4-mini".to_string(),
            description: "Compact, high-speed reasoning for STEM and code.".to_string(),
            provider: ProviderBrand::OpenAi,
            backend: BackendKind::Native,
            acp_agent: None,
            supported_reasoning: vec![R::Low, R::Medium, R::High],
            default_reasoning: Some(R::Medium),
            unset_display_reasoning: Some(R::Medium),
            context_window_tokens: 200_000,
            tag: None,
            is_default: false,
        },
        ModelSpec {
            id: "openai/gpt-4o".to_string(),
            display_name: "GPT-4o".to_string(),
            description: "Fast non-reasoning multimodal model.".to_string(),
            provider: ProviderBrand::OpenAi,
            backend: BackendKind::Native,
            acp_agent: None,
            supported_reasoning: Vec::new(),
            default_reasoning: None,
            unset_display_reasoning: None,
            context_window_tokens: 128_000,
            tag: None,
            is_default: false,
        },
        // Claude Code (CLI — BackendKind::Claude)
        ModelSpec {
            id: "opus".to_string(),
            display_name: "Opus".to_string(),
            description: "Latest Opus your CLI offers.".to_string(),
            provider: ProviderBrand::ClaudeCode,
            backend: BackendKind::Claude,
            acp_agent: None,
            supported_reasoning: vec![R::Low, R::Medium, R::High, R::XHigh, R::Max],
            default_reasoning: None,
            unset_display_reasoning: None,
            context_window_tokens: 0,
            tag: None,
            is_default: false,
        },
        ModelSpec {
            id: "sonnet".to_string(),
            display_name: "Sonnet".to_string(),
            description: "Latest Sonnet your CLI offers.".to_string(),
            provider: ProviderBrand::ClaudeCode,
            backend: BackendKind::Claude,
            acp_agent: None,
            supported_reasoning: vec![R::Low, R::Medium, R::High],
            default_reasoning: None,
            unset_display_reasoning: None,
            context_window_tokens: 0,
            tag: None,
            is_default: false,
        },
        ModelSpec {
            id: "haiku".to_string(),
            display_name: "Haiku".to_string(),
            description: "Latest Haiku your CLI offers.".to_string(),
            provider: ProviderBrand::ClaudeCode,
            backend: BackendKind::Claude,
            acp_agent: None,
            supported_reasoning: Vec::new(),
            default_reasoning: None,
            unset_display_reasoning: None,
            context_window_tokens: 0,
            tag: None,
            is_default: false,
        },
        // Codex (CLI — BackendKind::Codex)
        ModelSpec {
            id: "gpt-5.3-codex".to_string(),
            display_name: "GPT-5.3 Codex".to_string(),
            description: "Agentic coding via local Codex CLI.".to_string(),
            provider: ProviderBrand::Codex,
            backend: BackendKind::Codex,
            acp_agent: None,
            supported_reasoning: vec![R::Low, R::Medium, R::High, R::XHigh],
            default_reasoning: Some(R::Medium),
            unset_display_reasoning: Some(R::Medium),
            context_window_tokens: 0,
            tag: None,
            is_default: false,
        },
        ModelSpec {
            id: "gpt-5.4".to_string(),
            display_name: "GPT-5.4".to_string(),
            description: "Frontier general coding via local Codex CLI.".to_string(),
            provider: ProviderBrand::Codex,
            backend: BackendKind::Codex,
            acp_agent: None,
            supported_reasoning: vec![R::Low, R::Medium, R::High, R::XHigh],
            default_reasoning: Some(R::Medium),
            unset_display_reasoning: Some(R::Medium),
            context_window_tokens: 0,
            tag: None,
            is_default: false,
        },
        ModelSpec {
            id: "o4-mini".to_string(),
            display_name: "o4-mini".to_string(),
            description: "Fast reasoning turns via local Codex CLI.".to_string(),
            provider: ProviderBrand::Codex,
            backend: BackendKind::Codex,
            acp_agent: None,
            supported_reasoning: vec![R::Low, R::Medium, R::High],
            default_reasoning: Some(R::Medium),
            unset_display_reasoning: Some(R::Medium),
            context_window_tokens: 0,
            tag: None,
            is_default: false,
        },
    ];

    // Replace curated CLI suggestions when a live, stale, or empty catalog was reported.
    for backend in [BackendKind::Claude, BackendKind::Codex] {
        if let Some(provider) = provider_models.iter().find(|p| p.backend == backend) {
            match &provider.catalog {
                ModelCatalog::Live { models: discovered }
                | ModelCatalog::Stale { models: discovered } => {
                    models.retain(|m| m.backend != backend);
                    models.extend(discovered.iter().map(|m| advertised_to_spec(backend, m)));
                }
                ModelCatalog::Empty => {
                    models.retain(|m| m.backend != backend);
                }
                ModelCatalog::Unsupported | ModelCatalog::Failed => {}
            }
        }
    }

    // Replace API suggestions only when the connection listed something: an empty group
    // would disappear and take manual ID entry with it.
    for (provider, brand) in API_BRANDS {
        let Some(ModelCatalog::Live { models: listed } | ModelCatalog::Stale { models: listed }) =
            api_catalog(provider_models, provider)
        else {
            continue;
        };
        let (curated, rest): (Vec<_>, Vec<_>) =
            models.into_iter().partition(|m| m.provider == brand);
        models = rest;
        models.extend(listed.iter().map(|m| api_spec(brand, &curated, m)));
    }

    // Dynamic ACP entries for installed/available ACP agents (deduplicated, canonical CLI order).
    let mut acp_names: Vec<String> = Vec::new();
    for entry in available_backends {
        if entry.backend == BackendKind::Acp
            && entry.available
            && let Some(agent_name) = entry
                .acp_agent
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            && !acp_names.iter().any(|existing| existing == agent_name)
        {
            acp_names.push(agent_name.to_string());
        }
    }
    acp_names.sort_by_key(|a| acp_agent_sort_key(a));
    for agent_name in acp_names {
        if agent_name == "agy"
            && let Some(
                ModelCatalog::Live { models: listed } | ModelCatalog::Stale { models: listed },
            ) = provider_models
                .iter()
                .find(|p| p.backend == BackendKind::Acp)
                .map(|p| &p.catalog)
            && !listed.is_empty()
        {
            models.extend(listed.iter().map(|m| ModelSpec {
                acp_agent: Some(agent_name.clone()),
                ..advertised_to_spec(BackendKind::Acp, m)
            }));
            continue;
        }
        models.push(ModelSpec {
            id: agent_name.clone(),
            display_name: acp_agent_display_name(&agent_name),
            description: acp_agent_description(&agent_name).to_string(),
            provider: ProviderBrand::Acp,
            backend: BackendKind::Acp,
            acp_agent: Some(agent_name),
            supported_reasoning: Vec::new(),
            default_reasoning: None,
            unset_display_reasoning: None,
            context_window_tokens: 0,
            tag: None,
            is_default: false,
        });
    }

    models
}

/// Canonical display sort order for ACP-backed CLI agents:
/// Antigravity (`agy`), Gemini CLI (`gemini`), OpenCode (`opencode`), then custom sorted by name.
#[must_use]
pub fn acp_agent_sort_key(agent: &str) -> (u8, String) {
    let rank = match agent {
        "agy" => 0,
        "gemini" => 1,
        "opencode" => 2,
        _ => 3,
    };
    (rank, agent.to_ascii_lowercase())
}

/// Clean display name for an ACP-backed CLI agent (protocol/experimental details live in Providers).
#[must_use]
pub fn acp_agent_display_name(agent: &str) -> String {
    match agent {
        "agy" => "Antigravity".to_string(),
        "gemini" => "Gemini CLI".to_string(),
        "opencode" => "OpenCode".to_string(),
        other => other.to_string(),
    }
}

/// Protocol and experimental status copy shown only in Providers connection details.
#[must_use]
pub fn acp_agent_protocol_detail(agent: &str) -> &'static str {
    match agent {
        "agy" => "ACP protocol · Models and limits from Antigravity CLI",
        "gemini" => {
            "ACP protocol · Experimental (--experimental-acp) · Uses agent default; separate from Direct API billing"
        }
        "opencode" => {
            "ACP protocol · Experimental · Uses agent default (model discovery unsupported)"
        }
        _ => "ACP protocol · Uses agent default (model discovery unsupported)",
    }
}

fn acp_agent_description(agent: &str) -> &'static str {
    match agent {
        "gemini" | "opencode" => "Local CLI agent connected over ACP.",
        _ => "Local CLI agent connected over ACP.",
    }
}

fn api_provider_connected(keys: &[ProviderKeyStatus], provider: LlmProviderKind) -> bool {
    keys.iter()
        .any(|k| k.provider == provider && k.source != ApiKeySource::None)
}

fn cli_backend_available(available: &[BackendAvailability], backend: BackendKind) -> bool {
    available
        .iter()
        .any(|b| b.backend == backend && b.available)
}

/// Returns `true` if at least one direct API key or external CLI/ACP backend is connected.
#[must_use]
pub fn has_any_connected_provider(
    provider_keys: &[ProviderKeyStatus],
    available_backends: &[BackendAvailability],
) -> bool {
    provider_keys.iter().any(|k| k.source != ApiKeySource::None)
        || available_backends.iter().any(|b| b.available)
}

pub(crate) fn model_matches_active(
    spec: &ModelSpec,
    active_backend: BackendKind,
    active_model: Option<&str>,
    active_acp_agent: Option<&str>,
) -> bool {
    if spec.backend != active_backend {
        return false;
    }
    if active_backend == BackendKind::Acp {
        return spec.acp_agent.as_deref() == active_acp_agent
            && (active_acp_agent != Some("agy") || spec.id == active_model.unwrap_or("agy"));
    }
    let Some(raw) = active_model.map(str::trim).filter(|s| !s.is_empty()) else {
        return spec.is_provider_default();
    };
    if spec.id.eq_ignore_ascii_case(raw) {
        return true;
    }
    // Match bare model names against prefixed Native catalog IDs (e.g. "claude-opus-4-6" == "anthropic/claude-opus-4-6").
    spec.id
        .split_once('/')
        .is_some_and(|(_, bare)| bare.eq_ignore_ascii_case(raw))
}

fn synthesize_fallback_spec(
    active_backend: BackendKind,
    active_model: Option<&str>,
    active_acp_agent: Option<&str>,
    catalog: &[ModelSpec],
) -> ModelSpec {
    let trimmed_model = active_model.map(str::trim).filter(|s| !s.is_empty());
    if trimmed_model.is_none() && matches!(active_backend, BackendKind::Claude | BackendKind::Codex)
    {
        return provider_default_spec(active_backend, catalog);
    }
    let (provider, display_name, id) = match active_backend {
        BackendKind::Native => match trimmed_model {
            Some(model_id) => {
                let lower = model_id.to_ascii_lowercase();
                let brand = if lower.starts_with("gemini") || lower.starts_with("gemini/") {
                    ProviderBrand::Gemini
                } else if lower.starts_with("openai/")
                    || lower.starts_with("gpt")
                    || lower.starts_with("o1")
                    || lower.starts_with("o3")
                    || lower.starts_with("o4")
                    || lower.starts_with("codex")
                {
                    ProviderBrand::OpenAi
                } else {
                    ProviderBrand::Anthropic
                };
                let bare = model_id.split_once('/').map_or(model_id, |(_, rest)| rest);
                (brand, bare.to_string(), model_id.to_string())
            }
            None => (
                ProviderBrand::Anthropic,
                "Default model".to_string(),
                String::new(),
            ),
        },
        BackendKind::Claude => (
            ProviderBrand::ClaudeCode,
            trimmed_model
                .map(str::to_string)
                .unwrap_or_else(|| "Claude (default)".to_string()),
            trimmed_model.unwrap_or("").to_string(),
        ),
        BackendKind::Codex => (
            ProviderBrand::Codex,
            trimmed_model
                .map(str::to_string)
                .unwrap_or_else(|| "Codex (default)".to_string()),
            trimmed_model.unwrap_or("").to_string(),
        ),
        BackendKind::Acp => {
            let agent = active_acp_agent.unwrap_or("acp");
            (
                ProviderBrand::Acp,
                trimmed_model
                    .filter(|m| agent == "agy" && *m != agent)
                    .map(str::to_owned)
                    .unwrap_or_else(|| acp_agent_display_name(agent)),
                trimmed_model.unwrap_or(agent).to_string(),
            )
        }
        BackendKind::Echo => (
            ProviderBrand::Acp,
            trimmed_model
                .map(str::to_string)
                .unwrap_or_else(|| "Echo".to_string()),
            trimmed_model.unwrap_or("echo").to_string(),
        ),
    };

    ModelSpec {
        id,
        display_name,
        description: "Active session model.".to_string(),
        provider,
        backend: active_backend,
        acp_agent: active_acp_agent.map(str::to_string),
        supported_reasoning: Vec::new(),
        default_reasoning: None,
        unset_display_reasoning: None,
        context_window_tokens: 0,
        tag: None,
        is_default: false,
    }
}

/// Filters provider groups by model name, model ID, or provider name.
#[must_use]
pub fn filter_provider_groups(groups: &[ProviderGroup], query: &str) -> Vec<ProviderGroup> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return groups.to_vec();
    }
    let tokens: Vec<String> = trimmed
        .split_whitespace()
        .map(|tok| tok.to_ascii_lowercase())
        .collect();
    let allow_manual = !trimmed.chars().any(char::is_whitespace);

    // Kept for the end, so that Enter picks a real match of a later provider first.
    let mut manual_only = Vec::new();
    let mut filtered: Vec<ProviderGroup> = groups
        .iter()
        .filter_map(|group| {
            let provider_lower =
                format!("{} {}", group.brand.label(), group.brand.connection_label())
                    .to_ascii_lowercase();
            let mut models: Vec<ModelSpec> = group
                .models
                .iter()
                .filter(|m| {
                    let name_lower = m.display_name.to_ascii_lowercase();
                    let id_lower = m.id.to_ascii_lowercase();
                    tokens.iter().all(|tok| {
                        name_lower.contains(tok)
                            || id_lower.contains(tok)
                            || provider_lower.contains(tok)
                            || m.acp_agent.as_deref().is_some_and(|a| {
                                acp_agent_display_name(a).to_ascii_lowercase().contains(tok)
                            })
                    })
                })
                .cloned()
                .collect();
            let no_match = models.is_empty();
            // An API model needs its provider prefix, so Zeal never guesses the provider.
            let api = |prefix: &str| {
                trimmed
                    .split_once('/')
                    .is_some_and(|(typed, rest)| {
                        typed.eq_ignore_ascii_case(prefix) && !rest.is_empty()
                    })
                    .then_some(BackendKind::Native)
            };
            let manual_backend = match group.brand {
                ProviderBrand::ClaudeCode => Some(BackendKind::Claude),
                ProviderBrand::Codex => Some(BackendKind::Codex),
                ProviderBrand::Anthropic => api("anthropic"),
                ProviderBrand::Gemini => api("gemini"),
                ProviderBrand::OpenAi => api("openai"),
                ProviderBrand::Acp => None,
            };
            if let Some(backend) = manual_backend
                && allow_manual
                && !group.models.iter().any(|m| {
                    m.id == trimmed
                        || (backend == BackendKind::Native && m.id.eq_ignore_ascii_case(trimmed))
                })
            {
                let label = group.brand.label();
                models.push(ModelSpec {
                    id: trimmed.to_string(),
                    display_name: format!("Use \"{trimmed}\" with {label}"),
                    description: format!("Send this model ID directly to {label}."),
                    provider: group.brand,
                    backend,
                    acp_agent: None,
                    supported_reasoning: Vec::new(),
                    default_reasoning: None,
                    unset_display_reasoning: None,
                    context_window_tokens: 0,
                    tag: None,
                    is_default: false,
                });
            }
            if models.is_empty() {
                return None;
            }
            let found = ProviderGroup {
                brand: group.brand,
                models,
            };
            if no_match {
                manual_only.push(found);
                return None;
            }
            Some(found)
        })
        .collect();
    filtered.extend(manual_only);
    filtered
}

/// Filters the curated catalog to usable connected providers only.
///
/// Never inserts disconnected, signed-out, or disabled fallback rows into the returned
/// groups; use [`resolve_active_model`] to preserve the active session's identity.
#[must_use]
pub fn visible_provider_groups(
    provider_keys: &[ProviderKeyStatus],
    available_backends: &[BackendAvailability],
    provider_models: &[ProviderModels],
    _active_backend: BackendKind,
    _active_model: Option<&str>,
    _active_acp_agent: Option<&str>,
) -> Vec<ProviderGroup> {
    let catalog = curated_catalog(available_backends, provider_models);
    let mut groups: Vec<ProviderGroup> = Vec::new();

    for brand in ProviderBrand::ORDER {
        let connected = match brand {
            ProviderBrand::Anthropic => {
                api_provider_connected(provider_keys, LlmProviderKind::Anthropic)
            }
            ProviderBrand::Gemini => api_provider_connected(provider_keys, LlmProviderKind::Gemini),
            ProviderBrand::OpenAi => api_provider_connected(provider_keys, LlmProviderKind::OpenAi),
            ProviderBrand::ClaudeCode => {
                cli_backend_available(available_backends, BackendKind::Claude)
            }
            ProviderBrand::Codex => cli_backend_available(available_backends, BackendKind::Codex),
            ProviderBrand::Acp => cli_backend_available(available_backends, BackendKind::Acp),
        };
        if !connected {
            continue;
        }
        let mut models: Vec<ModelSpec> = catalog
            .iter()
            .filter(|m| m.provider == brand)
            .cloned()
            .collect();
        match brand {
            ProviderBrand::ClaudeCode => {
                models.insert(0, provider_default_spec(BackendKind::Claude, &catalog))
            }
            ProviderBrand::Codex => {
                models.insert(0, provider_default_spec(BackendKind::Codex, &catalog))
            }
            _ => {}
        }
        if !models.is_empty() {
            groups.push(ProviderGroup { brand, models });
        }
    }

    groups
}

/// Resolves the [`ModelSpec`] matching the session's active backend/model/acp_agent.
///
/// Checks visible usable groups first, then the known catalog, and finally synthesizes
/// a fallback spec so existing sessions always preserve their identity even when their
/// provider is signed out, disabled, or unavailable.
#[must_use]
pub fn resolve_active_model(
    groups: &[ProviderGroup],
    active_backend: BackendKind,
    active_model: Option<&str>,
    active_acp_agent: Option<&str>,
    catalog: &[ModelSpec],
) -> ModelSpec {
    for group in groups {
        if let Some(found) = group
            .models
            .iter()
            .find(|m| model_matches_active(m, active_backend, active_model, active_acp_agent))
        {
            return found.clone();
        }
    }
    if let Some(found) = catalog
        .iter()
        .find(|m| model_matches_active(m, active_backend, active_model, active_acp_agent))
    {
        return found.clone();
    }
    if active_backend != BackendKind::Acp
        && let Some(found) = curated_catalog(&[], &[])
            .into_iter()
            .find(|m| model_matches_active(m, active_backend, active_model, active_acp_agent))
    {
        return found;
    }
    synthesize_fallback_spec(active_backend, active_model, active_acp_agent, catalog)
}

/// Returns `true` when picking `spec` would change nothing about the session.
///
/// A provider default row also stands for the default effort, so it still applies
/// while an explicit effort is set.
#[must_use]
pub fn is_current_selection(
    spec: &ModelSpec,
    backend: BackendKind,
    model: Option<&str>,
    acp_agent: Option<&str>,
    effort: Option<&str>,
) -> bool {
    spec.backend == backend
        && spec.id == zeal_protocol::explicit_model(model).unwrap_or("")
        && spec.acp_agent.as_deref() == acp_agent
        && !(spec.is_provider_default() && effort.is_some())
}

/// Returns the reasoning effort to send when selecting `target` from `current`.
///
/// Selecting a provider default row always sends `None` so Zeal never fabricates an
/// explicit effort level for an unknown default model.
#[must_use]
pub fn reasoning_for_selection(
    target: &ModelSpec,
    current: Option<ReasoningLevel>,
) -> Option<ReasoningLevel> {
    if target.is_provider_default() {
        None
    } else {
        clamp_reasoning_for_switch(target, current)
    }
}

/// Returns the effective [`ReasoningLevel`] to display for `spec` given the session's wire `effort`.
#[must_use]
pub fn effective_reasoning_level(
    spec: &ModelSpec,
    wire_effort: Option<&str>,
) -> Option<ReasoningLevel> {
    if spec.supported_reasoning.is_empty() {
        return None;
    }
    let mut parsed = wire_effort.and_then(ReasoningLevel::from_wire_str);
    // The core drops a CLI effort that the model does not list, so show it as unset.
    // Native adapters map unlisted levels, so those clamp instead.
    if matches!(spec.backend, BackendKind::Claude | BackendKind::Codex) {
        parsed = parsed.filter(|lvl| spec.supported_reasoning.contains(lvl));
    }
    match parsed {
        Some(parsed) => clamp_reasoning_for_switch(spec, Some(parsed)),
        None => spec
            .unset_display_reasoning
            .or(spec.default_reasoning)
            .and_then(|lvl| clamp_reasoning_for_switch(spec, Some(lvl))),
    }
}

/// Clamps `current` onto `target`'s supported reasoning stops when switching models.
#[must_use]
pub fn clamp_reasoning_for_switch(
    target: &ModelSpec,
    current: Option<ReasoningLevel>,
) -> Option<ReasoningLevel> {
    if target.supported_reasoning.is_empty() {
        return None;
    }
    let Some(cur) = current else {
        return target
            .default_reasoning
            .filter(|d| target.supported_reasoning.contains(d));
    };
    if target.supported_reasoning.contains(&cur) {
        return Some(cur);
    }
    // Prefer clamping downward to the highest supported stop <= cur; otherwise pick lowest >= cur.
    target
        .supported_reasoning
        .iter()
        .copied()
        .rev()
        .find(|&lvl| lvl <= cur)
        .or_else(|| target.supported_reasoning.first().copied())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_default_is_a_curated_native_anthropic_model() {
        let default = zeal_core::config::ZealConfig::default().llm.default_model;
        assert!(
            curated_catalog(&[], &[]).iter().any(|spec| {
                spec.provider == ProviderBrand::Anthropic
                    && model_matches_active(spec, BackendKind::Native, Some(&default), None)
            }),
            "default model missing from catalog: {default}"
        );
    }

    #[test]
    fn native_gpt_54_hides_reasoning_but_codex_keeps_it() {
        let models = curated_catalog(&[], &[]);
        let native = models
            .iter()
            .find(|spec| spec.id == "openai/gpt-5.4")
            .unwrap();
        let codex = models.iter().find(|spec| spec.id == "gpt-5.4").unwrap();
        assert_eq!(effective_reasoning_level(native, Some("high")), None);
        assert_eq!(
            effective_reasoning_level(codex, Some("high")),
            Some(ReasoningLevel::High)
        );
    }

    fn key(provider: LlmProviderKind, source: ApiKeySource) -> ProviderKeyStatus {
        ProviderKeyStatus { provider, source }
    }

    fn cli(backend: BackendKind, acp_agent: Option<&str>, available: bool) -> BackendAvailability {
        BackendAvailability {
            backend,
            acp_agent: acp_agent.map(str::to_string),
            available,
        }
    }

    #[test]
    fn filters_to_connected_api_providers_and_available_clis() {
        let keys = vec![
            key(LlmProviderKind::Anthropic, ApiKeySource::Keychain),
            key(LlmProviderKind::OpenAi, ApiKeySource::None),
            key(LlmProviderKind::Gemini, ApiKeySource::None),
        ];
        let clis = vec![
            cli(BackendKind::Claude, None, false),
            cli(BackendKind::Codex, None, true),
            cli(BackendKind::Acp, Some("agy"), false),
        ];
        assert!(has_any_connected_provider(&keys, &clis));
        let groups = visible_provider_groups(
            &keys,
            &clis,
            &[],
            BackendKind::Native,
            Some("anthropic/claude-opus-4-6"),
            None,
        );
        let brands: Vec<ProviderBrand> = groups.iter().map(|g| g.brand).collect();
        assert_eq!(brands, vec![ProviderBrand::Anthropic, ProviderBrand::Codex]);
    }

    #[test]
    fn synthesizes_fallback_when_zero_providers_connected() {
        let keys = vec![
            key(LlmProviderKind::Anthropic, ApiKeySource::None),
            key(LlmProviderKind::OpenAi, ApiKeySource::None),
            key(LlmProviderKind::Gemini, ApiKeySource::None),
        ];
        let clis = vec![
            cli(BackendKind::Claude, None, false),
            cli(BackendKind::Codex, None, false),
        ];
        assert!(!has_any_connected_provider(&keys, &clis));
        let groups = visible_provider_groups(&keys, &clis, &[], BackendKind::Claude, None, None);
        assert!(
            groups.is_empty(),
            "zero usable providers must produce empty groups"
        );
        let catalog = curated_catalog(&clis, &[]);
        let active = resolve_active_model(&groups, BackendKind::Claude, None, None, &catalog);
        assert_eq!(active.provider, ProviderBrand::ClaudeCode);
    }

    #[test]
    fn clamps_xhigh_down_to_high_and_clears_for_gpt4o() {
        let catalog = curated_catalog(&[], &[]);
        let flash = catalog
            .iter()
            .find(|m| m.id == "gemini/gemini-2.5-flash")
            .expect("gemini flash");
        let gpt4o = catalog
            .iter()
            .find(|m| m.id == "openai/gpt-4o")
            .expect("gpt-4o");
        let opus = catalog
            .iter()
            .find(|m| m.id == "anthropic/claude-opus-4-6")
            .expect("opus");

        assert_eq!(
            clamp_reasoning_for_switch(flash, Some(ReasoningLevel::XHigh)),
            Some(ReasoningLevel::High)
        );
        assert_eq!(
            clamp_reasoning_for_switch(gpt4o, Some(ReasoningLevel::XHigh)),
            None
        );
        assert_eq!(
            clamp_reasoning_for_switch(opus, None),
            Some(ReasoningLevel::Medium)
        );
    }

    #[test]
    fn effective_reasoning_respects_unset_provider_defaults() {
        let catalog = curated_catalog(&[], &[]);
        let opus = catalog
            .iter()
            .find(|m| m.id == "anthropic/claude-opus-4-6")
            .expect("opus");
        let pro = catalog
            .iter()
            .find(|m| m.id == "gemini/gemini-2.5-pro")
            .expect("gemini pro");

        assert_eq!(
            effective_reasoning_level(opus, None),
            Some(ReasoningLevel::Off)
        );
        assert_eq!(
            effective_reasoning_level(pro, None),
            Some(ReasoningLevel::Medium)
        );
        assert_eq!(
            effective_reasoning_level(opus, Some("high")),
            Some(ReasoningLevel::High)
        );
    }

    #[test]
    fn dynamic_acp_agents_appear_when_available() {
        let clis = vec![
            cli(BackendKind::Acp, Some("z-custom"), true),
            cli(BackendKind::Acp, Some("agy"), true),
            cli(BackendKind::Acp, Some("agy"), true),
            cli(BackendKind::Acp, Some("a-custom"), true),
            cli(BackendKind::Acp, Some("opencode"), false),
        ];
        let listed = ProviderModels {
            backend: BackendKind::Acp,
            llm_provider: None,
            account: None,
            catalog: ModelCatalog::Live {
                models: vec![
                    serde_json::from_str(r#"{"id":"neon","display_name":"Gemini Neon"}"#).unwrap(),
                ],
            },
        };
        let catalog = curated_catalog(&clis, &[listed]);
        let neon = catalog.iter().find(|m| m.id == "neon").unwrap();
        assert!(model_matches_active(
            neon,
            BackendKind::Acp,
            Some("neon"),
            Some("agy")
        ));
        assert!(!model_matches_active(
            neon,
            BackendKind::Acp,
            Some("other"),
            Some("agy")
        ));
        assert!(!model_matches_active(
            neon,
            BackendKind::Acp,
            Some("neon"),
            Some("a-custom")
        ));
        let groups = visible_provider_groups(&[], &clis, &[], BackendKind::Acp, None, Some("agy"));
        let acp_group = groups
            .iter()
            .find(|g| g.brand == ProviderBrand::Acp)
            .expect("ACP group");
        let names: Vec<Option<&str>> = acp_group
            .models
            .iter()
            .map(|m| m.acp_agent.as_deref())
            .collect();
        assert_eq!(
            names,
            vec![Some("agy"), Some("a-custom"), Some("z-custom")],
            "deduplicated and ordered with built-ins first then custom sorted"
        );
        assert!(
            acp_group
                .models
                .iter()
                .all(|m| m.supported_reasoning.is_empty())
        );

        let exp_clis = vec![
            cli(BackendKind::Acp, Some("custom-x"), true),
            cli(BackendKind::Acp, Some("opencode"), true),
            cli(BackendKind::Acp, Some("gemini"), true),
            cli(BackendKind::Acp, Some("agy"), true),
        ];
        let exp_groups =
            visible_provider_groups(&[], &exp_clis, &[], BackendKind::Acp, None, Some("gemini"));
        let exp_models = &exp_groups
            .iter()
            .find(|g| g.brand == ProviderBrand::Acp)
            .expect("ACP group")
            .models;
        let ids: Vec<&str> = exp_models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, vec!["agy", "gemini", "opencode", "custom-x"]);
        assert_eq!(exp_models[0].display_name, "Antigravity");
        assert_eq!(exp_models[1].display_name, "Gemini CLI");
        assert_eq!(exp_models[2].display_name, "OpenCode");
        assert_eq!(exp_models[3].display_name, "custom-x");
        // Picker display names keep protocol and experimental details out (Providers-only).
        for m in exp_models {
            assert!(!m.display_name.contains("ACP"));
            assert!(!m.display_name.contains("Experimental"));
            assert!(!m.display_name.contains("(agy)"));
        }
        assert!(acp_agent_protocol_detail("agy").contains("ACP"));
        assert!(acp_agent_protocol_detail("gemini").contains("Experimental"));
        assert!(acp_agent_protocol_detail("opencode").contains("Experimental"));
        assert!(acp_agent_protocol_detail("custom-x").contains("ACP"));
    }

    #[test]
    fn no_selection_is_the_provider_default_and_never_a_catalog_entry() {
        for (backend, brand) in [
            (BackendKind::Claude, ProviderBrand::ClaudeCode),
            (BackendKind::Codex, ProviderBrand::Codex),
        ] {
            for connected in [true, false] {
                let clis = vec![cli(backend, None, connected)];
                let catalog = curated_catalog(&clis, &[]);
                let groups = visible_provider_groups(&[], &clis, &[], backend, None, None);
                if connected {
                    let group = groups
                        .iter()
                        .find(|g| g.brand == brand)
                        .expect("backend group");
                    let default_rows: Vec<_> = group
                        .models
                        .iter()
                        .filter(|m| m.is_provider_default())
                        .collect();
                    assert_eq!(default_rows.len(), 1, "exactly one default row");
                } else {
                    assert!(
                        groups.is_empty(),
                        "disconnected backend must not appear in picker groups"
                    );
                }

                let active = resolve_active_model(&groups, backend, None, None, &catalog);
                assert!(active.is_provider_default());
                assert_eq!(active.id, "");
                assert_eq!(active.context_window_label(), "");
                assert_eq!(
                    reasoning_for_selection(&active, Some(ReasoningLevel::High)),
                    None
                );
                // Clicking the selected default row again clears a picked effort.
                assert!(is_current_selection(&active, backend, None, None, None));
                assert!(!is_current_selection(
                    &active,
                    backend,
                    None,
                    None,
                    Some("high")
                ));

                // Reversing group and model order must yield the exact same default row.
                let mut reversed: Vec<ProviderGroup> = groups
                    .iter()
                    .rev()
                    .cloned()
                    .map(|mut g| {
                        g.models.reverse();
                        g
                    })
                    .collect();
                let active_rev = resolve_active_model(&reversed, backend, None, None, &catalog);
                assert_eq!(active_rev, active);
                reversed.clear();
            }

            // Custom unknown ID gives one synthesized active row with the ID unchanged.
            let clis = vec![cli(backend, None, true)];
            let catalog = curated_catalog(&clis, &[]);
            let groups =
                visible_provider_groups(&[], &clis, &[], backend, Some("my-org/custom-id"), None);
            let active =
                resolve_active_model(&groups, backend, Some("my-org/custom-id"), None, &catalog);
            assert_eq!(active.id, "my-org/custom-id");
            assert_eq!(active.context_window_label(), "");
            assert!(!active.is_provider_default());
        }
    }

    #[test]
    fn filter_provider_groups_matches_model_and_provider_names() {
        let keys = vec![
            key(LlmProviderKind::Anthropic, ApiKeySource::Keychain),
            key(LlmProviderKind::Gemini, ApiKeySource::Keychain),
            key(LlmProviderKind::OpenAi, ApiKeySource::Keychain),
        ];
        let groups = visible_provider_groups(&keys, &[], &[], BackendKind::Native, None, None);

        let by_provider = filter_provider_groups(&groups, "gemini");
        assert_eq!(by_provider.len(), 1);
        assert_eq!(by_provider[0].brand, ProviderBrand::Gemini);
        assert_eq!(by_provider[0].models[0].context_window_label(), "1M");

        let by_model = filter_provider_groups(&groups, "haiku");
        assert_eq!(by_model.len(), 1);
        assert_eq!(by_model[0].models.len(), 1);
        assert_eq!(by_model[0].models[0].display_name, "Claude Haiku 4.5");

        let empty = filter_provider_groups(&groups, "nonexistent-xyz");
        assert!(empty.is_empty());

        // A full API ID can be typed. A bare name or prefix alone adds nothing.
        let manual = filter_provider_groups(&groups, "openai/new-model");
        assert_eq!(manual.len(), 1);
        assert_eq!(manual[0].models[0].id, "openai/new-model");
        assert_eq!(manual[0].models[0].backend, BackendKind::Native);
        assert!(filter_provider_groups(&groups, "new-model").is_empty());
        assert!(
            filter_provider_groups(&groups, "openai/")
                .iter()
                .flat_map(|g| &g.models)
                .all(|m| !m.display_name.starts_with("Use "))
        );
        assert_eq!(filter_provider_groups(&groups, "api").len(), 3);

        // Gemini CLI and Gemini API stay distinct under separate headings with no duplicate routes.
        let gemini_key = vec![key(LlmProviderKind::Gemini, ApiKeySource::Keychain)];
        let gemini_cli = vec![cli(BackendKind::Acp, Some("gemini"), true)];
        let both = visible_provider_groups(
            &gemini_key,
            &gemini_cli,
            &[],
            BackendKind::Native,
            None,
            None,
        );
        let cli_only = filter_provider_groups(&both, "gemini cli");
        assert_eq!(cli_only.len(), 1);
        assert_eq!(cli_only[0].brand, ProviderBrand::Acp);
        assert_eq!(cli_only[0].models.len(), 1);
        assert_eq!(cli_only[0].models[0].backend, BackendKind::Acp);
        assert_eq!(cli_only[0].models[0].acp_agent.as_deref(), Some("gemini"));
        let both_gemini = filter_provider_groups(&both, "gemini");
        assert_eq!(both_gemini.len(), 2);
        assert_eq!(both_gemini[0].brand, ProviderBrand::Gemini);
        assert_eq!(both_gemini[1].brand, ProviderBrand::Acp);
        assert_eq!(filter_provider_groups(&both, "cli").len(), 1);
        assert_eq!(
            filter_provider_groups(&both, "cli")[0].brand,
            ProviderBrand::Acp
        );
    }

    #[test]
    fn discovered_codex_catalog_replaces_suggestions_and_handles_efforts_and_manual_entry() {
        let clis = vec![cli(BackendKind::Codex, None, true)];
        let live = vec![ProviderModels {
            backend: BackendKind::Codex,
            llm_provider: None,
            account: None,
            catalog: ModelCatalog::Live {
                models: vec![
                    AdvertisedModel {
                        id: "gpt-9-future".to_string(),
                        display_name: "GPT-9 Future".to_string(),
                        description: "Discovered model".to_string(),
                        is_default: true,
                        reasoning_efforts: vec![
                            "low".to_string(),
                            "high".to_string(),
                            "max".to_string(),
                            "none".to_string(),
                        ],
                        default_reasoning_effort: Some("high".to_string()),
                        input_modalities: vec!["text".to_string()],
                        context_window_tokens: None,
                    },
                    AdvertisedModel {
                        id: "gpt-9-ultra".to_string(),
                        display_name: "GPT-9 Ultra".to_string(),
                        description: "Offers ultra".to_string(),
                        is_default: false,
                        reasoning_efforts: vec!["low".to_string(), "ultra".to_string()],
                        default_reasoning_effort: Some("ultra".to_string()),
                        input_modalities: vec!["text".to_string()],
                        context_window_tokens: None,
                    },
                    AdvertisedModel {
                        id: "gpt-9-odd".to_string(),
                        display_name: "GPT-9 Odd".to_string(),
                        description: "Unknown default effort".to_string(),
                        is_default: false,
                        reasoning_efforts: vec!["low".to_string()],
                        default_reasoning_effort: Some("future-level".to_string()),
                        input_modalities: vec!["text".to_string()],
                        context_window_tokens: None,
                    },
                ],
            },
        }];

        let groups = visible_provider_groups(&[], &clis, &live, BackendKind::Codex, None, None);
        let codex = groups
            .iter()
            .find(|g| g.brand == ProviderBrand::Codex)
            .expect("Codex group");
        let ids: Vec<&str> = codex.models.iter().map(|m| m.id.as_str()).collect();
        // One default row + discovered rows only; curated rows like gpt-5.3-codex are gone.
        assert_eq!(ids, vec!["", "gpt-9-future", "gpt-9-ultra", "gpt-9-odd"]);
        assert!(!ids.contains(&"gpt-5.3-codex"));
        assert_eq!(
            codex
                .models
                .iter()
                .filter(|m| m.is_provider_default())
                .count(),
            1
        );

        // `max` is its own level and `none` is not mapped to Off.
        let future = &codex.models[1];
        assert_eq!(
            future.supported_reasoning,
            vec![
                ReasoningLevel::Low,
                ReasoningLevel::High,
                ReasoningLevel::Max
            ]
        );
        // A stored level that a CLI model lacks shows the provider default.
        assert_eq!(
            effective_reasoning_level(future, Some("xhigh")),
            Some(ReasoningLevel::High)
        );
        assert_eq!(future.unset_display_reasoning, Some(ReasoningLevel::High));
        assert_eq!(future.context_window_tokens, 0);

        assert_eq!(
            codex.models[2].supported_reasoning,
            vec![ReasoningLevel::Low, ReasoningLevel::Ultra]
        );

        // Unknown default effort hides the slider completely.
        let odd = &codex.models[3];
        assert!(odd.supported_reasoning.is_empty());
        assert_eq!(odd.default_reasoning, None);
        assert_eq!(odd.unset_display_reasoning, None);

        let tags: Vec<Option<&str>> = codex.models.iter().map(|m| m.tag).collect();
        assert_eq!(tags, vec![None, Some("Recommended"), None, None]);

        // Failed keeps curated suggestions, which claim no context size.
        let failed = vec![ProviderModels {
            backend: BackendKind::Codex,
            llm_provider: None,
            account: None,
            catalog: ModelCatalog::Failed,
        }];
        let failed_groups =
            visible_provider_groups(&[], &clis, &failed, BackendKind::Codex, None, None);
        let failed_codex = failed_groups
            .iter()
            .find(|g| g.brand == ProviderBrand::Codex)
            .expect("Codex group on Failed");
        assert!(failed_codex.models.iter().any(|m| m.id == "gpt-5.3-codex"));

        // Manual entry appears for an unknown single-token query and not for an exact match.
        let manual = filter_provider_groups(&groups, "custom-codex-1");
        let manual_codex = manual
            .iter()
            .find(|g| g.brand == ProviderBrand::Codex)
            .expect("Codex group kept for manual entry");
        assert_eq!(manual_codex.models.len(), 1);
        assert_eq!(manual_codex.models[0].id, "custom-codex-1");
        assert_eq!(
            manual_codex.models[0].display_name,
            "Use \"custom-codex-1\" with Codex"
        );
        assert!(manual_codex.models[0].supported_reasoning.is_empty());

        // A real match of a later provider stays ahead of the manual row.
        let with_acp = [clis[0].clone(), cli(BackendKind::Acp, Some("agy"), true)];
        let acp_groups =
            visible_provider_groups(&[], &with_acp, &live, BackendKind::Codex, None, None);
        let brands: Vec<_> = filter_provider_groups(&acp_groups, "agy")
            .iter()
            .map(|g| g.brand)
            .collect();
        assert_eq!(brands, [ProviderBrand::Acp, ProviderBrand::Codex]);

        let exact = filter_provider_groups(&groups, "gpt-9-future");
        let exact_codex = exact
            .iter()
            .find(|g| g.brand == ProviderBrand::Codex)
            .expect("Codex group for exact match");
        assert_eq!(exact_codex.models.len(), 1);
        assert_eq!(exact_codex.models[0].display_name, "GPT-9 Future");
    }

    #[test]
    fn discovered_claude_catalog_replaces_aliases_preserves_efforts_and_supports_manual_entry() {
        let clis = vec![cli(BackendKind::Claude, None, true)];

        // Fallback aliases: opus/sonnet/haiku, no invented effort on switch, default row keeps stops despite haiku having none.
        let fallback_catalog = curated_catalog(&clis, &[]);
        let opus = fallback_catalog
            .iter()
            .find(|m| m.backend == BackendKind::Claude && m.id == "opus")
            .expect("opus alias");
        let haiku = fallback_catalog
            .iter()
            .find(|m| m.backend == BackendKind::Claude && m.id == "haiku")
            .expect("haiku alias");
        assert!(haiku.supported_reasoning.is_empty());
        assert_eq!(clamp_reasoning_for_switch(opus, None), None);
        let default_row = provider_default_spec(BackendKind::Claude, &fallback_catalog);
        assert_eq!(
            default_row.supported_reasoning,
            vec![
                ReasoningLevel::Low,
                ReasoningLevel::Medium,
                ReasoningLevel::High
            ]
        );

        // Live discovered catalog replaces aliases.
        let live = vec![ProviderModels {
            backend: BackendKind::Claude,
            llm_provider: None,
            account: None,
            catalog: ModelCatalog::Live {
                models: vec![
                    AdvertisedModel {
                        id: "default".to_string(),
                        display_name: "Default (recommended)".to_string(),
                        description: "Future 9".to_string(),
                        is_default: true,
                        reasoning_efforts: vec![
                            "low".to_string(),
                            "medium".to_string(),
                            "high".to_string(),
                        ],
                        default_reasoning_effort: None,
                        input_modalities: Vec::new(),
                        context_window_tokens: None,
                    },
                    AdvertisedModel {
                        id: "claude-future-9".to_string(),
                        display_name: "Future 9".to_string(),
                        description: "Discovered".to_string(),
                        is_default: false,
                        reasoning_efforts: Vec::new(),
                        default_reasoning_effort: None,
                        input_modalities: Vec::new(),
                        context_window_tokens: None,
                    },
                ],
            },
        }];

        let groups = visible_provider_groups(&[], &clis, &live, BackendKind::Claude, None, None);
        let claude = groups
            .iter()
            .find(|g| g.brand == ProviderBrand::ClaudeCode)
            .expect("Claude group");
        let ids: Vec<&str> = claude.models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, vec!["", "default", "claude-future-9"]);
        assert!(!ids.contains(&"opus"));
        // Default row keeps effort stops even though claude-future-9 has none.
        assert_eq!(
            claude.models[0].supported_reasoning,
            vec![
                ReasoningLevel::Low,
                ReasoningLevel::Medium,
                ReasoningLevel::High
            ]
        );
        // Advertised `default` row has no default effort so switching with None stays None.
        assert_eq!(clamp_reasoning_for_switch(&claude.models[1], None), None);

        // Failed keeps alias fallbacks.
        let failed = vec![ProviderModels {
            backend: BackendKind::Claude,
            llm_provider: None,
            account: None,
            catalog: ModelCatalog::Failed,
        }];
        let failed_groups =
            visible_provider_groups(&[], &clis, &failed, BackendKind::Claude, None, None);
        let failed_claude = failed_groups
            .iter()
            .find(|g| g.brand == ProviderBrand::ClaudeCode)
            .expect("Claude group on Failed");
        assert!(failed_claude.models.iter().any(|m| m.id == "opus"));

        // Manual entry works for Claude, and real matches of a later provider stay ahead of both manual rows.
        let manual = filter_provider_groups(&groups, "custom-claude-1");
        let manual_claude = manual
            .iter()
            .find(|g| g.brand == ProviderBrand::ClaudeCode)
            .expect("Claude manual group");
        assert_eq!(manual_claude.models.len(), 1);
        assert_eq!(manual_claude.models[0].id, "custom-claude-1");
        assert_eq!(
            manual_claude.models[0].display_name,
            "Use \"custom-claude-1\" with Claude Code"
        );
        assert_eq!(manual_claude.models[0].backend, BackendKind::Claude);

        let both_and_acp = [
            cli(BackendKind::Claude, None, true),
            cli(BackendKind::Codex, None, true),
            cli(BackendKind::Acp, Some("agy"), true),
        ];
        let all_groups =
            visible_provider_groups(&[], &both_and_acp, &live, BackendKind::Claude, None, None);
        let brands: Vec<_> = filter_provider_groups(&all_groups, "agy")
            .iter()
            .map(|g| g.brand)
            .collect();
        assert_eq!(
            brands,
            [
                ProviderBrand::Acp,
                ProviderBrand::ClaudeCode,
                ProviderBrand::Codex
            ]
        );
    }

    #[test]
    fn a_listed_api_catalog_replaces_suggestions_and_keeps_what_is_known() {
        let listed = |id: &str, context_window_tokens| AdvertisedModel {
            id: id.to_string(),
            display_name: format!("Listed {id}"),
            description: String::new(),
            is_default: false,
            reasoning_efforts: Vec::new(),
            default_reasoning_effort: None,
            input_modalities: Vec::new(),
            context_window_tokens,
        };
        let api = |catalog| {
            vec![ProviderModels {
                backend: BackendKind::Native,
                llm_provider: Some(LlmProviderKind::Anthropic),
                account: None,
                catalog,
            }]
        };
        let keys = vec![key(LlmProviderKind::Anthropic, ApiKeySource::Keychain)];
        let rows = |provider_models: &[ProviderModels], active| {
            visible_provider_groups(
                &keys,
                &[],
                provider_models,
                BackendKind::Native,
                Some(active),
                None,
            )
            .remove(0)
            .models
        };
        let suggested = rows(&[], "anthropic/claude-opus-4-6");
        let opus = &suggested[0];
        let haiku = suggested
            .iter()
            .find(|m| m.id == "anthropic/claude-haiku-4-5")
            .expect("haiku suggestion");
        let live = api(ModelCatalog::Live {
            models: vec![
                listed("anthropic/claude-opus-4-6", Some(123_000)),
                listed("anthropic/claude-haiku-4-5-20251001", None),
                listed("anthropic/claude-new", None),
            ],
        });

        let shown = rows(&live, "anthropic/claude-opus-4-6");
        assert_eq!(shown.len(), 3);
        assert_eq!(shown[0].display_name, opus.display_name);
        assert_eq!(shown[0].supported_reasoning, opus.supported_reasoning);
        assert_eq!(shown[0].context_window_tokens, 123_000);
        assert_eq!(
            shown[1].display_name,
            "Listed anthropic/claude-haiku-4-5-20251001"
        );
        assert_eq!(shown[1].supported_reasoning, haiku.supported_reasoning);
        assert_eq!(shown[2].context_window_tokens, 0);
        assert!(shown[2].supported_reasoning.is_empty());

        // An active model that the API does not list keeps what Zeal knows about it.
        let catalog = curated_catalog(&[], &live);
        let active = resolve_active_model(
            &visible_provider_groups(
                &keys,
                &[],
                &live,
                BackendKind::Native,
                Some("claude-haiku-4-5"),
                None,
            ),
            BackendKind::Native,
            Some("claude-haiku-4-5"),
            None,
            &catalog,
        );
        assert_eq!(&active, haiku);
        let own = resolve_active_model(
            &visible_provider_groups(
                &keys,
                &[],
                &live,
                BackendKind::Native,
                Some("anthropic/my-own"),
                None,
            ),
            BackendKind::Native,
            Some("anthropic/my-own"),
            None,
            &catalog,
        );
        assert_eq!(own.id, "anthropic/my-own");

        for catalog in [
            ModelCatalog::Empty,
            ModelCatalog::Unsupported,
            ModelCatalog::Failed,
        ] {
            assert_eq!(rows(&api(catalog), "anthropic/claude-opus-4-6"), suggested);
        }
    }

    #[test]
    fn provider_default_preserves_advertised_default_reasoning_before_first_turn() {
        let clis = vec![
            cli(BackendKind::Codex, None, true),
            cli(BackendKind::Claude, None, true),
        ];

        // Live Codex catalog: capable advertised default alongside a non-reasoning model
        // and a single-stop model must keep the advertised default's reasoning stops
        // without inventing a default_reasoning override.
        let codex_live = vec![ProviderModels {
            backend: BackendKind::Codex,
            llm_provider: None,
            account: None,
            catalog: ModelCatalog::Live {
                models: vec![
                    AdvertisedModel {
                        id: "gpt-5.4".to_string(),
                        display_name: "GPT-5.4".to_string(),
                        description: "Default capable".to_string(),
                        is_default: true,
                        reasoning_efforts: vec![
                            "low".to_string(),
                            "medium".to_string(),
                            "high".to_string(),
                            "xhigh".to_string(),
                        ],
                        default_reasoning_effort: Some("medium".to_string()),
                        input_modalities: Vec::new(),
                        context_window_tokens: None,
                    },
                    AdvertisedModel {
                        id: "gpt-4.1".to_string(),
                        display_name: "GPT-4.1".to_string(),
                        description: "No reasoning".to_string(),
                        is_default: false,
                        reasoning_efforts: Vec::new(),
                        default_reasoning_effort: None,
                        input_modalities: Vec::new(),
                        context_window_tokens: None,
                    },
                    AdvertisedModel {
                        id: "gpt-single".to_string(),
                        display_name: "GPT Single".to_string(),
                        description: "Single stop".to_string(),
                        is_default: false,
                        reasoning_efforts: vec!["medium".to_string()],
                        default_reasoning_effort: Some("medium".to_string()),
                        input_modalities: Vec::new(),
                        context_window_tokens: None,
                    },
                ],
            },
        }];
        let catalog = curated_catalog(&clis, &codex_live);
        let default_row = provider_default_spec(BackendKind::Codex, &catalog);
        assert_eq!(
            default_row.supported_reasoning,
            vec![
                ReasoningLevel::Low,
                ReasoningLevel::Medium,
                ReasoningLevel::High,
                ReasoningLevel::XHigh,
            ]
        );
        assert_eq!(default_row.default_reasoning, None);
        assert_eq!(default_row.unset_display_reasoning, None);

        // When the advertised default itself has 0 or 1 stops, never invent levels.
        let codex_non_reasoning_default = vec![ProviderModels {
            backend: BackendKind::Codex,
            llm_provider: None,
            account: None,
            catalog: ModelCatalog::Live {
                models: vec![
                    AdvertisedModel {
                        id: "gpt-plain".to_string(),
                        display_name: "GPT Plain".to_string(),
                        description: "Default without reasoning".to_string(),
                        is_default: true,
                        reasoning_efforts: Vec::new(),
                        default_reasoning_effort: None,
                        input_modalities: Vec::new(),
                        context_window_tokens: None,
                    },
                    AdvertisedModel {
                        id: "gpt-5.4".to_string(),
                        display_name: "GPT-5.4".to_string(),
                        description: "Capable non-default".to_string(),
                        is_default: false,
                        reasoning_efforts: vec!["low".to_string(), "high".to_string()],
                        default_reasoning_effort: Some("low".to_string()),
                        input_modalities: Vec::new(),
                        context_window_tokens: None,
                    },
                ],
            },
        }];
        let catalog_plain = curated_catalog(&clis, &codex_non_reasoning_default);
        let default_plain = provider_default_spec(BackendKind::Codex, &catalog_plain);
        assert!(default_plain.supported_reasoning.is_empty());

        // When no model is marked is_default, intersect non-empty models (skipping empty).
        let codex_no_default_flag = vec![ProviderModels {
            backend: BackendKind::Codex,
            llm_provider: None,
            account: None,
            catalog: ModelCatalog::Live {
                models: vec![
                    AdvertisedModel {
                        id: "gpt-5.4".to_string(),
                        display_name: "GPT-5.4".to_string(),
                        description: String::new(),
                        is_default: false,
                        reasoning_efforts: vec![
                            "low".to_string(),
                            "medium".to_string(),
                            "high".to_string(),
                        ],
                        default_reasoning_effort: Some("medium".to_string()),
                        input_modalities: Vec::new(),
                        context_window_tokens: None,
                    },
                    AdvertisedModel {
                        id: "gpt-4.1".to_string(),
                        display_name: "GPT-4.1".to_string(),
                        description: String::new(),
                        is_default: false,
                        reasoning_efforts: Vec::new(),
                        default_reasoning_effort: None,
                        input_modalities: Vec::new(),
                        context_window_tokens: None,
                    },
                ],
            },
        }];
        let catalog_no_flag = curated_catalog(&clis, &codex_no_default_flag);
        let default_no_flag = provider_default_spec(BackendKind::Codex, &catalog_no_flag);
        assert_eq!(
            default_no_flag.supported_reasoning,
            vec![
                ReasoningLevel::Low,
                ReasoningLevel::Medium,
                ReasoningLevel::High,
            ]
        );
    }
}
