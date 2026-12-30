//! Tests for side chat requests, answers, and promotion.

use serde_json::json;
use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::{Notify, mpsc};
use tokio_util::sync::CancellationToken;
use zeal_agents::{AgentBackend, AgentError, SideQuestion, SideUsage};
use zeal_core::context::{self, FRAME_RULES};
use zeal_core::side_chat::{promotable, promoted_blocks, side_request};
use zeal_core::{EventStore, LlmConfig, NativeAgentBackend};
use zeal_llm::{
    ContentBlock, LlmError, LlmProvider, LlmRequest, LlmStreamEvent, MessageRole, TokenUsage,
};
use zeal_protocol::{EventEnvelope, LlmProviderKind, ServerEvent};

const SID: &str = "sess-side-1";

fn env(seq: u64, event: ServerEvent) -> EventEnvelope {
    EventEnvelope {
        session_id: SID.to_string(),
        seq,
        event,
    }
}

fn side_q(question_seq: u64, question: &str, attachments: Vec<String>) -> SideQuestion {
    SideQuestion {
        session_id: SID.to_string(),
        question_seq,
        model: Some("anthropic/claude-sonnet-4-5".to_string()),
        reasoning_effort: None,
        question: question.to_string(),
        attachments,
    }
}

fn user_text_blocks(req: &LlmRequest) -> Vec<String> {
    assert_eq!(req.messages.len(), 1);
    assert_eq!(req.messages[0].role, MessageRole::User);
    req.messages[0]
        .content
        .iter()
        .map(|b| match b {
            ContentBlock::Text { text } => text.clone(),
            other => panic!("unexpected content block: {other:?}"),
        })
        .collect()
}

enum StepBehavior {
    Events(Vec<LlmStreamEvent>),
    ErrorWithUsage { usage: TokenUsage, body: String },
    WaitForCancel(Arc<Notify>),
}

struct ScriptedProvider {
    steps: Mutex<VecDeque<StepBehavior>>,
}

impl ScriptedProvider {
    fn new(steps: Vec<StepBehavior>) -> Arc<Self> {
        Arc::new(Self {
            steps: Mutex::new(steps.into_iter().collect()),
        })
    }
}

impl LlmProvider for ScriptedProvider {
    fn kind(&self) -> LlmProviderKind {
        LlmProviderKind::Anthropic
    }

    fn stream<'a>(
        &'a self,
        _req: LlmRequest,
        tx: mpsc::Sender<LlmStreamEvent>,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<(), LlmError>> + Send + 'a>> {
        Box::pin(async move {
            let step = self
                .steps
                .lock()
                .expect("steps")
                .pop_front()
                .unwrap_or_else(|| StepBehavior::Events(vec![LlmStreamEvent::Done]));
            match step {
                StepBehavior::Events(events) => {
                    for ev in events {
                        if cancel.is_cancelled() {
                            return Err(LlmError::Cancelled);
                        }
                        let _ = tx.send(ev).await;
                    }
                    Ok(())
                }
                StepBehavior::ErrorWithUsage { usage, body } => {
                    let _ = tx.send(LlmStreamEvent::Usage(usage)).await;
                    Err(LlmError::ApiStatus { status: 500, body })
                }
                StepBehavior::WaitForCancel(started) => {
                    started.notify_one();
                    cancel.cancelled().await;
                    Err(LlmError::Cancelled)
                }
            }
        })
    }
}

struct TestHarness {
    _tmp: TempDir,
    session_id: String,
    seqs: Vec<u64>,
    backend: NativeAgentBackend,
}

fn setup_backend(steps: Vec<StepBehavior>, seed_events: &[ServerEvent]) -> TestHarness {
    let tmp = TempDir::new().expect("tempdir");
    let db_path = tmp.path().join("zeal.db");
    let store = Arc::new(EventStore::open(&db_path).expect("open store"));
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).expect("create ws");
    let session = store
        .create_session(&ws.to_string_lossy(), Some("side"))
        .expect("create session");
    let mut seqs = Vec::with_capacity(seed_events.len());
    for ev in seed_events {
        let env = store
            .append_event(&session.id, None, ev)
            .expect("append event");
        seqs.push(env.seq);
    }
    let provider = ScriptedProvider::new(steps);
    let backend = NativeAgentBackend::with_provider_override(
        store,
        LlmConfig::default(),
        tmp.path().join("config"),
        provider,
    );
    TestHarness {
        _tmp: tmp,
        session_id: session.id,
        seqs,
        backend,
    }
}

