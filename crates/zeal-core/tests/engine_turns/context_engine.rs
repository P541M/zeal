use std::collections::VecDeque;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::{Notify, mpsc};
use tokio_util::sync::CancellationToken;
use zeal_agents::{
    AgentBackend, AgentError, BackendEvent, BackendTurnRequest, ChildPidCallback,
    PermissionCallback,
};
use zeal_core::memory::NewMemory;
use zeal_core::{
    BackendRegistry, CommandOutcome, ContextConfig, CoreEngine, EventStore, LlmConfig,
    MemoryConfig, NativeAgentBackend, RepoMapConfig, ZealConfig,
};
use zeal_llm::{
    ContentBlock, LlmError, LlmMessage, LlmProvider, LlmRequest, LlmStreamEvent, TokenUsage,
};
use zeal_protocol::{
    AutonomyMode, BackendKind, ClientCommand, EventEnvelope, LlmProviderKind, MemoryChange,
    MemoryProvenance, MemoryScope, PinSource, ServerEvent, WorkspaceRef,
};

enum StepBehavior {
    Events(Vec<LlmStreamEvent>),
    Error(String),
    Gate {
        started: Arc<Notify>,
        release: Arc<Notify>,
        reply: String,
    },
    WaitForCancelWithError {
        started: Arc<Notify>,
        error: String,
    },
}

struct ScriptedProvider {
    steps: Mutex<VecDeque<StepBehavior>>,
    captured: Arc<Mutex<Vec<LlmRequest>>>,
}

impl ScriptedProvider {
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

impl LlmProvider for ScriptedProvider {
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
                StepBehavior::Gate {
                    started,
                    release,
                    reply,
                } => {
                    started.notify_one();
                    tokio::select! {
                        () = cancel.cancelled() => Err(LlmError::Cancelled),
                        () = release.notified() => {
                            let _ = tx.send(LlmStreamEvent::TextDelta(reply)).await;
                            let _ = tx.send(LlmStreamEvent::Done).await;
                            Ok(())
                        }
                    }
                }
                StepBehavior::WaitForCancelWithError { started, error } => {
                    started.notify_one();
                    cancel.cancelled().await;
                    Err(LlmError::ApiStatus {
                        status: 502,
                        body: error,
                    })
                }
            }
        })
    }
}

fn reply(text: &str) -> StepBehavior {
    StepBehavior::Events(vec![
        LlmStreamEvent::TextDelta(text.to_string()),
        LlmStreamEvent::Usage(TokenUsage {
            input_tokens: Some(100),
            cached_tokens: Some(10),
            output_tokens: Some(20),
            cost_micros: Some(50),
        }),
        LlmStreamEvent::Done,
    ])
}

fn reply_with_usage(text: &str, input: u64, cached: u64, output: u64, cost: u64) -> StepBehavior {
    StepBehavior::Events(vec![
        LlmStreamEvent::TextDelta(text.to_string()),
        LlmStreamEvent::Usage(TokenUsage {
            input_tokens: Some(input),
            cached_tokens: Some(cached),
            output_tokens: Some(output),
            cost_micros: Some(cost),
        }),
        LlmStreamEvent::Done,
    ])
}

fn all_text(messages: &[LlmMessage]) -> String {
    let mut out = String::new();
    for msg in messages {
        for block in &msg.content {
            if let ContentBlock::Text { text } = block {
                out.push_str(text);
                out.push('\n');
            }
        }
    }
    out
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

async fn collect_until_idle(
    rx: &mut tokio::sync::broadcast::Receiver<EventEnvelope>,
    session_id: &str,
) -> Vec<EventEnvelope> {
    let mut out = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let env = rx.recv().await.expect("broadcast recv");
            if env.session_id != session_id {
                continue;
            }
            let is_idle = matches!(
                &env.event,
                ServerEvent::AgentStateChanged { state } if state == "idle"
            );
            out.push(env);
            if is_idle {
                return out;
            }
        }
    })
    .await
    .expect("timed out waiting for idle")
}

struct TestHarness {
    _tmp: TempDir,
    workspace: std::path::PathBuf,
    store: Arc<EventStore>,
    engine: Arc<CoreEngine>,
}

impl TestHarness {
    fn with_native(
        steps: Vec<StepBehavior>,
        context: ContextConfig,
        with_safety_net: bool,
    ) -> (Self, Arc<Mutex<Vec<LlmRequest>>>) {
        let tmp = TempDir::new().expect("tempdir");
        let workspace = tmp.path().join("ws");
        std::fs::create_dir_all(&workspace).expect("create ws");
        let state_dir = tmp.path().join("state");
        std::fs::create_dir_all(&state_dir).expect("create state");
        let config_dir = tmp.path().join("config");
        std::fs::create_dir_all(&config_dir).expect("create config");

        let store = Arc::new(EventStore::open(&state_dir.join("zeal.db")).expect("open store"));
        let (provider, captured) = ScriptedProvider::new(steps);
        let llm_cfg = LlmConfig {
            default_model: "anthropic/claude-sonnet-4-5".to_string(),
            max_tokens: 1024,
            ..LlmConfig::default()
        };
        let backend = NativeAgentBackend::with_provider_override(
            Arc::clone(&store),
            llm_cfg.clone(),
            config_dir.clone(),
            Arc::new(provider),
        )
        .with_repo_map(RepoMapConfig {
            enabled: false,
            ..RepoMapConfig::default()
        })
        .with_context(context.clone(), MemoryConfig::default());

        let mut registry = BackendRegistry::echo_only();
        registry.register(Arc::new(backend));

        let config = ZealConfig {
            llm: llm_cfg,
            context,
            ..ZealConfig::default()
        };
        let mut engine = CoreEngine::with_shared_store(
            Arc::clone(&store),
            config,
            state_dir,
            registry,
            BackendKind::Native,
        )
        .with_global_hooks(config_dir);
        if with_safety_net {
            engine = engine.with_safety_net();
        }
        (
            Self {
                _tmp: tmp,
                workspace,
                store,
                engine: Arc::new(engine),
            },
            captured,
        )
    }

