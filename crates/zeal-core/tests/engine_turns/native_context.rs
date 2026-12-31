use serde_json::json;
use std::collections::{HashSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::{Notify, mpsc};
use tokio_util::sync::CancellationToken;
use zeal_agents::{AgentBackend, AgentError, BackendEvent, BackendTurnRequest};
use zeal_core::memory::NewMemory;
use zeal_core::{
    BackendRegistry, ContextConfig, CoreEngine, EventStore, LlmConfig, MemoryConfig,
    NativeAgentBackend, RepoMapConfig, ZealConfig,
};
use zeal_llm::{
    ContentBlock, LlmError, LlmMessage, LlmProvider, LlmRequest, LlmStreamEvent, MessageRole,
    TokenUsage,
};
use zeal_protocol::{
    AutonomyMode, BackendKind, ClientCommand, EventEnvelope, LlmProviderKind, MemoryProvenance,
    MemoryScope, PermissionScope, PinSource, ServerEvent,
};

enum StepBehavior {
    Events(Vec<LlmStreamEvent>),
    Error(String),
    WaitForCancel(Arc<Notify>),
    WaitForCancelWithError(Arc<Notify>),
}

struct FlexibleProvider {
    steps: Mutex<VecDeque<StepBehavior>>,
    captured: Arc<Mutex<Vec<LlmRequest>>>,
}

impl FlexibleProvider {
    fn new(steps: Vec<StepBehavior>) -> (Self, Arc<Mutex<Vec<LlmRequest>>>) {
        let captured = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                steps: Mutex::new(steps.into_iter().collect()),
                captured: Arc::clone(&captured),
            },
            captured,
        )
    }
}

impl LlmProvider for FlexibleProvider {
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
            self.captured.lock().expect("captured").push(req);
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
                StepBehavior::Error(msg) => Err(LlmError::ApiStatus {
                    status: 500,
                    body: msg,
                }),
                StepBehavior::WaitForCancel(started) => {
                    started.notify_one();
                    cancel.cancelled().await;
                    Err(LlmError::Cancelled)
                }
                StepBehavior::WaitForCancelWithError(started) => {
                    started.notify_one();
                    cancel.cancelled().await;
                    Err(LlmError::ApiStatus {
                        status: 502,
                        body: "connection reset on cancel".to_string(),
                    })
                }
            }
        })
    }
}

fn reply(text: &str) -> StepBehavior {
    StepBehavior::Events(vec![
        LlmStreamEvent::TextDelta(text.to_string()),
        LlmStreamEvent::Done,
    ])
}

fn reply_with_usage(text: &str, input: u64, output: u64) -> StepBehavior {
    StepBehavior::Events(vec![
        LlmStreamEvent::TextDelta(text.to_string()),
        LlmStreamEvent::Usage(TokenUsage {
            input_tokens: Some(input),
            cached_tokens: Some(0),
            output_tokens: Some(output),
            cost_micros: Some(10),
        }),
        LlmStreamEvent::Done,
    ])
}

fn tool_call(id: &str, name: &str, input: serde_json::Value) -> StepBehavior {
    StepBehavior::Events(vec![
        LlmStreamEvent::ToolUseComplete {
            gemini: None,
            id: id.to_string(),
            name: name.to_string(),
            input,
        },
        LlmStreamEvent::Done,
    ])
}

async fn recv_until<F>(
    rx: &mut tokio::sync::broadcast::Receiver<EventEnvelope>,
    mut predicate: F,
) -> EventEnvelope
where
    F: FnMut(&EventEnvelope) -> bool,
{
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match rx.recv().await {
                Ok(env) if predicate(&env) => return env,
                Ok(_) => continue,
                Err(err) => panic!("broadcast channel failed: {err}"),
            }
        }
    })
    .await
    .expect("timed out waiting for event")
}

fn assert_well_formed(messages: &[LlmMessage]) {
    assert!(!messages.is_empty(), "conversation must not be empty");
    assert_eq!(
        messages[0].role,
        MessageRole::User,
        "conversation must start with a User message"
    );
    for pair in messages.windows(2) {
        assert_ne!(
            pair[0].role, pair[1].role,
            "adjacent messages must alternate roles: {pair:?}"
        );
    }
    for (idx, msg) in messages.iter().enumerate() {
        let mut call_ids = HashSet::new();
        for block in &msg.content {
            match block {
                ContentBlock::ToolUse { id, .. } => {
                    assert_eq!(msg.role, MessageRole::Assistant);
                    call_ids.insert(id.clone());
                }
                ContentBlock::ToolResult { .. } => {
                    assert_eq!(msg.role, MessageRole::User);
                }
                _ => {}
            }
        }
        if !call_ids.is_empty() {
            let next = messages
                .get(idx + 1)
                .expect("ToolUse must be followed by ToolResult message");
            assert_eq!(next.role, MessageRole::User);
            let result_ids: HashSet<String> = next
                .content
                .iter()
                .filter_map(|b| match b {
                    ContentBlock::ToolResult { tool_use_id, .. } => Some(tool_use_id.clone()),
                    _ => None,
                })
                .collect();
            assert_eq!(call_ids, result_ids);
        }
        if msg.role == MessageRole::User {
            let result_ids: HashSet<String> = msg
                .content
                .iter()
                .filter_map(|b| match b {
                    ContentBlock::ToolResult { tool_use_id, .. } => Some(tool_use_id.clone()),
                    _ => None,
                })
                .collect();
            if !result_ids.is_empty() {
                assert!(idx > 0);
                let prev = &messages[idx - 1];
                assert_eq!(prev.role, MessageRole::Assistant);
                let prev_calls: HashSet<String> = prev
                    .content
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::ToolUse { id, .. } => Some(id.clone()),
                        _ => None,
                    })
                    .collect();
                assert_eq!(prev_calls, result_ids);
            }
        }
    }
}