#[test]
fn request_has_the_conversation_as_data_and_no_tools() {
    let events = vec![
        env(
            1,
            ServerEvent::UserMessage {
                content: "Refactor the parser".to_string(),
            },
        ),
        env(
            2,
            ServerEvent::TokenDelta {
                text: "I updated src/parser.rs.".to_string(),
            },
        ),
        env(3, ServerEvent::TurnCompleted),
        env(
            4,
            ServerEvent::SideChatQuestion {
                content: "What crate parses TOML here?".to_string(),
                fresh: false,
                thread_id: None,
                quote: None,
                target: None,
            },
        ),
        env(
            5,
            ServerEvent::SideChatAnswer {
                question_seq: 4,
                content: "The workspace uses the `toml` crate.".to_string(),
                error: None,
            },
        ),
        env(
            6,
            ServerEvent::SideChatQuestion {
                content: "Does it support serde?".to_string(),
                fresh: false,
                thread_id: None,
                quote: None,
                target: None,
            },
        ),
    ];

    let attachment = context::frame(
        "mention",
        context::Trust::Data,
        "Path: Cargo.toml\ntoml = \"0.8\"",
    );
    let q = side_q(6, "Does it support serde?", vec![attachment.clone()]);
    let req = side_request(&events, &q, "claude-sonnet-4-5").expect("live request");

    assert_eq!(req.model, "claude-sonnet-4-5");
    assert!(req.tools.is_empty());
    assert_eq!(req.max_tokens, 2_048);
    assert_eq!(req.reasoning_effort, None);
    assert!(!req.prompt_caching);

    let mut q_high = q.clone();
    q_high.reasoning_effort = Some("high".to_string());
    let req_high = side_request(&events, &q_high, "claude-sonnet-4-5").expect("live request");
    assert_eq!(req_high.reasoning_effort.as_deref(), Some("high"));
    assert_eq!(req_high.max_tokens, 8_192);

    let mut q_off = q;
    q_off.reasoning_effort = Some("off".to_string());
    let req_off = side_request(&events, &q_off, "claude-sonnet-4-5").expect("live request");
    assert_eq!(req_off.reasoning_effort.as_deref(), Some("off"));
    assert_eq!(req_off.max_tokens, 2_048);

    let system = req.system.as_deref().expect("system prompt");
    assert!(system.contains(FRAME_RULES));

    let blocks = user_text_blocks(&req);
    assert_eq!(blocks.len(), 4);
    assert!(blocks[0].starts_with("<zeal-context kind=\"main-conversation\" trust=\"data\">"));
    assert!(blocks[0].contains("User: Refactor the parser"));
    assert!(blocks[0].contains("Agent: I updated src/parser.rs."));
    assert!(blocks[1].starts_with("<zeal-context kind=\"side-chat\" trust=\"data\">"));
    assert!(blocks[1].contains("What crate parses TOML here?"));
    assert!(blocks[1].contains("The workspace uses the `toml` crate."));
    assert_eq!(blocks[2], attachment);
    assert_eq!(blocks[3], "Does it support serde?");
}

#[test]
fn long_conversation_keeps_its_end() {
    let head_marker = "HEAD_MARKER_SHOULD_BE_DROPPED";
    let tail_marker = "TAIL_MARKER_MUST_SURVIVE";
    let filler = "x".repeat(30_000);
    let events = vec![
        env(
            1,
            ServerEvent::UserMessage {
                content: format!("{head_marker} {filler}"),
            },
        ),
        env(
            2,
            ServerEvent::TokenDelta {
                text: format!("middle {tail_marker}"),
            },
        ),
        env(3, ServerEvent::TurnCompleted),
        env(
            4,
            ServerEvent::SideChatQuestion {
                content: "Where are we?".to_string(),
                fresh: false,
                thread_id: None,
                quote: None,
                target: None,
            },
        ),
    ];

    let q = side_q(4, "Where are we?", Vec::new());
    let req = side_request(&events, &q, "claude-sonnet-4-5").expect("live request");
    let blocks = user_text_blocks(&req);
    let conv_block = &blocks[0];
    assert!(conv_block.starts_with("<zeal-context kind=\"main-conversation\" trust=\"data\">"));
    assert!(!conv_block.contains(head_marker));
    assert!(conv_block.contains(tail_marker));
    // Inner body must be at most 24,000 characters.
    let inner = conv_block
        .strip_prefix("<zeal-context kind=\"main-conversation\" trust=\"data\">\n")
        .and_then(|s| s.strip_suffix("\n</zeal-context>"))
        .expect("framed main-conversation");
    assert!(inner.chars().count() <= 24_000);
}

