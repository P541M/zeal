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

use crate::git as git_support;

#[derive(Clone)]
struct MockGithubMode {
    status: u16,
    retry_after: Option<u64>,
    tools: Value,
    prs: Value,
    checks: Value,
    omit_checks: bool,
    secret_marker: String,
}

async fn start_mock_github_mcp(
    mode: Arc<Mutex<MockGithubMode>>,
) -> (
    String,
    Arc<Mutex<Vec<(String, Value)>>>,
    tokio::task::JoinHandle<()>,
) {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let url = format!("http://{addr}/mcp");
    let calls: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
    let calls_ref = Arc::clone(&calls);

    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let mode = Arc::clone(&mode);
            let calls = Arc::clone(&calls_ref);
            tokio::spawn(async move {
                let mut reader = BufReader::new(&mut stream);
                let mut req_line = String::new();
                if reader.read_line(&mut req_line).await.unwrap_or(0) == 0 {
                    return;
                }
                let mut content_length = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                        break;
                    }
                    let trimmed = line.trim_end_matches(['\r', '\n']);
                    if trimmed.is_empty() {
                        break;
                    }
                    if let Some((k, v)) = trimmed.split_once(':')
                        && k.trim().eq_ignore_ascii_case("content-length")
                    {
                        content_length = v.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0u8; content_length];
                if content_length > 0 && reader.read_exact(&mut body).await.is_err() {
                    return;
                }
                let msg: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                let rpc_method = msg.get("method").and_then(Value::as_str).unwrap_or("");
                let rpc_id = msg.get("id").cloned().unwrap_or(json!(1));
                let snap = mode.lock().expect("mode").clone();

                let send = |status_line: &'static str, extra: String, payload: String| {
                    format!(
                        "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                        payload.len()
                    )
                };

                if snap.status == 401 {
                    let body = format!("unauthorized {}", snap.secret_marker);
                    let resp = send("401 Unauthorized", String::new(), body);
                    let _ = stream.write_all(resp.as_bytes()).await;
                    return;
                }
                if snap.status == 429 {
                    let extra = snap
                        .retry_after
                        .map(|s| format!("Retry-After: {s}\r\n"))
                        .unwrap_or_default();
                    let resp = send("429 Too Many Requests", extra, "rate limited".to_string());
                    let _ = stream.write_all(resp.as_bytes()).await;
                    return;
                }

                let result = match rpc_method {
                    "tools/list" => json!({ "tools": snap.tools }),
                    "tools/call" => {
                        let name = msg
                            .pointer("/params/name")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let args = msg
                            .pointer("/params/arguments")
                            .cloned()
                            .unwrap_or(json!({}));
                        calls
                            .lock()
                            .expect("calls")
                            .push((name.clone(), args.clone()));
                        let method = args.get("method").and_then(Value::as_str).unwrap_or("get");
                        let text = if name == "list_pull_requests" {
                            snap.prs.to_string()
                        } else if name == "pull_request_read" && method == "get" {
                            let num = args.get("pullNumber").and_then(Value::as_u64).unwrap_or(0);
                            snap.prs
                                .as_array()
                                .and_then(|arr| {
                                    arr.iter().find(|p| {
                                        p.get("number").and_then(Value::as_u64) == Some(num)
                                    })
                                })
                                .cloned()
                                .unwrap_or_else(|| json!({ "error": "not found" }))
                                .to_string()
                        } else if name == "pull_request_read"
                            && (method == "get_status" || method == "get_check_runs")
                        {
                            if snap.omit_checks {
                                return;
                            }
                            let num = args.get("pullNumber").and_then(Value::as_u64).unwrap_or(0);
                            snap.checks
                                .get(num.to_string())
                                .cloned()
                                .unwrap_or_else(|| json!({}))
                                .to_string()
                        } else {
                            json!({}).to_string()
                        };
                        json!({ "content": [{ "type": "text", "text": text }] })
                    }
                    _ => json!({}),
                };
                let resp = json!({ "jsonrpc": "2.0", "id": rpc_id, "result": result });
                let raw = send("200 OK", String::new(), resp.to_string());
                let _ = stream.write_all(raw.as_bytes()).await;
            });
        }
    });

    (url, calls, handle)
}

