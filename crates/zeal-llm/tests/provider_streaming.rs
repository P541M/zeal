use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use zeal_llm::{
    AnthropicProvider, ContentBlock, GeminiProvider, LlmError, LlmMessage, LlmProvider, LlmRequest,
    LlmStreamEvent, MessageRole, OpenAiProvider, SecretString, ToolDefinition,
    infer_provider_from_model, parse_provider_and_model,
};
use zeal_protocol::LlmProviderKind;

struct MockResponse {
    status: String,
    headers: Vec<(String, String)>,
    body: String,
}

async fn spawn_mock_server(
    response: MockResponse,
) -> (
    String,
    Arc<Mutex<Option<(String, HashMap<String, String>, String)>>>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
    let addr = listener.local_addr().expect("mock local_addr");
    let captured = Arc::new(Mutex::new(None));
    let captured_clone = Arc::clone(&captured);

    let handle = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept");
        let mut buf = Vec::new();
        let mut temp = [0u8; 4096];
        let mut header_end = None;
        let mut content_length = 0usize;

        loop {
            let n = stream.read(&mut temp).await.expect("read request");
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&temp[..n]);
            if header_end.is_none()
                && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
            {
                let end = pos + 4;
                header_end = Some(end);
                let head = String::from_utf8_lossy(&buf[..pos]);
                for line in head.lines().skip(1) {
                    if let Some((k, v)) = line.split_once(':')
                        && k.trim().eq_ignore_ascii_case("content-length")
                    {
                        content_length = v.trim().parse().unwrap_or(0);
                    }
                }
            }
            if let Some(end) = header_end
                && buf.len() >= end + content_length
            {
                break;
            }
        }

        let end = header_end.unwrap_or(buf.len());
        let head = String::from_utf8_lossy(&buf[..end]).into_owned();
        let mut lines = head.lines();
        let request_line = lines.next().unwrap_or_default().to_string();
        let mut headers = HashMap::new();
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
            }
        }
        let body = String::from_utf8_lossy(&buf[end..]).into_owned();
        *captured_clone.lock().expect("lock captured") = Some((request_line, headers, body));

        let mut resp = format!("HTTP/1.1 {}\r\n", response.status);
        for (k, v) in response.headers {
            resp.push_str(&format!("{k}: {v}\r\n"));
        }
        resp.push_str(&format!(
            "Content-Length: {}\r\nConnection: close\r\n\r\n{}",
            response.body.len(),
            response.body
        ));
        let _ = stream.write_all(resp.as_bytes()).await;
        let _ = stream.shutdown().await;
    });

    (format!("http://{addr}"), captured, handle)
}

fn sample_request(model: &str, prompt_caching: bool) -> LlmRequest {
    LlmRequest {
        model: model.to_string(),
        system: Some("You are Zeal.".to_string()),
        messages: vec![LlmMessage {
            role: MessageRole::User,
            content: vec![ContentBlock::Text {
                text: "Read Cargo.toml".to_string(),
            }],
        }],
        tools: vec![ToolDefinition {
            name: "read_file".to_string(),
            description: "Reads a file".to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": { "path": { "type": "string" } },
                "required": ["path"]
            }),
        }],
        max_tokens: 1024,
        reasoning_effort: None,
        prompt_caching,
    }
}

#[test]
fn secret_string_redacts_debug_and_display() {
    let raw = "sk-ant-api03-supersecret-value-123456";
    let secret = SecretString::new(raw.to_string());
    assert_eq!(secret.expose_secret(), raw);
    assert_eq!(format!("{secret:?}"), "<redacted>");
    assert_eq!(format!("{secret}"), "<redacted>");
    assert!(!format!("{secret:?}").contains(raw));
    assert!(!format!("{secret}").contains(raw));

    assert_eq!(
        infer_provider_from_model("claude-sonnet-4-20250514"),
        LlmProviderKind::Anthropic
    );
    assert_eq!(infer_provider_from_model("gpt-5"), LlmProviderKind::OpenAi);
    assert_eq!(
        infer_provider_from_model("gemini-2.5-pro"),
        LlmProviderKind::Gemini
    );
    assert_eq!(
        parse_provider_and_model("openai/o3-mini"),
        (LlmProviderKind::OpenAi, "o3-mini".to_string())
    );
}

