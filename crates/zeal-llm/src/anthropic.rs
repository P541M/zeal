//! Anthropic Messages API direct SSE streaming provider.

use crate::secrets::SecretString;
use crate::{
    ContentBlock, LlmError, LlmMessage, LlmProvider, LlmRequest, LlmStreamEvent, MessageRole,
    TokenUsage, estimate_with_writes, next_sse_event, start_stream,
};
use reqwest::Client;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use zeal_protocol::LlmProviderKind;

const DEFAULT_BASE_URL: &str = "https://api.anthropic.com";
const ANTHROPIC_VERSION: &str = "2023-06-01";

/// Direct Anthropic Messages API provider (`POST /v1/messages`, `stream: true`).
pub struct AnthropicProvider {
    client: Client,
    api_key: SecretString,
    base_url: String,
}

impl AnthropicProvider {
    /// Creates a new [`AnthropicProvider`].
    #[must_use]
    pub fn new(api_key: SecretString, base_url: Option<String>) -> Self {
        let resolved_base = base_url
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_BASE_URL.to_string())
            .trim_end_matches('/')
            .to_string();
        Self {
            client: crate::build_http_client(&resolved_base),
            api_key,
            base_url: resolved_base,
        }
    }
}

impl LlmProvider for AnthropicProvider {
    fn kind(&self) -> LlmProviderKind {
        LlmProviderKind::Anthropic
    }

