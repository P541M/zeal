//! Direct SSE LLM providers (Anthropic, OpenAI, Google Gemini) and OS Keychain
//! secret storage for Zeal's native Rust agent.

pub mod anthropic;
pub mod gemini;
pub mod openai;
pub mod secrets;

pub use anthropic::AnthropicProvider;
pub use gemini::GeminiProvider;
pub use openai::OpenAiProvider;
pub use secrets::{
    InMemorySecretStore, KeyringSecretStore, SecretStore, SecretString, provider_env_var,
};

use eventsource_stream::{Event as SseEvent, EventStreamError};
use futures_util::{Stream, StreamExt};
use reqwest::{Client, Response, StatusCode};
use std::fmt::Display;
use std::future::Future;
use std::pin::Pin;
use std::time::{SystemTime, UNIX_EPOCH};
use thiserror::Error;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use zeal_protocol::LlmProviderKind;

/// Errors returned by `zeal-llm` providers and secret stores.
#[derive(Debug, Error)]
pub enum LlmError {
    /// No API key was found for the requested provider.
    #[error("missing API key for provider '{0:?}' (set env var or run `zeal auth set-key`)")]
    MissingApiKey(LlmProviderKind),

    /// OS Keychain or secret store error.
    #[error("secret store error: {0}")]
    Keyring(String),

    /// HTTP transport error.
    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),

    /// Non-2xx, non-429 HTTP error status returned by the provider API.
    #[error("provider API error (HTTP {status}): {body}")]
    ApiStatus { status: u16, body: String },

    /// HTTP 429 rate-limit response from the provider API.
    #[error("provider rate limited (retry_after={retry_after_secs:?}s): {message}")]
    RateLimited {
        retry_after_secs: Option<u64>,
        message: String,
    },

    /// Malformed or truncated SSE stream payload.
    #[error("SSE stream parse error: {0}")]
    StreamParse(String),

    /// Caller cancelled the streaming request.
    #[error("LLM request cancelled")]
    Cancelled,
}

/// Role of a message inside an [`LlmRequest`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageRole {
    User,
    Assistant,
}

/// Structured content block inside an [`LlmMessage`].
#[derive(Debug, Clone, PartialEq)]
pub enum ContentBlock {
    Text {
        text: String,
    },
    Thinking {
        text: String,
        signature: Option<String>,
    },
    ToolUse {
        id: String,
        name: String,
        input: serde_json::Value,
    },
    ToolResult {
        tool_use_id: String,
        content: String,
        is_error: bool,
    },
}

/// Single conversation message sent to an [`LlmProvider`].
#[derive(Debug, Clone, PartialEq)]
pub struct LlmMessage {
    pub role: MessageRole,
    pub content: Vec<ContentBlock>,
}

/// Tool schema exposed to an [`LlmProvider`].
#[derive(Debug, Clone, PartialEq)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub input_schema: serde_json::Value,
}

/// Normalized streaming generation request passed to [`LlmProvider::stream`].
#[derive(Debug, Clone)]
pub struct LlmRequest {
    pub model: String,
    pub system: Option<String>,
    pub messages: Vec<LlmMessage>,
    pub tools: Vec<ToolDefinition>,
    pub max_tokens: u32,
    pub reasoning_effort: Option<String>,
    pub prompt_caching: bool,
}

/// Normalized token and cost usage emitted by an [`LlmProvider`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TokenUsage {
    pub input_tokens: Option<u64>,
    pub cached_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cost_micros: Option<u64>,
}

/// Normalized streaming event emitted by [`LlmProvider::stream`].
#[derive(Debug, Clone, PartialEq)]
pub enum LlmStreamEvent {
    ThinkingDelta(String),
    ThinkingSignature(String),
    TextDelta(String),
    ToolUseComplete {
        id: String,
        name: String,
        input: serde_json::Value,
    },
    Usage(TokenUsage),
    RateLimited {
        reset_at_unix: Option<i64>,
        message: String,
    },
    Done,
}

/// Trait implemented by direct LLM API streaming providers.
pub trait LlmProvider: Send + Sync {
    /// Returns the provider kind handled by this implementation.
    fn kind(&self) -> LlmProviderKind;

    /// Streams one completion turn into `tx`, aborting promptly when `cancel` fires.
    fn stream<'a>(
        &'a self,
        req: LlmRequest,
        tx: mpsc::Sender<LlmStreamEvent>,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<(), LlmError>> + Send + 'a>>;
}

/// Infers the [`LlmProviderKind`] from a bare model identifier.
#[must_use]
pub fn infer_provider_from_model(model: &str) -> LlmProviderKind {
    let lower = model.trim().to_ascii_lowercase();
    if lower.starts_with("gemini") {
        LlmProviderKind::Gemini
    } else if lower.starts_with("gpt")
        || lower.starts_with("o1")
        || lower.starts_with("o3")
        || lower.starts_with("o4")
        || lower.starts_with("codex")
    {
        LlmProviderKind::OpenAi
    } else {
        LlmProviderKind::Anthropic
    }
}

