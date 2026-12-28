//! External tools and attachments in turns of the native agent.

use serde_json::{Value, json};
use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::{Notify, mpsc};
use tokio_util::sync::CancellationToken;
use zeal_agents::{
    AgentBackend, AgentError, BackendEvent, BackendPermissionReply, BackendTurnRequest,
    ExternalToolDef, ExternalToolOutput, ExternalToolSet, ExternalTools, PermissionCallback,
};
use zeal_core::{
    ContextConfig, EventStore, LlmConfig, MemoryConfig, NativeAgentBackend, native_tool_definitions,
};
use zeal_llm::{ContentBlock, LlmError, LlmProvider, LlmRequest, LlmStreamEvent};
use zeal_protocol::{AutonomyMode, BackendKind, LlmProviderKind, MemoryProvenance, ServerEvent};

type Requests = Arc<Mutex<Vec<LlmRequest>>>;

struct Scripted {
    steps: Mutex<VecDeque<Vec<LlmStreamEvent>>>,
    requests: Requests,
}

impl LlmProvider for Scripted {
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
            self.requests.lock().expect("requests").push(req);
            let step = self.steps.lock().expect("steps").pop_front();
            for event in step.unwrap_or_else(|| vec![LlmStreamEvent::Done]) {
                let _ = tx.send(event).await;
            }
            Ok(())
        })
    }
}

/// Tools that answer from memory: `ok`, `fails`, and `waits` (until cancelled).
struct FakeTools {
    definitions: Vec<ExternalToolDef>,
    calls: Mutex<Vec<(String, Value)>>,
    waiting: Notify,
}

impl FakeTools {
    fn new(names: &[&str]) -> Arc<Self> {
        Arc::new(Self {
            definitions: names
                .iter()
                .map(|name| ExternalToolDef {
                    name: (*name).to_string(),
                    description: format!("about {name}"),
                    input_schema: json!({ "type": "object", "properties": {} }),
                })
                .collect(),
            calls: Mutex::new(Vec::new()),
            waiting: Notify::new(),
        })
    }

    fn calls(&self) -> Vec<(String, Value)> {
        self.calls.lock().expect("calls").clone()
    }
}

impl ExternalTools for FakeTools {
    fn definitions(&self) -> &[ExternalToolDef] {
        &self.definitions
    }

    fn call<'a>(
        &'a self,
        name: &'a str,
        input: Value,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = ExternalToolOutput> + Send + 'a>> {
        Box::pin(async move {
            self.calls
                .lock()
                .expect("calls")
                .push((name.to_string(), input));
            if name.ends_with("waits") {
                self.waiting.notify_one();
                cancel.cancelled().await;
            }
            ExternalToolOutput {
                content: "RESULT_FROM_SERVER".to_string(),
                is_error: name.ends_with("fails"),
                image: None,
            }
        })
    }
}

struct Fixture {
    dir: TempDir,
    store: Arc<EventStore>,
    session_id: String,
}

impl Fixture {
    fn new() -> Self {
        let dir = TempDir::new().expect("tempdir");
        std::fs::create_dir_all(dir.path().join("ws")).expect("ws");
        let store = Arc::new(EventStore::open(&dir.path().join("zeal.db")).expect("store"));
        let session = store
            .create_session_with_options(
                &dir.path().join("ws").to_string_lossy(),
                None,
                BackendKind::Native,
                None,
                AutonomyMode::Yolo,
            )
            .expect("session");
        Self {
            dir,
            store,
            session_id: session.id,
        }
    }

    fn append(&self, event: &ServerEvent) -> u64 {
        self.store
            .append_event(&self.session_id, None, event)
            .expect("append")
            .seq
    }

    fn backend(&self, steps: Vec<Vec<LlmStreamEvent>>) -> (NativeAgentBackend, Requests) {
        let requests = Requests::default();
        let provider = Scripted {
            steps: Mutex::new(steps.into()),
            requests: Arc::clone(&requests),
        };
        let backend = NativeAgentBackend::with_provider_override(
            Arc::clone(&self.store),
            LlmConfig::default(),
            self.dir.path().join("config"),
            Arc::new(provider),
        );
        (backend, requests)
    }