    fn stream<'a>(
        &'a self,
        req: LlmRequest,
        tx: mpsc::Sender<LlmStreamEvent>,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<(), LlmError>> + Send + 'a>> {
        Box::pin(async move {
            let url = format!("{}/v1/messages", self.base_url);
            let body = build_request_body(&req);

            let request = self
                .client
                .post(&url)
                .header("x-api-key", self.api_key.expose_secret())
                .header("anthropic-version", ANTHROPIC_VERSION)
                .header("content-type", "application/json")
                .json(&body);
            let mut sse_stream = start_stream(request, &tx, &cancel).await?;
            let mut incomplete = None;
            let mut raw_input_tokens: Option<u64> = None;
            let mut cached_tokens: Option<u64> = None;
            let mut cache_creation_tokens: Option<u64> = None;
            let mut output_tokens: Option<u64> = None;
            let mut active_tools: BTreeMap<usize, (String, String, String)> = BTreeMap::new();
            let mut saw_message_stop = false;
            let mut model_reported = false;

            while let Some(ev) = next_sse_event(&mut sse_stream, &cancel).await? {
                if ev.data.trim().is_empty() || ev.event == "ping" {
                    continue;
                }
                let val: Value = serde_json::from_str(&ev.data).map_err(|err| {
                    LlmError::StreamParse(format!("invalid Anthropic SSE JSON: {err}"))
                })?;

                let event_type = if ev.event.is_empty() {
                    val.get("type").and_then(Value::as_str).unwrap_or("")
                } else {
                    ev.event.as_str()
                };

                match event_type {
                    "message_start" => {
                        if !model_reported
                            && let Some(model) = val
                                .pointer("/message/model")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                        {
                            if tx
                                .send(LlmStreamEvent::ModelReported(model.to_string()))
                                .await
                                .is_err()
                            {
                                return Err(LlmError::Cancelled);
                            }
                            model_reported = true;
                        }
                        if let Some(usage) = val.pointer("/message/usage") {
                            raw_input_tokens = usage.get("input_tokens").and_then(Value::as_u64);
                            cached_tokens =
                                usage.get("cache_read_input_tokens").and_then(Value::as_u64);
                            cache_creation_tokens = usage
                                .get("cache_creation_input_tokens")
                                .and_then(Value::as_u64);
                        }
                    }
                    "content_block_start" => {
                        let idx = val.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                        if let Some(block) = val.get("content_block")
                            && block.get("type").and_then(Value::as_str) == Some("tool_use")
                        {
                            let id = block
                                .get("id")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string();
                            let name = block
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string();
                            active_tools.insert(idx, (id, name, String::new()));
                        }
                    }
                    "content_block_delta" => {
                        let idx = val.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                        if let Some(delta) = val.get("delta") {
                            match delta.get("type").and_then(Value::as_str).unwrap_or("") {
                                "thinking_delta" => {
                                    if let Some(text) =
                                        delta.get("thinking").and_then(Value::as_str)
                                        && !text.is_empty()
                                        && tx
                                            .send(LlmStreamEvent::ThinkingDelta(text.to_string()))
                                            .await
                                            .is_err()
                                    {
                                        return Err(LlmError::Cancelled);
                                    }
                                }
                                "signature_delta" => {
                                    if let Some(sig) =
                                        delta.get("signature").and_then(Value::as_str)
                                        && !sig.is_empty()
                                        && tx
                                            .send(LlmStreamEvent::ThinkingSignature(
                                                sig.to_string(),
                                            ))
                                            .await
                                            .is_err()
                                    {
                                        return Err(LlmError::Cancelled);
                                    }
                                }
                                "text_delta" => {
                                    if let Some(text) = delta.get("text").and_then(Value::as_str)
                                        && !text.is_empty()
                                        && tx
                                            .send(LlmStreamEvent::TextDelta(text.to_string()))
                                            .await
                                            .is_err()
                                    {
                                        return Err(LlmError::Cancelled);
                                    }
                                }
                                "input_json_delta" => {
                                    if let (Some(partial), Some((_, _, buf))) = (
                                        delta.get("partial_json").and_then(Value::as_str),
                                        active_tools.get_mut(&idx),
                                    ) {
                                        buf.push_str(partial);
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    "content_block_stop" => {
                        let idx = val.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                        if let Some((id, name, json_buf)) = active_tools.remove(&idx) {
                            let input = if json_buf.trim().is_empty() {
                                json!({})
                            } else {
                                serde_json::from_str(&json_buf).map_err(|err| {
                                    LlmError::StreamParse(format!(
                                        "invalid Anthropic tool_use JSON for '{name}': {err}"
                                    ))
                                })?
                            };
                            if tx
                                .send(LlmStreamEvent::ToolUseComplete {
                                    id,
                                    name,
                                    input,
                                    gemini: None,
                                })
                                .await
                                .is_err()
                            {
                                return Err(LlmError::Cancelled);
                            }
                        }
                    }
                    "message_delta" => {
                        if let Some(reason) =
                            val.pointer("/delta/stop_reason").and_then(Value::as_str)
                            && !matches!(reason, "end_turn" | "tool_use" | "stop_sequence")
                        {
                            incomplete = Some(reason.to_owned());
                        }
                        if let Some(out) =
                            val.pointer("/usage/output_tokens").and_then(Value::as_u64)
                        {
                            output_tokens = Some(out);
                        }
                    }
                    "message_stop" => {
                        saw_message_stop = true;
                        break;
                    }
                    "error" => {
                        let msg = val
                            .pointer("/error/message")
                            .and_then(Value::as_str)
                            .unwrap_or("Anthropic stream error")
                            .to_string();
                        return Err(LlmError::StreamParse(msg));
                    }
                    _ => {}
                }
            }

            if !saw_message_stop {
                return Err(LlmError::StreamParse(
                    "Anthropic SSE stream ended before message_stop".to_string(),
                ));
            }

            let input_tokens = raw_input_tokens.map(|n| {
                n.saturating_add(cached_tokens.unwrap_or(0))
                    .saturating_add(cache_creation_tokens.unwrap_or(0))
            });
            if input_tokens.is_some() || cached_tokens.is_some() || output_tokens.is_some() {
                let cost_micros = match (raw_input_tokens, output_tokens) {
                    (Some(raw_in), Some(out)) => estimate_with_writes(
                        &req.model,
                        raw_in,
                        cached_tokens.unwrap_or(0),
                        cache_creation_tokens.unwrap_or(0),
                        out,
                    ),
                    _ => None,
                };
                let _ = tx
                    .send(LlmStreamEvent::Usage(TokenUsage {
                        input_tokens,
                        cached_tokens,
                        output_tokens,
                        cost_micros,
                    }))
                    .await;
            }
            if let Some(reason) = incomplete {
                return Err(LlmError::Incomplete(reason));
            }
            let _ = tx.send(LlmStreamEvent::Done).await;
            Ok(())
        })
    }
}

fn build_request_body(req: &LlmRequest) -> Value {
    let effort = req
        .reasoning_effort
        .as_deref()
        .map(|effort| effort.trim().to_ascii_lowercase());
    let adaptive_effort = effort
        .as_deref()
        .and_then(|effort| adaptive_effort(&req.model, effort));
    let thinking_budget = match (adaptive_effort, effort.as_deref()) {
        (None, Some("low")) => Some(2_048u32),
        (None, Some("medium")) => Some(8_192u32),
        (None, Some("high")) => Some(16_384u32),
        (None, Some("xhigh" | "max")) => Some(32_768u32),
        _ => None,
    };
    let max_tokens = match thinking_budget {
        Some(budget) if req.max_tokens <= budget => budget.saturating_add(4_096),
        _ => req.max_tokens,
    };

    let mut body = json!({
        "model": req.model,
        "max_tokens": max_tokens,
        "stream": true,
        "messages": req.messages.iter().map(encode_message).collect::<Vec<_>>(),
    });

    if let Some(effort) = adaptive_effort {
        body["thinking"] = json!({ "type": "adaptive" });
        body["output_config"] = json!({ "effort": effort });
    } else if let Some(budget) = thinking_budget {
        body["thinking"] = json!({
            "type": "enabled",
            "budget_tokens": budget,
        });
    }

    if let Some(system) = req.system.as_deref()
        && !system.is_empty()
    {
        if req.prompt_caching {
            body["system"] = json!([{
                "type": "text",
                "text": system,
                "cache_control": { "type": "ephemeral" }
            }]);
        } else {
            body["system"] = json!(system);
        }
    }

    if !req.tools.is_empty() {
        let mut tools: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "input_schema": t.input_schema,
                })
            })
            .collect();
        if req.prompt_caching
            && let Some(last) = tools.last_mut()
        {
            last["cache_control"] = json!({ "type": "ephemeral" });
        }
        body["tools"] = Value::Array(tools);
    }

