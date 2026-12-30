use serde_json::json;
use std::collections::VecDeque;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use zeal_agents::{
    AgentBackend, AgentError, BackendEvent, BackendTurnRequest, ChildPidCallback, ExternalToolDef,
    ExternalToolOutput, ExternalToolSet, ExternalTools, PermissionCallback, ToolImage,
};
use zeal_core::{
    BackendRegistry, CoreEngine, EventStore, LlmConfig, NativeAgentBackend, PermissionBroker,
    ToolActionKind, ZealConfig,
};
use zeal_llm::{
    ContentBlock, LlmError, LlmProvider, LlmRequest, LlmStreamEvent, MessageRole, TokenUsage,
};
use zeal_protocol::{
    AutonomyMode, BackendKind, ClientCommand, EventEnvelope, LlmProviderKind, PermissionScope,
    ServerEvent,
};

struct ScriptedProvider {
    steps: Mutex<VecDeque<Vec<LlmStreamEvent>>>,
    captured: Arc<Mutex<Vec<LlmRequest>>>,
}

impl ScriptedProvider {
    fn new(steps: Vec<Vec<LlmStreamEvent>>) -> (Self, Arc<Mutex<Vec<LlmRequest>>>) {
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
        _cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<(), LlmError>> + Send + 'a>> {
        Box::pin(async move {
            self.captured.lock().expect("captured").push(req);
            let next_step = self
                .steps
                .lock()
                .expect("steps")
                .pop_front()
                .unwrap_or_else(|| vec![LlmStreamEvent::Done]);
            for ev in next_step {
                let _ = tx.send(ev).await;
            }
            Ok(())
        })
    }
}

async fn recv_until<F>(
    rx: &mut tokio::sync::broadcast::Receiver<EventEnvelope>,
    mut predicate: F,
) -> EventEnvelope
where
    F: FnMut(&EventEnvelope) -> bool,
{
    tokio::time::timeout(Duration::from_secs(60), async {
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

#[tokio::test]
async fn native_agent_reads_edits_file_and_completes_through_permission_broker() {
    let ws = TempDir::new().expect("ws");
    let state = TempDir::new().expect("state");
    let cfg_dir = TempDir::new().expect("cfg");
    let file_path = ws.path().join("hello.txt");
    std::fs::write(&file_path, "hello world\n").expect("seed");

    let (provider, captured) = ScriptedProvider::new(vec![
        vec![
            LlmStreamEvent::ModelReported("claude-sonnet-4-6-20260101".into()),
            LlmStreamEvent::ThinkingSignature("opaque-signature".into()),
            LlmStreamEvent::ToolUseComplete {
                gemini: None,
                id: "t1".into(),
                name: "read_file".into(),
                input: json!({ "path": "hello.txt" }),
            },
            LlmStreamEvent::Usage(TokenUsage {
                input_tokens: Some(10),
                cached_tokens: Some(0),
                output_tokens: Some(5),
                cost_micros: Some(100),
            }),
            LlmStreamEvent::Done,
        ],
        vec![
            LlmStreamEvent::ToolUseComplete {
                gemini: None,
                id: "t2".into(),
                name: "edit_file".into(),
                input: json!({
                    "path": "hello.txt",
                    "old_text": "world",
                    "new_text": "zeal"
                }),
            },
            LlmStreamEvent::Done,
        ],
        vec![
            LlmStreamEvent::TextDelta("Updated hello.txt!".into()),
            LlmStreamEvent::Done,
        ],
    ]);

    let store = Arc::new(EventStore::open(&state.path().join("zeal.db")).expect("db"));
    let mut reg = BackendRegistry::new();
    reg.register(Arc::new(NativeAgentBackend::with_provider_override(
        Arc::clone(&store),
        LlmConfig::default(),
        cfg_dir.path().to_path_buf(),
        Arc::new(provider),
    )));
    let engine = CoreEngine::with_shared_store(
        store,
        ZealConfig::default(),
        state.path().to_path_buf(),
        reg,
        BackendKind::Native,
    );
    let mut rx = engine.subscribe_broadcast();

    let created = engine
        .handle_command(
            ClientCommand::CreateSession {
                account: None,
                workspace_root: ws.path().to_string_lossy().into_owned(),
                title: Some("native-test".into()),
                backend: Some(BackendKind::Native),
                model: None,
                autonomy_mode: Some(AutonomyMode::Supervised),
                acp_agent: None,
                reasoning_effort: None,
            },
            true,
        )
        .await
        .expect("create");
    let sid = match created {
        zeal_core::CommandOutcome::Accepted {
            session_id: Some(id),
        } => id,
        other => panic!("unexpected outcome: {other:?}"),
    };

    engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: sid.clone(),
                content: "Change world to zeal".into(),
            },
            true,
        )
        .await
        .expect("send");

    // Supervised mode auto-allows read_file and asks for edit_file.
    let perm_env = recv_until(&mut rx, |env| {
        env.session_id == sid && matches!(env.event, ServerEvent::PermissionRequested { .. })
    })
    .await;
    let req_id = match perm_env.event {
        ServerEvent::PermissionRequested {
            request_id,
            tool_name,
            ..
        } => {
            assert_eq!(tool_name, "edit_file");
            request_id
        }
        _ => unreachable!(),
    };

    engine
        .handle_command(
            ClientCommand::ApprovePermission {
                request_id: req_id,
                scope: PermissionScope::Once,
            },
            true,
        )
        .await
        .expect("approve");

    let mut reply = String::new();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let env = rx.recv().await.expect("recv");
            if env.session_id != sid {
                continue;
            }
            match env.event {
                ServerEvent::TokenDelta { text } => reply.push_str(&text),
                ServerEvent::TurnCompleted => break,
                _ => {}
            }
        }
    })
    .await
    .expect("turn completed");

    let persisted = engine.events_since(&sid, 0).await.expect("events_since");
    let saw_usage = persisted
        .iter()
        .any(|env| matches!(env.event, ServerEvent::UsageUpdated { .. }));
    let report = persisted
        .iter()
        .find_map(|env| match &env.event {
            ServerEvent::ModelReported { report } => Some(report.clone()),
            _ => None,
        })
        .expect("expected persisted ModelReported event");
    assert_eq!(
        report.requested.as_deref(),
        Some(ZealConfig::default().llm.default_model.as_str())
    );
    assert_eq!(report.model, "claude-sonnet-4-6-20260101");
    assert_eq!(reply, "Updated hello.txt!");
    assert!(saw_usage, "expected persisted UsageUpdated event");
    assert_eq!(
        std::fs::read_to_string(&file_path).expect("read"),
        "hello zeal\n"
    );

    // Ensure second LLM call received the read_file content + sha256.
    let reqs = captured.lock().expect("captured");
    assert_eq!(reqs.len(), 3);
    assert!(
        reqs[1]
            .messages
            .iter()
            .flat_map(|m| &m.content)
            .any(|block| {
                matches!(block, ContentBlock::Thinking { text, signature: Some(signature) }
            if text.is_empty() && signature == "opaque-signature")
            })
    );
    assert!(reqs[1].messages.iter().any(|m| {
        m.content.iter().any(|b| match b {
            ContentBlock::ToolResult {
                tool_use_id,
                content,
                is_error: false,
            } => {
                tool_use_id == "t1" && content.contains("hello world") && content.contains("sha256")
            }
            _ => false,
        })
    }));
}