#[tokio::test]
async fn anthropic_streams_thinking_text_tool_use_and_usage() {
    let sse = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"model\":\"claude-sonnet-4-20250514\",\"usage\":{\"input_tokens\":100,\"cache_read_input_tokens\":40}}}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"Need to inspect\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"sig_abc\"}}\n\n",
        "event: content_block_stop\n",
        "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"Let me read it.\"}}\n\n",
        "event: content_block_stop\n",
        "data: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":2,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"read_file\",\"input\":{}}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":2,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"path\\\":\\\"Cargo.toml\\\"}\"}}\n\n",
        "event: content_block_stop\n",
        "data: {\"type\":\"content_block_stop\",\"index\":2}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":25}}\n\n",
        "event: message_stop\n",
        "data: {\"type\":\"message_stop\"}\n\n"
    );

    let (base_url, captured, handle) = spawn_mock_server(MockResponse {
        status: "200 OK".to_string(),
        headers: vec![("Content-Type".to_string(), "text/event-stream".to_string())],
        body: sse.to_string(),
    })
    .await;

    let provider = AnthropicProvider::new(SecretString::new("ant-key-123".into()), Some(base_url));
    let (tx, mut rx) = mpsc::channel(32);
    provider
        .stream(
            sample_request("claude-sonnet-4-20250514", true),
            tx,
            CancellationToken::new(),
        )
        .await
        .expect("anthropic stream ok");
    tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .expect("server timeout")
        .expect("server join");

    let (_, headers, body) = captured
        .lock()
        .expect("lock")
        .take()
        .expect("captured request");
    assert_eq!(
        headers.get("x-api-key").map(String::as_str),
        Some("ant-key-123")
    );
    assert!(headers.contains_key("anthropic-version"));
    assert!(
        body.contains("cache_control"),
        "missing cache_control: {body}"
    );

    let mut events = Vec::new();
    while let Some(ev) = rx.recv().await {
        events.push(ev);
    }
    assert!(events.contains(&LlmStreamEvent::ModelReported(
        "claude-sonnet-4-20250514".into()
    )));
    assert_eq!(
        events
            .iter()
            .filter(|ev| matches!(ev, LlmStreamEvent::ModelReported(_)))
            .count(),
        1
    );
    assert!(events.contains(&LlmStreamEvent::ThinkingDelta("Need to inspect".into())));
    assert!(events.contains(&LlmStreamEvent::ThinkingSignature("sig_abc".into())));
    assert!(events.contains(&LlmStreamEvent::TextDelta("Let me read it.".into())));
    assert!(events.contains(&LlmStreamEvent::ToolUseComplete {
        gemini: None,
        id: "toolu_1".into(),
        name: "read_file".into(),
        input: serde_json::json!({ "path": "Cargo.toml" }),
    }));
    assert!(events.iter().any(|ev| matches!(
        ev,
        LlmStreamEvent::Usage(u) if u.input_tokens == Some(140) && u.cached_tokens == Some(40) && u.output_tokens == Some(25)
    )));
    assert_eq!(events.last(), Some(&LlmStreamEvent::Done));
}

#[tokio::test]
async fn openai_streams_text_tool_calls_and_usage() {
    let sse = concat!(
        "data: {\"model\":\"gpt-5-2025-08-07\",\"choices\":[{\"delta\":{\"content\":\"Checking...\"},\"finish_reason\":null}]}\n\n",
        "data: {\"model\":\"gpt-5-2025-08-07\",\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"function\":{\"name\":\"read_file\",\"arguments\":\"{\\\"path\\\":\"}}]},\"finish_reason\":null}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"Cargo.toml\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":80,\"prompt_tokens_details\":{\"cached_tokens\":16},\"completion_tokens\":20}}\n\n",
        "data: [DONE]\n\n"
    );

    let (base_url, captured, handle) = spawn_mock_server(MockResponse {
        status: "200 OK".to_string(),
        headers: vec![("Content-Type".to_string(), "text/event-stream".to_string())],
        body: sse.to_string(),
    })
    .await;

    let provider = OpenAiProvider::new(SecretString::new("oai-key-999".into()), Some(base_url));
    let (tx, mut rx) = mpsc::channel(32);
    provider
        .stream(sample_request("gpt-5", false), tx, CancellationToken::new())
        .await
        .expect("openai stream ok");
    tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .expect("server timeout")
        .expect("server join");

    let (_, headers, _) = captured
        .lock()
        .expect("lock")
        .take()
        .expect("captured request");
    assert_eq!(
        headers.get("authorization").map(String::as_str),
        Some("Bearer oai-key-999")
    );

    let mut events = Vec::new();
    while let Some(ev) = rx.recv().await {
        events.push(ev);
    }
    assert!(events.contains(&LlmStreamEvent::ModelReported("gpt-5-2025-08-07".into())));
    assert_eq!(
        events
            .iter()
            .filter(|ev| matches!(ev, LlmStreamEvent::ModelReported(_)))
            .count(),
        1
    );
    assert!(events.contains(&LlmStreamEvent::TextDelta("Checking...".into())));
    assert!(events.contains(&LlmStreamEvent::ToolUseComplete {
        gemini: None,
        id: "call_1".into(),
        name: "read_file".into(),
        input: serde_json::json!({ "path": "Cargo.toml" }),
    }));
    assert!(events.iter().any(|ev| matches!(
        ev,
        LlmStreamEvent::Usage(u) if u.input_tokens == Some(80) && u.cached_tokens == Some(16) && u.output_tokens == Some(20)
    )));
    assert_eq!(events.last(), Some(&LlmStreamEvent::Done));
}