    async fn create_session(&self, backend: BackendKind) -> String {
        match self
            .engine
            .handle_command(
                ClientCommand::CreateSession {
                    account: None,
                    workspace_root: self.workspace.to_string_lossy().into_owned(),
                    title: Some("test".to_string()),
                    backend: Some(backend),
                    model: None,
                    autonomy_mode: Some(AutonomyMode::AutoWorkspace),
                    acp_agent: None,
                    reasoning_effort: None,
                },
                true,
            )
            .await
            .expect("create session")
        {
            CommandOutcome::Accepted {
                session_id: Some(sid),
            } => sid,
            other => panic!("unexpected create_session outcome: {other:?}"),
        }
    }

    async fn send_and_wait(&self, session_id: &str, content: &str) -> Vec<EventEnvelope> {
        let mut rx = self.engine.subscribe_broadcast();
        let outcome = self
            .engine
            .handle_command(
                ClientCommand::SendMessage {
                    session_id: session_id.to_string(),
                    content: content.to_string(),
                },
                true,
            )
            .await
            .expect("send message");
        assert!(matches!(outcome, CommandOutcome::Accepted { .. }));
        collect_until_idle(&mut rx, session_id).await
    }
}

#[tokio::test]
async fn manual_compaction_runs_between_turns() {
    let context = ContextConfig {
        auto_compact: false,
        keep_recent_turns: 1,
        ..ContextConfig::default()
    };
    let (h, captured) = TestHarness::with_native(
        vec![
            reply("answer one"),
            reply("answer two"),
            reply("Summary of turn one."),
            reply("answer three"),
        ],
        context,
        false,
    );
    let sid = h.create_session(BackendKind::Native).await;
    h.send_and_wait(&sid, "prompt one").await;
    h.send_and_wait(&sid, "prompt two").await;

    let mut rx = h.engine.subscribe_broadcast();
    let outcome = h
        .engine
        .handle_command(
            ClientCommand::CompactSession {
                session_id: sid.clone(),
            },
            true,
        )
        .await
        .expect("compact command");
    assert!(matches!(outcome, CommandOutcome::Accepted { .. }));

    let compact_events = collect_until_idle(&mut rx, &sid).await;
    let states: Vec<&str> = compact_events
        .iter()
        .filter_map(|e| match &e.event {
            ServerEvent::AgentStateChanged { state } => Some(state.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(states, vec!["compacting", "idle"]);

    let compacted: Vec<_> = compact_events
        .iter()
        .filter_map(|e| match &e.event {
            ServerEvent::ContextCompacted {
                summary, automatic, ..
            } => Some((summary.as_str(), *automatic)),
            _ => None,
        })
        .collect();
    assert_eq!(compacted.len(), 1);
    assert!(
        !compacted[0].1,
        "manual compaction must have automatic=false"
    );
    assert!(compacted[0].0.contains("Summary of turn one."));

    h.send_and_wait(&sid, "prompt three").await;
    let reqs = captured.lock().expect("captured");
    let last_text = all_text(&reqs.last().expect("last request").messages);
    assert!(
        last_text.contains("Summary of turn one."),
        "next request must start from summary: {last_text}"
    );
    assert!(
        !last_text.contains("answer one"),
        "covered reply must be omitted: {last_text}"
    );
}

#[tokio::test]
async fn message_queued_behind_a_compaction_is_not_covered() {
    let started_t3 = Arc::new(Notify::new());
    let release_t3 = Arc::new(Notify::new());
    let context = ContextConfig {
        auto_compact: false,
        keep_recent_turns: 1,
        ..ContextConfig::default()
    };
    let (h, captured) = TestHarness::with_native(
        vec![
            reply("answer one"),
            reply("answer two"),
            StepBehavior::Gate {
                started: Arc::clone(&started_t3),
                release: Arc::clone(&release_t3),
                reply: "answer three".to_string(),
            },
            reply("Summary before message four."),
            reply("answer four"),
            reply("answer after rewind"),
        ],
        context,
        true,
    );
    let sid = h.create_session(BackendKind::Native).await;
    h.send_and_wait(&sid, "prompt one").await;
    h.send_and_wait(&sid, "prompt two").await;

    let mut rx = h.engine.subscribe_broadcast();
    h.engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: sid.clone(),
                content: "prompt three".to_string(),
            },
            true,
        )
        .await
        .expect("send turn 3");

    tokio::time::timeout(Duration::from_secs(5), started_t3.notified())
        .await
        .expect("turn 3 started");

    // Queue /compact while turn 3 is running, then queue message 4 behind it.
    let compact_out = h
        .engine
        .handle_command(
            ClientCommand::CompactSession {
                session_id: sid.clone(),
            },
            true,
        )
        .await
        .expect("compact");
    assert!(matches!(compact_out, CommandOutcome::Accepted { .. }));

    let msg4_out = h
        .engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: sid.clone(),
                content: "prompt four unique marker".to_string(),
            },
            true,
        )
        .await
        .expect("send turn 4");
    assert!(matches!(msg4_out, CommandOutcome::Accepted { .. }));

    release_t3.notify_one();

    // Wait for turn 3, compact, and turn 4 to all reach idle.
    let mut idle_count = 0;
    let mut collected = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), async {
        while idle_count < 3 {
            let env = rx.recv().await.expect("recv");
            if env.session_id == sid {
                if matches!(&env.event, ServerEvent::AgentStateChanged { state } if state == "idle")
                {
                    idle_count += 1;
                }
                collected.push(env);
            }
        }
    })
    .await
    .expect("three queued items finish");

    let msg4_seq = h
        .store
        .events_since(&sid, 0)
        .expect("events")
        .into_iter()
        .find_map(|e| match e.event {
            ServerEvent::UserMessage { content } if content == "prompt four unique marker" => {
                Some(e.seq)
            }
            _ => None,
        })
        .expect("msg4 seq");

    let through_seq = collected
        .iter()
        .find_map(|e| match e.event {
            ServerEvent::ContextCompacted { through_seq, .. } => Some(through_seq),
            _ => None,
        })
        .expect("compaction event");

    assert!(
        through_seq < msg4_seq,
        "compaction through_seq ({through_seq}) must be strictly below queued message 4 seq ({msg4_seq})"
    );

    // Rewind to the checkpoint of turn 4 (which was created when turn 4 started, after compaction).
    let checkpoints = h.store.list_checkpoints(&sid).expect("checkpoints");
    let cp4 = checkpoints
        .iter()
        .find(|c| c.turn_seq == msg4_seq)
        .expect("checkpoint for turn 4");
    let rewind_out = h
        .engine
        .handle_command(
            ClientCommand::RestoreCheckpoint {
                session_id: sid.clone(),
                checkpoint_id: cp4.id.clone(),
            },
            true,
        )
        .await
        .expect("rewind");
    assert!(
        matches!(rewind_out, CommandOutcome::Accepted { .. }),
        "expected rewind accepted, got {rewind_out:?}"
    );

    h.send_and_wait(&sid, "prompt five").await;
    let reqs = captured.lock().expect("captured");
    let last_text = all_text(&reqs.last().expect("last req").messages);
    assert!(
        last_text.contains("Summary before message four."),
        "summary must survive rewind to turn 4: {last_text}"
    );
    assert!(
        !last_text.contains("prompt four unique marker"),
        "rewound message 4 must not appear in next request: {last_text}"
    );
}