#[tokio::test]
async fn native_agent_feeds_permission_denial_back_to_llm_without_executing_tool() {
    let ws = TempDir::new().expect("ws");
    let state = TempDir::new().expect("state");
    let cfg_dir = TempDir::new().expect("cfg");
    let blocked_path = ws.path().join("blocked.txt");

    let (provider, captured) = ScriptedProvider::new(vec![
        vec![
            LlmStreamEvent::ToolUseComplete {
                gemini: None,
                id: "w1".into(),
                name: "write_file".into(),
                input: json!({ "path": "blocked.txt", "content": "nope" }),
            },
            LlmStreamEvent::Done,
        ],
        vec![
            LlmStreamEvent::TextDelta("Understood, skipped write.".into()),
            LlmStreamEvent::Done,
        ],
    ]);

    let store = Arc::new(EventStore::open(&state.path().join("zeal.db")).expect("db"));
    let mut reg = BackendRegistry::new();
    reg.register(Arc::new(NativeAgentBackend::with_provider_override(
        Arc::clone(&store),
        LlmConfig::default(),
        cfg_dir.path().to_path_buf(),
        Arc::new(provider),
    )));
    let engine = CoreEngine::with_shared_store(
        store,
        ZealConfig::default(),
        state.path().to_path_buf(),
        reg,
        BackendKind::Native,
    );
    let mut rx = engine.subscribe_broadcast();

    let created = engine
        .handle_command(
            ClientCommand::CreateSession {
                account: None,
                workspace_root: ws.path().to_string_lossy().into_owned(),
                title: None,
                backend: Some(BackendKind::Native),
                model: None,
                autonomy_mode: Some(AutonomyMode::Supervised),
                acp_agent: None,
                reasoning_effort: None,
            },
            true,
        )
        .await
        .expect("create");
    let sid = match created {
        zeal_core::CommandOutcome::Accepted {
            session_id: Some(id),
        } => id,
        _ => panic!("expected accepted"),
    };

    engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: sid.clone(),
                content: "Write blocked.txt".into(),
            },
            true,
        )
        .await
        .expect("send");

    let perm_env = recv_until(&mut rx, |env| {
        env.session_id == sid && matches!(env.event, ServerEvent::PermissionRequested { .. })
    })
    .await;
    let req_id = match perm_env.event {
        ServerEvent::PermissionRequested { request_id, .. } => request_id,
        _ => unreachable!(),
    };

    engine
        .handle_command(
            ClientCommand::DenyPermission {
                request_id: req_id,
                reason: Some("user declined".into()),
            },
            true,
        )
        .await
        .expect("deny");

    recv_until(&mut rx, |env| {
        env.session_id == sid && matches!(env.event, ServerEvent::TurnCompleted)
    })
    .await;

    assert!(!blocked_path.exists(), "denied tool must NEVER execute");
    let reqs = captured.lock().expect("captured");
    assert_eq!(reqs.len(), 2);
    assert!(reqs[1].messages.iter().any(|m| {
        m.content.iter().any(|b| match b {
            ContentBlock::ToolResult {
                tool_use_id,
                content,
                is_error: true,
            } => tool_use_id == "w1" && content.to_ascii_lowercase().contains("denied"),
            _ => false,
        })
    }));
}