/// Splits an optional `"provider/model"` specifier into its [`LlmProviderKind`]
/// and bare model name. Falls back to [`infer_provider_from_model`] if no known
/// prefix is present.
#[must_use]
pub fn parse_provider_and_model(spec: &str) -> (LlmProviderKind, String) {
    let trimmed = spec.trim();
    if let Some((prefix, rest)) = trimmed.split_once('/')
        && !rest.is_empty()
    {
        match prefix.to_ascii_lowercase().as_str() {
            "anthropic" => return (LlmProviderKind::Anthropic, rest.to_string()),
            "openai" => return (LlmProviderKind::OpenAi, rest.to_string()),
            "gemini" => return (LlmProviderKind::Gemini, rest.to_string()),
            _ => {}
        }
    }
    (infer_provider_from_model(trimmed), trimmed.to_string())
}

/// Estimates cost in micro-dollars (1e-6 USD) for known models, returning `None`
/// for unrecognized models rather than guessing.
#[must_use]
pub fn estimate_cost_micros(
    model: &str,
    input_tokens: u64,
    cached_tokens: u64,
    output_tokens: u64,
) -> Option<u64> {
    let lower = model.to_ascii_lowercase();
    // (input $/MTok, cached $/MTok, output $/MTok)
    let (in_rate, cache_rate, out_rate): (f64, f64, f64) = if lower.contains("claude-opus") {
        (15.0, 1.5, 75.0)
    } else if lower.contains("claude-sonnet") {
        (3.0, 0.3, 15.0)
    } else if lower.contains("claude-haiku") {
        (0.8, 0.08, 4.0)
    } else if lower.contains("gpt-5") {
        (2.5, 0.25, 10.0)
    } else if lower.contains("gpt-4o-mini") {
        (0.15, 0.075, 0.6)
    } else if lower.contains("gpt-4o") {
        (2.5, 1.25, 10.0)
    } else if lower.contains("gemini-2.5-pro") {
        (1.25, 0.3125, 10.0)
    } else if lower.contains("gemini-2.5-flash") {
        (0.15, 0.0375, 0.6)
    } else {
        return None;
    };

    let uncached = input_tokens.saturating_sub(cached_tokens) as f64;
    let usd = (uncached * in_rate
        + (cached_tokens as f64) * cache_rate
        + (output_tokens as f64) * out_rate)
        / 1_000_000.0;
    let micros = (usd * 1_000_000.0).round();
    if micros.is_finite() && micros >= 0.0 {
        Some(micros as u64)
    } else {
        None
    }
}

pub(crate) fn build_http_client(base_url: &str) -> Client {
    let lower = base_url.trim().to_ascii_lowercase();
    let is_loopback = lower.starts_with("http://127.0.0.1")
        || lower.starts_with("https://127.0.0.1")
        || lower.starts_with("http://localhost")
        || lower.starts_with("https://localhost")
        || lower.starts_with("http://[::1]")
        || lower.starts_with("https://[::1]");
    if is_loopback {
        Client::builder()
            .no_proxy()
            .build()
            .unwrap_or_else(|_| Client::new())
    } else {
        Client::new()
    }
}

pub(crate) async fn handle_error_response(
    resp: Response,
    tx: &mpsc::Sender<LlmStreamEvent>,
) -> LlmError {
    let status = resp.status();
    let retry_after_secs = resp
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok());
    let body = resp.text().await.unwrap_or_default();

    if status == StatusCode::TOO_MANY_REQUESTS {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
            .unwrap_or(0);
        let reset_at_unix = retry_after_secs
            .and_then(|secs| i64::try_from(secs).ok())
            .map(|secs| now.saturating_add(secs));
        let message = if body.trim().is_empty() {
            "rate limit exceeded (HTTP 429)".to_string()
        } else {
            body.trim().to_string()
        };
        let _ = tx
            .send(LlmStreamEvent::RateLimited {
                reset_at_unix,
                message: message.clone(),
            })
            .await;
        return LlmError::RateLimited {
            retry_after_secs,
            message,
        };
    }

    LlmError::ApiStatus {
        status: status.as_u16(),
        body,
    }
}

pub(crate) async fn next_sse_event<S, E>(
    stream: &mut S,
    cancel: &CancellationToken,
) -> Result<Option<SseEvent>, LlmError>
where
    S: Stream<Item = Result<SseEvent, EventStreamError<E>>> + Unpin,
    E: Display,
{
    let item = tokio::select! {
        () = cancel.cancelled() => return Err(LlmError::Cancelled),
        next = stream.next() => next,
    };
    match item {
        Some(Ok(ev)) => Ok(Some(ev)),
        Some(Err(err)) => Err(LlmError::StreamParse(err.to_string())),
        None => Ok(None),
    }
}