fn all_request_text(req: &LlmRequest) -> String {
    req.messages
        .iter()
        .flat_map(|m| &m.content)
        .filter_map(|b| match b {
            ContentBlock::Text { text } => Some(text.as_str()),
            ContentBlock::ToolResult { content, .. } => Some(content.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

struct NativeSession {
    _dir: TempDir,
    ws: std::path::PathBuf,
    db_path: std::path::PathBuf,
    engine: CoreEngine,
    store: Arc<EventStore>,
    session_id: String,
    requests: Arc<Mutex<Vec<LlmRequest>>>,
}

impl NativeSession {
    async fn new(
        steps: Vec<StepBehavior>,
        context: ContextConfig,
        memory: MemoryConfig,
        llm: LlmConfig,
        mode: AutonomyMode,
    ) -> Self {
        let dir = TempDir::new().expect("tempdir");
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(&ws).expect("ws");
        let state = dir.path().join("state");
        std::fs::create_dir_all(&state).expect("state");
        let db_path = state.join("zeal.db");
        let config_dir = dir.path().join("config");
        let (provider, requests) = FlexibleProvider::new(steps);
        let store = Arc::new(EventStore::open(&db_path).expect("db"));
        let mut registry = BackendRegistry::new();
        registry.register(Arc::new(
            NativeAgentBackend::with_provider_override(
                Arc::clone(&store),
                llm,
                config_dir.clone(),
                Arc::new(provider),
            )
            .with_repo_map(RepoMapConfig {
                enabled: false,
                ..RepoMapConfig::default()
            })
            .with_context(context, memory),
        ));
        let engine = CoreEngine::with_shared_store(
            Arc::clone(&store),
            ZealConfig::default(),
            state,
            registry,
            BackendKind::Native,
        )
        .with_safety_net()
        .with_global_hooks(config_dir);

        let sid = Self::create_session_on(&engine, &ws, mode).await;
        Self {
            _dir: dir,
            ws,
            db_path,
            engine,
            store,
            session_id: sid,
            requests,
        }
    }

    async fn create_session_on(
        engine: &CoreEngine,
        ws: &std::path::Path,
        mode: AutonomyMode,
    ) -> String {
        let created = engine
            .handle_command(
                ClientCommand::CreateSession {
                    account: None,
                    workspace_root: ws.to_string_lossy().into_owned(),
                    title: None,
                    backend: Some(BackendKind::Native),
                    model: None,
                    autonomy_mode: Some(mode),
                    acp_agent: None,
                    reasoning_effort: None,
                },
                true,
            )
            .await
            .expect("create");
        match created {
            zeal_core::CommandOutcome::Accepted {
                session_id: Some(id),
            } => id,
            other => panic!("unexpected create outcome: {other:?}"),
        }
    }

    async fn turn_in(&self, sid: &str, prompt: &str) -> Vec<EventEnvelope> {
        let mut rx = self.engine.subscribe_broadcast();
        self.engine
            .handle_command(
                ClientCommand::SendMessage {
                    session_id: sid.to_string(),
                    content: prompt.to_string(),
                },
                true,
            )
            .await
            .expect("send");
        let mut seen = Vec::new();
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let env = rx.recv().await.expect("recv");
                if env.session_id != sid {
                    continue;
                }
                let done =
                    matches!(&env.event, ServerEvent::AgentStateChanged { state } if state == "idle");
                seen.push(env);
                if done {
                    break;
                }
            }
        })
        .await
        .expect("turn idle");
        seen
    }

    async fn turn(&self, prompt: &str) -> Vec<EventEnvelope> {
        self.turn_in(&self.session_id, prompt).await
    }
}

#[tokio::test]
async fn long_session_is_compacted_and_goes_on() {
    let context = ContextConfig {
        auto_compact: true,
        budget_tokens: Some(4_500),
        compact_at_percent: 80,
        keep_recent_turns: 1,
    };
    let llm = LlmConfig {
        max_tokens: 500,
        ..LlmConfig::default()
    };
    let big1 = format!("OLD_REPLY_ONE {}", "x".repeat(2_500));
    let big2 = format!("OLD_REPLY_TWO {}", "y".repeat(2_500));
    let big3 = format!("RECENT_REPLY_THREE {}", "z".repeat(1_500));
    let session = NativeSession::new(
        vec![
            reply(&big1),
            reply(&big2),
            reply(&big3),
            // Turn 4 triggers auto-compaction: first request is summary, second is main turn 4.
            reply_with_usage("COMPACTED_SUMMARY_BODY", 500, 80),
            reply("FINAL_REPLY_FOUR"),
        ],
        context,
        MemoryConfig::default(),
        llm,
        AutonomyMode::Yolo,
    )
    .await;

    session
        .store
        .add_pin(
            &session.session_id,
            PinSource::Text {
                content: "PINNED_INVARIANT_TEXT".to_string(),
            },
        )
        .expect("pin");

    session.turn("turn 1 prompt").await;
    session.turn("turn 2 prompt").await;
    session.turn("turn 3 prompt").await;
    let turn4_events = session.turn("turn 4 prompt").await;

    // Exactly one ContextCompacted event, and no summary text in any TokenDelta.
    let compacted_count = turn4_events
        .iter()
        .filter(|e| {
            matches!(
                e.event,
                ServerEvent::ContextCompacted {
                    automatic: true,
                    ..
                }
            )
        })
        .count();
    assert_eq!(compacted_count, 1, "expected one automatic compaction");
    for ev in &turn4_events {
        if let ServerEvent::TokenDelta { text } = &ev.event {
            assert!(
                !text.contains("COMPACTED_SUMMARY_BODY"),
                "summary text must never leak into TokenDelta"
            );
        }
    }

    let reqs = session.requests.lock().expect("reqs");
    assert_eq!(reqs.len(), 5, "expected 3 turns + 1 summary + 1 turn 4");
    let summary_req = &reqs[3];
    assert!(
        summary_req.tools.is_empty(),
        "summary request must have no tools"
    );

    let turn4_req = &reqs[4];
    assert_well_formed(&turn4_req.messages);
    let body = all_request_text(turn4_req);
    assert!(body.contains("COMPACTED_SUMMARY_BODY"));
    assert!(body.contains("PINNED_INVARIANT_TEXT"));
    assert!(body.contains("RECENT_REPLY_THREE"));
    assert!(body.contains("turn 4 prompt"));
    assert!(!body.contains("OLD_REPLY_ONE"));
    assert!(!body.contains("OLD_REPLY_TWO"));
}

#[tokio::test]
async fn failed_summary_keeps_the_whole_history() {
    let context = ContextConfig {
        auto_compact: true,
        budget_tokens: Some(3_400),
        compact_at_percent: 80,
        keep_recent_turns: 1,
    };
    let llm = LlmConfig {
        max_tokens: 500,
        ..LlmConfig::default()
    };
    let big1 = format!("KEEP_ME_ONE {}", "x".repeat(2_000));
    let big2 = format!("KEEP_ME_TWO {}", "y".repeat(2_000));

    // Case 1: provider error; Case 2: empty answer; Case 3: tool call as summary answer.
    let failures = vec![
        StepBehavior::Error("summary upstream 500".to_string()),
        reply("   "),
        tool_call("s1", "read_file", json!({ "path": "a.txt" })),
    ];

    for failure in failures {
        let session = NativeSession::new(
            vec![
                reply(&big1),
                reply(&big2),
                failure,
                reply("TURN_THREE_DONE"),
            ],
            context.clone(),
            MemoryConfig::default(),
            llm.clone(),
            AutonomyMode::Yolo,
        )
        .await;

        session.turn("p1").await;
        session.turn("p2").await;
        let turn3_events = session.turn("p3").await;

        assert!(
            turn3_events
                .iter()
                .any(|e| matches!(e.event, ServerEvent::ContextCompactionFailed { .. })),
            "expected ContextCompactionFailed"
        );
        assert!(
            turn3_events
                .iter()
                .any(|e| matches!(e.event, ServerEvent::TurnCompleted)),
            "turn must still complete"
        );

        let reqs = session.requests.lock().expect("reqs");
        let main_req = reqs.last().expect("main req");
        assert_well_formed(&main_req.messages);
        let body = all_request_text(main_req);
        assert!(body.contains("KEEP_ME_ONE"), "history should be intact");
        assert!(body.contains("KEEP_ME_TWO"), "history should be intact");
    }
}

#[tokio::test]
async fn cancel_during_the_summary_records_nothing() {
    let context = ContextConfig {
        auto_compact: true,
        budget_tokens: Some(3_400),
        compact_at_percent: 80,
        keep_recent_turns: 1,
    };
    let llm = LlmConfig {
        max_tokens: 500,
        ..LlmConfig::default()
    };
    let summary_started = Arc::new(Notify::new());
    let big1 = format!("FULL_HIST_1 {}", "x".repeat(2_000));
    let big2 = format!("FULL_HIST_2 {}", "y".repeat(2_000));

    let session = NativeSession::new(
        vec![
            reply(&big1),
            reply(&big2),
            StepBehavior::WaitForCancel(Arc::clone(&summary_started)),
            // Turn 4 with auto_compact disabled? No, keep auto_compact on: if summary fails on turn 4,
            // we see full history in the summary transcript AND main request.
            StepBehavior::Error("skip".to_string()),
            reply("TURN_FOUR_OK"),
        ],
        context,
        MemoryConfig::default(),
        llm,
        AutonomyMode::Yolo,
    )
    .await;

    session.turn("p1").await;
    session.turn("p2").await;

    let mut rx = session.engine.subscribe_broadcast();
    session
        .engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: session.session_id.clone(),
                content: "p3 cancelled".to_string(),
            },
            true,
        )
        .await
        .expect("send p3");

    tokio::time::timeout(Duration::from_secs(5), summary_started.notified())
        .await
        .expect("summary request started");

    session
        .engine
        .handle_command(
            ClientCommand::CancelTurn {
                session_id: session.session_id.clone(),
            },
            true,
        )
        .await
        .expect("cancel");

    recv_until(&mut rx, |env| {
        env.session_id == session.session_id
            && matches!(&env.event, ServerEvent::AgentStateChanged { state } if state == "idle")
    })
    .await;

    let events = session
        .store
        .events_since(&session.session_id, 0)
        .expect("events");
    assert!(
        !events.iter().any(|e| matches!(
            e.event,
            ServerEvent::ContextCompacted { .. } | ServerEvent::ContextCompactionFailed { .. }
        )),
        "cancelled summary must record no compaction events"
    );

    // Next turn still sees the full history.
    session.turn("p4").await;
    let reqs = session.requests.lock().expect("reqs");
    let main_req = reqs.last().expect("main req");
    let body = all_request_text(main_req);
    assert!(body.contains("FULL_HIST_1"));
    assert!(body.contains("FULL_HIST_2"));
}