#[tokio::test]
async fn native_agent_loads_skill_on_demand_and_enforces_max_steps() {
    let ws = TempDir::new().expect("ws");
    let state = TempDir::new().expect("state");
    let cfg_dir = TempDir::new().expect("cfg");
    std::fs::create_dir_all(ws.path().join(".zeal/skills/demo")).expect("skill dir");
    std::fs::write(
        ws.path().join(".zeal/skills/demo/SKILL.md"),
        "---\nname: demo\ndescription: Demo skill\n---\n\nLOADED_SKILL_SECRET_BODY\n",
    )
    .expect("SKILL.md");

    // 1. load_skill works without asking permission
    let (skill_provider, skill_captured) = ScriptedProvider::new(vec![
        vec![
            LlmStreamEvent::ToolUseComplete {
                gemini: None,
                id: "s1".into(),
                name: "load_skill".into(),
                input: json!({ "name": "demo" }),
            },
            LlmStreamEvent::Done,
        ],
        vec![
            LlmStreamEvent::TextDelta("Loaded demo.".into()),
            LlmStreamEvent::Done,
        ],
    ]);

    let store = Arc::new(EventStore::open(&state.path().join("zeal.db")).expect("db"));
    // Skills of a repository are loaded only once the user trusts it.
    let root = ws.path().to_string_lossy().into_owned();
    let review = zeal_core::WorkspaceTrust::evaluate(&store, &root);
    assert!(review.state.is_restricted());
    let sha = review.bundle_sha256.expect("hash");
    zeal_core::WorkspaceTrust::grant(&store, &root, &sha).expect("trust");
    let mut reg = BackendRegistry::new();
    reg.register(Arc::new(NativeAgentBackend::with_provider_override(
        Arc::clone(&store),
        LlmConfig {
            max_steps: 5,
            ..LlmConfig::default()
        },
        cfg_dir.path().to_path_buf(),
        Arc::new(skill_provider),
    )));
    let engine = CoreEngine::with_shared_store(
        Arc::clone(&store),
        ZealConfig::default(),
        state.path().to_path_buf(),
        reg,
        BackendKind::Native,
    );
    let mut rx = engine.subscribe_broadcast();

    let sid = match engine
        .handle_command(
            ClientCommand::CreateSession {
                account: None,
                workspace_root: ws.path().to_string_lossy().into_owned(),
                title: None,
                backend: Some(BackendKind::Native),
                model: None,
                autonomy_mode: Some(AutonomyMode::Supervised),
                acp_agent: None,
                reasoning_effort: None,
            },
            true,
        )
        .await
        .expect("create")
    {
        zeal_core::CommandOutcome::Accepted {
            session_id: Some(id),
        } => id,
        _ => panic!("expected accepted"),
    };

    engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: sid.clone(),
                content: "Load demo skill".into(),
            },
            true,
        )
        .await
        .expect("send");

    recv_until(&mut rx, |env| {
        env.session_id == sid && matches!(env.event, ServerEvent::TurnCompleted)
    })
    .await;

    {
        let reqs = skill_captured.lock().expect("cap");
        assert_eq!(reqs.len(), 2);
        assert!(
            reqs[0]
                .system
                .as_deref()
                .is_some_and(|s| !s.contains("LOADED_SKILL_SECRET_BODY"))
        );
        assert!(reqs[1].messages.iter().any(|m| {
            m.content.iter().any(|b| match b {
                ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    is_error: false,
                } => tool_use_id == "s1" && content.contains("LOADED_SKILL_SECRET_BODY"),
                _ => false,
            })
        }));
    }

    // 2. Infinite loop stops cleanly at max_steps = 2
    let loop_steps = (0..10)
        .map(|i| {
            vec![
                LlmStreamEvent::ToolUseComplete {
                    gemini: None,
                    id: format!("l{i}"),
                    name: "list_files".into(),
                    input: json!({}),
                },
                LlmStreamEvent::Done,
            ]
        })
        .collect();
    let (loop_provider, loop_captured) = ScriptedProvider::new(loop_steps);
    let state2 = TempDir::new().expect("state2");
    let store2 = Arc::new(EventStore::open(&state2.path().join("zeal.db")).expect("db2"));
    let mut reg2 = BackendRegistry::new();
    reg2.register(Arc::new(NativeAgentBackend::with_provider_override(
        Arc::clone(&store2),
        LlmConfig {
            max_steps: 2,
            ..LlmConfig::default()
        },
        cfg_dir.path().to_path_buf(),
        Arc::new(loop_provider),
    )));
    let engine2 = CoreEngine::with_shared_store(
        store2,
        ZealConfig::default(),
        state2.path().to_path_buf(),
        reg2,
        BackendKind::Native,
    );
    let mut rx2 = engine2.subscribe_broadcast();
    let sid2 = match engine2
        .handle_command(
            ClientCommand::CreateSession {
                account: None,
                workspace_root: ws.path().to_string_lossy().into_owned(),
                title: None,
                backend: Some(BackendKind::Native),
                model: None,
                autonomy_mode: Some(AutonomyMode::Supervised),
                acp_agent: None,
                reasoning_effort: None,
            },
            true,
        )
        .await
        .expect("create2")
    {
        zeal_core::CommandOutcome::Accepted {
            session_id: Some(id),
        } => id,
        _ => panic!("expected accepted"),
    };
    engine2
        .handle_command(
            ClientCommand::SendMessage {
                session_id: sid2.clone(),
                content: "Loop forever".into(),
            },
            true,
        )
        .await
        .expect("send2");
    let err_env = recv_until(&mut rx2, |env| {
        env.session_id == sid2 && matches!(env.event, ServerEvent::Error { .. })
    })
    .await;
    assert!(
        matches!(err_env.event, ServerEvent::Error { ref message } if message.contains("max_steps"))
    );
    assert_eq!(loop_captured.lock().expect("cap2").len(), 2);
}