#[tokio::test]
async fn gemini_streams_thought_text_function_call_and_usage() {
    let sse = "data: {\"modelVersion\":\"gemini-2.5-pro-001\",\"candidates\":[{\"content\":{\"parts\":[{\"thought\":true,\"text\":\"Thinking first\"},{\"text\":\"Reading now.\"},{\"functionCall\":{\"name\":\"read_file\",\"args\":{\"path\":\"Cargo.toml\"}}}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":60,\"cachedContentTokenCount\":12,\"candidatesTokenCount\":18}}\n\n";

    let (base_url, captured, handle) = spawn_mock_server(MockResponse {
        status: "200 OK".to_string(),
        headers: vec![("Content-Type".to_string(), "text/event-stream".to_string())],
        body: sse.to_string(),
    })
    .await;

    let provider = GeminiProvider::new(SecretString::new("gem-key-777".into()), Some(base_url));
    let (tx, mut rx) = mpsc::channel(32);
    provider
        .stream(
            sample_request("gemini-2.5-pro", false),
            tx,
            CancellationToken::new(),
        )
        .await
        .expect("gemini stream ok");
    tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .expect("server timeout")
        .expect("server join");

    let (_, headers, _) = captured
        .lock()
        .expect("lock")
        .take()
        .expect("captured request");
    assert_eq!(
        headers.get("x-goog-api-key").map(String::as_str),
        Some("gem-key-777")
    );

    let mut events = Vec::new();
    while let Some(ev) = rx.recv().await {
        events.push(ev);
    }
    assert!(events.contains(&LlmStreamEvent::ModelReported("gemini-2.5-pro-001".into())));
    assert_eq!(
        events
            .iter()
            .filter(|ev| matches!(ev, LlmStreamEvent::ModelReported(_)))
            .count(),
        1
    );
    assert!(events.contains(&LlmStreamEvent::ThinkingDelta("Thinking first".into())));
    assert!(events.contains(&LlmStreamEvent::TextDelta("Reading now.".into())));
    assert!(events.iter().any(|ev| matches!(
        ev,
        LlmStreamEvent::ToolUseComplete { name, input, .. }
            if name == "read_file" && *input == serde_json::json!({ "path": "Cargo.toml" })
    )));
    assert!(events.iter().any(|ev| matches!(
        ev,
        LlmStreamEvent::Usage(u) if u.input_tokens == Some(60) && u.cached_tokens == Some(12) && u.output_tokens == Some(18)
    )));
    assert_eq!(events.last(), Some(&LlmStreamEvent::Done));
}

#[tokio::test]
async fn gemini_replays_sequential_tool_calls_with_their_own_results() {
    let mut request = sample_request("gemini-3.1-pro-preview", false);
    for (fixture, replayed_signature) in [
        (include_str!("fixtures/gemini_tool_step_1.sse"), None),
        (
            include_str!("fixtures/gemini_tool_step_2.sse"),
            Some("Y2FsbC0x+/8="),
        ),
    ] {
        let (base_url, captured, handle) = spawn_mock_server(MockResponse {
            status: "200 OK".to_string(),
            headers: vec![("Content-Type".to_string(), "text/event-stream".to_string())],
            body: fixture.to_string(),
        })
        .await;
        let provider = GeminiProvider::new(SecretString::new("gem-key".into()), Some(base_url));
        let (tx, mut rx) = mpsc::channel(32);
        tokio::time::timeout(
            Duration::from_secs(10),
            provider.stream(request.clone(), tx, CancellationToken::new()),
        )
        .await
        .expect("provider timeout")
        .expect("tool step stream");
        tokio::time::timeout(Duration::from_secs(10), handle)
            .await
            .expect("server timeout")
            .expect("server join");

        if let Some(signature) = replayed_signature {
            let (_, _, body) = captured.lock().expect("lock").take().expect("request");
            let body: serde_json::Value = serde_json::from_str(&body).expect("json body");
            assert_eq!(
                body["contents"][1]["parts"][0]["thoughtSignature"],
                signature
            );
        }

        let Some(LlmStreamEvent::ToolUseComplete {
            id,
            name,
            input,
            gemini,
        }) = rx.recv().await
        else {
            panic!("expected a tool call");
        };
        request.messages.extend([
            LlmMessage {
                role: MessageRole::Assistant,
                content: vec![ContentBlock::ToolUse {
                    id: id.clone(),
                    name,
                    input,
                    gemini,
                }],
            },
            LlmMessage {
                role: MessageRole::User,
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: id,
                    content: "ok".to_string(),
                    is_error: false,
                }],
            },
        ]);
    }

    let body = sent_body(
        |url| {
            Box::new(GeminiProvider::new(
                SecretString::new("gem-key".into()),
                Some(url),
            ))
        },
        request,
    )
    .await;
    assert_eq!(
        body["contents"][3]["parts"][0]["thoughtSignature"],
        "Y2FsbC0y+v8="
    );
    assert!(
        body["contents"][1]["parts"][0]["functionCall"]
            .get("id")
            .is_none()
    );
    assert!(
        body["contents"][2]["parts"][0]["functionResponse"]
            .get("id")
            .is_none()
    );
    assert_eq!(
        body["contents"][2]["parts"][0]["functionResponse"]["name"],
        "read_file"
    );
    assert_eq!(
        body["contents"][4]["parts"][0]["functionResponse"]["name"],
        "edit_file"
    );
}

