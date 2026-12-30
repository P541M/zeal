//! Google Gemini Generative Language API direct SSE streaming provider.

use crate::secrets::SecretString;
use crate::{
    ContentBlock, GeminiToolUse, LlmError, LlmProvider, LlmRequest, LlmStreamEvent, MessageRole,
    TokenUsage, estimate_cost_micros, next_sse_event, start_stream,
};
use reqwest::Client;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use zeal_protocol::LlmProviderKind;

const DEFAULT_BASE_URL: &str = "https://generativelanguage.googleapis.com";

/// Direct Google Gemini streaming provider (`POST /v1beta/models/{model}:streamGenerateContent?alt=sse`).
pub struct GeminiProvider {
    client: Client,
    api_key: SecretString,
    base_url: String,
}

impl GeminiProvider {
    /// Creates a new [`GeminiProvider`].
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

impl LlmProvider for GeminiProvider {
    fn kind(&self) -> LlmProviderKind {
        LlmProviderKind::Gemini
    }

    fn stream<'a>(
        &'a self,
        req: LlmRequest,
        tx: mpsc::Sender<LlmStreamEvent>,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<(), LlmError>> + Send + 'a>> {
        Box::pin(async move {
            let url = format!(
                "{}/v1beta/models/{}:streamGenerateContent?alt=sse",
                self.base_url, req.model
            );
            let body = build_request_body(&req);

            let request = self
                .client
                .post(&url)
                .header("x-goog-api-key", self.api_key.expose_secret())
                .header("content-type", "application/json")
                .json(&body);
            let mut sse_stream = start_stream(request, &tx, &cancel).await?;
            let mut incomplete = None;
            let mut usage: Option<TokenUsage> = None;
            let mut saw_any_event = false;
            let mut saw_finish_reason = false;
            let mut model_reported = false;

            while let Some(ev) = next_sse_event(&mut sse_stream, &cancel).await? {
                let data = ev.data.trim();
                if data.is_empty() {
                    continue;
                }
                let val: Value = serde_json::from_str(data).map_err(|err| {
                    LlmError::StreamParse(format!("invalid Gemini SSE JSON: {err}"))
                })?;
                saw_any_event = true;

                if !model_reported
                    && let Some(model) = val
                        .get("modelVersion")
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

                if let Some(meta) = val.get("usageMetadata") {
                    let input_tokens = meta.get("promptTokenCount").and_then(Value::as_u64);
                    let cached_tokens = meta.get("cachedContentTokenCount").and_then(Value::as_u64);
                    let candidates_tokens =
                        meta.get("candidatesTokenCount").and_then(Value::as_u64);
                    let thoughts_tokens = meta.get("thoughtsTokenCount").and_then(Value::as_u64);
                    let output_tokens =
                        candidates_tokens.map(|n| n.saturating_add(thoughts_tokens.unwrap_or(0)));
                    let cost_micros = match (input_tokens, output_tokens) {
                        (Some(inp), Some(out)) => {
                            estimate_cost_micros(&req.model, inp, cached_tokens.unwrap_or(0), out)
                        }
                        _ => None,
                    };
                    usage = Some(TokenUsage {
                        input_tokens,
                        cached_tokens,
                        output_tokens,
                        cost_micros,
                    });
                }

                if let Some(finish) = val
                    .pointer("/candidates/0/finishReason")
                    .and_then(Value::as_str)
                    && !finish.is_empty()
                {
                    saw_finish_reason = true;
                    if finish != "STOP" {
                        incomplete = Some(finish.to_owned());
                    }
                }
                if let Some(reason) = val
                    .pointer("/promptFeedback/blockReason")
                    .and_then(Value::as_str)
                {
                    incomplete = Some(reason.to_owned());
                }

                if let Some(parts) = val
                    .pointer("/candidates/0/content/parts")
                    .and_then(Value::as_array)
                {
                    for part in parts {
                        let is_thought = part
                            .get("thought")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        if let Some(text) = part.get("text").and_then(Value::as_str)
                            && !text.is_empty()
                        {
                            let event = if is_thought {
                                LlmStreamEvent::ThinkingDelta(text.to_string())
                            } else {
                                LlmStreamEvent::TextDelta(text.to_string())
                            };
                            if tx.send(event).await.is_err() {
                                return Err(LlmError::Cancelled);
                            }
                        }

                        if let Some(fc) = part.get("functionCall") {
                            let name = fc
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string();
                            let input = fc.get("args").cloned().unwrap_or_else(|| json!({}));
                            let provider_call_id = fc
                                .get("id")
                                .and_then(Value::as_str)
                                .filter(|id| !id.is_empty())
                                .map(str::to_string);
                            let id = provider_call_id
                                .clone()
                                .unwrap_or_else(|| format!("gemini_call_{}", uuid::Uuid::new_v4()));
                            let thought_signature = part
                                .get("thoughtSignature")
                                .and_then(Value::as_str)
                                .map(str::to_string);
                            if tx
                                .send(LlmStreamEvent::ToolUseComplete {
                                    id,
                                    name,
                                    input,
                                    gemini: Some(GeminiToolUse {
                                        thought_signature,
                                        provider_call_id,
                                    }),
                                })
                                .await
                                .is_err()
                            {
                                return Err(LlmError::Cancelled);
                            }
                        }
                    }
                }
            }

            if !saw_any_event || (!saw_finish_reason && incomplete.is_none()) {
                return Err(LlmError::StreamParse(
                    "Gemini SSE stream ended before finishReason".to_string(),
                ));
            }

            if let Some(u) = usage {
                let _ = tx.send(LlmStreamEvent::Usage(u)).await;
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
    let mut tool_calls_by_id = HashMap::new();
    for msg in &req.messages {
        for block in &msg.content {
            if let ContentBlock::ToolUse {
                id, name, gemini, ..
            } = block
            {
                let provider_call_id = gemini
                    .as_ref()
                    .and_then(|tool| tool.provider_call_id.as_deref());
                tool_calls_by_id.insert(id.as_str(), (name.as_str(), provider_call_id));
            }
        }
    }

    let contents: Vec<Value> = req
        .messages
        .iter()
        .map(|msg| {
            let role = match msg.role {
                MessageRole::User => "user",
                MessageRole::Assistant => "model",
            };
            let parts: Vec<Value> = msg
                .content
                .iter()
                .map(|block| match block {
                    ContentBlock::Text { text } => json!({ "text": text }),
                    ContentBlock::Thinking { text, .. } => {
                        json!({ "thought": true, "text": text })
                    }
                    ContentBlock::ToolUse {
                        name,
                        input,
                        gemini,
                        ..
                    } => {
                        let mut part = json!({
                            "functionCall": { "name": name, "args": input }
                        });
                        if let Some(tool) = gemini {
                            if let Some(id) = &tool.provider_call_id {
                                part["functionCall"]["id"] = json!(id);
                            }
                            if let Some(signature) = &tool.thought_signature {
                                part["thoughtSignature"] = json!(signature);
                            }
                        }
                        part
                    }
                    ContentBlock::Image {
                        media_type,
                        data_base64,
                    } => json!({
                        "inlineData": { "mimeType": media_type, "data": data_base64 }
                    }),
                    ContentBlock::ToolResult {
                        tool_use_id,
                        content,
                        is_error,
                    } => {
                        let (name, provider_call_id) = tool_calls_by_id
                            .get(tool_use_id.as_str())
                            .copied()
                            .unwrap_or(("tool", None));
                        let response = if *is_error {
                            json!({ "error": content })
                        } else {
                            json!({ "result": content })
                        };
                        let mut function_response = json!({ "name": name, "response": response });
                        if let Some(id) = provider_call_id {
                            function_response["id"] = json!(id);
                        }
                        json!({ "functionResponse": function_response })
                    }
                })
                .collect();
            json!({ "role": role, "parts": parts })
        })
        .collect();

    let mut gen_config = json!({
        "maxOutputTokens": req.max_tokens,
    });
    if let Some(effort) = req
        .reasoning_effort
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let lower_effort = effort.to_ascii_lowercase();
        let lower_model = req.model.to_ascii_lowercase();
        if lower_model.starts_with("gemini-3") {
            let level = match lower_effort.as_str() {
                "low" => Some("LOW"),
                "medium" => Some("MEDIUM"),
                "high" | "xhigh" | "max" => Some("HIGH"),
                _ => None,
            };
            if let Some(lvl) = level {
                gen_config["thinkingConfig"] = json!({
                    "thinkingLevel": lvl,
                    "includeThoughts": true,
                });
            }
        } else {
            let is_flash = lower_model.contains("flash");
            let budget = match lower_effort.as_str() {
                "off" if is_flash => Some((0u32, false)),
                "low" => Some((2_048u32, true)),
                "medium" => Some((8_192u32, true)),
                "high" => Some((16_384u32, true)),
                "xhigh" | "max" => Some((24_576u32, true)),
                _ => None,
            };
            if let Some((budget_tokens, include_thoughts)) = budget {
                if include_thoughts {
                    gen_config["thinkingConfig"] = json!({
                        "thinkingBudget": budget_tokens,
                        "includeThoughts": true,
                    });
                    if req.max_tokens <= budget_tokens {
                        gen_config["maxOutputTokens"] = json!(budget_tokens.saturating_add(4_096));
                    }
                } else {
                    gen_config["thinkingConfig"] = json!({
                        "thinkingBudget": budget_tokens,
                    });
                }
            }
        }
    }

    let mut body = json!({
        "contents": contents,
        "generationConfig": gen_config,
    });

    if let Some(system) = req.system.as_deref()
        && !system.is_empty()
    {
        body["systemInstruction"] = json!({
            "parts": [{ "text": system }]
        });
    }

    if !req.tools.is_empty() {
        let decls: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.input_schema,
                })
            })
            .collect();
        body["tools"] = json!([{ "functionDeclarations": decls }]);
    }

    body
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::LlmMessage;

    fn sample_req(model: &str, reasoning_effort: Option<&str>) -> LlmRequest {
        LlmRequest {
            model: model.to_string(),
            system: None,
            messages: vec![LlmMessage {
                role: MessageRole::User,
                content: vec![ContentBlock::Text {
                    text: "hi".to_string(),
                }],
            }],
            tools: Vec::new(),
            max_tokens: 8192,
            reasoning_effort: reasoning_effort.map(str::to_string),
            prompt_caching: false,
        }
    }

    #[test]
    fn reasoning_effort_serializes_gemini_thinking_config() {
        let pro_high = build_request_body(&sample_req("gemini-2.5-pro", Some("high")));
        assert_eq!(
            pro_high["generationConfig"]["thinkingConfig"]["thinkingBudget"],
            16384
        );
        assert_eq!(
            pro_high["generationConfig"]["thinkingConfig"]["includeThoughts"],
            true
        );
        assert!(
            pro_high["generationConfig"]["maxOutputTokens"]
                .as_u64()
                .unwrap()
                >= 16384 + 4096,
            "maxOutputTokens must exceed thinkingBudget: {pro_high}"
        );

        let pro_off = build_request_body(&sample_req("gemini-2.5-pro", Some("off")));
        assert!(pro_off["generationConfig"].get("thinkingConfig").is_none());

        let flash_off = build_request_body(&sample_req("gemini-2.5-flash", Some("off")));
        assert_eq!(
            flash_off["generationConfig"]["thinkingConfig"]["thinkingBudget"],
            0
        );

        let g3_xhigh = build_request_body(&sample_req("gemini-3.1-pro-preview", Some("xhigh")));
        assert_eq!(
            g3_xhigh["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "HIGH"
        );
        assert_eq!(
            g3_xhigh["generationConfig"]["thinkingConfig"]["includeThoughts"],
            true
        );
    }
}