#[tokio::test]
async fn summary_never_stores_a_secret() {
    let secret = "sk-ant-api03-verysecretvalue1234567890abcdef";
    let context = ContextConfig {
        auto_compact: true,
        budget_tokens: Some(3_000),
        compact_at_percent: 80,
        keep_recent_turns: 0,
    };
    let llm = LlmConfig {
        max_tokens: 500,
        ..LlmConfig::default()
    };
    let session = NativeSession::new(
        vec![
            reply(&"x".repeat(4_000)),
            reply(&format!("Goal: use key {secret} for deploy")),
            reply("done"),
        ],
        context,
        MemoryConfig::default(),
        llm,
        AutonomyMode::Yolo,
    )
    .await;

    session.turn("p1").await;
    session.turn("p2").await;

    let events = session
        .store
        .events_since(&session.session_id, 0)
        .expect("events");
    let summary = events
        .iter()
        .find_map(|e| match &e.event {
            ServerEvent::ContextCompacted { summary, .. } => Some(summary.as_str()),
            _ => None,
        })
        .expect("expected ContextCompacted");
    assert!(!summary.contains(secret), "secret leaked into event");
    assert!(summary.contains("[REDACTED]"));

    let raw_db = std::fs::read(&session.db_path).expect("read db");
    assert!(
        !raw_db.windows(secret.len()).any(|w| w == secret.as_bytes()),
        "secret leaked into raw SQLite file"
    );
}

#[tokio::test]
async fn long_tool_loop_stays_within_the_budget() {
    let context = ContextConfig {
        auto_compact: false,
        budget_tokens: Some(4_500),
        compact_at_percent: 70,
        keep_recent_turns: 2,
    };
    let llm = LlmConfig {
        max_tokens: 500,
        max_steps: 20,
        ..LlmConfig::default()
    };

    let mut steps = Vec::new();
    for i in 0..12 {
        steps.push(tool_call(
            &format!("c{i}"),
            "read_file",
            json!({ "path": "big.txt" }),
        ));
    }
    steps.push(reply("all 12 steps complete"));

    let session = NativeSession::new(
        steps,
        context,
        MemoryConfig::default(),
        llm,
        AutonomyMode::Yolo,
    )
    .await;

    // Each read returns ~3,000 bytes (~1,000 tokens); 12 steps would be ~12,000 tokens > usable (4,000).
    std::fs::write(session.ws.join("big.txt"), "L".repeat(2_800)).expect("write big.txt");

    let events = session.turn("inspect big.txt repeatedly").await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e.event, ServerEvent::TurnCompleted)),
        "turn must complete"
    );

    let reqs = session.requests.lock().expect("reqs");
    assert_eq!(reqs.len(), 13);
    for (idx, req) in reqs.iter().enumerate() {
        assert_well_formed(&req.messages);
        let msg_tokens = zeal_core::context::estimate_messages(&req.messages);
        assert!(
            msg_tokens <= 4_000,
            "request {idx} exceeded usable budget: {msg_tokens} tokens"
        );
        if idx > 0 {
            let expected_id = format!("c{}", idx - 1);
            let has_newest = req.messages.last().is_some_and(|m| {
                m.content.iter().any(|b| match b {
                    ContentBlock::ToolResult {
                        tool_use_id,
                        content,
                        ..
                    } => {
                        tool_use_id == &expected_id
                            && !content.contains("output removed to save context")
                    }
                    _ => false,
                })
            });
            assert!(
                has_newest,
                "request {idx} must contain newest tool result {expected_id}"
            );
        }
    }
}

#[tokio::test]
async fn large_file_read_is_cut_and_kept_in_next_request() {
    let context = ContextConfig {
        auto_compact: false,
        budget_tokens: Some(20_000),
        compact_at_percent: 80,
        keep_recent_turns: 2,
    };
    let llm = LlmConfig {
        max_tokens: 4_096,
        max_steps: 5,
        ..LlmConfig::default()
    };

    let session = NativeSession::new(
        vec![
            tool_call("c_big", "read_file", json!({ "path": "huge.txt" })),
            reply("saw the truncated file"),
        ],
        context,
        MemoryConfig::default(),
        llm,
        AutonomyMode::Yolo,
    )
    .await;

    // 56 KB file (~19,115 tokens) > usable (20_000 - 4_096 = 15_904 tokens).
    let file_body = format!("HEADER-MARKER\n{}", "A".repeat(56 * 1024));
    std::fs::write(session.ws.join("huge.txt"), &file_body).expect("write huge.txt");

    let events = session.turn("read huge.txt").await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e.event, ServerEvent::TurnCompleted)),
        "turn must complete"
    );

    let reqs = session.requests.lock().expect("reqs");
    assert_eq!(reqs.len(), 2);
    assert_well_formed(&reqs[1].messages);
    let last_result = reqs[1]
        .messages
        .last()
        .and_then(|m| {
            m.content.iter().find_map(|b| match b {
                ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    ..
                } if tool_use_id == "c_big" => Some(content.as_str()),
                _ => None,
            })
        })
        .expect("next request must contain the tool result for c_big");
    assert!(
        last_result.contains("HEADER-MARKER"),
        "cut result should keep the beginning of the file"
    );
    assert!(
        last_result.chars().count() >= 2_000,
        "cut result should keep at least 2,000 characters"
    );
    assert!(
        last_result.len() < file_body.len(),
        "56 KB result should have been cut to fit budget_tokens = 20_000"
    );
    assert!(
        last_result.to_ascii_lowercase().contains("truncat")
            || last_result.to_ascii_lowercase().contains("cut"),
        "cut result should include a visible truncation note"
    );
}