#[tokio::test]
async fn native_agent_reconstructs_conversation_history_on_second_turn() {
    let ws = TempDir::new().expect("ws");
    let state = TempDir::new().expect("state");
    let cfg_dir = TempDir::new().expect("cfg");

    let (provider, captured) = ScriptedProvider::new(vec![
        vec![
            LlmStreamEvent::TextDelta("First answer.".into()),
            LlmStreamEvent::Done,
        ],
        vec![
            LlmStreamEvent::TextDelta("Second answer.".into()),
            LlmStreamEvent::Done,
        ],
    ]);

    let store = Arc::new(EventStore::open(&state.path().join("zeal.db")).expect("db"));
    let mut reg = BackendRegistry::new();
    reg.register(Arc::new(NativeAgentBackend::with_provider_override(
        Arc::clone(&store),
        LlmConfig::default(),
        cfg_dir.path().to_path_buf(),
        Arc::new(provider),
    )));
    let engine = CoreEngine::with_shared_store(
        store,
        ZealConfig::default(),
        state.path().to_path_buf(),
        reg,
        BackendKind::Native,
    );
    let mut rx = engine.subscribe_broadcast();

    let sid = match engine
        .handle_command(
            ClientCommand::CreateSession {
                account: None,
                workspace_root: ws.path().to_string_lossy().into_owned(),
                title: None,
                backend: Some(BackendKind::Native),
                model: None,
                autonomy_mode: Some(AutonomyMode::Supervised),
                acp_agent: None,
                reasoning_effort: None,
            },
            true,
        )
        .await
        .expect("create")
    {
        zeal_core::CommandOutcome::Accepted {
            session_id: Some(id),
        } => id,
        _ => panic!("expected accepted"),
    };

    engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: sid.clone(),
                content: "First question".into(),
            },
            true,
        )
        .await
        .expect("send1");
    recv_until(&mut rx, |env| {
        env.session_id == sid && matches!(env.event, ServerEvent::TurnCompleted)
    })
    .await;

    engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: sid.clone(),
                content: "Second question".into(),
            },
            true,
        )
        .await
        .expect("send2");
    recv_until(&mut rx, |env| {
        env.session_id == sid && matches!(env.event, ServerEvent::TurnCompleted)
    })
    .await;

    let reqs = captured.lock().expect("cap");
    assert_eq!(reqs.len(), 2);
    // Turn 1 must not duplicate the already-persisted trailing UserMessage.
    assert_eq!(reqs[0].messages.len(), 1);
    assert_eq!(reqs[0].messages[0].role, MessageRole::User);
    // Turn 2 must carry Turn 1 user + Turn 1 assistant + Turn 2 user.
    assert_eq!(reqs[1].messages.len(), 3);
    assert!(matches!(
        &reqs[1].messages[0].content[0],
        ContentBlock::Text { text } if text == "First question"
    ));
    assert_eq!(reqs[1].messages[1].role, MessageRole::Assistant);
    assert!(matches!(
        &reqs[1].messages[1].content[0],
        ContentBlock::Text { text } if text == "First answer."
    ));
    assert!(matches!(
        &reqs[1].messages[2].content[0],
        ContentBlock::Text { text } if text == "Second question"
    ));
}