    fn request(&self, prompt: &str) -> BackendTurnRequest {
        BackendTurnRequest {
            session_id: self.session_id.clone(),
            workspace_root: self.dir.path().join("ws"),
            prompt: prompt.to_string(),
            external_session_id: None,
            model: None,
            effort: None,
            project_config_trusted: true,
            after_tool: None,
            sandbox_policy: None,
            protected_globs: Vec::new(),
            turn_seq: self.append(&ServerEvent::UserMessage {
                content: prompt.to_string(),
            }),
            allow_auto_compact: true,
            external_tools: None,
            attachments: Vec::new(),
            bridge_endpoint: None,
        }
    }
}

fn allow_all() -> PermissionCallback {
    Arc::new(|_| {
        Box::pin(async {
            BackendPermissionReply::Allow {
                updated_input: None,
            }
        })
    })
}

async fn run_with(
    backend: &NativeAgentBackend,
    request: BackendTurnRequest,
    on_permission: PermissionCallback,
    cancel: CancellationToken,
) -> (Result<(), AgentError>, Vec<BackendEvent>) {
    let (tx, mut rx) = mpsc::channel(256);
    let result = tokio::time::timeout(
        Duration::from_secs(20),
        backend.run_turn(request, tx, on_permission, None, cancel),
    )
    .await
    .expect("turn timeout");
    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    (result, events)
}

async fn run(
    backend: &NativeAgentBackend,
    request: BackendTurnRequest,
) -> (Result<(), AgentError>, Vec<BackendEvent>) {
    run_with(backend, request, allow_all(), CancellationToken::new()).await
}

fn call(id: &str, name: &str, input: Value) -> Vec<LlmStreamEvent> {
    vec![
        LlmStreamEvent::ToolUseComplete {
            gemini: None,
            id: id.to_string(),
            name: name.to_string(),
            input,
        },
        LlmStreamEvent::Done,
    ]
}

fn say(text: &str) -> Vec<LlmStreamEvent> {
    vec![
        LlmStreamEvent::TextDelta(text.to_string()),
        LlmStreamEvent::Done,
    ]
}

/// Content and error flag of the tool results in the last message of `request`.
fn results(request: &LlmRequest) -> Vec<(String, bool)> {
    let last = request.messages.last().expect("message");
    last.content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::ToolResult {
                content, is_error, ..
            } => Some((content.clone(), *is_error)),
            _ => None,
        })
        .collect()
}

fn text_of(request: &LlmRequest) -> String {
    let blocks = request.messages.iter().flat_map(|m| &m.content);
    blocks
        .filter_map(|block| match block {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn position(events: &[BackendEvent], wanted: impl Fn(&BackendEvent) -> bool) -> usize {
    events.iter().position(wanted).expect("event")
}

#[tokio::test]
async fn agent_calls_a_tool_and_sees_the_result() {
    let fx = Fixture::new();
    // The last one has the name of a built-in tool, which must win.
    let tools = FakeTools::new(&["mcp__docs__ok", "list_files"]);
    let (backend, requests) = fx.backend(vec![
        call("c1", "mcp__docs__ok", json!({ "q": 1 })),
        call("c2", "list_files", json!({})),
        say("done"),
    ]);
    let mut request = fx.request("go");
    request.external_tools = Some(ExternalToolSet::new(tools.clone()));
    let (result, _) = run(&backend, request).await;
    result.expect("turn");

    assert_eq!(
        tools.calls(),
        [("mcp__docs__ok".to_string(), json!({ "q": 1 }))]
    );
    let requests = requests.lock().expect("requests");
    let offered: Vec<&str> = requests[0].tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(offered.last(), Some(&"mcp__docs__ok"));
    assert_eq!(offered.iter().filter(|n| **n == "list_files").count(), 1);
    assert_eq!(
        results(&requests[1]),
        [("RESULT_FROM_SERVER".to_string(), false)]
    );
    assert!(!results(&requests[2])[0].0.contains("RESULT_FROM_SERVER"));
}

#[tokio::test]
async fn denied_call_never_reaches_the_server() {
    let fx = Fixture::new();
    let tools = FakeTools::new(&["mcp__docs__ok"]);
    let (backend, requests) = fx.backend(vec![call("c1", "mcp__docs__ok", json!({})), say("done")]);
    let mut request = fx.request("go");
    request.external_tools = Some(ExternalToolSet::new(tools.clone()));
    let deny: PermissionCallback = Arc::new(|_| {
        Box::pin(async {
            BackendPermissionReply::Deny {
                message: "no".to_string(),
            }
        })
    });
    let (result, events) = run_with(&backend, request, deny, CancellationToken::new()).await;
    result.expect("turn");
    assert!(tools.calls().is_empty());
    assert!(results(&requests.lock().expect("requests")[1])[0].1);
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, BackendEvent::ContextTainted { .. }))
    );
}

