//! Model lists from the providers' own list endpoints.
//!
//! A listed model is not a confirmed one: only a real turn shows that a key may use it.

use crate::secrets::SecretString;
use crate::{LlmError, anthropic, gemini, openai};
use serde_json::Value;
use std::collections::HashSet;
use std::time::Duration;
use zeal_protocol::{AdvertisedModel, LlmProviderKind, redact_secrets, sanitize_single_line_text};

const TIMEOUT: Duration = Duration::from_secs(10);
const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;
const MAX_MODELS: usize = 500;
const MAX_ID_BYTES: usize = 200;

/// Whole `-`-separated parts of IDs that the default hosts use for models without chat.
const NON_CHAT: &[&str] = &[
    "audio",
    "babbage",
    "dall",
    "davinci",
    "embedding",
    "image",
    "instruct",
    "live",
    "moderation",
    "realtime",
    "search",
    "sora",
    "transcribe",
    "tts",
    "whisper",
];

/// Lists the models that `provider` reports for `api_key`, with bare model IDs.
///
/// Sends one `GET` without retries or redirects. Errors never carry the response body.
///
/// # Errors
///
/// [`LlmError::RateLimited`] on 429, [`LlmError::ApiStatus`] on another non-2xx status,
/// and a transport, timeout or parse error otherwise.
pub async fn list_models(
    provider: LlmProviderKind,
    api_key: &SecretString,
    base_url: Option<&str>,
) -> Result<Vec<AdvertisedModel>, LlmError> {
    tokio::time::timeout(TIMEOUT, fetch(provider, api_key, base_url))
        .await
        .map_err(|_| LlmError::IdleTimeout)?
}