#[test]
fn classify_tool_handles_native_claude_and_codex_paths() {
    let ws = Path::new("C:\\repo");
    assert_eq!(
        PermissionBroker::classify_tool("read_file", &json!({ "path": "a.rs" }), ws).0,
        ToolActionKind::Read
    );
    assert_eq!(
        PermissionBroker::classify_tool("load_skill", &json!({ "name": "demo" }), ws).0,
        ToolActionKind::Read
    );
    assert_eq!(
        PermissionBroker::classify_tool("search_files", &json!({ "query": "foo" }), ws).0,
        ToolActionKind::Search
    );
    assert_eq!(
        PermissionBroker::classify_tool("list_files", &json!({}), ws).0,
        ToolActionKind::Search
    );
    assert_eq!(
        PermissionBroker::classify_tool("edit_file", &json!({ "path": "a.rs" }), ws).0,
        ToolActionKind::Edit
    );
    assert_eq!(
        PermissionBroker::classify_tool("write_file", &json!({ "path": "a.rs" }), ws).0,
        ToolActionKind::Edit
    );
    let (shell_act, _, cmd) =
        PermissionBroker::classify_tool("run_shell", &json!({ "command": "cargo test" }), ws);
    assert_eq!(shell_act, ToolActionKind::Shell);
    assert_eq!(cmd.as_deref(), Some("cargo test"));

    // Codex Edit approval carries `paths: [...]` array.
    let (codex_act, codex_paths, _) =
        PermissionBroker::classify_tool("Edit", &json!({ "paths": [".env", "src/lib.rs"] }), ws);
    assert_eq!(codex_act, ToolActionKind::Edit);
    assert_eq!(codex_paths.len(), 2);
    assert!(codex_paths[0].ends_with(".env"));
    assert!(codex_paths[1].ends_with("src/lib.rs") || codex_paths[1].ends_with("src\\lib.rs"));
}

#[tokio::test]
async fn native_agent_merges_consecutive_user_messages_and_aborts_sequential_batch_on_cancel() {
    let ws = TempDir::new().expect("ws");
    let state = TempDir::new().expect("state");
    let cfg_dir = TempDir::new().expect("cfg");
    let store = Arc::new(EventStore::open(&state.path().join("zeal.db")).expect("db"));

    // Seed two consecutive UserMessage events (simulating a prior cancelled turn with no text).
    let s = store
        .create_session_with_options(
            &ws.path().to_string_lossy(),
            None,
            BackendKind::Native,
            None,
            AutonomyMode::AutoWorkspace,
        )
        .expect("session");
    store
        .append_event(
            &s.id,
            None,
            &ServerEvent::UserMessage {
                content: "First orphan prompt".into(),
            },
        )
        .expect("u1");
    let u2 = store
        .append_event(
            &s.id,
            None,
            &ServerEvent::UserMessage {
                content: "Second prompt".into(),
            },
        )
        .expect("u2");

    let second_file = ws.path().join("must_not_exist.txt");
    let (provider, captured) = ScriptedProvider::new(vec![vec![
        LlmStreamEvent::ToolUseComplete {
            gemini: None,
            id: "s1".into(),
            name: "write_file".into(),
            input: json!({ "path": "first.txt", "content": "one" }),
        },
        LlmStreamEvent::ToolUseComplete {
            gemini: None,
            id: "s2".into(),
            name: "write_file".into(),
            input: json!({ "path": "must_not_exist.txt", "content": "two" }),
        },
        LlmStreamEvent::Done,
    ]]);

    let backend = NativeAgentBackend::with_provider_override(
        Arc::clone(&store),
        LlmConfig::default(),
        cfg_dir.path().to_path_buf(),
        Arc::new(provider),
    );
    let cancel = CancellationToken::new();
    let cancel_in_perm = cancel.clone();
    let perm_calls = Arc::new(Mutex::new(0usize));
    let perm_calls_cb = Arc::clone(&perm_calls);
    let on_perm: zeal_agents::PermissionCallback = Arc::new(move |_| {
        let mut n = perm_calls_cb.lock().expect("lock");
        *n += 1;
        if *n == 1 {
            cancel_in_perm.cancel();
        }
        Box::pin(async {
            zeal_agents::BackendPermissionReply::Allow {
                updated_input: None,
            }
        })
    });

    let (ev_tx, _ev_rx) = mpsc::channel(32);
    let res = zeal_agents::AgentBackend::run_turn(
        &backend,
        zeal_agents::BackendTurnRequest {
            session_id: s.id,
            workspace_root: ws.path().to_path_buf(),
            prompt: "Second prompt".into(),
            external_session_id: None,
            model: None,
            effort: None,
            project_config_trusted: true,
            after_tool: None,
            sandbox_policy: None,
            protected_globs: Vec::new(),
            turn_seq: u2.seq,
            allow_auto_compact: true,
            external_tools: None,
            attachments: Vec::new(),
            bridge_endpoint: None,
        },
        ev_tx,
        on_perm,
        None,
        cancel,
    )
    .await;
    assert!(
        matches!(res, Err(zeal_agents::AgentError::Cancelled)),
        "expected Cancelled, got: {res:?}"
    );
    assert!(
        !second_file.exists(),
        "tool #2 must NOT execute after cancellation during tool #1"
    );
    let reqs = captured.lock().expect("cap");
    assert_eq!(reqs.len(), 1);
    assert_eq!(
        reqs[0].messages.len(),
        1,
        "consecutive UserMessages should merge into 1 message: {:?}",
        reqs[0].messages
    );
}