#[tokio::test]
async fn rewind_is_refused_while_a_compaction_is_queued_or_running() {
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let context = ContextConfig {
        auto_compact: false,
        keep_recent_turns: 1,
        ..ContextConfig::default()
    };
    let (h, _) = TestHarness::with_native(
        vec![
            reply("answer one"),
            reply("answer two"),
            StepBehavior::Gate {
                started: Arc::clone(&started),
                release: Arc::clone(&release),
                reply: "Summary text".to_string(),
            },
        ],
        context,
        true,
    );
    let sid = h.create_session(BackendKind::Native).await;
    h.send_and_wait(&sid, "prompt one").await;
    h.send_and_wait(&sid, "prompt two").await;

    let cp = h
        .store
        .list_checkpoints(&sid)
        .expect("checkpoints")
        .into_iter()
        .next()
        .expect("at least one checkpoint");

    let mut rx = h.engine.subscribe_broadcast();
    h.engine
        .handle_command(
            ClientCommand::CompactSession {
                session_id: sid.clone(),
            },
            true,
        )
        .await
        .expect("compact");
    tokio::time::timeout(Duration::from_secs(5), started.notified())
        .await
        .expect("compaction running");

    let rewind_out = h
        .engine
        .handle_command(
            ClientCommand::RestoreCheckpoint {
                session_id: sid.clone(),
                checkpoint_id: cp.id.clone(),
            },
            true,
        )
        .await
        .expect("rewind");
    assert!(
        matches!(rewind_out, CommandOutcome::Rejected { .. }),
        "rewind must be refused while compacting, got {rewind_out:?}"
    );

    release.notify_one();
    collect_until_idle(&mut rx, &sid).await;
}