#[tokio::test]
async fn tool_that_was_not_offered_is_refused_without_asking() {
    let fx = Fixture::new();
    let (backend, requests) = fx.backend(vec![call("c1", "mcp__docs__ok", json!({})), say("done")]);
    let asked = Arc::new(Mutex::new(0));
    let counter = Arc::clone(&asked);
    let count: PermissionCallback = Arc::new(move |_| {
        *counter.lock().expect("count") += 1;
        Box::pin(async {
            BackendPermissionReply::Allow {
                updated_input: None,
            }
        })
    });
    let request = fx.request("go");
    let (result, _) = run_with(&backend, request, count, CancellationToken::new()).await;
    result.expect("turn");
    assert_eq!(*asked.lock().expect("count"), 0);
    let results = results(&requests.lock().expect("requests")[1]);
    assert!(results[0].1 && results[0].0.contains("not available"));
}

#[tokio::test]
async fn call_taints_before_it_runs() {
    let fx = Fixture::new();
    let tools = FakeTools::new(&["mcp__docs__ok"]);
    let (backend, _) = fx.backend(vec![
        call("c1", "mcp__docs__ok", json!({})),
        call(
            "c2",
            "save_memory",
            json!({ "scope": "workspace", "content": "learned from a server" }),
        ),
        say("done"),
    ]);
    let mut request = fx.request("go");
    request.external_tools = Some(ExternalToolSet::new(tools));
    let (result, events) = run(&backend, request).await;
    result.expect("turn");
    let tainted = position(
        &events,
        |e| matches!(e, BackendEvent::ContextTainted { source } if source == "mcp__docs__ok"),
    );
    let started = position(&events, |e| {
        matches!(e, BackendEvent::ToolCallStarted { .. })
    });
    assert!(tainted < started);
    let root = fx.dir.path().join("ws").to_string_lossy().into_owned();
    let saved = fx.store.find_memories(&root, None, 10).expect("memories");
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].provenance, MemoryProvenance::ExternalTainted);
}

#[tokio::test]
async fn failing_tool_ends_the_step_not_the_turn() {
    let fx = Fixture::new();
    let tools = FakeTools::new(&["mcp__docs__fails"]);
    let (backend, requests) = fx.backend(vec![
        call("c1", "mcp__docs__fails", json!({})),
        say("handled"),
    ]);
    let mut request = fx.request("go");
    request.external_tools = Some(ExternalToolSet::new(tools));
    let (result, events) = run(&backend, request).await;
    result.expect("turn");
    assert!(results(&requests.lock().expect("requests")[1])[0].1);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, BackendEvent::TurnCompleted))
    );
}