#[test]
fn fresh_forgets_earlier_questions() {
    let events = vec![
        env(
            1,
            ServerEvent::SideChatQuestion {
                content: "Old question 1".to_string(),
                fresh: false,
                thread_id: None,
                quote: None,
                target: None,
            },
        ),
        env(
            2,
            ServerEvent::SideChatAnswer {
                question_seq: 1,
                content: "Old answer 1".to_string(),
                error: None,
            },
        ),
        env(
            3,
            ServerEvent::SideChatQuestion {
                content: "Fresh start question".to_string(),
                fresh: true,
                thread_id: None,
                quote: None,
                target: None,
            },
        ),
        env(
            4,
            ServerEvent::SideChatAnswer {
                question_seq: 3,
                content: "Fresh start answer".to_string(),
                error: None,
            },
        ),
        env(
            5,
            ServerEvent::SideChatQuestion {
                content: "Follow-up after fresh".to_string(),
                fresh: false,
                thread_id: None,
                quote: None,
                target: None,
            },
        ),
    ];

    // Asking with `fresh: true` at seq 3 forgets seq 1-2.
    let q_fresh = side_q(3, "Fresh start question", Vec::new());
    let req_fresh = side_request(&events, &q_fresh, "claude-sonnet-4-5").expect("live request");
    let fresh_blocks = user_text_blocks(&req_fresh);
    assert!(
        !fresh_blocks
            .iter()
            .any(|b| b.contains("Old question 1") || b.contains("Old answer 1"))
    );
    assert!(
        !fresh_blocks
            .iter()
            .any(|b| b.contains("kind=\"side-chat\""))
    );

    // Asking a follow-up at seq 5 sees seq 3-4, but still not seq 1-2.
    let q_followup = side_q(5, "Follow-up after fresh", Vec::new());
    let req_followup =
        side_request(&events, &q_followup, "claude-sonnet-4-5").expect("live request");
    let followup_blocks = user_text_blocks(&req_followup);
    let side_block = followup_blocks
        .iter()
        .find(|b| b.starts_with("<zeal-context kind=\"side-chat\" trust=\"data\">"))
        .expect("side-chat block present");
    assert!(side_block.contains("Fresh start question"));
    assert!(side_block.contains("Fresh start answer"));
    assert!(!side_block.contains("Old question 1"));
    assert!(!side_block.contains("Old answer 1"));
}