#[tokio::test]
async fn http_429_with_retry_after_emits_rate_limited_and_malformed_sse_errors_cleanly() {
    // 1. HTTP 429 with Retry-After
    let (base_url_429, _, handle_429) = spawn_mock_server(MockResponse {
        status: "429 Too Many Requests".to_string(),
        headers: vec![
            ("Content-Type".to_string(), "application/json".to_string()),
            ("Retry-After".to_string(), "42".to_string()),
        ],
        body: "{\"error\":\"rate limit exceeded\"}".to_string(),
    })
    .await;

    let provider = OpenAiProvider::new(SecretString::new("k".into()), Some(base_url_429));
    let (tx, mut rx) = mpsc::channel(16);
    let err = provider
        .stream(sample_request("gpt-5", false), tx, CancellationToken::new())
        .await
        .expect_err("expected 429 error");
    tokio::time::timeout(Duration::from_secs(5), handle_429)
        .await
        .expect("429 server timeout")
        .expect("join 429");
    assert!(
        matches!(
            err,
            LlmError::RateLimited {
                retry_after_secs: Some(42),
                ..
            }
        ),
        "unexpected error: {err:?}"
    );
    let ev = rx.recv().await.expect("rate limit event");
    assert!(
        matches!(
            ev,
            LlmStreamEvent::RateLimited {
                reset_at_unix: Some(_),
                ..
            }
        ),
        "unexpected event: {ev:?}"
    );

    // 2. Malformed JSON SSE payload
    let (base_url_bad, _, handle_bad) = spawn_mock_server(MockResponse {
        status: "200 OK".to_string(),
        headers: vec![("Content-Type".to_string(), "text/event-stream".to_string())],
        body: "data: {not-valid-json\n\n".to_string(),
    })
    .await;
    let provider_bad = OpenAiProvider::new(SecretString::new("k".into()), Some(base_url_bad));
    let (tx2, _rx2) = mpsc::channel(16);
    let err2 = provider_bad
        .stream(
            sample_request("gpt-5", false),
            tx2,
            CancellationToken::new(),
        )
        .await
        .expect_err("expected parse error");
    tokio::time::timeout(Duration::from_secs(5), handle_bad)
        .await
        .expect("bad server timeout")
        .expect("join bad");
    assert!(
        matches!(err2, LlmError::StreamParse(_)),
        "expected StreamParse, got: {err2:?}"
    );

    // 3. Truncated Anthropic SSE stream (missing message_stop)
    let (base_url_trunc, _, handle_trunc) = spawn_mock_server(MockResponse {
        status: "200 OK".to_string(),
        headers: vec![("Content-Type".to_string(), "text/event-stream".to_string())],
        body: "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"partial\"}}\n\n".to_string(),
    })
    .await;
    let provider_trunc =
        AnthropicProvider::new(SecretString::new("k".into()), Some(base_url_trunc));
    let (tx3, _rx3) = mpsc::channel(16);
    let err3 = provider_trunc
        .stream(
            sample_request("claude-sonnet-4-20250514", false),
            tx3,
            CancellationToken::new(),
        )
        .await
        .expect_err("expected truncated stream error");
    tokio::time::timeout(Duration::from_secs(5), handle_trunc)
        .await
        .expect("trunc server timeout")
        .expect("join trunc");
    assert!(
        matches!(err3, LlmError::StreamParse(_)),
        "expected StreamParse on truncated stream, got: {err3:?}"
    );

    // 4. Truncated Gemini SSE stream (missing finishReason)
    let (base_url_gem_trunc, _, handle_gem_trunc) = spawn_mock_server(MockResponse {
        status: "200 OK".to_string(),
        headers: vec![("Content-Type".to_string(), "text/event-stream".to_string())],
        body: "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"partial\"}]}}]}\n\n"
            .to_string(),
    })
    .await;
    let provider_gem_trunc =
        GeminiProvider::new(SecretString::new("k".into()), Some(base_url_gem_trunc));
    let (tx4, _rx4) = mpsc::channel(16);
    let err4 = provider_gem_trunc
        .stream(
            sample_request("gemini-2.5-pro", false),
            tx4,
            CancellationToken::new(),
        )
        .await
        .expect_err("expected truncated Gemini stream error");
    tokio::time::timeout(Duration::from_secs(5), handle_gem_trunc)
        .await
        .expect("gem trunc timeout")
        .expect("join gem trunc");
    assert!(
        matches!(err4, LlmError::StreamParse(_)),
        "expected StreamParse on truncated Gemini stream, got: {err4:?}"
    );
}

#[test]
fn loopback_check_rejects_spoofed_hosts_and_anthropic_cost_does_not_double_subtract() {
    use zeal_llm::{estimate_anthropic_cost_micros, is_loopback_url};

    assert!(is_loopback_url("http://127.0.0.1:8080/v1"));
    assert!(is_loopback_url("http://localhost:3000"));
    assert!(is_loopback_url("http://[::1]:9000"));
    assert!(!is_loopback_url("http://localhost.evil.com"));
    assert!(!is_loopback_url("http://127.0.0.1.nip.io"));
    assert!(!is_loopback_url("http://localhost@evil.com"));

    // claude-sonnet: $3/M uncached input, $0.3/M cached read, $15/M output
    // For Anthropic: input_tokens=100 is ALREADY uncached, cached=100, output=0 -> 300 + 30 = 330 micros
    let cost = estimate_anthropic_cost_micros("claude-sonnet-4-20250514", 100, 100, 0);
    assert_eq!(cost, Some(330));
}

#[tokio::test]
async fn anthropic_input_includes_cache_reads_and_writes() {
    let sse = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":100,\"cache_read_input_tokens\":40,\"cache_creation_input_tokens\":10}}}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":25}}\n\n",
        "event: message_stop\n",
        "data: {\"type\":\"message_stop\"}\n\n"
    );

    let (base_url, _captured, handle) = spawn_mock_server(MockResponse {
        status: "200 OK".to_string(),
        headers: vec![("Content-Type".to_string(), "text/event-stream".to_string())],
        body: sse.to_string(),
    })
    .await;

    let provider = AnthropicProvider::new(SecretString::new("ant-key-123".into()), Some(base_url));
    let (tx, mut rx) = mpsc::channel(16);
    tokio::time::timeout(
        Duration::from_secs(5),
        provider.stream(
            sample_request("claude-sonnet-4-20250514", true),
            tx,
            CancellationToken::new(),
        ),
    )
    .await
    .expect("stream timeout")
    .expect("anthropic stream ok");
    tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .expect("server timeout")
        .expect("server join");

    let mut usage = None;
    while let Some(ev) = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("recv timeout")
    {
        if let LlmStreamEvent::Usage(u) = ev {
            usage = Some(u);
        }
    }
    let usage = usage.expect("usage event");
    assert_eq!(usage.input_tokens, Some(150));
    assert_eq!(usage.cached_tokens, Some(40));
    assert_eq!(usage.output_tokens, Some(25));
    assert_eq!(usage.cost_micros, Some(725));
}