    body
}

fn adaptive_effort(model: &str, effort: &str) -> Option<&'static str> {
    let model = model.to_ascii_lowercase();
    let (family, version) = model.strip_prefix("claude-")?.split_once('-')?;
    if !matches!(family, "opus" | "sonnet" | "haiku" | "fable" | "mythos") {
        return None;
    }
    let mut components = version.split('-');
    let major: u8 = components.next()?.parse().ok()?;
    let minor: u8 = components
        .next()
        .and_then(|part| part.parse().ok())
        .unwrap_or(0);
    if (major, minor) < (4, 6) {
        return None;
    }

    match effort {
        "low" => Some("low"),
        "medium" => Some("medium"),
        "high" => Some("high"),
        // Claude 4.6 accepts max but predates the xhigh API value.
        "xhigh" if (major, minor) == (4, 6) => Some("max"),
        "xhigh" => Some("xhigh"),
        "max" => Some("max"),
        _ => None,
    }
}

fn encode_message(msg: &LlmMessage) -> Value {
    let role = match msg.role {
        MessageRole::User => "user",
        MessageRole::Assistant => "assistant",
    };
    let blocks: Vec<Value> = msg
        .content
        .iter()
        .map(|block| match block {
            ContentBlock::Text { text } => json!({ "type": "text", "text": text }),
            ContentBlock::Thinking { text, signature } => {
                let mut obj = json!({ "type": "thinking", "thinking": text });
                if let Some(sig) = signature {
                    obj["signature"] = json!(sig);
                }
                obj
            }
            ContentBlock::ToolUse {
                id, name, input, ..
            } => json!({
                "type": "tool_use",
                "id": id,
                "name": name,
                "input": input,
            }),
            ContentBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
            } => json!({
                "type": "tool_result",
                "tool_use_id": tool_use_id,
                "content": content,
                "is_error": is_error,
            }),
            ContentBlock::Image {
                media_type,
                data_base64,
            } => json!({
                "type": "image",
                "source": { "type": "base64", "media_type": media_type, "data": data_base64 },
            }),
        })
        .collect();
    json!({ "role": role, "content": blocks })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_req(reasoning_effort: Option<&str>, max_tokens: u32) -> LlmRequest {
        LlmRequest {
            model: "claude-haiku-4-5-20251001".to_string(),
            system: None,
            messages: vec![LlmMessage {
                role: MessageRole::User,
                content: vec![ContentBlock::Text {
                    text: "hi".to_string(),
                }],
            }],
            tools: Vec::new(),
            max_tokens,
            reasoning_effort: reasoning_effort.map(str::to_string),
            prompt_caching: false,
        }
    }

    #[test]
    fn newer_models_use_adaptive_thinking_with_model_supported_effort() {
        for (model, effort, expected) in [
            ("claude-opus-4-6", "xhigh", "max"),
            ("claude-sonnet-4-6", "low", "low"),
            ("claude-opus-4-8", "high", "high"),
            ("claude-sonnet-5", "xhigh", "xhigh"),
            ("claude-haiku-5-5", "medium", "medium"),
        ] {
            let mut request = sample_req(Some(effort), 8192);
            request.model = model.to_string();
            let body = build_request_body(&request);
            assert_eq!(body["thinking"], json!({"type": "adaptive"}), "{model}");
            assert_eq!(body["output_config"]["effort"], expected, "{model}");
            assert_eq!(body["max_tokens"], 8192, "{model}");
        }
    }

    #[test]
    fn reasoning_effort_serializes_thinking_and_raises_max_tokens() {
        let none_body = build_request_body(&sample_req(None, 8192));
        assert!(none_body.get("thinking").is_none());

        let off_body = build_request_body(&sample_req(Some("off"), 8192));
        assert!(off_body.get("thinking").is_none());

        let med_body = build_request_body(&sample_req(Some("medium"), 8192));
        assert_eq!(med_body["thinking"]["type"], "enabled");
        assert_eq!(med_body["thinking"]["budget_tokens"], 8192);
        assert!(
            med_body["max_tokens"].as_u64().unwrap() >= 8192 + 4096,
            "max_tokens must exceed budget_tokens: {med_body}"
        );

        let xhigh_body = build_request_body(&sample_req(Some("xhigh"), 8192));
        assert_eq!(xhigh_body["thinking"]["budget_tokens"], 32768);
        assert!(
            xhigh_body["max_tokens"].as_u64().unwrap() >= 32768 + 4096,
            "max_tokens must exceed xhigh budget: {xhigh_body}"
        );
    }
}