#[tokio::test]
async fn rewind_before_a_compaction_restores_the_turns() {
    let context = ContextConfig {
        auto_compact: true,
        budget_tokens: Some(4_500),
        compact_at_percent: 80,
        keep_recent_turns: 1,
    };
    let llm = LlmConfig {
        max_tokens: 500,
        ..LlmConfig::default()
    };
    let big1 = format!("TURN_ONE_DETAIL {}", "x".repeat(2_500));
    let big2 = format!("TURN_TWO_DETAIL {}", "y".repeat(2_500));
    let big3 = format!("TURN_THREE_DETAIL {}", "z".repeat(1_500));
    let session = NativeSession::new(
        vec![
            reply(&big1),
            reply(&big2),
            reply(&big3),
            // Turn 4 triggers compaction:
            reply("COMPACT_SUMMARY_4"),
            reply("TURN_FOUR_DETAIL"),
            // After rewind to turn 2 (restores turn 1 in full, no summary):
            reply("AFTER_REWIND_REPLY"),
            // After undo rewind (restores summary):
            reply("AFTER_UNDO_REPLY"),
        ],
        context,
        MemoryConfig::default(),
        llm,
        AutonomyMode::Yolo,
    )
    .await;

    session.turn("p1").await;
    session.turn("p2").await;
    session.turn("p3").await;
    session.turn("p4").await;

    let cps = session
        .store
        .list_checkpoints(&session.session_id)
        .expect("checkpoints");
    let cp_turn2 = cps
        .iter()
        .find(|c| c.summary == "p2")
        .expect("turn 2 checkpoint")
        .clone();

    session
        .engine
        .handle_command(
            ClientCommand::RestoreCheckpoint {
                session_id: session.session_id.clone(),
                checkpoint_id: cp_turn2.id,
            },
            true,
        )
        .await
        .expect("rewind to turn 2");

    let safety_cp = session
        .store
        .list_checkpoints(&session.session_id)
        .expect("checkpoints after rewind")[0]
        .clone();

    session.turn("after rewind").await;
    {
        let reqs = session.requests.lock().expect("reqs");
        let after_rewind_req = reqs.last().expect("req");
        let body = all_request_text(after_rewind_req);
        assert!(body.contains("TURN_ONE_DETAIL"));
        assert!(!body.contains("COMPACT_SUMMARY_4"));
    }

    session
        .engine
        .handle_command(
            ClientCommand::RestoreCheckpoint {
                session_id: session.session_id.clone(),
                checkpoint_id: safety_cp.id,
            },
            true,
        )
        .await
        .expect("undo rewind");

    session.turn("after undo").await;
    {
        let reqs = session.requests.lock().expect("reqs");
        let after_undo_req = reqs.last().expect("req");
        let body = all_request_text(after_undo_req);
        assert!(body.contains("COMPACT_SUMMARY_4"));
    }
}

#[tokio::test]
async fn pinned_file_is_current_in_each_turn() {
    let session = NativeSession::new(
        vec![reply("ok 1"), reply("ok 2")],
        ContextConfig::default(),
        MemoryConfig::default(),
        LlmConfig::default(),
        AutonomyMode::Yolo,
    )
    .await;

    let pinned_path = session.ws.join("notes.md");
    std::fs::write(&pinned_path, "VERSION_ONE_CONTENT").expect("write v1");
    session
        .store
        .add_pin(
            &session.session_id,
            PinSource::File {
                path: "notes.md".to_string(),
            },
        )
        .expect("pin");

    session.turn("first").await;
    std::fs::write(&pinned_path, "VERSION_TWO_CONTENT").expect("write v2");
    session.turn("second").await;

    let reqs = session.requests.lock().expect("reqs");
    let body1 = all_request_text(&reqs[0]);
    let body2 = all_request_text(&reqs[1]);
    assert!(body1.contains("VERSION_ONE_CONTENT"));
    assert!(body2.contains("VERSION_TWO_CONTENT"));
    assert!(!body2.contains("VERSION_ONE_CONTENT"));
}

#[tokio::test]
async fn agent_saves_workspace_memory_and_finds_it_in_a_new_session() {
    let session = NativeSession::new(
        vec![
            tool_call(
                "m1",
                "save_memory",
                json!({
                    "scope": "workspace",
                    "content": "Always run cargo test with -j 4 in this repo"
                }),
            ),
            reply("saved it"),
            reply("found it in session 2"),
        ],
        ContextConfig::default(),
        MemoryConfig::default(),
        LlmConfig::default(),
        AutonomyMode::Supervised,
    )
    .await;

    session.turn("remember our test flag").await;

    let stored = session
        .store
        .find_memories(&session.ws.to_string_lossy(), None, 10)
        .expect("find");
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].provenance, MemoryProvenance::VerifiedTurn);
    assert_eq!(stored[0].scope, MemoryScope::Workspace);

    let sid2 =
        NativeSession::create_session_on(&session.engine, &session.ws, AutonomyMode::Supervised)
            .await;
    session.turn_in(&sid2, "how do we run tests?").await;

    let reqs = session.requests.lock().expect("reqs");
    let req2 = reqs.last().expect("session 2 req");
    let body2 = all_request_text(req2);
    assert!(body2.contains("Always run cargo test with -j 4 in this repo"));
    assert!(body2.contains("<zeal-context kind=\"memory\" trust=\"data\">"));
    assert!(
        req2.system
            .as_deref()
            .unwrap_or("")
            .contains(zeal_core::context::FRAME_RULES)
    );
}

#[tokio::test]
async fn memory_after_a_shell_command_is_tainted_and_held_back() {
    let context = ContextConfig {
        auto_compact: true,
        budget_tokens: Some(3_000),
        compact_at_percent: 80,
        keep_recent_turns: 0,
    };
    let llm = LlmConfig {
        max_tokens: 500,
        ..LlmConfig::default()
    };

    let echo_cmd = "echo hello";
    let session = NativeSession::new(
        vec![
            // Turn 1: run_shell taints the session, then long reply to trigger compaction on turn 2.
            tool_call("sh1", "run_shell", json!({ "command": echo_cmd })),
            reply(&format!("SHELL_DONE {}", "x".repeat(4_000))),
            // Turn 2: auto-compaction summary, then save_memory (must STILL be tainted!).
            reply("COMPACTED_AFTER_SHELL"),
            tool_call(
                "m1",
                "save_memory",
                json!({
                    "scope": "workspace",
                    "content": "Tainted fact after shell and compaction"
                }),
            ),
            reply("saved tainted"),
            // Session 2: must NOT inject the unapproved tainted memory.
            reply("session 2 ok"),
        ],
        context,
        MemoryConfig::default(),
        llm,
        AutonomyMode::Yolo,
    )
    .await;

    session.turn("run shell").await;
    session.turn("save a fact").await;

    let stored = session
        .store
        .find_memories(&session.ws.to_string_lossy(), None, 10)
        .expect("find");
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].provenance, MemoryProvenance::ExternalTainted);
    assert!(!stored[0].approved);

    let sid2 =
        NativeSession::create_session_on(&session.engine, &session.ws, AutonomyMode::Yolo).await;
    session.turn_in(&sid2, "tell me about tainted fact").await;

    let reqs = session.requests.lock().expect("reqs");
    let req2 = reqs.last().expect("session 2 req");
    let body2 = all_request_text(req2);
    assert!(!body2.contains("Tainted fact after shell and compaction"));
}