#[tokio::test]
async fn cancelled_compaction_leaves_the_session_usable() {
    let started = Arc::new(Notify::new());
    let context = ContextConfig {
        auto_compact: false,
        keep_recent_turns: 1,
        ..ContextConfig::default()
    };
    let (h, _) = TestHarness::with_native(
        vec![
            reply("answer one"),
            reply("answer two"),
            // Provider answers cancel with a non-Cancelled error; must still record neither event.
            StepBehavior::WaitForCancelWithError {
                started: Arc::clone(&started),
                error: "upstream reset".to_string(),
            },
            reply("answer after cancel"),
        ],
        context,
        false,
    );
    let sid = h.create_session(BackendKind::Native).await;
    h.send_and_wait(&sid, "prompt one").await;
    h.send_and_wait(&sid, "prompt two").await;

    let mut rx = h.engine.subscribe_broadcast();
    h.engine
        .handle_command(
            ClientCommand::CompactSession {
                session_id: sid.clone(),
            },
            true,
        )
        .await
        .expect("compact");
    tokio::time::timeout(Duration::from_secs(5), started.notified())
        .await
        .expect("compact started");

    h.engine
        .handle_command(
            ClientCommand::CancelTurn {
                session_id: sid.clone(),
            },
            true,
        )
        .await
        .expect("cancel");

    let events = collect_until_idle(&mut rx, &sid).await;
    assert!(
        !events.iter().any(|e| matches!(
            e.event,
            ServerEvent::ContextCompacted { .. } | ServerEvent::ContextCompactionFailed { .. }
        )),
        "cancelled compaction must record neither ContextCompacted nor ContextCompactionFailed: {events:?}"
    );

    // Session must still be usable for a subsequent turn.
    let turn_events = h.send_and_wait(&sid, "prompt three").await;
    assert!(
        turn_events
            .iter()
            .any(|e| matches!(e.event, ServerEvent::TurnCompleted)),
        "session must remain usable after cancelled compaction"
    );
}

#[tokio::test]
async fn compact_is_rejected_for_other_backends() {
    let (h, _) = TestHarness::with_native(vec![], ContextConfig::default(), false);
    let sid = h.create_session(BackendKind::Echo).await;
    let outcome = h
        .engine
        .handle_command(ClientCommand::CompactSession { session_id: sid }, true)
        .await
        .expect("compact");
    match outcome {
        CommandOutcome::Rejected { reason } => {
            assert!(
                reason.contains("echo manages its own context"),
                "unexpected rejection reason: {reason}"
            );
        }
        other => panic!("expected Rejected, got {other:?}"),
    }
}

#[tokio::test]
async fn failed_compaction_does_not_block_the_queue() {
    let context = ContextConfig {
        auto_compact: false,
        keep_recent_turns: 1,
        ..ContextConfig::default()
    };
    let (h, _) = TestHarness::with_native(
        vec![
            reply("answer one"),
            reply("answer two"),
            StepBehavior::Error("provider 500".to_string()),
            reply("answer three"),
        ],
        context,
        false,
    );
    let sid = h.create_session(BackendKind::Native).await;

    // 1) Nothing to compact: reports ContextCompactionFailed once, goes idle.
    let mut rx = h.engine.subscribe_broadcast();
    h.engine
        .handle_command(
            ClientCommand::CompactSession {
                session_id: sid.clone(),
            },
            true,
        )
        .await
        .expect("compact empty");
    let empty_events = collect_until_idle(&mut rx, &sid).await;
    let empty_fails = empty_events
        .iter()
        .filter(|e| matches!(e.event, ServerEvent::ContextCompactionFailed { .. }))
        .count();
    assert_eq!(empty_fails, 1, "nothing-to-compact must be reported once");

    // 2) Provider failure during compaction does not block a queued message behind it.
    h.send_and_wait(&sid, "prompt one").await;
    h.send_and_wait(&sid, "prompt two").await;

    let mut rx2 = h.engine.subscribe_broadcast();
    h.engine
        .handle_command(
            ClientCommand::CompactSession {
                session_id: sid.clone(),
            },
            true,
        )
        .await
        .expect("compact fail");
    h.engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: sid.clone(),
                content: "prompt three".to_string(),
            },
            true,
        )
        .await
        .expect("queued prompt three");

    let compact_events = collect_until_idle(&mut rx2, &sid).await;
    let fail_count = compact_events
        .iter()
        .filter(|e| matches!(e.event, ServerEvent::ContextCompactionFailed { .. }))
        .count();
    assert_eq!(
        fail_count, 1,
        "failed compaction must be reported once, not twice"
    );

    let turn_events = collect_until_idle(&mut rx2, &sid).await;
    assert!(
        turn_events
            .iter()
            .any(|e| matches!(e.event, ServerEvent::TurnCompleted)),
        "turn queued behind failed compaction must run and complete"
    );
}