/// Engine with checkpoints and one native session driven by a scripted provider.
struct NativeSession {
    dir: TempDir,
    engine: CoreEngine,
    store: Arc<EventStore>,
    session_id: String,
    requests: Arc<Mutex<Vec<LlmRequest>>>,
}

impl NativeSession {
    async fn new(steps: Vec<Vec<LlmStreamEvent>>) -> Self {
        Self::with_config(steps, ZealConfig::default()).await
    }

    async fn with_config(steps: Vec<Vec<LlmStreamEvent>>, config: ZealConfig) -> Self {
        let dir = TempDir::new().expect("tempdir");
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(&ws).expect("ws");
        let state = dir.path().join("state");
        let config_dir = dir.path().join("config");
        let (provider, requests) = ScriptedProvider::new(steps);
        let store = Arc::new(EventStore::open(&state.join("zeal.db")).expect("db"));
        let mut registry = BackendRegistry::new();
        registry.register(Arc::new(NativeAgentBackend::with_provider_override(
            Arc::clone(&store),
            LlmConfig::default(),
            config_dir.clone(),
            Arc::new(provider),
        )));
        let engine = CoreEngine::with_shared_store(
            Arc::clone(&store),
            config,
            state,
            registry,
            BackendKind::Native,
        )
        .with_safety_net()
        .with_global_hooks(config_dir);
        engine
            .handle_command(
                ClientCommand::CreateSession {
                    account: None,
                    workspace_root: ws.to_string_lossy().into_owned(),
                    title: None,
                    backend: None,
                    model: None,
                    autonomy_mode: Some(AutonomyMode::Yolo),
                    acp_agent: None,
                    reasoning_effort: None,
                },
                true,
            )
            .await
            .expect("create");
        let session_id = store.list_sessions().expect("sessions")[0].id.clone();
        Self {
            dir,
            engine,
            store,
            session_id,
            requests,
        }
    }

    /// Writes the user's own `hooks.toml`.
    fn write_hooks(&self, content: &str) {
        let config_dir = self.dir.path().join("config");
        std::fs::create_dir_all(&config_dir).expect("mkdir");
        std::fs::write(config_dir.join("hooks.toml"), content).expect("hooks");
    }

    /// Sends `prompt` and waits until the turn has ended.
    async fn turn(&self, prompt: &str) {
        let mut rx = self.engine.subscribe_broadcast();
        self.engine
            .handle_command(
                ClientCommand::SendMessage {
                    session_id: self.session_id.clone(),
                    content: prompt.to_string(),
                },
                true,
            )
            .await
            .expect("send");
        recv_until(&mut rx, |env| {
            if let ServerEvent::CheckpointFailed { reason, .. } = &env.event {
                panic!("checkpoint failed: {reason}");
            }
            matches!(&env.event, ServerEvent::AgentStateChanged { state } if state == "idle")
        })
        .await;
    }

    /// Text and tool results of every message in the given model request.
    fn request_texts(&self, idx: usize) -> Vec<String> {
        self.requests.lock().expect("requests")[idx]
            .messages
            .iter()
            .flat_map(|m| &m.content)
            .filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.clone()),
                ContentBlock::ToolResult { content, .. } => Some(content.clone()),
                _ => None,
            })
            .collect()
    }
}

fn reply(text: &str) -> Vec<LlmStreamEvent> {
    vec![LlmStreamEvent::TextDelta(text.into()), LlmStreamEvent::Done]
}

