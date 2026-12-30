//! OpenAI Chat Completions direct SSE streaming provider.

use crate::secrets::SecretString;
use crate::{
    ContentBlock, LlmError, LlmProvider, LlmRequest, LlmStreamEvent, MessageRole, TokenUsage,
    estimate_cost_micros, next_sse_event, start_stream,
};
use reqwest::Client;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use zeal_protocol::LlmProviderKind;

const DEFAULT_BASE_URL: &str = "https://api.openai.com";

/// Direct OpenAI Chat Completions API provider (`POST /v1/chat/completions`, `stream: true`).
pub struct OpenAiProvider {
    client: Client,
    api_key: SecretString,
    base_url: String,
}

impl OpenAiProvider {
    /// Creates a new [`OpenAiProvider`].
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

impl LlmProvider for OpenAiProvider {
    fn kind(&self) -> LlmProviderKind {
        LlmProviderKind::OpenAi
    }

    fn stream<'a>(
        &'a self,
        req: LlmRequest,
        tx: mpsc::Sender<LlmStreamEvent>,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<(), LlmError>> + Send + 'a>> {
        Box::pin(async move {
            let url = format!("{}/v1/chat/completions", self.base_url);
            let body = build_request_body(&req);

            let request = self
                .client
                .post(&url)
                .bearer_auth(self.api_key.expose_secret())
                .header("content-type", "application/json")
                .json(&body);
            let mut sse_stream = start_stream(request, &tx, &cancel).await?;
            let mut incomplete = None;
            let mut tool_calls: BTreeMap<usize, (String, String, String)> = BTreeMap::new();
            let mut usage: Option<TokenUsage> = None;
            let mut saw_done = false;
            let mut model_reported = false;

            while let Some(ev) = next_sse_event(&mut sse_stream, &cancel).await? {
                let data = ev.data.trim();
                if data.is_empty() {
                    continue;
                }
                if data == "[DONE]" {
                    saw_done = true;
                    break;
                }

                let val: Value = serde_json::from_str(data).map_err(|err| {
                    LlmError::StreamParse(format!("invalid OpenAI SSE JSON: {err}"))
                })?;

                if !model_reported
                    && let Some(model) = val
                        .get("model")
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

                if let Some(u) = val.get("usage").filter(|v| !v.is_null()) {
                    let input_tokens = u.get("prompt_tokens").and_then(Value::as_u64);
                    let cached_tokens = u
                        .pointer("/prompt_tokens_details/cached_tokens")
                        .and_then(Value::as_u64);
                    let output_tokens = u.get("completion_tokens").and_then(Value::as_u64);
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

                if let Some(choices) = val.get("choices").and_then(Value::as_array) {
                    for choice in choices {
                        if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str)
                            && !matches!(reason, "stop" | "tool_calls" | "function_call")
                        {
                            incomplete = Some(reason.to_owned());
                        }
                        if choice
                            .pointer("/delta/refusal")
                            .and_then(Value::as_str)
                            .is_some_and(|s| !s.is_empty())
                        {
                            incomplete = Some("refusal".to_owned());
                        }
                        if let Some(delta) = choice.get("delta") {
                            if let Some(reasoning) =
                                delta.get("reasoning_content").and_then(Value::as_str)
                                && !reasoning.is_empty()
                                && tx
                                    .send(LlmStreamEvent::ThinkingDelta(reasoning.to_string()))
                                    .await
                                    .is_err()
                            {
                                return Err(LlmError::Cancelled);
                            }

                            if let Some(text) = delta.get("content").and_then(Value::as_str)
                                && !text.is_empty()
                                && tx
                                    .send(LlmStreamEvent::TextDelta(text.to_string()))
                                    .await
                                    .is_err()
                            {
                                return Err(LlmError::Cancelled);
                            }

                            if let Some(tc_list) = delta.get("tool_calls").and_then(Value::as_array)
                            {
                                for tc in tc_list {
                                    let idx = tc.get("index").and_then(Value::as_u64).unwrap_or(0)
                                        as usize;
                                    let entry = tool_calls.entry(idx).or_insert_with(|| {
                                        (String::new(), String::new(), String::new())
                                    });
                                    if let Some(id) = tc.get("id").and_then(Value::as_str)
                                        && !id.is_empty()
                                    {
                                        entry.0 = id.to_string();
                                    }
                                    if let Some(func) = tc.get("function") {
                                        if let Some(name) = func.get("name").and_then(Value::as_str)
                                            && !name.is_empty()
                                        {
                                            entry.1 = name.to_string();
                                        }
                                        if let Some(args) =
                                            func.get("arguments").and_then(Value::as_str)
                                        {
                                            entry.2.push_str(args);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if !saw_done {
                return Err(LlmError::StreamParse(
                    "OpenAI SSE stream ended before [DONE]".to_string(),
                ));
            }

            if let Some(u) = usage {
                let _ = tx.send(LlmStreamEvent::Usage(u)).await;
            }
            if let Some(reason) = incomplete {
                return Err(LlmError::Incomplete(reason));
            }
            for (_idx, (id, name, args_buf)) in tool_calls {
                let input = if args_buf.trim().is_empty() {
                    json!({})
                } else {
                    serde_json::from_str(&args_buf).map_err(|err| {
                        LlmError::StreamParse(format!(
                            "invalid OpenAI tool_call JSON arguments for '{name}': {err}"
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

            let _ = tx.send(LlmStreamEvent::Done).await;
            Ok(())
        })
    }
}

fn build_request_body(req: &LlmRequest) -> Value {
    let mut messages = Vec::new();
    if let Some(system) = req.system.as_deref()
        && !system.is_empty()
    {
        messages.push(json!({ "role": "system", "content": system }));
    }

    for msg in &req.messages {
        match msg.role {
            MessageRole::User => {
                let mut text_parts = Vec::new();
                let mut images = Vec::new();
                for block in &msg.content {
                    match block {
                        ContentBlock::Text { text } => text_parts.push(text.clone()),
                        ContentBlock::ToolResult {
                            tool_use_id,
                            content,
                            ..
                        } => {
                            messages.push(json!({
                                "role": "tool",
                                "tool_call_id": tool_use_id,
                                "content": content,
                            }));
                        }
                        ContentBlock::Image {
                            media_type,
                            data_base64,
                        } => images.push(json!({
                            "type": "image_url",
                            "image_url": {
                                "url": format!("data:{media_type};base64,{data_base64}"),
                            },
                        })),
                        ContentBlock::Thinking { .. } | ContentBlock::ToolUse { .. } => {}
                    }
                }
                if !images.is_empty() {
                    // With pictures the content is a list of parts.
                    let mut parts: Vec<Value> = Vec::new();
                    if !text_parts.is_empty() {
                        parts.push(json!({ "type": "text", "text": text_parts.join("\n") }));
                    }
                    parts.append(&mut images);
                    messages.push(json!({ "role": "user", "content": parts }));
                } else if !text_parts.is_empty() {
                    messages.push(json!({
                        "role": "user",
                        "content": text_parts.join("\n"),
                    }));
                }
            }
            MessageRole::Assistant => {
                let mut text_parts = Vec::new();
                let mut calls = Vec::new();
                for block in &msg.content {
                    match block {
                        ContentBlock::Text { text } => text_parts.push(text.clone()),
                        ContentBlock::ToolUse {
                            id, name, input, ..
                        } => {
                            calls.push(json!({
                                "id": id,
                                "type": "function",
                                "function": {
                                    "name": name,
                                    "arguments": input.to_string(),
                                }
                            }));
                        }
                        ContentBlock::Thinking { .. }
                        | ContentBlock::ToolResult { .. }
                        | ContentBlock::Image { .. } => {}
                    }
                }
                let mut obj = json!({ "role": "assistant" });
                if !text_parts.is_empty() {
                    obj["content"] = json!(text_parts.join(""));
                } else {
                    obj["content"] = Value::Null;
                }
                if !calls.is_empty() {
                    obj["tool_calls"] = Value::Array(calls);
                }
                messages.push(obj);
            }
        }
    }

    let mut body = json!({
        "model": req.model,
        "max_completion_tokens": req.max_tokens,
        "stream": true,
        "stream_options": { "include_usage": true },
        "messages": messages,
    });

    if !req.tools.is_empty() && chat_completions_tools_require_no_reasoning(&req.model) {
        body["reasoning_effort"] = json!("none");
    } else if let Some(effort) = req
        .reasoning_effort
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("off"))
    {
        body["reasoning_effort"] = json!(effort);
    }

    if !req.tools.is_empty() {
        let tools: Vec<Value> = req
            .tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "function": {
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.input_schema,
                    }
                })
            })
            .collect();
        body["tools"] = Value::Array(tools);
    }

    body
}

fn chat_completions_tools_require_no_reasoning(model: &str) -> bool {
    let Some(version) = model
        .strip_prefix("gpt-")
        .and_then(|id| id.split('-').next())
    else {
        return false;
    };
    let (major, minor) = version.split_once('.').unwrap_or((version, "0"));
    matches!(
        (major.parse::<u8>(), minor.parse::<u8>()),
        (Ok(5), Ok(4..)) | (Ok(6..), Ok(_))
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::LlmMessage;

    fn sample_req(reasoning_effort: Option<&str>) -> LlmRequest {
        LlmRequest {
            model: "gpt-5.4".to_string(),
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
    fn chat_completions_uses_none_for_tool_requests_on_newer_gpt_models() {
        for (model, effort, expected) in [
            ("gpt-5.3-codex", Some("high"), "high"),
            ("gpt-5.4", Some("high"), "none"),
            ("gpt-5.4-2026-03-05", Some("xhigh"), "none"),
            ("gpt-5.6-terra", None, "none"),
        ] {
            let mut request = sample_req(effort);
            request.model = model.to_string();
            request.tools.push(crate::ToolDefinition {
                name: "read_file".to_string(),
                description: "Read a file".to_string(),
                input_schema: json!({"type": "object"}),
            });
            let body = build_request_body(&request);
            assert_eq!(body["tools"][0]["function"]["name"], "read_file");
            assert_eq!(body["reasoning_effort"], expected, "{model}");
        }
    }

    #[test]
    fn reasoning_effort_omits_off_and_passes_active_levels() {
        assert!(
            build_request_body(&sample_req(None))
                .get("reasoning_effort")
                .is_none()
        );
        assert!(
            build_request_body(&sample_req(Some("off")))
                .get("reasoning_effort")
                .is_none()
        );
        assert_eq!(
            build_request_body(&sample_req(Some("high")))["reasoning_effort"],
            "high"
        );
        assert_eq!(
            build_request_body(&sample_req(Some("xhigh")))["reasoning_effort"],
            "xhigh"
        );
    }
}