#[tokio::test]
async fn gemini_output_includes_thoughts() {
    use zeal_llm::estimate_cost_micros;

    let sse = "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Done.\"}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":60,\"cachedContentTokenCount\":12,\"candidatesTokenCount\":18,\"thoughtsTokenCount\":7}}\n\n";

    let (base_url, _captured, handle) = spawn_mock_server(MockResponse {
        status: "200 OK".to_string(),
        headers: vec![("Content-Type".to_string(), "text/event-stream".to_string())],
        body: sse.to_string(),
    })
    .await;

    let provider = GeminiProvider::new(SecretString::new("gem-key-777".into()), Some(base_url));
    let (tx, mut rx) = mpsc::channel(16);
    tokio::time::timeout(
        Duration::from_secs(5),
        provider.stream(
            sample_request("gemini-2.5-pro", false),
            tx,
            CancellationToken::new(),
        ),
    )
    .await
    .expect("stream timeout")
    .expect("gemini stream ok");
    tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .expect("server timeout")
        .expect("server join");

    let mut usage = None;
    while let Some(ev) = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("recv timeout")
    {
        if let LlmStreamEvent::Usage(u) = ev {
            usage = Some(u);
        }
    }
    let usage = usage.expect("usage event");
    assert_eq!(usage.input_tokens, Some(60));
    assert_eq!(usage.cached_tokens, Some(12));
    assert_eq!(usage.output_tokens, Some(25));
    assert_eq!(
        usage.cost_micros,
        estimate_cost_micros("gemini-2.5-pro", 60, 12, 25)
    );
}

#[tokio::test]
async fn missing_output_gives_no_cost() {
    // 1. Anthropic: missing output_tokens
    {
        let sse = concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":100,\"cache_read_input_tokens\":20}}}\n\n",
            "event: message_stop\n",
            "data: {\"type\":\"message_stop\"}\n\n"
        );
        let (base_url, _, handle) = spawn_mock_server(MockResponse {
            status: "200 OK".to_string(),
            headers: vec![("Content-Type".to_string(), "text/event-stream".to_string())],
            body: sse.to_string(),
        })
        .await;
        let provider = AnthropicProvider::new(SecretString::new("k".into()), Some(base_url));
        let (tx, mut rx) = mpsc::channel(16);
        tokio::time::timeout(
            Duration::from_secs(5),
            provider.stream(
                sample_request("claude-sonnet-4-20250514", false),
                tx,
                CancellationToken::new(),
            ),
        )
        .await
        .expect("anthropic timeout")
        .expect("anthropic ok");
        tokio::time::timeout(Duration::from_secs(5), handle)
            .await
            .expect("server timeout")
            .expect("server join");

        let mut usage = None;
        while let Some(ev) = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("recv timeout")
        {
            if let LlmStreamEvent::Usage(u) = ev {
                usage = Some(u);
            }
        }
        let usage = usage.expect("anthropic usage");
        assert_eq!(usage.input_tokens, Some(120));
        assert_eq!(usage.cached_tokens, Some(20));
        assert_eq!(usage.output_tokens, None);
        assert_eq!(usage.cost_micros, None);
    }

    // 2. OpenAI: missing completion_tokens
    {
        let sse = concat!(
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":80,\"prompt_tokens_details\":{\"cached_tokens\":16}}}\n\n",
            "data: [DONE]\n\n"
        );
        let (base_url, _, handle) = spawn_mock_server(MockResponse {
            status: "200 OK".to_string(),
            headers: vec![("Content-Type".to_string(), "text/event-stream".to_string())],
            body: sse.to_string(),
        })
        .await;
        let provider = OpenAiProvider::new(SecretString::new("k".into()), Some(base_url));
        let (tx, mut rx) = mpsc::channel(16);
        tokio::time::timeout(
            Duration::from_secs(5),
            provider.stream(sample_request("gpt-5", false), tx, CancellationToken::new()),
        )
        .await
        .expect("openai timeout")
        .expect("openai ok");
        tokio::time::timeout(Duration::from_secs(5), handle)
            .await
            .expect("server timeout")
            .expect("server join");

        let mut usage = None;
        while let Some(ev) = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("recv timeout")
        {
            if let LlmStreamEvent::Usage(u) = ev {
                usage = Some(u);
            }
        }
        let usage = usage.expect("openai usage");
        assert_eq!(usage.input_tokens, Some(80));
        assert_eq!(usage.cached_tokens, Some(16));
        assert_eq!(usage.output_tokens, None);
        assert_eq!(usage.cost_micros, None);
    }

    // 3. Gemini: missing candidatesTokenCount (even with thoughtsTokenCount present)
    {
        let sse = "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Done.\"}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":60,\"cachedContentTokenCount\":12,\"thoughtsTokenCount\":7}}\n\n";
        let (base_url, _, handle) = spawn_mock_server(MockResponse {
            status: "200 OK".to_string(),
            headers: vec![("Content-Type".to_string(), "text/event-stream".to_string())],
            body: sse.to_string(),
        })
        .await;
        let provider = GeminiProvider::new(SecretString::new("k".into()), Some(base_url));
        let (tx, mut rx) = mpsc::channel(16);
        tokio::time::timeout(
            Duration::from_secs(5),
            provider.stream(
                sample_request("gemini-2.5-pro", false),
                tx,
                CancellationToken::new(),
            ),
        )
        .await
        .expect("gemini timeout")
        .expect("gemini ok");
        tokio::time::timeout(Duration::from_secs(5), handle)
            .await
            .expect("server timeout")
            .expect("server join");

        let mut usage = None;
        while let Some(ev) = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("recv timeout")
        {
            if let LlmStreamEvent::Usage(u) = ev {
                usage = Some(u);
            }
        }
        let usage = usage.expect("gemini usage");
        assert_eq!(usage.input_tokens, Some(60));
        assert_eq!(usage.cached_tokens, Some(12));
        assert_eq!(usage.output_tokens, None);
        assert_eq!(usage.cost_micros, None);
    }
}