#[tokio::test]
async fn every_turn_has_a_ledger_row_before_it_completes() {
    // 1) Native turn with a gate retry: one row with both reports added, visible on TurnCompleted.
    let context = ContextConfig {
        auto_compact: false,
        ..ContextConfig::default()
    };
    let (h, _) = TestHarness::with_native(
        vec![
            StepBehavior::Events(vec![
                LlmStreamEvent::ToolUseComplete {
                    gemini: None,
                    id: "c1".to_string(),
                    name: "write_file".to_string(),
                    input: serde_json::json!({"path": "a.txt", "content": "hi"}),
                },
                LlmStreamEvent::Usage(TokenUsage {
                    input_tokens: Some(40),
                    cached_tokens: Some(5),
                    output_tokens: Some(10),
                    cost_micros: Some(100),
                }),
                LlmStreamEvent::Done,
            ]),
            reply_with_usage("first attempt done", 60, 15, 20, 200),
            reply_with_usage("fixed after gate", 80, 20, 30, 300),
        ],
        context,
        false,
    );

    // Install a global on_stop hook that fails once (when gate-ran doesn't exist), then passes.
    let config_dir = h._tmp.path().join("config");
    let hook_cmd_array = if cfg!(windows) {
        serde_json::json!([
            "cmd",
            "/D",
            "/C",
            "if exist gate-ran (exit 0) else (echo ok>gate-ran& exit 1)"
        ])
    } else {
        serde_json::json!([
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

    let sid = h.create_session(BackendKind::Native).await;
    let mut rx = h.engine.subscribe_broadcast();
    h.engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: sid.clone(),
                content: "write a.txt".to_string(),
            },
            true,
        )
        .await
        .expect("send");

    // Read the ledger immediately upon receiving TurnCompleted (before waiting for idle).
    recv_until(&mut rx, |e| {
        e.session_id == sid && matches!(e.event, ServerEvent::TurnCompleted)
    })
    .await;

    let rows = h.store.usage_totals(Some(&sid), 0).expect("usage_totals");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].backend, BackendKind::Native);
    assert_eq!(rows[0].provider.as_deref(), Some("anthropic"));
    assert_eq!(rows[0].model.as_deref(), Some("claude-sonnet-4-5"));
    assert_eq!(rows[0].turns, 1);
    assert_eq!(rows[0].incomplete_turns, 0);
    assert_eq!(rows[0].input_tokens, Some(180));
    assert_eq!(rows[0].cached_tokens, Some(40));
    assert_eq!(rows[0].output_tokens, Some(60));
    assert_eq!(rows[0].cost_micros, Some(600));

    // 2) Echo backend without usage reports gives NULL tokens and incomplete = 1.
    let echo_sid = h.create_session(BackendKind::Echo).await;
    h.send_and_wait(&echo_sid, "hello echo").await;
    let echo_rows = h
        .store
        .usage_totals(Some(&echo_sid), 0)
        .expect("echo usage");
    assert_eq!(echo_rows.len(), 1);
    assert_eq!(echo_rows[0].backend, BackendKind::Echo);
    assert_eq!(echo_rows[0].turns, 1);
    assert_eq!(echo_rows[0].incomplete_turns, 1);
    assert_eq!(echo_rows[0].input_tokens, None);
    assert_eq!(echo_rows[0].output_tokens, None);
}

struct FailingBackend;

impl AgentBackend for FailingBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Codex
    }

    fn run_turn<'a>(
        &'a self,
        _req: BackendTurnRequest,
        event_tx: mpsc::Sender<BackendEvent>,
        _on_permission: PermissionCallback,
        _on_spawn: Option<ChildPidCallback>,
        _cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>> {
        Box::pin(async move {
            let _ = event_tx
                .send(BackendEvent::UsageUpdated {
                    input_tokens: Some(12),
                    cached_tokens: None,
                    output_tokens: Some(3),
                    cost_micros: None,
                    context_window_tokens: None,
                })
                .await;
            Err(AgentError::Protocol("boom".to_string()))
        })
    }
}

#[tokio::test]
async fn failed_and_cancelled_turns_are_recorded_as_incomplete() {
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let (h, _) = TestHarness::with_native(
        vec![
            StepBehavior::Error("provider error".to_string()),
            StepBehavior::Gate {
                started: Arc::clone(&started),
                release: Arc::clone(&release),
                reply: "never".to_string(),
            },
        ],
        ContextConfig::default(),
        false,
    );
    let sid = h.create_session(BackendKind::Native).await;

    // Failed turn.
    h.send_and_wait(&sid, "fail me").await;

    // Cancelled turn.
    let mut rx = h.engine.subscribe_broadcast();
    h.engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: sid.clone(),
                content: "cancel me".to_string(),
            },
            true,
        )
        .await
        .expect("send cancel");
    tokio::time::timeout(Duration::from_secs(5), started.notified())
        .await
        .expect("started");
    h.engine
        .handle_command(
            ClientCommand::CancelTurn {
                session_id: sid.clone(),
            },
            true,
        )
        .await
        .expect("cancel");
    collect_until_idle(&mut rx, &sid).await;

    // Also test failure during turn setup (invalid global hooks.toml).
    std::fs::write(
        h._tmp.path().join("config").join("hooks.toml"),
        "not valid toml = [",
    )
    .expect("write broken hooks.toml");
    h.send_and_wait(&sid, "setup fail").await;

    let rows = h.store.usage_totals(Some(&sid), 0).expect("usage_totals");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].turns, 3);
    assert_eq!(rows[0].incomplete_turns, 3);

    // Also verify a custom failing backend that reported partial usage is recorded as incomplete.
    let tmp = TempDir::new().expect("tempdir");
    let store = Arc::new(EventStore::open(&tmp.path().join("z.db")).expect("open"));
    let mut reg = BackendRegistry::new();
    reg.register(Arc::new(FailingBackend));
    let engine = CoreEngine::with_shared_store(
        Arc::clone(&store),
        ZealConfig::default(),
        tmp.path().to_path_buf(),
        reg,
        BackendKind::Codex,
    );
    let sid2 = match engine
        .handle_command(
            ClientCommand::CreateSession {
                account: None,
                workspace_root: tmp.path().to_string_lossy().into_owned(),
                title: None,
                backend: Some(BackendKind::Codex),
                model: Some("o4-mini".to_string()),
                autonomy_mode: None,
                acp_agent: None,
                reasoning_effort: None,
            },
            true,
        )
        .await
        .expect("create")
    {
        CommandOutcome::Accepted {
            session_id: Some(s),
        } => s,
        other => panic!("unexpected: {other:?}"),
    };
    let mut rx2 = engine.subscribe_broadcast();
    engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: sid2.clone(),
                content: "hi".to_string(),
            },
            true,
        )
        .await
        .expect("send");
    collect_until_idle(&mut rx2, &sid2).await;
    let rows2 = store.usage_totals(Some(&sid2), 0).expect("usage2");
    assert_eq!(rows2.len(), 1);
    assert_eq!(rows2[0].turns, 1);
    assert_eq!(rows2[0].incomplete_turns, 1);
    assert_eq!(rows2[0].input_tokens, Some(12));
    assert_eq!(rows2[0].output_tokens, Some(3));
}