#[test]
fn earlier_side_exchanges_bounded_to_10_and_12000_chars() {
    let mut events = Vec::new();
    let mut seq = 1u64;
    for i in 1..=12u64 {
        let q_seq = seq;
        events.push(env(
            q_seq,
            ServerEvent::SideChatQuestion {
                content: format!("Q#{i}"),
                fresh: false,
                thread_id: None,
                quote: None,
                target: None,
            },
        ));
        seq += 1;
        events.push(env(
            seq,
            ServerEvent::SideChatAnswer {
                question_seq: q_seq,
                content: format!("A#{i}"),
                error: None,
            },
        ));
        seq += 1;
    }
    let current_seq = seq;
    events.push(env(
        current_seq,
        ServerEvent::SideChatQuestion {
            content: "Latest".to_string(),
            fresh: false,
            thread_id: None,
            quote: None,
            target: None,
        },
    ));

    let q = side_q(current_seq, "Latest", Vec::new());
    let req = side_request(&events, &q, "claude-sonnet-4-5").expect("live request");
    let blocks = user_text_blocks(&req);
    let side_block = blocks
        .iter()
        .find(|b| b.starts_with("<zeal-context kind=\"side-chat\" trust=\"data\">"))
        .expect("side-chat block");
    // Only the last 10 (3..=12) should be included.
    assert!(!side_block.contains("Q#1\n"));
    assert!(!side_block.contains("Q#2\n"));
    assert!(side_block.contains("Q#3"));
    assert!(side_block.contains("Q#12"));

    // Also test the 12,000-char bound.
    let mut big_events = Vec::new();
    let mut bseq = 1u64;
    for i in 1..=5u64 {
        let q_seq = bseq;
        big_events.push(env(
            q_seq,
            ServerEvent::SideChatQuestion {
                content: format!("BigQ#{i}"),
                fresh: false,
                thread_id: None,
                quote: None,
                target: None,
            },
        ));
        bseq += 1;
        big_events.push(env(
            bseq,
            ServerEvent::SideChatAnswer {
                question_seq: q_seq,
                content: format!("BigA#{i} {}", "z".repeat(4_000)),
                error: None,
            },
        ));
        bseq += 1;
    }
    big_events.push(env(
        bseq,
        ServerEvent::SideChatQuestion {
            content: "Final".to_string(),
            fresh: false,
            thread_id: None,
            quote: None,
            target: None,
        },
    ));
    let bq = side_q(bseq, "Final", Vec::new());
    let breq = side_request(&big_events, &bq, "claude-sonnet-4-5").expect("live request");
    let bblocks = user_text_blocks(&breq);
    let bside = bblocks
        .iter()
        .find(|b| b.starts_with("<zeal-context kind=\"side-chat\" trust=\"data\">"))
        .expect("side-chat block");
    let inner = bside
        .strip_prefix("<zeal-context kind=\"side-chat\" trust=\"data\">\n")
        .and_then(|s| s.strip_suffix("\n</zeal-context>"))
        .expect("framed side-chat");
    assert!(inner.chars().count() <= 12_000);
    assert!(inner.contains("BigQ#5"));
    assert!(!inner.contains("BigQ#1"));
}

#[test]
fn side_events_never_reach_the_main_context() {
    let base_events = vec![
        env(
            1,
            ServerEvent::UserMessage {
                content: "First turn".to_string(),
            },
        ),
        env(
            2,
            ServerEvent::TokenDelta {
                text: "First reply".to_string(),
            },
        ),
        env(3, ServerEvent::TurnCompleted),
        env(
            10,
            ServerEvent::UserMessage {
                content: "Second turn".to_string(),
            },
        ),
        env(
            11,
            ServerEvent::TokenDelta {
                text: "Second reply".to_string(),
            },
        ),
        env(12, ServerEvent::TurnCompleted),
        env(
            20,
            ServerEvent::UserMessage {
                content: "Third turn".to_string(),
            },
        ),
    ];

    let mut with_side = base_events.clone();
    with_side.push(env(
        4,
        ServerEvent::SideChatQuestion {
            content: "Secret side question".to_string(),
            fresh: false,
            thread_id: None,
            quote: None,
            target: None,
        },
    ));
    with_side.push(env(
        5,
        ServerEvent::SideChatAnswer {
            question_seq: 4,
            content: "Secret side answer".to_string(),
            error: None,
        },
    ));
    with_side.push(env(6, ServerEvent::SideChatPromoted { question_seq: 4 }));
    with_side.sort_by_key(|e| e.seq);

    let conv_base = context::build_conversation(&base_events, 20, "Third turn");
    let conv_side = context::build_conversation(&with_side, 20, "Third turn");
    assert_eq!(conv_base, conv_side);

    let plan_base =
        context::plan_compaction(&base_events, 20, 1, 10_000, 10_000).expect("compaction plan");
    let plan_side =
        context::plan_compaction(&with_side, 20, 1, 10_000, 10_000).expect("compaction plan");
    assert_eq!(plan_base.transcript, plan_side.transcript);
    assert!(!plan_side.transcript.contains("Secret side"));

    let ws = TempDir::new().expect("tempdir");
    assert_eq!(
        context::history_is_tainted(&base_events, ws.path()),
        context::history_is_tainted(&with_side, ws.path())
    );
    assert!(!context::history_is_tainted(&with_side, ws.path()));
}

