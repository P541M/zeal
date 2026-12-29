//! Plugin manifest parsing, validation, and mention-to-tool resolution.

use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use thiserror::Error;
use zeal_mcp::config::describe_toml_error;
use zeal_mcp::{McpServerConfig, Origin, validate};
use zeal_protocol::redact_secrets;

/// Maximum accepted size of a `plugin.toml` manifest file (64 KiB).
pub const MAX_MANIFEST_BYTES: usize = 64 * 1024;

/// Context variables that a mention rule may reference in addition to its pattern placeholders.
const KNOWN_CONTEXT_VARS: &[&str] = &["git_owner", "git_repo"];

/// Reserved words used by built-in mention syntax that plugins may not use as IDs.
const RESERVED_MENTION_IDS: &[&str] = &["symbol", "commit"];

/// Typed validation and resolution error for plugin manifests.
#[derive(Debug, Error)]
pub enum ManifestError {
    #[error("{0}")]
    Invalid(String),
}

/// A single mention pattern mapped to one fixed MCP tool call.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MentionRule {
    pub pattern: String,
    pub tool: String,
    #[serde(default)]
    pub args: BTreeMap<String, toml::Value>,
}

/// A validated plugin loaded from a built-in preset or `<config_dir>/plugins/<id>/plugin.toml`.
#[derive(Debug, Clone)]
pub struct Plugin {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub builtin: bool,
    pub enabled: bool,
    pub server: McpServerConfig,
    pub mentions: Vec<MentionRule>,
    pub skills_dir: Option<PathBuf>,
}

/// The concrete MCP tool name and JSON arguments resolved for a plugin mention.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginCall {
    pub tool: String,
    pub args: serde_json::Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawManifest {
    id: String,
    name: String,
    #[serde(default)]
    description: Option<String>,
    server: McpServerConfig,
    #[serde(default)]
    mentions: Vec<MentionRule>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PatternPart {
    Literal(String),
    Placeholder(String),
}

pub(crate) fn parse_manifest(
    text: &str,
    expected_dir_name: Option<&str>,
    builtin: bool,
    default_enabled: bool,
    skills_dir: Option<PathBuf>,
) -> Result<Plugin, ManifestError> {
    if text.len() > MAX_MANIFEST_BYTES {
        return Err(ManifestError::Invalid(format!(
            "manifest exceeds {MAX_MANIFEST_BYTES} bytes"
        )));
    }

    let raw: RawManifest = toml::from_str(text).map_err(|err| {
        ManifestError::Invalid(describe_toml_error(text, err.message(), err.span()))
    })?;

    validate_plugin_id(&raw.id, expected_dir_name)?;

    if raw.name.trim().is_empty() {
        return Err(ManifestError::Invalid(format!(
            "plugin '{}': 'name' must not be empty",
            raw.id
        )));
    }

    validate(&raw.id, &raw.server, Origin::Plugin)
        .map_err(|err| ManifestError::Invalid(redact_secrets(&err)))?;

    for (idx, rule) in raw.mentions.iter().enumerate() {
        validate_mention_rule(&raw.id, idx, rule)?;
    }

    let description = raw
        .description
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    Ok(Plugin {
        id: raw.id,
        name: raw.name,
        description,
        builtin,
        enabled: default_enabled,
        server: raw.server,
        mentions: raw.mentions,
        skills_dir,
    })
}

fn validate_plugin_id(id: &str, expected_dir_name: Option<&str>) -> Result<(), ManifestError> {
    if id.len() < 2 {
        return Err(ManifestError::Invalid(format!(
            "plugin '{id}': id must be at least 2 characters"
        )));
    }
    if RESERVED_MENTION_IDS.contains(&id) || id.starts_with("git-") {
        return Err(ManifestError::Invalid(format!(
            "plugin '{id}': id is reserved by built-in mention syntax"
        )));
    }
    if let Some(dir_name) = expected_dir_name
        && id != dir_name
    {
        return Err(ManifestError::Invalid(format!(
            "plugin id '{id}' does not match directory name '{dir_name}'"
        )));
    }
    Ok(())
}

fn validate_mention_rule(
    plugin_id: &str,
    idx: usize,
    rule: &MentionRule,
) -> Result<(), ManifestError> {
    if rule.tool.is_empty()
        || rule
            .tool
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(ManifestError::Invalid(format!(
            "plugin '{plugin_id}': mention rule {idx} has an invalid tool name"
        )));
    }

    let parts = parse_pattern(&rule.pattern).map_err(|reason| {
        ManifestError::Invalid(format!(
            "plugin '{plugin_id}': mention rule {idx} pattern invalid: {reason}"
        ))
    })?;

    let mut placeholders = BTreeSet::new();
    for part in &parts {
        if let PatternPart::Placeholder(name) = part {
            placeholders.insert(name.as_str());
        }
    }

    for (key, value) in &rule.args {
        validate_arg_value(plugin_id, idx, key, value, &placeholders)?;
    }

    Ok(())
}

