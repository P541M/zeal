//! Lifecycle hooks: configuration from `hooks.toml` (§8.2).

use serde::Deserialize;
use std::time::Duration;
use zeal_protocol::HookStage;

const MAX_HOOKS_PER_STAGE: usize = 16;
const DEFAULT_MAX_ATTEMPTS: u32 = 3;
const MAX_ATTEMPTS_LIMIT: u32 = 10;

/// Which file a hook came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookSource {
    /// The user's own `hooks.toml` in the Zeal config directory.
    Global,
    /// A trusted repository's `.zeal/hooks.toml`.
    Project,
}

/// One validated hook.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hook {
    pub stage: HookStage,
    pub source: HookSource,
    pub name: String,
    /// Program and arguments. Never passed through a shell.
    pub command: Vec<String>,
    /// Tool names or action kinds this hook applies to; empty means all.
    pub tools: Vec<String>,
    pub timeout: Duration,
    /// How often an `on_stop` gate may fail in one turn before the turn fails.
    pub max_attempts: u32,
}

/// Hooks of all stages in the order they run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HookSet {
    pub hooks: Vec<Hook>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawHooks {
    pre_tool: Vec<RawHook>,
    post_edit: Vec<RawHook>,
    on_stop: Vec<RawHook>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawHook {
    name: String,
    command: Vec<String>,
    #[serde(default)]
    tools: Vec<String>,
    timeout_secs: Option<u64>,
    max_attempts: Option<u32>,
}

impl HookSet {
    /// Parses and validates a `hooks.toml` document.
    pub fn parse(text: &str, source: HookSource) -> Result<Self, String> {
        let raw: RawHooks = toml::from_str(text).map_err(|err| err.to_string())?;
        let mut hooks = Vec::new();
        for (stage, entries) in [
            (HookStage::PreTool, raw.pre_tool),
            (HookStage::PostEdit, raw.post_edit),
            (HookStage::OnStop, raw.on_stop),
        ] {
            if entries.len() > MAX_HOOKS_PER_STAGE {
                return Err(format!(
                    "more than {MAX_HOOKS_PER_STAGE} {} hooks",
                    stage.as_str()
                ));
            }
            for entry in entries {
                hooks.push(validate(stage, source, entry)?);
            }
        }
        Ok(Self { hooks })
    }

    /// Appends the hooks of `other` after the existing ones.
    pub fn extend(&mut self, other: Self) {
        self.hooks.extend(other.hooks);
    }

    /// Returns the hooks of `stage` in order.
    pub fn stage(&self, stage: HookStage) -> impl Iterator<Item = &Hook> {
        self.hooks.iter().filter(move |hook| hook.stage == stage)
    }
}

impl Hook {
    /// Returns `true` if the hook applies to a tool with this name and action kind.
    #[must_use]
    pub fn applies_to(&self, tool_name: &str, action: &str) -> bool {
        self.tools.is_empty()
            || self
                .tools
                .iter()
                .any(|t| t.eq_ignore_ascii_case(tool_name) || t.eq_ignore_ascii_case(action))
    }
}

fn validate(stage: HookStage, source: HookSource, raw: RawHook) -> Result<Hook, String> {
    let label = format!("{} hook '{}'", stage.as_str(), raw.name);
    if raw.name.is_empty()
        || raw.name.len() > 64
        || !raw
            .name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(format!(
            "{label}: name must be 1-64 letters, digits, '-', '_' or '.'"
        ));
    }
    if raw
        .command
        .first()
        .is_none_or(|program| program.trim().is_empty())
    {
        return Err(format!("{label}: command must name a program"));
    }
    if stage == HookStage::OnStop && !raw.tools.is_empty() {
        return Err(format!("{label}: `tools` does not apply to on_stop"));
    }
    if stage != HookStage::OnStop && raw.max_attempts.is_some() {
        return Err(format!("{label}: `max_attempts` applies only to on_stop"));
    }
    let (default_secs, max_secs) = match stage {
        HookStage::PreTool => (30, 120),
        HookStage::PostEdit => (60, 600),
        HookStage::OnStop => (600, 3600),
    };
    let secs = raw.timeout_secs.unwrap_or(default_secs);
    if !(1..=max_secs).contains(&secs) {
        return Err(format!("{label}: timeout_secs must be 1-{max_secs}"));
    }
    let max_attempts = raw.max_attempts.unwrap_or(DEFAULT_MAX_ATTEMPTS);
    if !(1..=MAX_ATTEMPTS_LIMIT).contains(&max_attempts) {
        return Err(format!(
            "{label}: max_attempts must be 1-{MAX_ATTEMPTS_LIMIT}"
        ));
    }
    Ok(Hook {
        stage,
        source,
        name: raw.name,
        command: raw.command,
        tools: raw.tools,
        timeout: Duration::from_secs(secs),
        max_attempts,
    })
}