#[test]
fn promoted_answer_belongs_to_the_next_message_only() {
    // Turn 1 at seq 1, queued msg 2 at seq 2, side Q/A/Promote at 3/4/5,
    // Turn 3 at seq 7, Turn 4 at seq 10.
    let events = vec![
        env(
            1,
            ServerEvent::UserMessage {
                content: "First".to_string(),
            },
        ),
        env(
            2,
            ServerEvent::UserMessage {
                content: "Queued earlier".to_string(),
            },
        ),
        env(
            3,
            ServerEvent::SideChatQuestion {
                content: "How does X work?".to_string(),
                fresh: false,
                thread_id: None,
                quote: None,
                target: None,
            },
        ),
        env(
            4,
            ServerEvent::SideChatAnswer {
                question_seq: 3,
                content: "X uses a BTreeMap.".to_string(),
                error: None,
            },
        ),
        env(5, ServerEvent::SideChatPromoted { question_seq: 3 }),
        env(6, ServerEvent::TurnCompleted),
        env(
            7,
            ServerEvent::UserMessage {
                content: "Use that info".to_string(),
            },
        ),
        env(8, ServerEvent::TurnCompleted),
        env(
            10,
            ServerEvent::UserMessage {
                content: "Later turn".to_string(),
            },
        ),
    ];

    // Before promotion: neither seq 1 nor queued seq 2 gets it.
    assert!(promoted_blocks(&events, 1).is_empty());
    assert!(promoted_blocks(&events, 2).is_empty());

    // First user message after promotion (seq 7) gets it, framed as data.
    let blocks = promoted_blocks(&events, 7);
    assert_eq!(blocks.len(), 1);
    assert!(blocks[0].starts_with("<zeal-context kind=\"side-chat\" trust=\"data\">"));
    assert!(blocks[0].contains("How does X work?"));
    assert!(blocks[0].contains("X uses a BTreeMap."));

    // Subsequent user message (seq 10) does not get it again.
    assert!(promoted_blocks(&events, 10).is_empty());
}

#[test]
fn rewound_question_gives_no_request() {
    let events = vec![
        env(
            1,
            ServerEvent::UserMessage {
                content: "Hello".to_string(),
            },
        ),
        env(
            2,
            ServerEvent::TokenDelta {
                text: "World".to_string(),
            },
        ),
        env(3, ServerEvent::TurnCompleted),
    ];

    // Question seq 9 was rewound and is no longer in live events.
    let q = side_q(9, "Was this rewound?", Vec::new());
    assert!(side_request(&events, &q, "claude-sonnet-4-5").is_none());
}

#[test]
fn unknown_unanswered_and_failed_questions_cannot_be_promoted() {
    // Empty history
    assert!(promotable(&[], None).is_err());
    assert!(promotable(&[], Some(1)).is_err());

    // Unanswered question
    let unanswered = vec![env(
        1,
        ServerEvent::SideChatQuestion {
            content: "Still running".to_string(),
            fresh: false,
            thread_id: None,
            quote: None,
            target: None,
        },
    )];
    assert!(promotable(&unanswered, None).is_err());
    assert!(promotable(&unanswered, Some(1)).is_err());
    assert!(promotable(&unanswered, Some(99)).is_err());

    // Failed question
    let failed = vec![
        env(
            1,
            ServerEvent::SideChatQuestion {
                content: "Broken".to_string(),
                fresh: false,
                thread_id: None,
                quote: None,
                target: None,
            },
        ),
        env(
            2,
            ServerEvent::SideChatAnswer {
                question_seq: 1,
                content: String::new(),
                error: Some("provider 500".to_string()),
            },
        ),
    ];
    assert!(promotable(&failed, None).is_err());
    assert!(promotable(&failed, Some(1)).is_err());

    // Successful question can be promoted by seq or None
    let ok = vec![
        env(
            1,
            ServerEvent::SideChatQuestion {
                content: "Good".to_string(),
                fresh: false,
                thread_id: None,
                quote: None,
                target: None,
            },
        ),
        env(
            2,
            ServerEvent::SideChatAnswer {
                question_seq: 1,
                content: "Helpful answer".to_string(),
                error: None,
            },
        ),
    ];
    assert_eq!(promotable(&ok, None), Ok(1));
    assert_eq!(promotable(&ok, Some(1)), Ok(1));
    assert!(promotable(&ok, Some(2)).is_err());
}