#[tokio::test]
async fn tainted_search_memory_taints_later_save_memory_even_after_compaction() {
    let context = ContextConfig {
        auto_compact: true,
        budget_tokens: Some(3_000),
        compact_at_percent: 80,
        keep_recent_turns: 0,
    };
    let llm = LlmConfig {
        max_tokens: 500,
        ..LlmConfig::default()
    };

    let session = NativeSession::new(
        vec![
            // Turn 1: search_memory sees an unapproved tainted memory, then long reply.
            tool_call("sm1", "search_memory", json!({ "query": "untrusted" })),
            reply(&format!("SEARCH_DONE {}", "z".repeat(4_000))),
            // Turn 2: auto-compaction summary, then save_memory -> must still be ExternalTainted!
            reply("COMPACTED_AFTER_SEARCH"),
            tool_call(
                "m2",
                "save_memory",
                json!({
                    "scope": "workspace",
                    "content": "Derived from tainted search result"
                }),
            ),
            reply("saved derived"),
        ],
        context,
        MemoryConfig::default(),
        llm,
        AutonomyMode::Yolo,
    )
    .await;

    // Seed an unapproved tainted memory in the workspace.
    session
        .store
        .save_memory(&NewMemory {
            scope: MemoryScope::Workspace,
            workspace_root: &session.ws.to_string_lossy(),
            content: "Untrusted external note",
            provenance: MemoryProvenance::ExternalTainted,
            approved_by_user: false,
            source_session_id: None,
        })
        .expect("seed tainted");

    session.turn("search memory").await;
    session.turn("save derived fact").await;

    let stored = session
        .store
        .find_memories(&session.ws.to_string_lossy(), Some("Derived"), 10)
        .expect("find");
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].provenance, MemoryProvenance::ExternalTainted);
    assert!(!stored[0].approved);
}

#[tokio::test]
async fn approved_tainted_memory_injected_at_turn_start_does_not_taint() {
    let session = NativeSession::new(
        vec![
            tool_call(
                "m1",
                "save_memory",
                json!({
                    "scope": "workspace",
                    "content": "Clean fact after seeing approved memory"
                }),
            ),
            reply("saved cleanly"),
        ],
        ContextConfig::default(),
        MemoryConfig::default(),
        LlmConfig::default(),
        AutonomyMode::Yolo,
    )
    .await;

    let ws_str = session.ws.to_string_lossy().into_owned();
    let seeded = session
        .store
        .save_memory(&NewMemory {
            scope: MemoryScope::Workspace,
            workspace_root: &ws_str,
            content: "Approved external build note",
            provenance: MemoryProvenance::ExternalTainted,
            approved_by_user: false,
            source_session_id: None,
        })
        .expect("seed");
    session
        .store
        .approve_memory(&ws_str, &seeded.id[..8])
        .expect("approve");

    session.turn("build note").await;

    // The approved memory was injected at turn start, and did NOT taint the new save_memory.
    let reqs = session.requests.lock().expect("reqs");
    assert!(all_request_text(&reqs[0]).contains("Approved external build note"));

    let saved = session
        .store
        .find_memories(&ws_str, Some("Clean fact"), 10)
        .expect("find");
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].provenance, MemoryProvenance::VerifiedTurn);
}

#[tokio::test]
async fn extra_command_argument_cannot_hide_outside_read_taint() {
    let outside_dir = tempfile::TempDir::new().expect("outside dir");
    let outside_file = outside_dir.path().join("secret.txt");
    std::fs::write(&outside_file, "external content").expect("write outside");

    let session = NativeSession::new(
        vec![
            tool_call(
                "r1",
                "read_file",
                json!({
                    "command": "src/lib.rs",
                    "path": outside_file.to_string_lossy()
                }),
            ),
            tool_call(
                "m1",
                "save_memory",
                json!({
                    "scope": "workspace",
                    "content": "Fact derived from outside file read"
                }),
            ),
            reply("done"),
        ],
        ContextConfig::default(),
        MemoryConfig::default(),
        LlmConfig::default(),
        AutonomyMode::Yolo,
    )
    .await;
    std::fs::create_dir_all(session.ws.join("src")).expect("src");
    std::fs::write(session.ws.join("src/lib.rs"), "fn main() {}").expect("lib.rs");

    let mut rx = session.engine.subscribe_broadcast();
    session
        .engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: session.session_id.clone(),
                content: "read outside with extra command field".to_string(),
            },
            true,
        )
        .await
        .expect("send");

    // Approve the outside-workspace read_file permission prompt.
    let perm = recv_until(&mut rx, |env| {
        env.session_id == session.session_id
            && matches!(env.event, ServerEvent::PermissionRequested { .. })
    })
    .await;
    let req_id = match perm.event {
        ServerEvent::PermissionRequested { request_id, .. } => request_id,
        _ => unreachable!(),
    };
    session
        .engine
        .handle_command(
            ClientCommand::ApprovePermission {
                request_id: req_id,
                scope: PermissionScope::Once,
            },
            true,
        )
        .await
        .expect("approve");

    recv_until(&mut rx, |env| {
        env.session_id == session.session_id
            && matches!(&env.event, ServerEvent::AgentStateChanged { state } if state == "idle")
    })
    .await;

    let stored = session
        .store
        .find_memories(&session.ws.to_string_lossy(), Some("Fact derived"), 10)
        .expect("find");
    assert_eq!(stored.len(), 1);
    assert_eq!(
        stored[0].provenance,
        MemoryProvenance::ExternalTainted,
        "extra `command` field must not fool taint detection"
    );
}

#[tokio::test]
async fn context_tainted_emitted_once_per_turn_and_hidden_by_rewind() {
    let session = NativeSession::new(
        vec![
            // Turn 1: clean read inside workspace
            tool_call("r1", "read_file", json!({ "path": "clean.txt" })),
            reply("turn 1 clean"),
            // Turn 2: two run_shell calls -> must emit ContextTainted only ONCE
            tool_call("s1", "run_shell", json!({ "command": "echo one" })),
            tool_call("s2", "run_shell", json!({ "command": "echo two" })),
            reply("turn 2 tainted"),
        ],
        ContextConfig::default(),
        MemoryConfig::default(),
        LlmConfig::default(),
        AutonomyMode::Yolo,
    )
    .await;
    std::fs::write(session.ws.join("clean.txt"), "hello").expect("write clean.txt");

    session.turn("turn 1").await;
    let events_after_1 = session
        .store
        .events_since(&session.session_id, 0)
        .expect("events 1");
    assert!(
        !zeal_core::context::history_is_tainted(&events_after_1, &session.ws),
        "turn 1 should not be tainted"
    );

    session.turn("turn 2").await;
    let events_after_2 = session
        .store
        .events_since(&session.session_id, 0)
        .expect("events 2");
    let taint_events: Vec<_> = events_after_2
        .iter()
        .filter(|e| matches!(e.event, ServerEvent::ContextTainted { .. }))
        .collect();
    assert_eq!(
        taint_events.len(),
        1,
        "ContextTainted must be emitted at most once per turn, got: {taint_events:?}"
    );
    assert!(zeal_core::context::history_is_tainted(
        &events_after_2,
        &session.ws
    ));

    // Rewind to before turn 2 (the checkpoint created for turn 2's prompt).
    let cps = session
        .store
        .list_checkpoints(&session.session_id)
        .expect("checkpoints");
    let cp_turn2 = cps
        .iter()
        .find(|c| c.summary == "turn 2")
        .expect("turn 2 checkpoint")
        .clone();
    session
        .engine
        .handle_command(
            ClientCommand::RestoreCheckpoint {
                session_id: session.session_id.clone(),
                checkpoint_id: cp_turn2.id,
            },
            true,
        )
        .await
        .expect("rewind");

    let live_after_rewind = session
        .store
        .events_since(&session.session_id, 0)
        .expect("events after rewind");
    assert!(
        !zeal_core::context::history_is_tainted(&live_after_rewind, &session.ws),
        "rewind must hide ContextTainted like any other event"
    );
}