/// A tool step of two calls, their results, and the image of the first one.
fn image_request(model: &str) -> LlmRequest {
    let call = |id: &str, name: &str| ContentBlock::ToolUse {
        gemini: None,
        id: id.to_string(),
        name: name.to_string(),
        input: serde_json::json!({}),
    };
    let result = |id: &str, content: &str| ContentBlock::ToolResult {
        tool_use_id: id.to_string(),
        content: content.to_string(),
        is_error: false,
    };
    let mut request = sample_request(model, false);
    request.messages = vec![
        LlmMessage {
            role: MessageRole::Assistant,
            content: vec![call("t1", "shot"), call("t2", "read")],
        },
        LlmMessage {
            role: MessageRole::User,
            content: vec![
                result("t1", "taken"),
                result("t2", "text"),
                ContentBlock::Image {
                    media_type: "image/jpeg".to_string(),
                    data_base64: "QUJD".to_string(),
                },
            ],
        },
    ];
    request
}

/// The JSON body that `provider` sends for `request`. The server refuses it.
async fn sent_body(
    provider: impl FnOnce(String) -> Box<dyn LlmProvider>,
    request: LlmRequest,
) -> serde_json::Value {
    let (base_url, captured, handle) = spawn_mock_server(MockResponse {
        status: "400 Bad Request".to_string(),
        headers: Vec::new(),
        body: String::new(),
    })
    .await;
    let (tx, _rx) = mpsc::channel(32);
    let sent = tokio::time::timeout(
        Duration::from_secs(30),
        provider(base_url).stream(request, tx, CancellationToken::new()),
    )
    .await
    .expect("provider timeout");
    assert!(sent.is_err(), "the server refuses every request");
    tokio::time::timeout(Duration::from_secs(30), handle)
        .await
        .expect("server timeout")
        .expect("server join");
    let (_, _, body) = captured.lock().expect("lock").take().expect("request");
    serde_json::from_str(&body).expect("json body")
}

#[tokio::test]
async fn anthropic_an_image_follows_the_tool_results() {
    let body = sent_body(
        |url| {
            Box::new(AnthropicProvider::new(
                SecretString::new("k".into()),
                Some(url),
            ))
        },
        image_request("claude-sonnet-4-20250514"),
    )
    .await;
    assert_eq!(
        body["messages"][1],
        serde_json::json!({ "role": "user", "content": [
            { "type": "tool_result", "tool_use_id": "t1", "content": "taken", "is_error": false },
            { "type": "tool_result", "tool_use_id": "t2", "content": "text", "is_error": false },
            { "type": "image", "source":
                { "type": "base64", "media_type": "image/jpeg", "data": "QUJD" } }
        ] })
    );
}

#[tokio::test]
async fn openai_an_image_follows_the_tool_results() {
    let body = sent_body(
        |url| {
            Box::new(OpenAiProvider::new(
                SecretString::new("k".into()),
                Some(url),
            ))
        },
        image_request("gpt-5"),
    )
    .await;
    let messages = body["messages"].as_array().expect("messages");
    assert_eq!(
        serde_json::Value::Array(messages[2..].to_vec()),
        serde_json::json!([
            { "role": "tool", "tool_call_id": "t1", "content": "taken" },
            { "role": "tool", "tool_call_id": "t2", "content": "text" },
            { "role": "user", "content": [
                { "type": "image_url", "image_url": { "url": "data:image/jpeg;base64,QUJD" } }
            ] }
        ])
    );
}

#[tokio::test]
async fn gemini_an_image_follows_the_tool_results() {
    let body = sent_body(
        |url| {
            Box::new(GeminiProvider::new(
                SecretString::new("k".into()),
                Some(url),
            ))
        },
        image_request("gemini-2.5-pro"),
    )
    .await;
    assert_eq!(
        body["contents"][1],
        serde_json::json!({ "role": "user", "parts": [
            { "functionResponse": { "name": "shot", "response": { "result": "taken" } } },
            { "functionResponse": { "name": "read", "response": { "result": "text" } } },
            { "inlineData": { "mimeType": "image/jpeg", "data": "QUJD" } }
        ] })
    );
}

#[test]
fn catalog_prices_are_model_specific() {
    use zeal_llm::estimate_cost_micros as cost;
    for (model, total) in [
        ("claude-opus-4-6", 30_000_000),
        ("claude-haiku-4-5", 6_000_000),
        ("anthropic/claude-sonnet-4-6", 18_000_000),
        ("gpt-5.3-codex", 15_750_000),
        ("gpt-4o", 12_500_000),
        ("gemini-2.5-flash", 2_800_000),
    ] {
        assert_eq!(cost(model, 1_000_000, 0, 1_000_000), Some(total), "{model}");
    }
    assert_eq!(cost("gpt-5.4", 1000, 100, 1000), Some(17_275));
    assert_eq!(
        cost("gemini-3.1-pro-preview", 1000, 100, 1000),
        Some(13_820)
    );
    assert_eq!(cost("gemini-2.5-pro", 200_001, 0, 1000), Some(515_003));
    assert_eq!(cost("gpt-5.4-unknown", 1, 0, 1), None);
}