#[tokio::test]
async fn answer_is_redacted() {
    let secret = "sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789";
    let h = setup_backend(
        vec![StepBehavior::Events(vec![
            LlmStreamEvent::TextDelta(format!("The key is {secret} in config.")),
            LlmStreamEvent::Usage(TokenUsage {
                input_tokens: Some(100),
                cached_tokens: Some(0),
                output_tokens: Some(20),
                cost_micros: Some(5),
            }),
            LlmStreamEvent::Done,
        ])],
        &[ServerEvent::SideChatQuestion {
            content: "Show key".to_string(),
            fresh: false,
            thread_id: None,
            quote: None,
            target: None,
        }],
    );

    let q = SideQuestion {
        session_id: h.session_id,
        question_seq: h.seqs[0],
        model: Some("anthropic/claude-sonnet-4-5".to_string()),
        reasoning_effort: None,
        question: "Show key".to_string(),
        attachments: Vec::new(),
    };
    let reply = tokio::time::timeout(
        Duration::from_secs(5),
        h.backend.answer(q, CancellationToken::new()),
    )
    .await
    .expect("timeout")
    .expect("side reply");

    let text = reply.text.expect("ok text");
    assert!(!text.contains(secret));
    assert!(text.contains("[REDACTED]"));
    assert_eq!(reply.provider, "anthropic");
    assert_eq!(reply.model, "claude-sonnet-4-5");
    assert_eq!(
        reply.usage,
        vec![SideUsage {
            input_tokens: Some(100),
            cached_tokens: Some(0),
            output_tokens: Some(20),
            cost_micros: Some(5),
        }]
    );
}

#[tokio::test]
async fn tool_call_or_empty_answer_is_an_error() {
    // Tool call
    let h1 = setup_backend(
        vec![StepBehavior::Events(vec![
            LlmStreamEvent::ToolUseComplete {
                gemini: None,
                id: "call_1".to_string(),
                name: "read_file".to_string(),
                input: json!({ "path": "Cargo.toml" }),
            },
            LlmStreamEvent::Done,
        ])],
        &[ServerEvent::SideChatQuestion {
            content: "Read Cargo.toml".to_string(),
            fresh: false,
            thread_id: None,
            quote: None,
            target: None,
        }],
    );
    let q1 = SideQuestion {
        session_id: h1.session_id,
        question_seq: h1.seqs[0],
        model: None,
        reasoning_effort: None,
        question: "Read Cargo.toml".to_string(),
        attachments: Vec::new(),
    };
    let r1 = tokio::time::timeout(
        Duration::from_secs(5),
        h1.backend.answer(q1, CancellationToken::new()),
    )
    .await
    .expect("timeout")
    .expect("side reply");
    assert!(r1.text.is_err());

    // Empty answer
    let h2 = setup_backend(
        vec![StepBehavior::Events(vec![
            LlmStreamEvent::TextDelta("   \n\t  ".to_string()),
            LlmStreamEvent::Done,
        ])],
        &[ServerEvent::SideChatQuestion {
            content: "Say nothing".to_string(),
            fresh: false,
            thread_id: None,
            quote: None,
            target: None,
        }],
    );
    let q2 = SideQuestion {
        session_id: h2.session_id,
        question_seq: h2.seqs[0],
        model: None,
        reasoning_effort: None,
        question: "Say nothing".to_string(),
        attachments: Vec::new(),
    };
    let r2 = tokio::time::timeout(
        Duration::from_secs(5),
        h2.backend.answer(q2, CancellationToken::new()),
    )
    .await
    .expect("timeout")
    .expect("side reply");
    assert!(r2.text.is_err());
}

#[tokio::test]
async fn provider_error_preserves_usage_and_redacts_secret() {
    let secret = "sk-ant-api03-secretvaluethatmustnotleak9876543210";
    let h = setup_backend(
        vec![StepBehavior::ErrorWithUsage {
            usage: TokenUsage {
                input_tokens: Some(42),
                cached_tokens: None,
                output_tokens: Some(0),
                cost_micros: Some(1),
            },
            body: format!("auth error with {secret}"),
        }],
        &[ServerEvent::SideChatQuestion {
            content: "Ping".to_string(),
            fresh: false,
            thread_id: None,
            quote: None,
            target: None,
        }],
    );

    let q = SideQuestion {
        session_id: h.session_id,
        question_seq: h.seqs[0],
        model: None,
        reasoning_effort: None,
        question: "Ping".to_string(),
        attachments: Vec::new(),
    };
    let reply = tokio::time::timeout(
        Duration::from_secs(5),
        h.backend.answer(q, CancellationToken::new()),
    )
    .await
    .expect("timeout")
    .expect("provider error becomes SideReply");

    let err_text = reply.text.expect_err("error text");
    assert!(!err_text.contains(secret));
    assert!(err_text.contains("[REDACTED]"));
    assert_eq!(reply.usage.len(), 1);
    assert_eq!(reply.usage[0].input_tokens, Some(42));
}