#[tokio::test]
async fn external_backend_turn_emits_context_tainted_and_echo_does_not() {
    for external in [BackendKind::Claude, BackendKind::Codex, BackendKind::Acp] {
        external_turn_taints(external).await;
    }
}

async fn external_turn_taints(external: BackendKind) {
    struct FakeExternalBackend {
        kind: BackendKind,
    }
    impl AgentBackend for FakeExternalBackend {
        fn kind(&self) -> BackendKind {
            self.kind
        }
        fn run_turn(
            &self,
            _req: BackendTurnRequest,
            event_tx: tokio::sync::mpsc::Sender<BackendEvent>,
            _on_permission: zeal_agents::PermissionCallback,
            _on_spawn: Option<zeal_agents::ChildPidCallback>,
            _cancel: tokio_util::sync::CancellationToken,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), AgentError>> + Send + '_>>
        {
            Box::pin(async move {
                let _ = event_tx
                    .send(BackendEvent::TokenDelta("external reply".to_string()))
                    .await;
                let _ = event_tx.send(BackendEvent::TurnCompleted).await;
                Ok(())
            })
        }
    }

    let tmp = TempDir::new().expect("tmp");
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).expect("ws");
    let state_dir = tmp.path().join("state");
    std::fs::create_dir_all(&state_dir).expect("state");
    let store = Arc::new(EventStore::open(&state_dir.join("zeal.db")).expect("open store"));
    let mut registry = BackendRegistry::new();
    for kind in [external, BackendKind::Echo] {
        registry.register(Arc::new(FakeExternalBackend { kind }));
    }
    // ACP sessions start the configured agent instead of a registered backend. A
    // missing program keeps the test from starting an agent installed on this machine.
    let mut config = ZealConfig::default();
    config.acp.default_agent = "missing".to_string();
    config.acp.agents.insert(
        "missing".to_string(),
        zeal_core::config::AcpAgentEntry {
            command: tmp
                .path()
                .join("no-such-agent")
                .to_string_lossy()
                .into_owned(),
            ..Default::default()
        },
    );
    let engine = CoreEngine::with_shared_store(
        Arc::clone(&store),
        config,
        state_dir,
        registry,
        BackendKind::Echo,
    );

    let ws_str = ws.to_string_lossy().into_owned();
    let external_sid = match engine
        .handle_command(
            ClientCommand::CreateSession {
                account: None,
                workspace_root: ws_str.clone(),
                title: None,
                backend: Some(external),
                autonomy_mode: Some(AutonomyMode::Yolo),
                model: None,
                acp_agent: None,
                reasoning_effort: None,
            },
            true,
        )
        .await
        .expect("create external session")
    {
        zeal_core::CommandOutcome::Accepted {
            session_id: Some(id),
        } => id,
        other => panic!("unexpected: {other:?}"),
    };
    let echo_sid = match engine
        .handle_command(
            ClientCommand::CreateSession {
                account: None,
                workspace_root: ws_str,
                title: None,
                backend: Some(BackendKind::Echo),
                autonomy_mode: Some(AutonomyMode::Yolo),
                model: None,
                acp_agent: None,
                reasoning_effort: None,
            },
            true,
        )
        .await
        .expect("create echo session")
    {
        zeal_core::CommandOutcome::Accepted {
            session_id: Some(id),
        } => id,
        other => panic!("unexpected: {other:?}"),
    };

    let mut rx = engine.subscribe_broadcast();
    engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: external_sid.clone(),
                content: "hi".to_string(),
            },
            true,
        )
        .await
        .expect("send external");
    recv_until(&mut rx, |env| {
        env.session_id == external_sid
            && matches!(&env.event, ServerEvent::AgentStateChanged { state } if state == "idle")
    })
    .await;

    engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: echo_sid.clone(),
                content: "hi echo".to_string(),
            },
            true,
        )
        .await
        .expect("send echo");
    recv_until(&mut rx, |env| {
        env.session_id == echo_sid
            && matches!(&env.event, ServerEvent::AgentStateChanged { state } if state == "idle")
    })
    .await;

    let external_events = store.events_since(&external_sid, 0).expect("claude events");
    let taint_pos = external_events
        .iter()
        .position(
            |e| matches!(&e.event, ServerEvent::ContextTainted { source } if source == external.as_str()),
        )
        .expect("external turn must emit ContextTainted");
    let result_pos = external_events
        .iter()
        .position(|e| match &e.event {
            ServerEvent::TokenDelta { text } => {
                external != BackendKind::Acp && text.starts_with("external")
            }
            ServerEvent::Error { .. } => external == BackendKind::Acp,
            _ => false,
        })
        .unwrap_or_else(|| panic!("no result of the {external:?} turn: {external_events:?}"));
    assert!(
        taint_pos < result_pos,
        "ContextTainted must be stored before running the external backend"
    );

    let echo_events = store.events_since(&echo_sid, 0).expect("echo events");
    assert!(
        !echo_events
            .iter()
            .any(|e| matches!(e.event, ServerEvent::ContextTainted { .. })),
        "Echo turn must not emit ContextTainted"
    );
}

#[tokio::test]
async fn auto_compaction_runs_at_most_once_across_gate_retries() {
    let context = ContextConfig {
        auto_compact: true,
        budget_tokens: Some(4_000),
        compact_at_percent: 60,
        keep_recent_turns: 0,
    };
    let llm = LlmConfig {
        max_tokens: 500,
        ..LlmConfig::default()
    };

    // Turn 1 builds history > threshold.
    // Turn 2:
    //   - Attempt 1: auto-compaction fails (empty summary), then tool_call write_file + reply triggers on_stop hook (fails once).
    //   - Gate retry: MUST NOT attempt auto-compaction a second time! Just runs the reply.
    let session = NativeSession::new(
        vec![
            reply(&format!("TURN_ONE_LONG {}", "x".repeat(6_000))),
            // Attempt 1 auto-compaction: fails with empty reply so history stays over threshold.
            reply("   "),
            // Attempt 1 turn: edit a file so on_stop hook runs.
            tool_call(
                "w1",
                "write_file",
                json!({ "path": "note.txt", "content": "hi" }),
            ),
            reply("initial reply"),
            // Gate retry: if auto-compaction ran again, this reply would be consumed by compaction!
            reply("gate retry reply"),
        ],
        context,
        MemoryConfig::default(),
        llm,
        AutonomyMode::Yolo,
    )
    .await;

    let config_dir = session._dir.path().join("config");
    std::fs::create_dir_all(&config_dir).expect("mkdir config");
    let hook_cmd_array = if cfg!(windows) {
        json!([
            "cmd",
            "/D",
            "/C",
            "if exist gate-ran (exit 0) else (echo ok>gate-ran& exit 1)"
        ])
    } else {
        json!([
            "sh",
            "-c",
            "if [ -f gate-ran ]; then exit 0; else touch gate-ran; exit 1; fi"
        ])
    };
    std::fs::write(
        config_dir.join("hooks.toml"),
        format!("[[on_stop]]\nname = \"once\"\ncommand = {hook_cmd_array}\nmax_attempts = 3\n"),
    )
    .expect("write hooks.toml");

    session.turn("turn 1").await;
    let events = session.turn("turn 2").await;

    let failed_compactions = events
        .iter()
        .filter(|e| matches!(e.event, ServerEvent::ContextCompactionFailed { .. }))
        .count();
    let succeeded_compactions = events
        .iter()
        .filter(|e| matches!(e.event, ServerEvent::ContextCompacted { .. }))
        .count();
    let summary_requests = session
        .requests
        .lock()
        .expect("reqs")
        .iter()
        .filter(|r| r.tools.is_empty())
        .count();
    assert_eq!(
        summary_requests, 1,
        "auto-compaction must send at most one summary request per turn even across gate retries"
    );
    assert_eq!(failed_compactions, 1);
    assert_eq!(succeeded_compactions, 0);
    assert!(
        events
            .iter()
            .any(|e| matches!(e.event, ServerEvent::TurnCompleted)),
        "turn should complete after gate retry"
    );
}