#[tokio::test]
async fn rewind_keeps_the_ledger() {
    let (h, _) = TestHarness::with_native(
        vec![reply_with_usage("first", 50, 0, 10, 25)],
        ContextConfig::default(),
        true,
    );
    let sid = h.create_session(BackendKind::Native).await;
    h.send_and_wait(&sid, "turn one").await;

    let cp = h
        .store
        .list_checkpoints(&sid)
        .expect("checkpoints")
        .into_iter()
        .next()
        .expect("checkpoint");
    let out = h
        .engine
        .handle_command(
            ClientCommand::RestoreCheckpoint {
                session_id: sid.clone(),
                checkpoint_id: cp.id,
            },
            true,
        )
        .await
        .expect("rewind");
    assert!(matches!(out, CommandOutcome::Accepted { .. }));

    let rows = h.store.usage_totals(Some(&sid), 0).expect("usage");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].turns, 1);
    assert_eq!(rows[0].input_tokens, Some(50));
}

#[tokio::test]
async fn context_commands_need_a_privileged_caller() {
    let (h, _) = TestHarness::with_native(vec![], ContextConfig::default(), false);
    // Make the workspace restricted (untrusted project config) to also verify read-only commands work there.
    let zeal_dir = h.workspace.join(".zeal");
    std::fs::create_dir_all(&zeal_dir).expect("create .zeal");
    std::fs::write(
        zeal_dir.join("config.toml"),
        "[permissions]\nextra_protected_globs = [\"secrets/**\"]\n",
    )
    .expect("write project config");

    let sid = h.create_session(BackendKind::Native).await;

    let privileged_cmds = vec![
        ClientCommand::CompactSession {
            session_id: sid.clone(),
        },
        ClientCommand::PinContext {
            session_id: sid.clone(),
            source: PinSource::Text {
                content: "unpriv".to_string(),
            },
        },
        ClientCommand::UnpinContext {
            session_id: sid.clone(),
            pin_id: "1234".to_string(),
        },
        ClientCommand::SaveMemory {
            session_id: sid.clone(),
            scope: MemoryScope::Workspace,
            content: "unpriv".to_string(),
        },
        ClientCommand::ApproveMemory {
            session_id: sid.clone(),
            memory_id: "1234".to_string(),
        },
        ClientCommand::DeleteMemory {
            session_id: sid.clone(),
            memory_id: "1234".to_string(),
        },
    ];
    for cmd in privileged_cmds {
        let out = h
            .engine
            .handle_command(cmd, false)
            .await
            .expect("unprivileged cmd");
        assert!(
            matches!(out, CommandOutcome::Rejected { .. }),
            "expected Rejected for unprivileged caller, got {out:?}"
        );
    }
    assert!(h.store.pins(&sid).expect("pins").is_empty());
    assert!(
        h.store
            .find_memories(&h.workspace.to_string_lossy(), None, 10)
            .expect("memories")
            .is_empty()
    );

    // Three read-only commands succeed for unprivileged callers AND in a restricted workspace.
    let list_pins = h
        .engine
        .handle_command(
            ClientCommand::ListPins {
                session_id: sid.clone(),
            },
            false,
        )
        .await
        .expect("list pins");
    assert!(matches!(
        list_pins,
        CommandOutcome::Direct(ServerEvent::PinnedContext { .. })
    ));

    let list_mem = h
        .engine
        .handle_command(
            ClientCommand::ListMemories {
                session_id: sid.clone(),
                query: None,
            },
            false,
        )
        .await
        .expect("list memories");
    assert!(matches!(
        list_mem,
        CommandOutcome::Direct(ServerEvent::MemoryList { .. })
    ));

    let usage = h
        .engine
        .handle_command(
            ClientCommand::GetUsage {
                session_id: Some(sid.clone()),
                days: 30,
            },
            false,
        )
        .await
        .expect("get usage");
    assert!(matches!(
        usage,
        CommandOutcome::Direct(ServerEvent::UsageReport { .. })
    ));
}