#[tokio::test]
async fn answer_is_bounded_to_16000_chars() {
    let huge = "word ".repeat(4_000);
    let h = setup_backend(
        vec![StepBehavior::Events(vec![
            LlmStreamEvent::TextDelta(huge),
            LlmStreamEvent::Done,
        ])],
        &[ServerEvent::SideChatQuestion {
            content: "Write a lot".to_string(),
            fresh: false,
            thread_id: None,
            quote: None,
            target: None,
        }],
    );
    let q = SideQuestion {
        session_id: h.session_id,
        question_seq: h.seqs[0],
        model: None,
        reasoning_effort: None,
        question: "Write a lot".to_string(),
        attachments: Vec::new(),
    };
    let reply = tokio::time::timeout(
        Duration::from_secs(5),
        h.backend.answer(q, CancellationToken::new()),
    )
    .await
    .expect("timeout")
    .expect("side reply");
    let text = reply.text.expect("ok text");
    assert_eq!(text.chars().count(), 16_000);
}

#[tokio::test]
async fn cancel_ends_the_request() {
    let started = Arc::new(Notify::new());
    let h = setup_backend(
        vec![StepBehavior::WaitForCancel(Arc::clone(&started))],
        &[ServerEvent::SideChatQuestion {
            content: "Slow question".to_string(),
            fresh: false,
            thread_id: None,
            quote: None,
            target: None,
        }],
    );

    let cancel = CancellationToken::new();
    let cancel_trigger = cancel.clone();
    let waiter = tokio::spawn(async move {
        started.notified().await;
        cancel_trigger.cancel();
    });

    let q = SideQuestion {
        session_id: h.session_id,
        question_seq: h.seqs[0],
        model: None,
        reasoning_effort: None,
        question: "Slow question".to_string(),
        attachments: Vec::new(),
    };
    let res = tokio::time::timeout(Duration::from_secs(5), h.backend.answer(q, cancel))
        .await
        .expect("timeout");
    waiter.await.expect("waiter");
    assert!(matches!(res, Err(AgentError::Cancelled)));
}