#[tokio::test]
async fn incomplete_answers_fail_without_done() {
    for (model, body, reason) in [
        (
            "claude",
            "event: message_delta\ndata: {\"delta\":{\"stop_reason\":\"max_tokens\"}}\n\nevent: message_stop\ndata: {}\n\n",
            "max_tokens",
        ),
        (
            "gpt",
            "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"},\"finish_reason\":\"length\"}]}\n\ndata: [DONE]\n\n",
            "length",
        ),
        (
            "gemini",
            "data: {\"candidates\":[{\"finishReason\":\"MAX_TOKENS\"}]}\n\n",
            "MAX_TOKENS",
        ),
        (
            "gemini",
            "data: {\"promptFeedback\":{\"blockReason\":\"SAFETY\"}}\n\n",
            "SAFETY",
        ),
        (
            "gpt",
            "data: {\"choices\":[{\"delta\":{\"refusal\":\"sorry\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
            "refusal",
        ),
    ] {
        let (url, _, server) = spawn_mock_server(MockResponse {
            status: "200 OK".into(),
            headers: vec![],
            body: body.into(),
        })
        .await;
        let key = SecretString::new("k".into());
        let provider: Box<dyn LlmProvider> = match model {
            "claude" => Box::new(AnthropicProvider::new(key, Some(url))),
            "gpt" => Box::new(OpenAiProvider::new(key, Some(url))),
            _ => Box::new(GeminiProvider::new(key, Some(url))),
        };
        let (tx, mut rx) = mpsc::channel(8);
        let err = provider
            .stream(sample_request(model, false), tx, CancellationToken::new())
            .await
            .unwrap_err();
        assert!(err.to_string().contains(reason), "{err}");
        while let Some(event) = rx.recv().await {
            assert!(!matches!(event, LlmStreamEvent::Done));
        }
        server.await.unwrap();
    }
}

#[tokio::test]
async fn retries_overload_then_times_out_after_partial_output() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        for response in [
            "HTTP/1.1 529 Overloaded\r\nRetry-After: 0\r\nContent-Length: 0\r\n\r\n",
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\ndata: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n",
        ] {
            let (mut socket, _) = listener.accept().await.unwrap();
            socket.read_exact(&mut [0; 4]).await.unwrap();
            socket.write_all(response.as_bytes()).await.unwrap();
            if response.contains("529") {
                socket.shutdown().await.unwrap();
            }
            let _ = socket.read_to_end(&mut Vec::new()).await;
        }
    });
    let (tx, mut rx) = mpsc::channel(8);
    let task = tokio::spawn(async move {
        OpenAiProvider::new(SecretString::new("k".into()), Some(url))
            .stream(
                sample_request("gpt-4o", false),
                tx,
                CancellationToken::new(),
            )
            .await
    });
    assert!(matches!(
        rx.recv().await,
        Some(LlmStreamEvent::TextDelta(_))
    ));
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(121)).await;
    assert!(matches!(task.await.unwrap(), Err(LlmError::IdleTimeout)));
    server.await.unwrap();
}

#[tokio::test]
async fn cancellation_interrupts_retry_after() {
    let (url, _, server) = spawn_mock_server(MockResponse {
        status: "503 Service Unavailable".into(),
        headers: vec![("Retry-After".into(), "60".into())],
        body: String::new(),
    })
    .await;
    let cancel = CancellationToken::new();
    let token = cancel.clone();
    let (tx, _rx) = mpsc::channel(8);
    let task = tokio::spawn(async move {
        OpenAiProvider::new(SecretString::new("k".into()), Some(url))
            .stream(sample_request("gpt-4o", false), tx, token)
            .await
    });
    server.await.unwrap();
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(2)).await;
    cancel.cancel();
    let result = tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(result, Err(LlmError::Cancelled)));
}

#[tokio::test]
async fn http_401_fails_without_retry_and_redacts_secret() {
    let (url, _, server) = spawn_mock_server(MockResponse {
        status: "401 Unauthorized".into(),
        headers: vec![("Content-Type".into(), "application/json".into())],
        body: r#"{"error":{"message":"invalid api key sk-ant-api03-expiredkey123456"}}"#.into(),
    })
    .await;
    let (tx, _rx) = mpsc::channel(8);
    let err = AnthropicProvider::new(SecretString::new("k".into()), Some(url))
        .stream(
            sample_request("claude-sonnet-4-6", false),
            tx,
            CancellationToken::new(),
        )
        .await
        .expect_err("expected HTTP 401 error");
    server.await.unwrap();
    match err {
        LlmError::ApiStatus { status, body } => {
            assert_eq!(status, 401);
            assert!(body.contains("[REDACTED]"), "expected redaction: {body}");
            assert!(
                !body.contains("expiredkey123456"),
                "secret leaked in error body: {body}"
            );
        }
        other => panic!("expected ApiStatus(401), got {other:?}"),
    }
}

fn json_response(status: &str, headers: &[(&str, &str)], body: String) -> MockResponse {
    MockResponse {
        status: status.to_string(),
        headers: headers
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect(),
        body,
    }
}