async fn fetch(
    provider: LlmProviderKind,
    api_key: &SecretString,
    base_url: Option<&str>,
) -> Result<Vec<AdvertisedModel>, LlmError> {
    let (default, path) = match provider {
        LlmProviderKind::Anthropic => (anthropic::DEFAULT_BASE_URL, "/v1/models?limit=1000"),
        LlmProviderKind::OpenAi => (openai::DEFAULT_BASE_URL, "/v1/models"),
        LlmProviderKind::Gemini => (gemini::DEFAULT_BASE_URL, "/v1beta/models?pageSize=1000"),
    };
    let base = crate::resolve_base(base_url, default);
    // reqwest keeps `x-api-key` and `x-goog-api-key` across hosts, so never follow.
    let client = crate::http_client_builder(&base)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(transport)?;
    // shortcut: one page. It holds 1000 entries and the list keeps 500.
    let request = client.get(format!("{base}{path}"));
    let key = api_key.expose_secret();
    let request = match provider {
        LlmProviderKind::Anthropic => request
            .header("x-api-key", key)
            .header("anthropic-version", anthropic::ANTHROPIC_VERSION),
        LlmProviderKind::OpenAi => request.bearer_auth(key),
        LlmProviderKind::Gemini => request.header("x-goog-api-key", key),
    };
    let mut response = request.send().await.map_err(transport)?;
    let status = response.status();
    if status.as_u16() == 429 {
        return Err(LlmError::RateLimited {
            retry_after_secs: crate::retry_after(&response).map(|d| d.as_secs()),
            message: "model list rate limited".to_string(),
        });
    }
    if !status.is_success() {
        return Err(LlmError::ApiStatus {
            status: status.as_u16(),
            body: String::new(),
        });
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(transport)? {
        if body.len() + chunk.len() > MAX_BODY_BYTES {
            return Err(invalid());
        }
        body.extend_from_slice(&chunk);
    }
    let value: Value = serde_json::from_slice(&body).map_err(|_| invalid())?;
    parse_models(provider, base.eq_ignore_ascii_case(default), &value)
}

fn transport(err: reqwest::Error) -> LlmError {
    LlmError::Http(err.without_url())
}

fn invalid() -> LlmError {
    LlmError::StreamParse("invalid model list".to_string())
}

/// `default_host` says that the IDs follow the provider's own naming.
fn parse_models(
    provider: LlmProviderKind,
    default_host: bool,
    value: &Value,
) -> Result<Vec<AdvertisedModel>, LlmError> {
    let key = match provider {
        LlmProviderKind::Gemini => "models",
        LlmProviderKind::Anthropic | LlmProviderKind::OpenAi => "data",
    };
    let mut items: Vec<&Value> = value
        .get(key)
        .and_then(Value::as_array)
        .ok_or_else(invalid)?
        .iter()
        .collect();
    if provider == LlmProviderKind::OpenAi {
        items.sort_by_key(|item| {
            std::cmp::Reverse(item.get("created").and_then(Value::as_i64).unwrap_or(0))
        });
    }
    let mut seen = HashSet::new();
    Ok(items
        .into_iter()
        .filter_map(|item| parse_model(provider, default_host, item))
        .filter(|model| seen.insert(model.id.clone()))
        .take(MAX_MODELS)
        .collect())
}

fn parse_model(
    provider: LlmProviderKind,
    default_host: bool,
    item: &Value,
) -> Option<AdvertisedModel> {
    let text = |field: &str| item.get(field).and_then(Value::as_str);
    let clean = |value: &str, max: usize| -> String {
        sanitize_single_line_text(&redact_secrets(value))
            .chars()
            .take(max)
            .collect()
    };
    let (id, name, context_field) = match provider {
        LlmProviderKind::Anthropic => (text("id")?, text("display_name"), "max_input_tokens"),
        LlmProviderKind::OpenAi => (text("id")?, None, ""),
        LlmProviderKind::Gemini => {
            let generates = item
                .get("supportedGenerationMethods")?
                .as_array()?
                .iter()
                .any(|method| method.as_str() == Some("generateContent"));
            if !generates {
                return None;
            }
            let name = text("name")?;
            (
                name.strip_prefix("models/").unwrap_or(name),
                text("displayName"),
                "inputTokenLimit",
            )
        }
    };
    if id.is_empty()
        || id.len() > MAX_ID_BYTES
        || id.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    // Names on a custom endpoint are unknown to us, and Anthropic lists chat models only.
    if default_host
        && provider != LlmProviderKind::Anthropic
        && id.split('-').any(|part| NON_CHAT.contains(&part))
    {
        return None;
    }
    let reasoning_efforts = if provider == LlmProviderKind::Anthropic {
        ["low", "medium", "high", "xhigh", "max"]
            .into_iter()
            .filter(|level| {
                item.pointer(&format!("/capabilities/effort/{level}/supported"))
                    .and_then(Value::as_bool)
                    == Some(true)
            })
            .map(str::to_string)
            .collect()
    } else {
        Vec::new()
    };
    let display_name = name
        .map(|name| clean(name, 120))
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| clean(id, MAX_ID_BYTES));
    Some(AdvertisedModel {
        id: id.to_string(),
        display_name,
        description: text("description").map_or_else(String::new, |d| clean(d, 200)),
        is_default: false,
        reasoning_efforts,
        default_reasoning_effort: None,
        input_modalities: Vec::new(),
        context_window_tokens: item.get(context_field).and_then(Value::as_u64),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn keeps_unknown_names_of_custom_hosts_and_drops_bad_ids() {
        let mut data = vec![
            json!({"id": "text-embedding-3-small"}),
            json!({"id": "text-embedding-3-small"}),
            json!({"id": ""}),
            json!({"id": "two words"}),
            json!({"id": "x".repeat(MAX_ID_BYTES + 1)}),
        ];
        data.extend((0..MAX_MODELS + 10).map(|n| json!({"id": format!("local-{n}")})));
        let value = json!({ "data": data });

        let custom = parse_models(LlmProviderKind::OpenAi, false, &value).unwrap();
        assert_eq!(custom.len(), MAX_MODELS);
        assert_eq!(custom[0].id, "text-embedding-3-small");
        assert_eq!(custom[1].id, "local-0");
        let default = parse_models(LlmProviderKind::OpenAi, true, &value).unwrap();
        assert_eq!(default[0].id, "local-0");

        let value = json!({"data": [{"id": "claude-x", "capabilities": null}]});
        let listed = parse_models(LlmProviderKind::Anthropic, true, &value).unwrap();
        assert!(listed[0].reasoning_efforts.is_empty());
    }
}