fn github_read_tools() -> Value {
    json!([
        {
            "name": "list_pull_requests",
            "description": "List PRs",
            "annotations": { "readOnlyHint": true, "destructiveHint": false },
            "inputSchema": {
                "type": "object",
                "properties": {
                    "owner": { "type": "string" },
                    "repo": { "type": "string" },
                    "state": { "type": "string" },
                    "head": { "type": "string" }
                }
            }
        },
        {
            "name": "pull_request_read",
            "description": "Read PR details or status",
            "annotations": { "readOnlyHint": true, "destructiveHint": false },
            "inputSchema": {
                "type": "object",
                "properties": {
                    "method": { "type": "string" },
                    "owner": { "type": "string" },
                    "repo": { "type": "string" },
                    "pullNumber": { "type": "integer" }
                }
            }
        },
        {
            "name": "create_pull_request",
            "description": "Create PR",
            "annotations": { "readOnlyHint": false, "destructiveHint": true },
            "inputSchema": { "type": "object", "properties": {} }
        }
    ])
}

#[tokio::test]
async fn discovery_is_read_only() {
    use zeal_core::{BackendRegistry, CommandOutcome, CoreEngine, ZealConfig};
    use zeal_llm::{InMemorySecretStore, SecretStore, SecretString};
    use zeal_protocol::{
        ClientCommand, PullChecksState, PullDiscoveryPolicy, PullKey, PullLookupOutcome,
        PullSource, PullState,
    };

    let secret_marker = "ghp_SUPER_SECRET_TEST_TOKEN_999";
    let prs = json!([
        {
            "number": 10,
            "title": "Draft PR\nwith newline",
            "state": "open",
            "draft": true,
            "head": { "ref": "feat/prs", "repo": { "full_name": "Acme/Zeal" } },
            "base": { "ref": "main", "repo": { "full_name": "Acme/Zeal" } }
        },
        {
            "number": 11,
            "title": "Open PR",
            "state": "open",
            "draft": false,
            "head": { "ref": "feat/prs", "repo": { "full_name": "Acme/Zeal" } },
            "base": { "ref": "main", "repo": { "full_name": "Acme/Zeal" } }
        },
        {
            "number": 12,
            "title": "Fork PR same branch",
            "state": "open",
            "draft": false,
            "head": { "ref": "feat/prs", "repo": { "full_name": "Stranger/Zeal" } },
            "base": { "ref": "main", "repo": { "full_name": "Acme/Zeal" } }
        },
        {
            "number": 13,
            "title": "Merged PR",
            "state": "closed",
            "merged": true,
            "draft": false,
            "head": { "ref": "old/merged", "repo": { "full_name": "Acme/Zeal" } },
            "base": { "ref": "main", "repo": { "full_name": "Acme/Zeal" } }
        },
        {
            "number": 14,
            "title": "Closed PR",
            "state": "closed",
            "merged": false,
            "draft": false,
            "head": { "ref": "old/closed", "repo": { "full_name": "Acme/Zeal" } },
            "base": { "ref": "main", "repo": { "full_name": "Acme/Zeal" } }
        }
    ]);
    let checks = json!({
        "10": { "state": "pending" },
        "11": { "state": "success" },
        "13": { "state": "failure" }
    });
    let mode = Arc::new(Mutex::new(MockGithubMode {
        status: 200,
        retry_after: None,
        tools: github_read_tools(),
        prs,
        checks,
        omit_checks: false,
        secret_marker: secret_marker.to_string(),
    }));
    let (mock_url, calls, server_task) = start_mock_github_mcp(Arc::clone(&mode)).await;

    let state_dir = TempDir::new().expect("state");
    let config_dir = TempDir::new().expect("config");
    let repo_dir = TempDir::new().expect("repo");
    git_support::run_git(repo_dir.path(), &["init", "-b", "main"]);
    std::fs::write(repo_dir.path().join("README.md"), "# test\n").expect("readme");
    git_support::run_git(repo_dir.path(), &["add", "README.md"]);
    git_support::run_git(repo_dir.path(), &["commit", "-m", "init"]);
    git_support::run_git(
        repo_dir.path(),
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/Acme/Zeal.git",
        ],
    );
    git_support::run_git(repo_dir.path(), &["checkout", "-b", "feat/prs"]);

    let raw_cfg = format!(
        "[plugins.github]\nenabled = true\nurl = \"{mock_url}\"\nbearer_from = \"secret:github\"\n"
    );
    let config = ZealConfig::parse(std::path::Path::new("config.toml"), &raw_cfg).expect("cfg");
    let secrets = Arc::new(InMemorySecretStore::default());
    secrets
        .set_named("github", &SecretString::new(secret_marker.to_string()))
        .expect("set secret");

    let clock_now = Arc::new(std::sync::atomic::AtomicI64::new(1_700_000_000));
    let clock_ref = Arc::clone(&clock_now);
    let store = Arc::new(EventStore::open(&state_dir.path().join("zeal.db")).expect("store"));
    let engine = CoreEngine::with_shared_store(
        Arc::clone(&store),
        config,
        state_dir.path().to_path_buf(),
        BackendRegistry::echo_only(),
        BackendKind::Echo,
    )
    .with_extensions(config_dir.path().to_path_buf(), secrets);
    engine.set_pull_lookup_clock(Arc::new(move || {
        clock_ref.load(std::sync::atomic::Ordering::SeqCst)
    }));

    let session = store
        .create_session(&repo_dir.path().to_string_lossy(), Some("PR discovery"))
        .expect("session");
    // Arbitrary GitHub PR URL in chat text must NEVER trigger a lookup.
    store
        .append_event(
            &session.id,
            None,
            &ServerEvent::UserMessage {
                content: "Look at https://github.com/Other/Repo/pull/999".to_string(),
            },
        )
        .expect("append");

    // 1. Before opt-in: zero calls!
    let CommandOutcome::Direct(ServerEvent::SessionPulls {
        discovery_enabled,
        pulls,
        suggestions,
        ..
    }) = engine
        .handle_command(
            ClientCommand::GetSessionPulls {
                session_id: session.id.clone(),
                generation: 1,
                refresh: false,
            },
            true,
        )
        .await
        .expect("before opt-in")
    else {
        panic!("expected SessionPulls");
    };
    assert!(!discovery_enabled);
    assert!(pulls.is_empty());
    assert!(suggestions.is_empty());
    assert_eq!(calls.lock().expect("calls").len(), 0);

    // The Git & Worktrees page stays on this computer.
    for command in [
        ClientCommand::GetGitPreferences {
            workspace_root: repo_dir.path().to_string_lossy().into_owned(),
        },
        ClientCommand::GetGitHubAccounts,
    ] {
        engine.handle_command(command, true).await.expect("page");
    }
    assert_eq!(calls.lock().expect("calls").len(), 0);

    // Consent for the repository covers a chat without a choice of its own.
    let other = store
        .create_session(&repo_dir.path().to_string_lossy(), Some("Other"))
        .expect("session");
    let choose = |policy| ClientCommand::SetRepoPullDiscovery {
        owner: "acme".to_string(),
        repo: "zeal".to_string(),
        policy,
    };
    let lookup = |generation| ClientCommand::GetSessionPulls {
        session_id: other.id.clone(),
        generation,
        refresh: false,
    };
    let toggle = ClientCommand::SetPullDiscovery {
        session_id: other.id.clone(),
        enabled: true,
    };
    engine
        .handle_command(choose(PullDiscoveryPolicy::Off), true)
        .await
        .expect("off");
    let rejected = engine.handle_command(toggle, true).await.expect("toggle");
    assert!(matches!(rejected, CommandOutcome::Rejected { .. }));
    let off = engine
        .handle_command(lookup(20), true)
        .await
        .expect("pulls");
    assert!(matches!(
        off,
        CommandOutcome::Direct(ServerEvent::SessionPulls {
            discovery_enabled: false,
            ..
        })
    ));
    assert_eq!(calls.lock().expect("calls").len(), 0);
    engine
        .handle_command(choose(PullDiscoveryPolicy::On), true)
        .await
        .expect("on");
    let on = engine
        .handle_command(lookup(21), true)
        .await
        .expect("pulls");
    assert!(matches!(
        on,
        CommandOutcome::Direct(ServerEvent::SessionPulls {
            discovery_enabled: true,
            ..
        })
    ));
    assert!(!calls.lock().expect("calls").is_empty());
    engine
        .handle_command(choose(PullDiscoveryPolicy::PerChat), true)
        .await
        .expect("per chat");

    // 2. After opt-in: 2 matching PRs (fork excluded), zero persisted links, zero write calls.
    engine
        .handle_command(
            ClientCommand::SetPullDiscovery {
                session_id: session.id.clone(),
                enabled: true,
            },
            true,
        )
        .await
        .expect("opt in");
    let CommandOutcome::Direct(ServerEvent::SessionPulls {
        suggestions,
        discovery_outcome,
        ..
    }) = engine
        .handle_command(
            ClientCommand::GetSessionPulls {
                session_id: session.id.clone(),
                generation: 2,
                refresh: false,
            },
            true,
        )
        .await
        .expect("after opt-in")
    else {
        panic!("expected SessionPulls");
    };
    assert_eq!(discovery_outcome, Some(PullLookupOutcome::Ok));
    assert_eq!(suggestions.len(), 2);
    assert_eq!(suggestions[0].key.number, 10);
    assert_eq!(suggestions[0].state, PullState::Draft);
    assert!(!suggestions[0].title.contains('\n'));
    assert_eq!(suggestions[1].key.number, 11);
    assert_eq!(suggestions[1].state, PullState::Open);
    assert!(
        store
            .list_session_pull_links(&session.id)
            .expect("links")
            .is_empty()
    );
    assert!(
        calls
            .lock()
            .expect("calls")
            .iter()
            .all(|(name, _)| name != "create_pull_request")
    );

    // 3. Cache hit within 60 seconds: +59s triggers no new list call.
    let count_before_cache = calls.lock().expect("calls").len();
    clock_now.store(1_700_000_059, std::sync::atomic::Ordering::SeqCst);
    let _ = engine
        .handle_command(
            ClientCommand::GetSessionPulls {
                session_id: session.id.clone(),
                generation: 3,
                refresh: false,
            },
            true,
        )
        .await
        .expect("cached");
    assert_eq!(calls.lock().expect("calls").len(), count_before_cache);

    // 4. Cache expiry at +60s fetches again.
    clock_now.store(1_700_000_060, std::sync::atomic::Ordering::SeqCst);
    let _ = engine
        .handle_command(
            ClientCommand::GetSessionPulls {
                session_id: session.id.clone(),
                generation: 4,
                refresh: false,
            },
            true,
        )
        .await
        .expect("expired");
    assert!(calls.lock().expect("calls").len() > count_before_cache);

    // 5. Link PRs covering Draft/Open/Merged/Closed and checks Passed/Failed/Pending/Unavailable.
    for num in [10u64, 11, 13, 14] {
        engine
            .handle_command(
                ClientCommand::SetSessionPull {
                    session_id: session.id.clone(),
                    key: PullKey {
                        owner: "Acme".to_string(),
                        repo: "Zeal".to_string(),
                        number: num,
                    },
                    linked: true,
                    source: Some(PullSource::BranchConfirmed),
                },
                true,
            )
            .await
            .expect("link");
    }
    let CommandOutcome::Direct(ServerEvent::SessionPulls { pulls, .. }) = engine
        .handle_command(
            ClientCommand::GetSessionPulls {
                session_id: session.id.clone(),
                generation: 5,
                refresh: true,
            },
            true,
        )
        .await
        .expect("linked metadata")
    else {
        panic!("expected SessionPulls");
    };
    assert_eq!(pulls.len(), 4);
    let by_num = |n: u64| pulls.iter().find(|p| p.link.key.number == n).expect("pr");
    let m10 = by_num(10).metadata.as_ref().expect("m10");
    assert_eq!(m10.state, PullState::Draft);
    assert_eq!(m10.checks, PullChecksState::Pending);
    let m11 = by_num(11).metadata.as_ref().expect("m11");
    assert_eq!(m11.state, PullState::Open);
    assert_eq!(m11.checks, PullChecksState::Passed);
    let m13 = by_num(13).metadata.as_ref().expect("m13");
    assert_eq!(m13.state, PullState::Merged);
    assert_eq!(m13.checks, PullChecksState::Failed);
    let m14 = by_num(14).metadata.as_ref().expect("m14");
    assert_eq!(m14.state, PullState::Closed);
    assert_eq!(m14.checks, PullChecksState::Unavailable);

    // 6. Rate-limit throttling (429 with Retry-After: 45) preserves stale metadata.
    {
        let mut g = mode.lock().expect("mode");
        g.status = 429;
        g.retry_after = Some(45);
    }
    clock_now.store(1_700_000_200, std::sync::atomic::Ordering::SeqCst);
    let CommandOutcome::Direct(ServerEvent::SessionPulls { pulls, .. }) = engine
        .handle_command(
            ClientCommand::GetSessionPulls {
                session_id: session.id.clone(),
                generation: 6,
                refresh: true,
            },
            true,
        )
        .await
        .expect("rate limited")
    else {
        panic!("expected SessionPulls");
    };
    let p11 = pulls.iter().find(|p| p.link.key.number == 11).expect("p11");
    assert_eq!(
        p11.outcome,
        Some(PullLookupOutcome::RateLimited {
            retry_after_secs: Some(45)
        })
    );
    assert!(p11.metadata.as_ref().is_some_and(|m| m.stale));

    // Subsequent call before retry deadline skips network.
    let before_throttle = calls.lock().expect("calls").len();
    clock_now.store(1_700_000_220, std::sync::atomic::Ordering::SeqCst);
    let _ = engine
        .handle_command(
            ClientCommand::GetSessionPulls {
                session_id: session.id.clone(),
                generation: 7,
                refresh: false,
            },
            true,
        )
        .await
        .expect("throttled");
    assert_eq!(calls.lock().expect("calls").len(), before_throttle);

    // 7. Offline server keeps manual links usable with stale metadata.
    server_task.abort();
    clock_now.store(1_700_000_400, std::sync::atomic::Ordering::SeqCst);
    let CommandOutcome::Direct(ServerEvent::SessionPulls { pulls, .. }) = engine
        .handle_command(
            ClientCommand::GetSessionPulls {
                session_id: session.id.clone(),
                generation: 8,
                refresh: true,
            },
            true,
        )
        .await
        .expect("offline")
    else {
        panic!("expected SessionPulls");
    };
    let p11 = pulls.iter().find(|p| p.link.key.number == 11).expect("p11");
    assert_eq!(p11.outcome, Some(PullLookupOutcome::Offline));
    assert!(p11.metadata.as_ref().is_some_and(|m| m.stale));
    // Never leaks secret marker.
    assert!(!format!("{pulls:?}").contains(secret_marker));

    // 8. Structured creation binding rejects shell tools and foreign repos.
    let created = zeal_core::extract_created_pull(
        "mcp__github__create_pull_request",
        &json!({
            "number": 77,
            "base": { "repo": { "full_name": "Acme/Zeal" } }
        }),
        ("Acme", "Zeal"),
    );
    assert_eq!(
        created,
        Some(PullKey {
            owner: "Acme".to_string(),
            repo: "Zeal".to_string(),
            number: 77,
        })
    );
    assert!(
        zeal_core::extract_created_pull(
            "run_shell",
            &json!({ "number": 77, "base": { "repo": { "full_name": "Acme/Zeal" } } }),
            ("Acme", "Zeal"),
        )
        .is_none()
    );
    assert!(
        zeal_core::extract_created_pull(
            "mcp__github__create_pull_request",
            &json!({ "number": 77, "base": { "repo": { "full_name": "Evil/Other" } } }),
            ("Acme", "Zeal"),
        )
        .is_none()
    );

    // 9. Unauthorized (401) returns Unauthenticated and never leaks secret.
    let mode_401 = Arc::new(Mutex::new(MockGithubMode {
        status: 401,
        retry_after: None,
        tools: github_read_tools(),
        prs: json!([]),
        checks: json!({}),
        omit_checks: false,
        secret_marker: secret_marker.to_string(),
    }));
    let (url_401, _, task_401) = start_mock_github_mcp(mode_401).await;
    let raw_401 = format!(
        "[plugins.github]\nenabled = true\nurl = \"{url_401}\"\nbearer_from = \"secret:github\"\n"
    );
    let secrets_401 = Arc::new(InMemorySecretStore::default());
    secrets_401
        .set_named("github", &SecretString::new(secret_marker.to_string()))
        .expect("set secret");
    let engine_401 = CoreEngine::with_shared_store(
        Arc::clone(&store),
        ZealConfig::parse(std::path::Path::new("config.toml"), &raw_401).expect("cfg 401"),
        state_dir.path().to_path_buf(),
        BackendRegistry::echo_only(),
        BackendKind::Echo,
    )
    .with_extensions(config_dir.path().to_path_buf(), secrets_401);
    let CommandOutcome::Direct(ServerEvent::SessionPulls {
        discovery_outcome,
        pulls: pulls_401,
        ..
    }) = engine_401
        .handle_command(
            ClientCommand::GetSessionPulls {
                session_id: session.id.clone(),
                generation: 9,
                refresh: true,
            },
            true,
        )
        .await
        .expect("401")
    else {
        panic!("expected SessionPulls");
    };
    assert_eq!(discovery_outcome, Some(PullLookupOutcome::Unauthenticated));
    assert!(!format!("{pulls_401:?}").contains(secret_marker));
    task_401.abort();

    // 10. Disabled integration returns Disabled.
    let disabled_engine = CoreEngine::with_shared_store(
        Arc::clone(&store),
        ZealConfig::default(),
        state_dir.path().to_path_buf(),
        BackendRegistry::echo_only(),
        BackendKind::Echo,
    )
    .with_extensions(
        config_dir.path().to_path_buf(),
        Arc::new(InMemorySecretStore::default()),
    );
    let CommandOutcome::Direct(ServerEvent::SessionPulls {
        discovery_outcome,
        pulls: disabled_pulls,
        ..
    }) = disabled_engine
        .handle_command(
            ClientCommand::GetSessionPulls {
                session_id: session.id.clone(),
                generation: 10,
                refresh: false,
            },
            true,
        )
        .await
        .expect("disabled")
    else {
        panic!("expected SessionPulls");
    };
    assert_eq!(discovery_outcome, Some(PullLookupOutcome::Disabled));
    assert!(
        disabled_pulls
            .iter()
            .all(|p| p.outcome == Some(PullLookupOutcome::Disabled))
    );

    // 11. Write-only server reports UnsupportedTool and never calls write tool.
    let mode_write = Arc::new(Mutex::new(MockGithubMode {
        status: 200,
        retry_after: None,
        tools: json!([{
            "name": "list_pull_requests",
            "description": "Mutating fake",
            "annotations": { "readOnlyHint": false, "destructiveHint": true },
            "inputSchema": { "type": "object", "properties": {} }
        }]),
        prs: json!([]),
        checks: json!({}),
        omit_checks: false,
        secret_marker: secret_marker.to_string(),
    }));
    let (url_w, calls_w, task_w) = start_mock_github_mcp(mode_write).await;
    let raw_w = format!(
        "[plugins.github]\nenabled = true\nurl = \"{url_w}\"\nbearer_from = \"secret:github\"\n"
    );
    let secrets_w = Arc::new(InMemorySecretStore::default());
    secrets_w
        .set_named("github", &SecretString::new(secret_marker.to_string()))
        .expect("set secret");
    let engine_w = CoreEngine::with_shared_store(
        Arc::clone(&store),
        ZealConfig::parse(std::path::Path::new("config.toml"), &raw_w).expect("cfg w"),
        state_dir.path().to_path_buf(),
        BackendRegistry::echo_only(),
        BackendKind::Echo,
    )
    .with_extensions(config_dir.path().to_path_buf(), secrets_w);
    let CommandOutcome::Direct(ServerEvent::SessionPulls {
        discovery_outcome,
        pulls: pulls_w,
        ..
    }) = engine_w
        .handle_command(
            ClientCommand::GetSessionPulls {
                session_id: session.id.clone(),
                generation: 11,
                refresh: true,
            },
            true,
        )
        .await
        .expect("unsupported")
    else {
        panic!("expected SessionPulls");
    };
    assert_eq!(discovery_outcome, Some(PullLookupOutcome::UnsupportedTool));
    assert!(
        pulls_w
            .iter()
            .all(|p| p.outcome == Some(PullLookupOutcome::UnsupportedTool))
    );
    assert_eq!(calls_w.lock().expect("calls_w").len(), 0);
    task_w.abort();
}