fn parse_pattern(pattern: &str) -> Result<Vec<PatternPart>, String> {
    if pattern.is_empty() {
        return Err("pattern must not be empty".to_string());
    }
    if pattern.starts_with('/') || pattern.ends_with('/') {
        return Err("pattern must not start or end with '/'".to_string());
    }
    if pattern.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("pattern must not contain whitespace or control characters".to_string());
    }

    let mut parts = Vec::new();
    let mut seen_placeholders = BTreeSet::new();
    let mut literal = String::new();
    let mut chars = pattern.chars().peekable();

    while let Some(ch) = chars.next() {
        match ch {
            '{' => {
                if !literal.is_empty() {
                    parts.push(PatternPart::Literal(std::mem::take(&mut literal)));
                } else if matches!(parts.last(), Some(PatternPart::Placeholder(_))) {
                    return Err(
                        "adjacent placeholders must be separated by literal text".to_string()
                    );
                }

                let mut name = String::new();
                let mut closed = false;
                for inner in chars.by_ref() {
                    if inner == '}' {
                        closed = true;
                        break;
                    }
                    if inner == '{' {
                        return Err("nested '{' in pattern".to_string());
                    }
                    name.push(inner);
                }
                if !closed {
                    return Err("unclosed '{' in pattern".to_string());
                }
                if !is_valid_placeholder_name(&name) {
                    return Err(format!("invalid placeholder name '{name}'"));
                }
                if !seen_placeholders.insert(name.clone()) {
                    return Err(format!("duplicate placeholder '{name}'"));
                }
                parts.push(PatternPart::Placeholder(name));
            }
            '}' => {
                return Err("unmatched '}' in pattern".to_string());
            }
            other => literal.push(other),
        }
    }

    if !literal.is_empty() {
        parts.push(PatternPart::Literal(literal));
    }

    Ok(parts)
}

fn is_valid_placeholder_name(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn validate_arg_value(
    plugin_id: &str,
    idx: usize,
    key: &str,
    value: &toml::Value,
    placeholders: &BTreeSet<&str>,
) -> Result<(), ManifestError> {
    match value {
        toml::Value::String(s) => {
            let refs = extract_template_vars(s).map_err(|reason| {
                ManifestError::Invalid(format!(
                    "plugin '{plugin_id}': mention rule {idx} arg '{key}': {reason}"
                ))
            })?;
            for name in refs {
                if !placeholders.contains(name.as_str())
                    && !KNOWN_CONTEXT_VARS.contains(&name.as_str())
                {
                    return Err(ManifestError::Invalid(format!(
                        "plugin '{plugin_id}': mention rule {idx} arg '{key}' references unknown placeholder '{{{name}}}'"
                    )));
                }
            }
            Ok(())
        }
        toml::Value::Array(items) => {
            for item in items {
                validate_arg_value(plugin_id, idx, key, item, placeholders)?;
            }
            Ok(())
        }
        toml::Value::Table(table) => {
            for (sub_k, sub_v) in table {
                validate_arg_value(plugin_id, idx, sub_k, sub_v, placeholders)?;
            }
            Ok(())
        }
        toml::Value::Integer(_)
        | toml::Value::Float(_)
        | toml::Value::Boolean(_)
        | toml::Value::Datetime(_) => Ok(()),
    }
}

fn extract_template_vars(template: &str) -> Result<Vec<String>, String> {
    let mut vars = Vec::new();
    let mut chars = template.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '{' => {
                let mut name = String::new();
                let mut closed = false;
                for inner in chars.by_ref() {
                    if inner == '}' {
                        closed = true;
                        break;
                    }
                    if inner == '{' {
                        return Err("nested '{' in argument template".to_string());
                    }
                    name.push(inner);
                }
                if !closed {
                    return Err("unclosed '{' in argument template".to_string());
                }
                if !is_valid_placeholder_name(&name) {
                    return Err(format!("invalid placeholder '{{{name}}}'"));
                }
                vars.push(name);
            }
            '}' => return Err("unmatched '}' in argument template".to_string()),
            _ => {}
        }
    }
    Ok(vars)
}

impl Plugin {
    /// Fills the first matching mention rule for `item`.
    ///
    /// `vars` supplies context values such as `git_owner` and `git_repo`. A
    /// missing required value returns an error that names the missing variable.
    pub fn resolve(&self, item: &str, vars: &BTreeMap<&str, String>) -> Result<PluginCall, String> {
        if item.is_empty() || item.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(format!("plugin '{}': invalid mention item", self.id));
        }