#[tokio::test]
async fn native_file_discovery_excludes_protected_globs() {
    let mut config = ZealConfig::default();
    config.permissions.extra_protected_globs = vec!["*.private".into(), "private/**".into()];
    let session = NativeSession::with_config(
        vec![
            vec![
                LlmStreamEvent::ToolUseComplete {
                    id: "search".into(),
                    name: "search_files".into(),
                    input: json!({"query": "fixture"}),
                    gemini: None,
                },
                LlmStreamEvent::ToolUseComplete {
                    id: "list".into(),
                    name: "list_files".into(),
                    input: json!({}),
                    gemini: None,
                },
                LlmStreamEvent::Done,
            ],
            reply("done"),
        ],
        config,
    )
    .await;
    let ws = session.dir.path().join("ws");
    std::fs::create_dir(ws.join("private")).expect("private fixture directory");
    for (path, text) in [
        ("visible.txt", "fixture public\n"),
        ("hidden.private", "fixture by suffix\n"),
        ("private/hidden.txt", "fixture by directory\n"),
    ] {
        std::fs::write(ws.join(path), text).expect("write fixture");
    }
    session.turn("Find fixture files").await;

    let requests = session.requests.lock().expect("requests");
    let results = requests[1].messages.iter().flat_map(|m| &m.content);
    let output = |id| {
        results
            .clone()
            .find_map(|block| match block {
                ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    is_error: false,
                } if tool_use_id == id => Some(content),
                _ => None,
            })
            .expect("successful tool result")
    };
    let found: serde_json::Value = serde_json::from_str(output("search")).expect("search output");
    assert_eq!(
        found,
        json!([{"path": "visible.txt", "line_number": 1, "line_text": "fixture public"}])
    );
    let files: Vec<String> = serde_json::from_str(output("list")).expect("listing output");
    assert_eq!(files, ["visible.txt"]);
}

#[tokio::test]
async fn native_history_is_truncated_exactly_after_rewind() {
    let session = NativeSession::new(vec![reply("first"), reply("second"), reply("third")]).await;
    session.turn("p1").await;
    session.turn("p2").await;
    let target = session
        .store
        .list_checkpoints(&session.session_id)
        .expect("list")[0]
        .clone();
    session
        .engine
        .handle_command(
            ClientCommand::RestoreCheckpoint {
                session_id: session.session_id.clone(),
                checkpoint_id: target.id,
            },
            true,
        )
        .await
        .expect("rewind");
    session.turn("p3").await;
    assert_eq!(session.request_texts(2), ["p1", "first", "p3"]);
}

#[tokio::test]
async fn native_model_sees_a_failed_post_edit_hook_in_the_tool_result() {
    let session = NativeSession::new(vec![
        vec![
            LlmStreamEvent::ToolUseComplete {
                gemini: None,
                id: "t1".into(),
                name: "write_file".into(),
                input: json!({ "path": "a.txt", "content": "x" }),
            },
            LlmStreamEvent::Done,
        ],
        reply("done"),
    ])
    .await;
    let command = if cfg!(windows) {
        json!(["cmd", "/D", "/C", "echo line too long& exit 1"])
    } else {
        json!(["sh", "-c", "echo line too long; exit 1"])
    };
    session.write_hooks(&format!(
        "[[post_edit]]\nname = \"lint\"\ncommand = {command}\n"
    ));
    session.turn("go").await;
    let texts = session.request_texts(1);
    let result = texts.last().expect("tool result");
    assert!(
        result.contains("Hook 'lint' failed: exit code 1\nline too long"),
        "{result}"
    );
    let written = session.dir.path().join("ws").join("a.txt");
    assert!(written.exists(), "a failed hook does not undo the edit");
}

#[tokio::test]
async fn native_model_sees_gate_feedback_once_in_its_history() {
    let write = |path: &str| {
        vec![
            LlmStreamEvent::ToolUseComplete {
                gemini: None,
                id: "t1".into(),
                name: "write_file".into(),
                input: json!({ "path": path, "content": "x" }),
            },
            LlmStreamEvent::Done,
        ]
    };
    let session = NativeSession::new(vec![
        write("a.txt"),
        reply("finished"),
        write("fixed.txt"),
        reply("fixed it"),
        reply("later"),
    ])
    .await;
    let command = if cfg!(windows) {
        json!(["cmd", "/D", "/C", "if not exist fixed.txt exit 1"])
    } else {
        json!(["sh", "-c", "test -e fixed.txt"])
    };
    session.write_hooks(&format!(
        "[[on_stop]]\nname = \"tests\"\ncommand = {command}\n"
    ));
    session.turn("go").await;
    session.turn("next").await;

    let texts = session.request_texts(4);
    assert_eq!(texts.len(), 5, "{texts:?}");
    assert_eq!([&texts[0], &texts[1]], ["go", "finished"]);
    assert!(texts[2].contains("'tests' failed"), "{}", texts[2]);
    assert_eq!([&texts[3], &texts[4]], ["fixed it", "next"]);
}

const IMAGE_DATA: &str = "SU1BR0VfQllURVNfTk9UX0ZPUl9USEVfTE9H";

/// `shot` answers with an image, `plain` with text only.
struct ImageTools(Vec<ExternalToolDef>);