#[tokio::test]
async fn model_lists_parse_each_providers_metadata() {
    const KEY: &str = "fake-model-list-key";
    let secret = SecretString::new(KEY.to_string());
    // A mock is a custom endpoint, so `parse_models` has the name filter test.
    for (provider, fixture, request_line, auth_header, auth_value, expected) in [
        (
            LlmProviderKind::Anthropic,
            include_str!("fixtures/models_anthropic.json"),
            "GET /v1/models?limit=1000 HTTP/1.1",
            "x-api-key",
            KEY.to_string(),
            vec![
                ("claude-opus-9", Some(1_000_000), "low medium high max"),
                ("claude-haiku-4-5-20251001", Some(200_000), ""),
            ],
        ),
        (
            LlmProviderKind::OpenAi,
            include_str!("fixtures/models_openai.json"),
            "GET /v1/models HTTP/1.1",
            "authorization",
            format!("Bearer {KEY}"),
            // Newest first.
            vec![
                ("text-embedding-3-small", None, ""),
                ("gpt-4o-audio-preview", None, ""),
                ("gpt-9", None, ""),
                ("gpt-4o", None, ""),
            ],
        ),
        (
            LlmProviderKind::Gemini,
            include_str!("fixtures/models_gemini.json"),
            "GET /v1beta/models?pageSize=1000 HTTP/1.1",
            "x-goog-api-key",
            KEY.to_string(),
            vec![
                ("gemini-9-pro", Some(2_000_000), ""),
                ("gemini-9-flash-tts", None, ""),
            ],
        ),
    ] {
        let response = json_response("200 OK", &[], fixture.to_string());
        let (url, captured, _server) = spawn_mock_server(response).await;
        let models = zeal_llm::list_models(provider, &secret, Some(&url))
            .await
            .expect("list");
        let listed: Vec<_> = models
            .iter()
            .map(|m| {
                (
                    m.id.as_str(),
                    m.context_window_tokens,
                    m.reasoning_efforts.join(" "),
                )
            })
            .collect();
        let expected: Vec<_> = expected
            .into_iter()
            .map(|(id, context, efforts)| (id, context, efforts.to_string()))
            .collect();
        assert_eq!(listed, expected, "{provider:?}");
        let (line, headers, _) = captured.lock().unwrap().clone().expect("request");
        assert_eq!(line, request_line);
        assert_eq!(headers.get(auth_header), Some(&auth_value), "{provider:?}");
    }
}

#[tokio::test]
async fn model_list_failures_never_carry_the_key_or_follow_redirects() {
    const KEY: &str = "fake-model-list-key";
    let secret = SecretString::new(KEY.to_string());
    let (other, other_captured, _other) =
        spawn_mock_server(json_response("200 OK", &[], r#"{"data":[]}"#.to_string())).await;
    let echo = format!("key {KEY} rejected");
    let location = format!("{other}/v1/models");
    let oversized = format!(r#"{{"data":[],"pad":"{}"}}"#, "x".repeat(4 * 1024 * 1024));
    let cases = [
        (json_response("401 Unauthorized", &[], echo.clone()), 401),
        (json_response("404 Not Found", &[], echo.clone()), 404),
        (
            json_response(
                "429 Too Many Requests",
                &[("retry-after", "7")],
                echo.clone(),
            ),
            429,
        ),
        (json_response("200 OK", &[], echo.clone()), 0),
        (json_response("200 OK", &[], oversized), 0),
        (
            json_response("302 Found", &[("location", location.as_str())], echo),
            302,
        ),
    ];
    for (response, expected) in cases {
        let (url, _, _server) = spawn_mock_server(response).await;
        let err = zeal_llm::list_models(LlmProviderKind::Anthropic, &secret, Some(&url))
            .await
            .expect_err("failure");
        assert!(!format!("{err} {err:?}").contains(KEY), "{err:?}");
        match (&err, expected) {
            (
                LlmError::RateLimited {
                    retry_after_secs, ..
                },
                429,
            ) => assert_eq!(*retry_after_secs, Some(7)),
            (LlmError::ApiStatus { status, .. }, _) => assert_eq!(*status, expected),
            // The oversized mock can be cut off while it is still writing.
            (LlmError::StreamParse(_) | LlmError::Http(_), 0) => {}
            _ => panic!("unexpected error for {expected}: {err:?}"),
        }
    }
    assert!(other_captured.lock().unwrap().is_none());
}

#[tokio::test]
async fn streaming_does_not_follow_redirects_with_api_keys() {
    let ok = |headers| MockResponse {
        status: "200 OK".to_string(),
        headers,
        body: String::new(),
    };
    for kind in [
        LlmProviderKind::Anthropic,
        LlmProviderKind::OpenAi,
        LlmProviderKind::Gemini,
    ] {
        let (target_url, leaked, target) = spawn_mock_server(ok(Vec::new())).await;
        let (base_url, _, _) = spawn_mock_server(MockResponse {
            status: "307 Temporary Redirect".to_string(),
            ..ok(vec![("Location".to_string(), target_url)])
        })
        .await;

        let key = SecretString::new("test-key".into());
        let base = Some(base_url);
        let provider: Box<dyn LlmProvider> = match kind {
            LlmProviderKind::Anthropic => Box::new(AnthropicProvider::new(key, base)),
            LlmProviderKind::OpenAi => Box::new(OpenAiProvider::new(key, base)),
            LlmProviderKind::Gemini => Box::new(GeminiProvider::new(key, base)),
        };
        let (tx, _rx) = mpsc::channel(32);
        let result = provider
            .stream(
                sample_request("test-model", false),
                tx,
                CancellationToken::new(),
            )
            .await;

        assert!(
            leaked.lock().expect("lock").is_none(),
            "{kind:?} followed the redirect"
        );
        assert!(
            matches!(result, Err(LlmError::ApiStatus { status: 307, .. })),
            "{kind:?}: {result:?}"
        );
        target.abort();
    }
}