#[tokio::test]
async fn pinning_respects_global_and_project_globs() {
    let tmp = TempDir::new().expect("tempdir");
    let workspace = tmp.path().join("ws");
    std::fs::create_dir_all(workspace.join("secrets")).expect("secrets dir");
    std::fs::create_dir_all(workspace.join("global_blocked")).expect("global_blocked dir");
    std::fs::create_dir_all(workspace.join(".zeal")).expect(".zeal dir");
    std::fs::write(workspace.join("secrets/a.txt"), "project secret").expect("write secret");
    std::fs::write(workspace.join("global_blocked/b.txt"), "global secret").expect("write global");
    std::fs::write(workspace.join("ok.txt"), "safe note").expect("write ok");
    std::fs::write(workspace.join(".env"), "KEY=1").expect("write .env");
    std::fs::write(
        workspace.join(".zeal/config.toml"),
        "[permissions]\nextra_protected_globs = [\"secrets/**\"]\n",
    )
    .expect("write project config");

    let store = Arc::new(EventStore::open(&tmp.path().join("zeal.db")).expect("open"));
    let mut config = ZealConfig::default();
    config
        .permissions
        .extra_protected_globs
        .push("global_blocked/**".to_string());
    let engine = CoreEngine::with_shared_store(
        Arc::clone(&store),
        config,
        tmp.path().to_path_buf(),
        BackendRegistry::echo_only(),
        BackendKind::Echo,
    );
    let sid = match engine
        .handle_command(
            ClientCommand::CreateSession {
                account: None,
                workspace_root: workspace.to_string_lossy().into_owned(),
                title: None,
                backend: Some(BackendKind::Echo),
                model: None,
                autonomy_mode: None,
                acp_agent: None,
                reasoning_effort: None,
            },
            true,
        )
        .await
        .expect("create")
    {
        CommandOutcome::Accepted {
            session_id: Some(s),
        } => s,
        other => panic!("unexpected: {other:?}"),
    };

    // Even in an untrusted workspace, built-in protected paths (.env) and global globs are refused.
    for blocked in [".env", "global_blocked/b.txt"] {
        let out = engine
            .handle_command(
                ClientCommand::PinContext {
                    session_id: sid.clone(),
                    source: PinSource::File {
                        path: blocked.to_string(),
                    },
                },
                true,
            )
            .await
            .expect("pin blocked");
        assert!(
            matches!(out, CommandOutcome::Rejected { .. }),
            "expected {blocked} to be refused, got {out:?}"
        );
    }

    // Trust the project config so its protected_globs take effect.
    let trust_status = engine
        .handle_command(
            ClientCommand::GetWorkspaceTrust {
                workspace: WorkspaceRef::Session {
                    session_id: sid.clone(),
                },
            },
            true,
        )
        .await
        .expect("get trust");
    let sha = match trust_status {
        CommandOutcome::Direct(ServerEvent::WorkspaceTrustStatus {
            bundle_sha256: Some(sha),
            ..
        }) => sha,
        other => panic!("expected bundle hash, got {other:?}"),
    };
    engine
        .handle_command(
            ClientCommand::TrustWorkspace {
                workspace: WorkspaceRef::Session {
                    session_id: sid.clone(),
                },
                bundle_sha256: sha,
            },
            true,
        )
        .await
        .expect("grant trust");

    let proj_blocked = engine
        .handle_command(
            ClientCommand::PinContext {
                session_id: sid.clone(),
                source: PinSource::File {
                    path: "secrets/a.txt".to_string(),
                },
            },
            true,
        )
        .await
        .expect("pin project blocked");
    assert!(
        matches!(proj_blocked, CommandOutcome::Rejected { .. }),
        "project glob must block pinning secrets/a.txt: {proj_blocked:?}"
    );

    // Allowed file succeeds and can be unpinned.
    let ok_pin = engine
        .handle_command(
            ClientCommand::PinContext {
                session_id: sid.clone(),
                source: PinSource::File {
                    path: "ok.txt".to_string(),
                },
            },
            true,
        )
        .await
        .expect("pin ok");
    let pin_id = match ok_pin {
        CommandOutcome::Direct(ServerEvent::PinnedContext { pins, .. }) => {
            assert_eq!(pins.len(), 1);
            pins[0].id.clone()
        }
        other => panic!("expected PinnedContext, got {other:?}"),
    };
    let unpinned = engine
        .handle_command(
            ClientCommand::UnpinContext {
                session_id: sid.clone(),
                pin_id: pin_id[..6].to_string(),
            },
            true,
        )
        .await
        .expect("unpin");
    match unpinned {
        CommandOutcome::Direct(ServerEvent::PinnedContext { pins, .. }) => {
            assert!(pins.is_empty());
        }
        other => panic!("expected empty PinnedContext, got {other:?}"),
    }
    let _ = Path::new("ok.txt");
}

