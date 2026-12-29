//! Redacts the answer and thinking text of a turn before it is stored or shown.

use std::collections::VecDeque;
use std::mem;

use tokio::sync::mpsc;
use zeal_agents::BackendEvent;
use zeal_protocol::StreamRedactor;

/// Answers can hold long words that are no secrets, such as addresses and encoded data.
const MAX_WORD_BYTES: usize = 64 * 1024;

/// The events of a backend, with secrets removed from their text also when a secret is split
/// over several events. The last word is held back until the next event shows that it is complete.
pub(crate) struct RedactedEvents {
    rx: mpsc::Receiver<BackendEvent>,
    redactor: StreamRedactor,
    /// Whether the held text is thinking and not the answer.
    thinking: bool,
    ready: VecDeque<BackendEvent>,
}

impl RedactedEvents {
    pub(crate) fn new(rx: mpsc::Receiver<BackendEvent>) -> Self {
        Self {
            rx,
            redactor: StreamRedactor::with_max_held(MAX_WORD_BYTES),
            thinking: false,
            ready: VecDeque::new(),
        }
    }

    pub(crate) async fn recv(&mut self) -> Option<BackendEvent> {
        loop {
            if let Some(event) = self.ready.pop_front() {
                return Some(event);
            }
            match self.rx.recv().await {
                Some(BackendEvent::TokenDelta(text)) => self.push_text(&text, false),
                Some(BackendEvent::ThinkingDelta(text)) => self.push_text(&text, true),
                // These can arrive in the middle of a text, so they do not end it.
                Some(
                    event @ (BackendEvent::ExternalSessionId(_)
                    | BackendEvent::UsageUpdated { .. }
                    | BackendEvent::ModelReported(_)
                    | BackendEvent::RateLimitHit { .. }
                    | BackendEvent::ToolCallOutput { .. }
                    | BackendEvent::ToolCallCompleted { .. }),
                ) => return Some(event),
                Some(event) => {
                    self.flush();
                    self.ready.push_back(event);
                }
                None => {
                    self.flush();
                    return self.ready.pop_front();
                }
            }
        }
    }

    fn push_text(&mut self, text: &str, thinking: bool) {
        if thinking != self.thinking {
            self.flush();
            self.thinking = thinking;
        }
        let safe = self.redactor.push(text.as_bytes());
        self.queue_text(safe);
    }

    fn flush(&mut self) {
        let next = StreamRedactor::with_max_held(MAX_WORD_BYTES);
        let rest = mem::replace(&mut self.redactor, next).finish();
        self.queue_text(rest);
    }

    fn queue_text(&mut self, text: String) {
        if text.is_empty() {
            return;
        }
        self.ready.push_back(if self.thinking {
            BackendEvent::ThinkingDelta(text)
        } else {
            BackendEvent::TokenDelta(text)
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn split_keys_are_redacted_and_text_keeps_its_place() {
        let (tx, rx) = mpsc::channel(16);
        for event in [
            BackendEvent::ThinkingDelta("saw sk-ant-api03-".into()),
            BackendEvent::ThinkingDelta("thinkingkey0001".into()),
            BackendEvent::TokenDelta("It is sk-ant-".into()),
            BackendEvent::ExternalSessionId("id".into()),
            BackendEvent::TokenDelta("api03-answerkey0002 in".into()),
            BackendEvent::TokenDelta(" .env -----BEGIN PRIVATE KEY-----\nkeybody1\n".into()),
            BackendEvent::ToolCallOutput {
                call_id: "c".into(),
                chunk: String::new(),
                is_error: false,
            },
            BackendEvent::TokenDelta("keybody2\n-----END PRIVATE KEY----- ok".into()),
            BackendEvent::ToolCallStarted {
                call_id: "d".into(),
                tool_name: "Read".into(),
                input_summary: String::new(),
                target: None,
                detail: None,
            },
            BackendEvent::TokenDelta("done".into()),
        ] {
            tx.send(event).await.expect("send");
        }
        drop(tx);

        let mut events = RedactedEvents::new(rx);
        let mut seen = String::new();
        let mut last = "";
        while let Some(event) = events.recv().await {
            let (kind, text) = match event {
                BackendEvent::ThinkingDelta(text) => ("thinking", text),
                BackendEvent::TokenDelta(text) => ("answer", text),
                BackendEvent::ToolCallStarted { .. } => ("tool", String::new()),
                _ => continue,
            };
            if kind != last {
                seen.push_str(&format!("<{kind}>"));
                last = kind;
            }
            seen.push_str(&text);
        }
        assert_eq!(
            seen,
            "<thinking>saw [REDACTED]<answer>It is [REDACTED] in .env [REDACTED] ok<tool><answer>done"
        );
    }
}