impl ExternalTools for ImageTools {
    fn definitions(&self) -> &[ExternalToolDef] {
        &self.0
    }

    fn call<'a>(
        &'a self,
        name: &'a str,
        _input: serde_json::Value,
        _cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = ExternalToolOutput> + Send + 'a>> {
        let mut output = ExternalToolOutput::text(format!("{name} done"));
        output.image = (name == "shot").then(|| ToolImage {
            media_type: "image/jpeg".to_string(),
            data_base64: IMAGE_DATA.to_string(),
        });
        Box::pin(async move { output })
    }
}

/// The native agent with [`ImageTools`] added to every turn.
struct WithImageTools(NativeAgentBackend);

impl AgentBackend for WithImageTools {
    fn kind(&self) -> BackendKind {
        BackendKind::Native
    }

    fn run_turn<'a>(
        &'a self,
        mut req: BackendTurnRequest,
        event_tx: mpsc::Sender<BackendEvent>,
        on_permission: PermissionCallback,
        on_spawn: Option<ChildPidCallback>,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>> {
        let definition = |name: &str| ExternalToolDef {
            name: name.to_string(),
            description: name.to_string(),
            input_schema: json!({ "type": "object", "properties": {} }),
        };
        req.external_tools = Some(ExternalToolSet::new(Arc::new(ImageTools(vec![
            definition("shot"),
            definition("plain"),
        ]))));
        self.0
            .run_turn(req, event_tx, on_permission, on_spawn, cancel)
    }
}

/// One turn that calls `shot` and then `plain`: the requests and the stored events.
async fn image_turn() -> (Vec<LlmRequest>, Vec<EventEnvelope>) {
    let ws = TempDir::new().expect("ws");
    let state = TempDir::new().expect("state");
    let call = |id: &str, name: &str| LlmStreamEvent::ToolUseComplete {
        gemini: None,
        id: id.into(),
        name: name.into(),
        input: json!({}),
    };
    let (provider, captured) = ScriptedProvider::new(vec![
        vec![
            call("t1", "shot"),
            call("t2", "plain"),
            LlmStreamEvent::Done,
        ],
        vec![
            LlmStreamEvent::TextDelta("seen".into()),
            LlmStreamEvent::Done,
        ],
    ]);
    let store = Arc::new(EventStore::open(&state.path().join("zeal.db")).expect("db"));
    let mut reg = BackendRegistry::new();
    reg.register(Arc::new(WithImageTools(
        NativeAgentBackend::with_provider_override(
            Arc::clone(&store),
            LlmConfig::default(),
            state.path().join("config"),
            Arc::new(provider),
        ),
    )));
    let engine = CoreEngine::with_shared_store(
        store,
        ZealConfig::default(),
        state.path().to_path_buf(),
        reg,
        BackendKind::Native,
    );
    let mut rx = engine.subscribe_broadcast();
    let created = engine
        .handle_command(
            ClientCommand::CreateSession {
                account: None,
                workspace_root: ws.path().to_string_lossy().into_owned(),
                title: None,
                backend: Some(BackendKind::Native),
                model: Some("claude-sonnet-4-20250514".into()),
                autonomy_mode: Some(AutonomyMode::Yolo),
                acp_agent: None,
                reasoning_effort: None,
            },
            true,
        )
        .await
        .expect("create");
    let zeal_core::CommandOutcome::Accepted {
        session_id: Some(sid),
    } = created
    else {
        panic!("unexpected outcome: {created:?}");
    };
    engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: sid.clone(),
                content: "look".into(),
            },
            true,
        )
        .await
        .expect("send");
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let env = rx.recv().await.expect("recv");
            if env.session_id == sid && matches!(env.event, ServerEvent::TurnCompleted) {
                break;
            }
        }
    })
    .await
    .expect("turn completed");
    let events = engine.events_since(&sid, 0).await.expect("events");
    let requests = captured.lock().expect("captured").clone();
    (requests, events)
}

#[tokio::test]
async fn images_come_after_all_tool_results_of_the_message() {
    let (requests, _) = image_turn().await;
    let result = requests[1].messages.last().expect("result message");
    assert_eq!(result.role, MessageRole::User);
    let tool_result = |id: &str, content: &str| ContentBlock::ToolResult {
        tool_use_id: id.to_string(),
        content: content.to_string(),
        is_error: false,
    };
    assert_eq!(
        result.content,
        vec![
            tool_result("t1", "shot done"),
            tool_result("t2", "plain done"),
            ContentBlock::Image {
                media_type: "image/jpeg".to_string(),
                data_base64: IMAGE_DATA.to_string(),
            },
        ]
    );
}

#[tokio::test]
async fn images_are_not_stored() {
    let (_, events) = image_turn().await;
    let stored = serde_json::to_string(&events).expect("json");
    assert!(stored.contains("shot done"), "the text is stored: {stored}");
    assert!(!stored.contains(IMAGE_DATA));
}