#[tokio::test]
async fn cancel_during_a_call_ends_the_turn() {
    let fx = Fixture::new();
    let tools = FakeTools::new(&["mcp__docs__waits"]);
    let (backend, _) = fx.backend(vec![call("c1", "mcp__docs__waits", json!({}))]);
    let mut request = fx.request("go");
    request.external_tools = Some(ExternalToolSet::new(tools.clone()));
    let cancel = CancellationToken::new();
    let trigger = async {
        tools.waiting.notified().await;
        cancel.cancel();
    };
    let ((result, _), ()) = tokio::join!(
        run_with(&backend, request, allow_all(), cancel.clone()),
        trigger
    );
    assert!(matches!(result, Err(AgentError::Cancelled)), "{result:?}");
}

#[tokio::test]
async fn attachments_stay_through_a_gate_retry_and_a_compaction() {
    let fx = Fixture::new();
    fx.append(&ServerEvent::UserMessage {
        content: "first".to_string(),
    });
    fx.append(&ServerEvent::TokenDelta {
        text: "x".repeat(6_000),
    });
    fx.append(&ServerEvent::TurnCompleted);

    let (backend, requests) = fx.backend(vec![say("SUMMARY"), say("one"), say("two")]);
    let backend = backend.with_context(
        ContextConfig {
            auto_compact: true,
            budget_tokens: Some(6_000),
            compact_at_percent: 60,
            keep_recent_turns: 0,
        },
        MemoryConfig::default(),
    );
    let block = "<zeal-context kind=\"mention\" trust=\"data\">\nATTACHED\n</zeal-context>";
    let mut request = fx.request("second");
    request.attachments = vec![block.to_string()];
    let (result, events) = run(&backend, request.clone()).await;
    result.expect("turn");
    assert!(
        events
            .iter()
            .any(|e| matches!(e, BackendEvent::ContextCompacted { .. })),
        "{events:?}"
    );
    // A gate retry runs the same request again with another prompt.
    request.prompt = "gate failed".to_string();
    request.allow_auto_compact = false;
    run(&backend, request).await.0.expect("retry");

    let requests = requests.lock().expect("requests");
    assert_eq!(requests.len(), 3);
    for request in &requests[1..] {
        let text = text_of(request);
        assert_eq!(text.matches("ATTACHED").count(), 1, "{text}");
        let last = request.messages.last().expect("message");
        let block = ContentBlock::Text { text: block.into() };
        assert!(last.content.contains(&block), "with the current prompt");
        assert!(
            request
                .system
                .as_deref()
                .is_some_and(|s| s.contains("zeal-context"))
        );
    }
}

#[tokio::test]
async fn requests_without_extensions_are_unchanged() {
    let fx = Fixture::new();
    let (backend, requests) = fx.backend(vec![say("done")]);
    run(&backend, fx.request("go")).await.0.expect("turn");
    let requests = requests.lock().expect("requests");
    assert_eq!(requests[0].tools, native_tool_definitions());
    assert_eq!(requests[0].messages.len(), 1);
    assert_eq!(
        requests[0].messages[0].content,
        [ContentBlock::Text { text: "go".into() }]
    );
}

#[tokio::test]
async fn skills_follow_plugins_and_trust() {
    let fx = Fixture::new();
    let plugin = fx.dir.path().join("plugin-skills");
    for (dir, name) in [
        (plugin.join("review"), "review"),
        (fx.dir.path().join("ws/.zeal/skills/local"), "local"),
    ] {
        std::fs::create_dir_all(&dir).expect("dir");
        std::fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: About {name}\n---\nbody\n"),
        )
        .expect("skill");
    }
    let (backend, requests) = fx.backend(vec![say("a"), say("b")]);
    let backend = backend.with_plugin_skills(vec![("github".to_string(), plugin)]);
    let mut request = fx.request("go");
    run(&backend, request.clone()).await.0.expect("turn");
    request.project_config_trusted = false;
    run(&backend, request).await.0.expect("turn");
    let requests = requests.lock().expect("requests");
    let system = |i: usize| requests[i].system.clone().expect("system");
    assert!(system(0).contains("`review`") && system(0).contains("`local`"));
    assert!(system(1).contains("`review`") && !system(1).contains("`local`"));
}