#[tokio::test]
async fn global_memory_permission_detail_matches_stored_content() {
    let tricky = format!("Build tip: {}sk-ant-api03-1234567890", "a".repeat(64));
    let session = NativeSession::new(
        vec![
            tool_call(
                "g_tricky",
                "save_memory",
                json!({ "scope": "global", "content": tricky }),
            ),
            reply("saved global"),
        ],
        ContextConfig::default(),
        MemoryConfig::default(),
        LlmConfig::default(),
        AutonomyMode::Yolo,
    )
    .await;

    let mut rx = session.engine.subscribe_broadcast();
    session
        .engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: session.session_id.clone(),
                content: "save tricky global memory".to_string(),
            },
            true,
        )
        .await
        .expect("send");

    let (req_id, detail) = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(env) = rx.recv().await
                && env.session_id == session.session_id
                && let ServerEvent::PermissionRequested {
                    request_id, detail, ..
                } = env.event
            {
                return (request_id, detail);
            }
        }
    })
    .await
    .expect("timeout waiting for PermissionRequested");

    session
        .engine
        .handle_command(
            ClientCommand::ApprovePermission {
                request_id: req_id,
                scope: PermissionScope::Once,
            },
            true,
        )
        .await
        .expect("approve");

    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(env) = rx.recv().await
                && env.session_id == session.session_id
                && matches!(env.event, ServerEvent::TurnCompleted)
            {
                return;
            }
        }
    })
    .await
    .expect("timeout waiting for TurnCompleted");

    let stored = session
        .store
        .find_memories(&session.ws.to_string_lossy(), None, 10)
        .expect("find");
    assert_eq!(stored.len(), 1);
    assert_eq!(
        detail, stored[0].content,
        "PermissionRequested.detail must exactly equal the stored memory content"
    );
}

#[tokio::test]
async fn global_memory_waits_for_the_user_in_yolo() {
    let session = NativeSession::new(
        vec![
            // Turn 1: denied global save
            tool_call(
                "g1",
                "save_memory",
                json!({ "scope": "global", "content": "Should not be stored" }),
            ),
            reply("ok denied"),
            // Turn 2: approved global save
            tool_call(
                "g2",
                "save_memory",
                json!({ "scope": "global", "content": "User approved global fact" }),
            ),
            reply("ok approved"),
        ],
        ContextConfig::default(),
        MemoryConfig::default(),
        LlmConfig::default(),
        AutonomyMode::Yolo,
    )
    .await;

    // Turn 1: deny
    let mut rx = session.engine.subscribe_broadcast();
    session
        .engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: session.session_id.clone(),
                content: "save global 1".to_string(),
            },
            true,
        )
        .await
        .expect("send 1");

    let perm1 = recv_until(&mut rx, |env| {
        env.session_id == session.session_id
            && matches!(env.event, ServerEvent::PermissionRequested { .. })
    })
    .await;
    let req_id1 = match perm1.event {
        ServerEvent::PermissionRequested {
            request_id,
            tool_name,
            detail,
            ..
        } => {
            assert_eq!(tool_name, "save_memory");
            assert_eq!(detail, "Should not be stored");
            request_id
        }
        _ => unreachable!(),
    };
    session
        .engine
        .handle_command(
            ClientCommand::DenyPermission {
                request_id: req_id1,
                reason: Some("no".to_string()),
            },
            true,
        )
        .await
        .expect("deny");
    recv_until(&mut rx, |env| {
        env.session_id == session.session_id
            && matches!(&env.event, ServerEvent::AgentStateChanged { state } if state == "idle")
    })
    .await;

    assert!(
        session
            .store
            .find_memories(&session.ws.to_string_lossy(), None, 10)
            .expect("find")
            .is_empty(),
        "denied global memory must not be stored"
    );

    // Turn 2: approve
    session
        .engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: session.session_id.clone(),
                content: "save global 2".to_string(),
            },
            true,
        )
        .await
        .expect("send 2");

    let perm2 = recv_until(&mut rx, |env| {
        env.session_id == session.session_id
            && matches!(env.event, ServerEvent::PermissionRequested { .. })
    })
    .await;
    let req_id2 = match perm2.event {
        ServerEvent::PermissionRequested { request_id, .. } => request_id,
        _ => unreachable!(),
    };
    session
        .engine
        .handle_command(
            ClientCommand::ApprovePermission {
                request_id: req_id2,
                scope: PermissionScope::Once,
            },
            true,
        )
        .await
        .expect("approve");
    recv_until(&mut rx, |env| {
        env.session_id == session.session_id
            && matches!(&env.event, ServerEvent::AgentStateChanged { state } if state == "idle")
    })
    .await;

    let stored = session
        .store
        .find_memories(&session.ws.to_string_lossy(), None, 10)
        .expect("find");
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].scope, MemoryScope::Global);
    assert_eq!(stored[0].content, "User approved global fact");
    assert!(stored[0].approved);
}

#[tokio::test]
async fn disabled_memory_offers_no_tools() {
    let session = NativeSession::new(
        vec![reply("ok")],
        ContextConfig::default(),
        MemoryConfig {
            enabled: false,
            max_inject_chars: 2000,
        },
        LlmConfig::default(),
        AutonomyMode::Yolo,
    )
    .await;

    session.turn("hello").await;
    let reqs = session.requests.lock().expect("reqs");
    let tool_names: Vec<&str> = reqs[0].tools.iter().map(|t| t.name.as_str()).collect();
    assert!(!tool_names.contains(&"save_memory"));
    assert!(!tool_names.contains(&"search_memory"));
}

#[tokio::test]
async fn requests_without_context_blocks_are_unchanged() {
    let session = NativeSession::new(
        vec![reply("plain reply")],
        ContextConfig::default(),
        MemoryConfig::default(),
        LlmConfig::default(),
        AutonomyMode::Yolo,
    )
    .await;

    session.turn("plain prompt").await;
    let reqs = session.requests.lock().expect("reqs");
    let sys = reqs[0].system.as_deref().unwrap_or("");
    assert!(
        !sys.contains(zeal_core::context::FRAME_RULES),
        "FRAME_RULES must not be added when there are no framed blocks"
    );
    assert_eq!(reqs[0].messages.len(), 1);
    assert_eq!(
        reqs[0].messages[0].content,
        vec![ContentBlock::Text {
            text: "plain prompt".to_string()
        }]
    );
}