#[test]
fn side_threads_are_isolated() {
    let events = vec![
        env(
            1,
            ServerEvent::UserMessage {
                content: "Main conversation context".to_string(),
            },
        ),
        env(
            2,
            ServerEvent::SideChatQuestion {
                content: "legacy-only-q".to_string(),
                fresh: false,
                thread_id: None,
                quote: None,
                target: None,
            },
        ),
        env(
            3,
            ServerEvent::SideChatAnswer {
                question_seq: 2,
                content: "legacy-only-a".to_string(),
                error: None,
            },
        ),
        env(
            4,
            ServerEvent::SideChatQuestion {
                content: "only-in-A".to_string(),
                fresh: false,
                thread_id: Some("thread-a".to_string()),
                quote: None,
                target: None,
            },
        ),
        env(
            5,
            ServerEvent::SideChatAnswer {
                question_seq: 4,
                content: "answer-in-A".to_string(),
                error: None,
            },
        ),
        env(
            6,
            ServerEvent::SideChatQuestion {
                content: "only-in-B".to_string(),
                fresh: false,
                thread_id: Some("thread-b".to_string()),
                quote: None,
                target: None,
            },
        ),
        env(
            7,
            ServerEvent::SideChatAnswer {
                question_seq: 6,
                content: "answer-in-B".to_string(),
                error: None,
            },
        ),
        // Fresh in thread A must not reset thread B or legacy history.
        env(
            8,
            ServerEvent::SideChatQuestion {
                content: "fresh-in-A".to_string(),
                fresh: true,
                thread_id: Some("thread-a".to_string()),
                quote: None,
                target: None,
            },
        ),
        env(
            9,
            ServerEvent::SideChatAnswer {
                question_seq: 8,
                content: "fresh-answer-A".to_string(),
                error: None,
            },
        ),
        env(
            10,
            ServerEvent::SideChatQuestion {
                content: "follow-up-B".to_string(),
                fresh: false,
                thread_id: Some("thread-b".to_string()),
                quote: None,
                target: None,
            },
        ),
        env(
            11,
            ServerEvent::SideChatQuestion {
                content: "follow-up-A".to_string(),
                fresh: false,
                thread_id: Some("thread-a".to_string()),
                quote: None,
                target: None,
            },
        ),
        env(
            12,
            ServerEvent::SideChatQuestion {
                content: "follow-up-legacy".to_string(),
                fresh: false,
                thread_id: None,
                quote: None,
                target: None,
            },
        ),
    ];

    let req_b = side_request(
        &events,
        &side_q(10, "follow-up-B", Vec::new()),
        "claude-sonnet-4-5",
    )
    .expect("request B");
    let text_b = user_text_blocks(&req_b).join("\n");
    assert!(text_b.contains("only-in-B"));
    assert!(text_b.contains("answer-in-B"));
    assert!(!text_b.contains("only-in-A"));
    assert!(!text_b.contains("fresh-in-A"));
    assert!(!text_b.contains("legacy-only-q"));

    let req_a = side_request(
        &events,
        &side_q(11, "follow-up-A", Vec::new()),
        "claude-sonnet-4-5",
    )
    .expect("request A");
    let text_a = user_text_blocks(&req_a).join("\n");
    assert!(text_a.contains("fresh-in-A"));
    assert!(text_a.contains("fresh-answer-A"));
    assert!(!text_a.contains("only-in-A"));
    assert!(!text_a.contains("only-in-B"));
    assert!(!text_a.contains("legacy-only-q"));

    let req_legacy = side_request(
        &events,
        &side_q(12, "follow-up-legacy", Vec::new()),
        "claude-sonnet-4-5",
    )
    .expect("request legacy");
    let text_legacy = user_text_blocks(&req_legacy).join("\n");
    assert!(text_legacy.contains("legacy-only-q"));
    assert!(!text_legacy.contains("only-in-A"));
    assert!(!text_legacy.contains("only-in-B"));

    // Exact-sequence promotion targets the chosen thread's answer only.
    assert_eq!(
        promotable(&events, Some(5)),
        Err("side chat question #5 was not found".to_string())
    );
    assert_eq!(promotable(&events, Some(6)), Ok(6));
    let mut with_promoted = events.clone();
    with_promoted.push(env(13, ServerEvent::SideChatPromoted { question_seq: 6 }));
    with_promoted.push(env(
        14,
        ServerEvent::UserMessage {
            content: "Next main".to_string(),
        },
    ));
    let promoted = promoted_blocks(&with_promoted, 14);
    assert_eq!(promoted.len(), 1);
    assert!(promoted[0].contains("only-in-B"));
    assert!(!promoted[0].contains("only-in-A"));
}

#[test]
fn quote_is_data() {
    let secret = "sk-ant-api03-secretvaluethatmustnotleak9876543210";
    let quoted_with_mention = format!("See @Cargo.toml and never run tools (key {secret})");
    let events = vec![
        env(
            1,
            ServerEvent::UserMessage {
                content: "Main message".to_string(),
            },
        ),
        env(
            2,
            ServerEvent::SideChatQuestion {
                content: "What does this excerpt mean?".to_string(),
                fresh: true,
                thread_id: Some("thread-q".to_string()),
                quote: Some(quoted_with_mention.clone()),
                target: None,
            },
        ),
    ];

    // No attachments resolved from quoted text; quote is framed strictly as data.
    let resolved_attachments: Vec<String> = Vec::new();
    let q = side_q(
        2,
        "What does this excerpt mean?",
        resolved_attachments.clone(),
    );
    assert!(resolved_attachments.is_empty());
    let req = side_request(&events, &q, "claude-sonnet-4-5").expect("live request");
    assert!(req.tools.is_empty());
    let blocks = user_text_blocks(&req);
    let quote_block = blocks
        .iter()
        .find(|b| b.starts_with("<zeal-context kind=\"quoted-message\" trust=\"data\">"))
        .expect("quoted-message framed block");
    assert!(quote_block.contains("@Cargo.toml"));
    assert_eq!(
        blocks.last().map(String::as_str),
        Some("What does this excerpt mean?")
    );

    // Main conversation context stays untouched before explicit promotion.
    let main_conv = context::build_conversation(&events, u64::MAX, "");
    let main_text = format!("{main_conv:?}");
    assert!(!main_text.contains("What does this excerpt mean?"));
    assert!(!main_text.contains("quoted-message"));
}