#[tokio::test]
async fn user_memory_is_saved_approved_and_deleted() {
    let (h, _) = TestHarness::with_native(vec![], ContextConfig::default(), false);
    let sid = h.create_session(BackendKind::Native).await;

    // Save a user memory.
    let saved = h
        .engine
        .handle_command(
            ClientCommand::SaveMemory {
                session_id: sid.clone(),
                scope: MemoryScope::Global,
                content: "always run cargo test before commit".to_string(),
            },
            true,
        )
        .await
        .expect("save memory");
    let user_mem_id = match saved {
        CommandOutcome::Direct(ServerEvent::MemoryChanged {
            change: MemoryChange::Saved,
            memory,
        }) => {
            assert_eq!(memory.scope, MemoryScope::Global);
            assert_eq!(memory.provenance, MemoryProvenance::User);
            assert!(memory.approved);
            memory.id
        }
        other => panic!("expected MemoryChanged::Saved, got {other:?}"),
    };

    // Seed a tainted workspace memory to approve through the command.
    let tainted = h
        .store
        .save_memory(&NewMemory {
            scope: MemoryScope::Workspace,
            workspace_root: &h.workspace.to_string_lossy(),
            content: "workspace uses mold linker",
            provenance: MemoryProvenance::ExternalTainted,
            approved_by_user: false,
            source_session_id: Some(&sid),
        })
        .expect("seed tainted");
    assert!(!tainted.approved);

    let approved = h
        .engine
        .handle_command(
            ClientCommand::ApproveMemory {
                session_id: sid.clone(),
                memory_id: tainted.id[..8].to_string(),
            },
            true,
        )
        .await
        .expect("approve memory");
    match approved {
        CommandOutcome::Direct(ServerEvent::MemoryChanged {
            change: MemoryChange::Approved,
            memory,
        }) => {
            assert!(memory.approved);
            assert_eq!(memory.provenance, MemoryProvenance::ExternalTainted);
        }
        other => panic!("expected MemoryChanged::Approved, got {other:?}"),
    }

    // List with query finds the matching memory.
    let listed = h
        .engine
        .handle_command(
            ClientCommand::ListMemories {
                session_id: sid.clone(),
                query: Some("mold".to_string()),
            },
            true,
        )
        .await
        .expect("list memories");
    match listed {
        CommandOutcome::Direct(ServerEvent::MemoryList { memories }) => {
            assert_eq!(memories.len(), 1);
            assert_eq!(memories[0].id, tainted.id);
        }
        other => panic!("expected MemoryList, got {other:?}"),
    }

    // Delete the user memory.
    let deleted = h
        .engine
        .handle_command(
            ClientCommand::DeleteMemory {
                session_id: sid.clone(),
                memory_id: user_mem_id[..8].to_string(),
            },
            true,
        )
        .await
        .expect("delete memory");
    match deleted {
        CommandOutcome::Direct(ServerEvent::MemoryChanged {
            change: MemoryChange::Deleted,
            memory,
        }) => {
            assert_eq!(memory.id, user_mem_id);
        }
        other => panic!("expected MemoryChanged::Deleted, got {other:?}"),
    }
}

#[tokio::test]
async fn a_summary_request_without_a_report_leaves_a_gap_in_the_usage() {
    let manual = ContextConfig {
        auto_compact: false,
        keep_recent_turns: 0,
        ..ContextConfig::default()
    };
    let (h, _) = TestHarness::with_native(
        vec![
            reply_with_usage("one", 10, 0, 5, 1),
            StepBehavior::Error("provider 500".to_string()),
        ],
        manual,
        false,
    );
    let sid = h.create_session(BackendKind::Native).await;
    h.send_and_wait(&sid, "prompt one").await;
    assert!(!h.store.usage_totals(Some(&sid), 0).expect("totals")[0].has_gaps);
    let mut rx = h.engine.subscribe_broadcast();
    h.engine
        .handle_command(
            ClientCommand::CompactSession {
                session_id: sid.clone(),
            },
            true,
        )
        .await
        .expect("compact");
    let events = collect_until_idle(&mut rx, &sid).await;
    assert!(
        !events
            .iter()
            .any(|env| matches!(env.event, ServerEvent::UsageUpdated { .. })),
        "nothing was reported"
    );
    let rows = h.store.usage_totals(Some(&sid), 0).expect("totals");
    assert_eq!((rows[0].turns, rows[0].incomplete_turns), (1, 0));
    assert_eq!(rows[0].input_tokens, Some(10));
    assert!(rows[0].has_gaps);

    let automatic = ContextConfig {
        budget_tokens: Some(4_000),
        keep_recent_turns: 0,
        ..ContextConfig::default()
    };
    let (h, _) = TestHarness::with_native(
        vec![
            reply_with_usage(&"x".repeat(9_000), 10, 0, 5, 1),
            StepBehavior::Error("provider 500".to_string()),
            reply_with_usage("two", 10, 0, 5, 1),
        ],
        automatic,
        false,
    );
    let sid = h.create_session(BackendKind::Native).await;
    h.send_and_wait(&sid, "prompt one").await;
    let events = h.send_and_wait(&sid, "prompt two").await;
    assert!(
        events
            .iter()
            .any(|env| matches!(env.event, ServerEvent::ContextCompactionFailed { .. }))
    );
    let rows = h.store.usage_totals(Some(&sid), 0).expect("totals");
    assert_eq!((rows[0].turns, rows[0].incomplete_turns), (2, 1));
    assert!(rows[0].has_gaps);
}