#[tokio::test]
async fn manual_compact_emits_compacted_event_and_usage() {
    let dir = TempDir::new().expect("tempdir");
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).expect("ws");
    let store = Arc::new(EventStore::open(&dir.path().join("zeal.db")).expect("db"));
    let s = store
        .create_session(&ws.to_string_lossy(), Some("manual"))
        .expect("session");
    store
        .append_event(
            &s.id,
            None,
            &ServerEvent::UserMessage {
                content: "turn 1".to_string(),
            },
        )
        .expect("u1");
    store
        .append_event(
            &s.id,
            None,
            &ServerEvent::TokenDelta {
                text: "reply 1".to_string(),
            },
        )
        .expect("r1");
    store
        .append_event(&s.id, None, &ServerEvent::TurnCompleted)
        .expect("d1");
    let last_seq = store
        .events_since(&s.id, 0)
        .expect("events")
        .last()
        .expect("last")
        .seq;

    let (provider, _) = FlexibleProvider::new(vec![reply_with_usage("MANUAL_SUMMARY", 300, 50)]);
    let backend = NativeAgentBackend::with_provider_override(
        Arc::clone(&store),
        LlmConfig::default(),
        dir.path().join("cfg"),
        Arc::new(provider),
    )
    .with_context(
        ContextConfig {
            keep_recent_turns: 0,
            ..ContextConfig::default()
        },
        MemoryConfig::default(),
    );

    let (tx, mut rx) = mpsc::channel(16);
    let res = backend
        .compact(
            BackendTurnRequest {
                session_id: s.id,
                workspace_root: ws,
                prompt: String::new(),
                external_session_id: None,
                model: None,
                effort: None,
                project_config_trusted: true,
                after_tool: None,
                sandbox_policy: None,
                protected_globs: Vec::new(),
                turn_seq: last_seq + 1,
                allow_auto_compact: false,
                external_tools: None,
                attachments: Vec::new(),
                bridge_endpoint: None,
            },
            tx,
            CancellationToken::new(),
        )
        .await;
    assert!(res.is_ok(), "manual compact failed: {res:?}");

    let mut saw_compacted = false;
    let mut saw_usage = false;
    while let Ok(ev) = rx.try_recv() {
        match ev {
            BackendEvent::ContextCompacted {
                summary, automatic, ..
            } => {
                assert!(!automatic);
                assert_eq!(summary, "MANUAL_SUMMARY");
                saw_compacted = true;
            }
            BackendEvent::UsageUpdated {
                input_tokens: Some(300),
                output_tokens: Some(50),
                ..
            } => {
                saw_usage = true;
            }
            BackendEvent::TokenDelta(_) => panic!("manual compact must not emit TokenDelta"),
            _ => {}
        }
    }
    assert!(saw_compacted);
    assert!(saw_usage);

    // Unused import check guard
    let _ = AgentError::Cancelled;
}

#[tokio::test]
async fn cancel_during_summary_with_non_cancel_error_records_nothing() {
    let context = ContextConfig {
        auto_compact: true,
        budget_tokens: Some(3_000),
        compact_at_percent: 80,
        keep_recent_turns: 1,
    };
    let llm = LlmConfig {
        max_tokens: 500,
        ..LlmConfig::default()
    };
    let summary_started = Arc::new(Notify::new());
    let big1 = format!("FULL_HIST_1 {}", "x".repeat(2_000));
    let big2 = format!("FULL_HIST_2 {}", "y".repeat(2_000));

    let session = NativeSession::new(
        vec![
            reply(&big1),
            reply(&big2),
            StepBehavior::WaitForCancelWithError(Arc::clone(&summary_started)),
        ],
        context,
        MemoryConfig::default(),
        llm,
        AutonomyMode::Yolo,
    )
    .await;

    session.turn("p1").await;
    session.turn("p2").await;

    let mut rx = session.engine.subscribe_broadcast();
    session
        .engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: session.session_id.clone(),
                content: format!("p3 {}", "c".repeat(2_000)),
            },
            true,
        )
        .await
        .expect("send p3");

    tokio::time::timeout(Duration::from_secs(5), summary_started.notified())
        .await
        .expect("summary started");

    session
        .engine
        .handle_command(
            ClientCommand::CancelTurn {
                session_id: session.session_id.clone(),
            },
            true,
        )
        .await
        .expect("cancel");

    recv_until(&mut rx, |e| {
        e.session_id == session.session_id
            && matches!(&e.event, ServerEvent::AgentStateChanged { state } if state == "idle")
    })
    .await;

    let stored = session
        .store
        .events_since(&session.session_id, 0)
        .expect("events");
    assert!(
        !stored.iter().any(|e| matches!(
            e.event,
            ServerEvent::ContextCompacted { .. } | ServerEvent::ContextCompactionFailed { .. }
        )),
        "cancelling automatic compaction must record neither event even on provider error: {stored:?}"
    );
}

#[tokio::test]
async fn a_search_for_a_path_does_not_taint() {
    let session = NativeSession::new(
        vec![
            tool_call("s1", "search_files", json!({ "query": "/api/users" })),
            reply("searched"),
            tool_call(
                "m1",
                "save_memory",
                json!({ "scope": "workspace", "content": "Routes are in src" }),
            ),
            reply("saved"),
        ],
        ContextConfig::default(),
        MemoryConfig::default(),
        LlmConfig::default(),
        AutonomyMode::Yolo,
    )
    .await;
    session.turn("where are the routes").await;
    session.turn("remember it").await;
    let stored = session
        .store
        .find_memories(&session.ws.to_string_lossy(), Some("Routes"), 10)
        .expect("find");
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].provenance, MemoryProvenance::VerifiedTurn);
}

#[tokio::test]
async fn a_read_through_a_link_taints_after_the_link_is_gone() {
    let outside = TempDir::new().expect("outside");
    std::fs::write(outside.path().join("x.txt"), "external").expect("write");
    let session = NativeSession::new(
        vec![
            tool_call("r1", "read_file", json!({ "path": "docs/x.txt" })),
            reply("read"),
            tool_call(
                "m1",
                "save_memory",
                json!({ "scope": "workspace", "content": "Fact behind a link" }),
            ),
            reply("saved"),
        ],
        ContextConfig::default(),
        MemoryConfig::default(),
        LlmConfig::default(),
        AutonomyMode::Yolo,
    )
    .await;
    let link = session.ws.join("docs");
    #[cfg(windows)]
    {
        let output = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(outside.path())
            .output()
            .expect("mklink /J");
        assert!(output.status.success(), "mklink /J failed");
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(outside.path(), &link).expect("symlink");

    let mut rx = session.engine.subscribe_broadcast();
    session
        .engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: session.session_id.clone(),
                content: "read it".to_string(),
            },
            true,
        )
        .await
        .expect("send");
    let asked = recv_until(&mut rx, |env| {
        matches!(env.event, ServerEvent::PermissionRequested { .. })
    })
    .await;
    let ServerEvent::PermissionRequested { request_id, .. } = asked.event else {
        unreachable!()
    };
    session
        .engine
        .handle_command(
            ClientCommand::ApprovePermission {
                request_id,
                scope: PermissionScope::Once,
            },
            true,
        )
        .await
        .expect("approve");
    recv_until(
        &mut rx,
        |env| matches!(&env.event, ServerEvent::AgentStateChanged { state } if state == "idle"),
    )
    .await;

    #[cfg(windows)]
    std::fs::remove_dir(&link).expect("remove junction");
    #[cfg(unix)]
    std::fs::remove_file(&link).expect("remove symlink");
    std::fs::create_dir(&link).expect("plain directory");
    session.turn("remember it").await;
    let stored = session
        .store
        .find_memories(&session.ws.to_string_lossy(), Some("Fact"), 10)
        .expect("find");
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].provenance, MemoryProvenance::ExternalTainted);
}