        for rule in &self.mentions {
            let Ok(parts) = parse_pattern(&rule.pattern) else {
                continue;
            };
            if let Some(captures) = match_pattern(&parts, item) {
                let mut obj = serde_json::Map::new();
                for (key, val) in &rule.args {
                    let rendered = render_value(&self.id, val, &captures, vars)?;
                    obj.insert(key.clone(), rendered);
                }
                return Ok(PluginCall {
                    tool: rule.tool.clone(),
                    args: serde_json::Value::Object(obj),
                });
            }
        }

        Err(format!(
            "plugin '{}': '{}' does not match any mention pattern",
            self.id,
            redact_secrets(item)
        ))
    }
}

fn match_pattern(parts: &[PatternPart], item: &str) -> Option<BTreeMap<String, String>> {
    let mut captures = BTreeMap::new();
    let mut rest = item;

    for (idx, part) in parts.iter().enumerate() {
        match part {
            PatternPart::Literal(lit) => {
                rest = rest.strip_prefix(lit.as_str())?;
            }
            PatternPart::Placeholder(name) => {
                let captured = match parts.get(idx + 1) {
                    Some(PatternPart::Literal(next_lit)) => {
                        let pos = rest.find(next_lit.as_str())?;
                        let val = &rest[..pos];
                        rest = &rest[pos..];
                        val
                    }
                    Some(PatternPart::Placeholder(_)) => return None,
                    None => {
                        let val = rest;
                        rest = "";
                        val
                    }
                };

                if !validate_captured_value(name, captured) {
                    return None;
                }
                captures.insert(name.clone(), captured.to_string());
            }
        }
    }

    if rest.is_empty() {
        Some(captures)
    } else {
        None
    }
}

fn validate_captured_value(name: &str, value: &str) -> bool {
    if value.is_empty() {
        return false;
    }
    if name == "number" {
        return value.bytes().all(|b| b.is_ascii_digit()) && value.parse::<u64>().is_ok();
    }
    if value == "." || value == ".." {
        return false;
    }
    !value.contains('/') && !value.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn render_value(
    plugin_id: &str,
    value: &toml::Value,
    captures: &BTreeMap<String, String>,
    vars: &BTreeMap<&str, String>,
) -> Result<serde_json::Value, String> {
    match value {
        toml::Value::String(s) => {
            if s == "{number}" {
                let raw = lookup_var(plugin_id, "number", captures, vars)?;
                let parsed = raw
                    .parse::<u64>()
                    .map_err(|_| format!("plugin '{plugin_id}': invalid number"))?;
                return Ok(serde_json::Value::Number(parsed.into()));
            }
            let rendered = substitute_template(plugin_id, s, captures, vars)?;
            Ok(serde_json::Value::String(rendered))
        }
        toml::Value::Integer(i) => Ok(serde_json::Value::Number((*i).into())),
        toml::Value::Float(f) => serde_json::Number::from_f64(*f)
            .map(serde_json::Value::Number)
            .ok_or_else(|| format!("plugin '{plugin_id}': non-finite float in mention args")),
        toml::Value::Boolean(b) => Ok(serde_json::Value::Bool(*b)),
        toml::Value::Datetime(dt) => Ok(serde_json::Value::String(dt.to_string())),
        toml::Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(render_value(plugin_id, item, captures, vars)?);
            }
            Ok(serde_json::Value::Array(out))
        }
        toml::Value::Table(table) => {
            let mut out = serde_json::Map::new();
            for (k, v) in table {
                out.insert(k.clone(), render_value(plugin_id, v, captures, vars)?);
            }
            Ok(serde_json::Value::Object(out))
        }
    }
}

fn substitute_template(
    plugin_id: &str,
    template: &str,
    captures: &BTreeMap<String, String>,
    vars: &BTreeMap<&str, String>,
) -> Result<String, String> {
    let mut out = String::with_capacity(template.len());
    let mut chars = template.chars();
    while let Some(ch) = chars.next() {
        if ch == '{' {
            let mut name = String::new();
            for inner in chars.by_ref() {
                if inner == '}' {
                    break;
                }
                name.push(inner);
            }
            let val = lookup_var(plugin_id, &name, captures, vars)?;
            out.push_str(val);
        } else {
            out.push(ch);
        }
    }
    Ok(out)
}

fn lookup_var<'a>(
    plugin_id: &str,
    name: &str,
    captures: &'a BTreeMap<String, String>,
    vars: &'a BTreeMap<&str, String>,
) -> Result<&'a str, String> {
    if let Some(v) = captures.get(name) {
        return Ok(v.as_str());
    }
    if let Some(v) = vars.get(name) {
        return Ok(v.as_str());
    }
    if name == "git_owner" || name == "git_repo" {
        return Err(format!(
            "plugin '{plugin_id}': missing '{name}' (no GitHub 'origin' remote found)"
        ));
    }
    Err(format!(
        "plugin '{plugin_id}': missing required value '{name}'"
    ))
}
