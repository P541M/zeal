//! The managed browser behind the permission broker, for the native agent and over the
//! Internal MCP Bridge. A fake browser answers; nothing needs to be installed.

#[path = "../../../zeal-browser/tests/support/fake_cdp.rs"]
mod fake_cdp;

use fake_cdp::FakeLauncher;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::fmt::Write as _;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{Notify, broadcast, mpsc};
use tokio_util::sync::CancellationToken;
use zeal_agents::{
    AgentBackend, AgentError, BackendEvent, BackendPermissionQuery, BackendPermissionReply,
    BackendTurnRequest, BridgeEndpointConfig, ChildPidCallback, PermissionCallback,
};
use zeal_core::{
    BackendRegistry, CommandOutcome, CoreEngine, EventStore, LiveConfig, LlmConfig,
    NativeAgentBackend, RepoMapConfig, ZealConfig,
};
use zeal_llm::{ContentBlock, LlmError, LlmProvider, LlmRequest, LlmStreamEvent};
use zeal_protocol::{
    AutonomyMode, BackendKind, BrowserInput, BrowserPhase, ClientCommand, EventEnvelope,
    LlmProviderKind, PermissionScope, SecretText, ServerEvent, TaskIsolation,
};

/// Only guards against hanging.
const WAIT: Duration = Duration::from_secs(60);

type Step = (String, Value);

/// Answers with one tool call per step, then with text.
struct Scripted {
    steps: Arc<Mutex<VecDeque<Step>>>,
    requests: Arc<Mutex<Vec<LlmRequest>>>,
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
            let number = {
                let mut requests = self.requests.lock().expect("requests");
                requests.push(req);
                requests.len()
            };
            let step = self.steps.lock().expect("steps").pop_front();
            if let Some((name, input)) = step {
                let call = LlmStreamEvent::ToolUseComplete {
                    gemini: None,
                    id: format!("call-{number}"),
                    name,
                    input,
                };
                let _ = tx.send(call).await;
            }
            let _ = tx.send(LlmStreamEvent::Done).await;
            Ok(())
        })
    }
}

/// What the running turn of an external agent was given.
struct Turn {
    endpoint: Option<BridgeEndpointConfig>,
    on_permission: PermissionCallback,
}

/// An external agent that hands its turn to the test and waits for it.
struct External {
    turns: mpsc::UnboundedSender<Turn>,
    finish: Arc<Notify>,
}

impl AgentBackend for External {
    fn kind(&self) -> BackendKind {
        BackendKind::Claude
    }

    fn run_turn<'a>(
        &'a self,
        req: BackendTurnRequest,
        _event_tx: mpsc::Sender<BackendEvent>,
        on_permission: PermissionCallback,
        _on_spawn: Option<ChildPidCallback>,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>> {
        Box::pin(async move {
            let _ = self.turns.send(Turn {
                endpoint: req.bridge_endpoint,
                on_permission,
            });
            tokio::select! {
                () = self.finish.notified() => Ok(()),
                () = cancel.cancelled() => Err(AgentError::Cancelled),
            }
        })
    }
}

#[derive(Default)]
struct Setup {
    hooks: Option<String>,
    browser_toml: String,
    sandbox_toml: String,
}

struct Harness {
    engine: Arc<CoreEngine>,
    store: Arc<EventStore>,
    launcher: Arc<FakeLauncher>,
    session_id: String,
    events: broadcast::Receiver<EventEnvelope>,
    turns: mpsc::UnboundedReceiver<Turn>,
    finish: Arc<Notify>,
    steps: Arc<Mutex<VecDeque<Step>>>,
    requests: Arc<Mutex<Vec<LlmRequest>>>,
    dir: TempDir,
}

fn toml_path(path: &std::path::Path) -> String {
    format!("'{}'", path.display())
}

impl Harness {
    async fn new(backend: BackendKind, mode: AutonomyMode) -> Self {
        Self::with(backend, mode, Setup::default()).await
    }

    async fn with(backend: BackendKind, mode: AutonomyMode, setup: Setup) -> Self {
        let dir = TempDir::new().expect("tempdir");
        let ws = dir.path().join("ws");
        let state = dir.path().join("state");
        let config_dir = dir.path().join("config");
        for path in [&ws, &state, &config_dir] {
            std::fs::create_dir_all(path).expect("dir");
        }
        // Any file outside the workspace: the fake launcher starts nothing.
        let program = dir.path().join("browser.exe");
        std::fs::write(&program, b"").expect("program");
        if let Some(hooks) = &setup.hooks {
            std::fs::write(config_dir.join("hooks.toml"), hooks).expect("hooks");
        }
        let executable = if setup.browser_toml.contains("executable") {
            String::new()
        } else {
            format!("executable = {}\n", toml_path(&program))
        };
        let toml = format!(
            "[browser]\n{executable}{}\n[sandbox]\n{}\n",
            setup.browser_toml, setup.sandbox_toml
        );
        std::fs::write(config_dir.join("config.toml"), &toml).expect("config");
        let config: ZealConfig = toml::from_str(&toml).expect("parse config");

        let store = Arc::new(EventStore::open(&state.join("zeal.db")).expect("db"));
        let steps = Arc::new(Mutex::new(VecDeque::new()));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let provider = Scripted {
            steps: Arc::clone(&steps),
            requests: Arc::clone(&requests),
        };
        let native = NativeAgentBackend::with_provider_override(
            Arc::clone(&store),
            LlmConfig::default(),
            config_dir.clone(),
            Arc::new(provider),
        )
        .with_repo_map(RepoMapConfig {
            enabled: false,
            max_chars: 1000,
        });
        let (turn_tx, turns) = mpsc::unbounded_channel();
        let finish = Arc::new(Notify::new());
        let mut registry = BackendRegistry::new();
        registry.register(Arc::new(native));
        registry.register(Arc::new(External {
            turns: turn_tx,
            finish: Arc::clone(&finish),
        }));
        let launcher = Arc::new(FakeLauncher::default());
        let engine = CoreEngine::with_shared_store(
            Arc::clone(&store),
            LiveConfig::new(config),
            state.clone(),
            registry,
            BackendKind::Native,
        )
        .with_global_hooks(config_dir.clone())
        .with_extensions(config_dir, Arc::new(zeal_llm::InMemorySecretStore::new()))
        .with_browser_launcher(launcher.clone());
        let engine = Arc::new(engine);
        if backend != BackendKind::Native {
            engine.ensure_bridge().await.expect("bridge");
        }
        let events = engine.subscribe_broadcast();
        let outcome = engine
            .handle_command(
                ClientCommand::CreateSession {
                    account: None,
                    workspace_root: ws.to_string_lossy().into_owned(),
                    title: None,
                    backend: Some(backend),
                    model: None,
                    acp_agent: None,
                    reasoning_effort: None,
                    autonomy_mode: Some(mode),
                },
                true,
            )
            .await
            .expect("create");
        let CommandOutcome::Accepted {
            session_id: Some(session_id),
        } = outcome
        else {
            panic!("unexpected {outcome:?}");
        };
        Self {
            engine,
            store,
            launcher,
            session_id,
            events,
            turns,
            finish,
            steps,
            requests,
            dir,
        }
    }

    fn script(&self, steps: &[(&str, Value)]) {
        self.steps.lock().expect("steps").extend(
            steps
                .iter()
                .map(|(name, input)| ((*name).to_string(), input.clone())),
        );
    }

    async fn command(&self, command: ClientCommand) -> CommandOutcome {
        self.engine
            .handle_command(command, true)
            .await
            .expect("command")
    }

    async fn prompt(&self) {
        self.command(ClientCommand::SendPrompt {
            session_id: self.session_id.clone(),
            content: "go".to_string(),
        })
        .await;
    }

    async fn wait_event(&mut self, wanted: impl Fn(&ServerEvent) -> bool) -> ServerEvent {
        tokio::time::timeout(WAIT, async {
            loop {
                let envelope = self.events.recv().await.expect("event");
                if wanted(&envelope.event) {
                    return envelope.event;
                }
            }
        })
        .await
        .expect("expected event in time")
    }

    /// The next question as `(request id, tool name, detail)`.
    async fn question(&mut self) -> (String, String, String) {
        let event = self
            .wait_event(|event| matches!(event, ServerEvent::PermissionRequested { .. }))
            .await;
        let ServerEvent::PermissionRequested {
            request_id,
            tool_name,
            detail,
            ..
        } = event
        else {
            unreachable!("filtered above");
        };
        (request_id, tool_name, detail)
    }

    async fn approve(&self, request_id: String) {
        self.command(ClientCommand::ApprovePermission {
            request_id,
            scope: PermissionScope::Once,
        })
        .await;
    }

    async fn approve_next(&mut self) -> (String, String) {
        let (request_id, tool_name, detail) = self.question().await;
        self.approve(request_id).await;
        (tool_name, detail)
    }

    async fn turn_done(&mut self) {
        self.wait_event(|event| matches!(event, ServerEvent::TurnCompleted))
            .await;
    }

    async fn external_turn(&mut self) -> Turn {
        tokio::time::timeout(WAIT, self.turns.recv())
            .await
            .expect("turn in time")
            .expect("turn")
    }

    /// The results that the model was given.
    fn tool_results(&self) -> Vec<String> {
        let requests = self.requests.lock().expect("requests");
        let Some(last) = requests.last() else {
            return Vec::new();
        };
        last.messages
            .iter()
            .flat_map(|message| &message.content)
            .filter_map(|block| match block {
                ContentBlock::ToolResult { content, .. } => Some(content.clone()),
                _ => None,
            })
            .collect()
    }

    fn stored(&self) -> Vec<ServerEvent> {
        self.store
            .events_since(&self.session_id, 0)
            .expect("events")
            .into_iter()
            .map(|envelope| envelope.event)
            .collect()
    }

    fn audit(&self) -> Vec<zeal_core::PermissionAuditRecord> {
        self.store
            .list_permission_audit(&self.session_id)
            .expect("audit")
    }

    fn questions_asked(&self) -> usize {
        self.stored()
            .iter()
            .filter(|event| matches!(event, ServerEvent::PermissionRequested { .. }))
            .count()
    }

    fn commands_sent(&self, method: &str) -> usize {
        (0..self.launcher.launches())
            .map(|index| self.launcher.browser(index).count(method))
            .sum()
    }

    fn tainted(&self) -> bool {
        self.stored()
            .iter()
            .any(|event| matches!(event, ServerEvent::ContextTainted { .. }))
    }
}

async fn rpc(endpoint: &BridgeEndpointConfig, method: &str, params: Value) -> Value {
    let address = endpoint
        .url
        .strip_prefix("http://")
        .and_then(|url| url.strip_suffix("/mcp"))
        .expect("bridge url");
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params }).to_string();
    let request = format!(
        "POST /mcp HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {}\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        endpoint.bearer_token,
        body.len()
    );
    let mut stream = TcpStream::connect(address).await.expect("connect");
    stream.write_all(request.as_bytes()).await.expect("write");
    let mut reply = String::new();
    stream.read_to_string(&mut reply).await.expect("read");
    let (_, body) = reply.split_once("\r\n\r\n").expect("body");
    serde_json::from_str::<Value>(body).expect("json")["result"].clone()
}

/// Calls a bridge tool and returns `(is_error, text)`.
fn call(
    endpoint: &BridgeEndpointConfig,
    name: &'static str,
    arguments: Value,
) -> tokio::task::JoinHandle<(bool, String)> {
    let endpoint = endpoint.clone();
    tokio::spawn(async move {
        let result = rpc(
            &endpoint,
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        )
        .await;
        (
            result["isError"].as_bool().expect("isError"),
            result["content"][0]["text"]
                .as_str()
                .expect("text")
                .to_string(),
        )
    })
}

async fn finished(call: tokio::task::JoinHandle<(bool, String)>) -> (bool, String) {
    tokio::time::timeout(WAIT, call)
        .await
        .expect("reply in time")
        .expect("call")
}

#[tokio::test]
async fn native_open_asks_once_and_audits() {
    let mut harness = Harness::new(BackendKind::Native, AutonomyMode::Supervised).await;
    harness.script(&[(
        "browser_open",
        json!({ "url": "http://a.test/page?token=QUERYMARKER" }),
    )]);
    harness.prompt().await;
    let (tool_name, detail) = harness.approve_next().await;
    assert_eq!(tool_name, "browser_open");
    assert!(detail.contains("http://a.test/page"), "{detail}");
    assert!(!detail.contains("QUERYMARKER"), "{detail}");
    harness.turn_done().await;

    assert_eq!(harness.questions_asked(), 1);
    let audit = harness.audit();
    assert_eq!(audit.len(), 1, "{audit:?}");
    assert_eq!(audit[0].tool_name, "browser_open");
    assert_eq!(audit[0].decided_by, "user");
    assert!(!audit[0].args_json.contains("QUERYMARKER"));
    assert_eq!(harness.commands_sent("Page.navigate"), 1);
}

#[tokio::test]
async fn bridge_open_uses_the_same_question() {
    let mut harness = Harness::new(BackendKind::Claude, AutonomyMode::Supervised).await;
    harness.prompt().await;
    let turn = harness.external_turn().await;
    let endpoint = turn.endpoint.expect("bridge");

    let listed = rpc(&endpoint, "tools/list", json!({})).await;
    let names: Vec<&str> = listed["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    assert!(names.contains(&"zeal_browser_open"), "{names:?}");

    let open = call(
        &endpoint,
        "zeal_browser_open",
        json!({ "url": "http://a.test/" }),
    );
    let (tool_name, _) = harness.approve_next().await;
    assert_eq!(tool_name, "browser_open");
    let (is_error, text) = finished(open).await;
    assert!(!is_error, "{text}");
    assert_eq!(harness.questions_asked(), 1);
    assert_eq!(harness.audit().len(), 1);
    harness.finish.notify_one();
    harness.turn_done().await;
}

#[tokio::test]
async fn a_sub_agent_gets_an_error_instead_of_a_question() {
    let mut harness = Harness::new(BackendKind::Claude, AutonomyMode::Supervised).await;
    let workspace_root = harness.dir.path().join("ws").to_string_lossy().into_owned();
    harness
        .command(ClientCommand::EnqueueTask {
            workspace_root,
            prompt: "go".to_string(),
            backend: Some(BackendKind::Claude),
            model: None,
            acp_agent: None,
            isolation: TaskIsolation::Local,
            autonomy_mode: AutonomyMode::Supervised,
            verification_gate: None,
        })
        .await;
    let turn = harness.external_turn().await;
    let endpoint = turn.endpoint.expect("bridge");
    let (is_error, text) = finished(call(
        &endpoint,
        "zeal_browser_open",
        json!({ "url": "http://a.test/" }),
    ))
    .await;
    assert!(is_error);
    assert_eq!(text, "this needs approval in an interactive session");
    assert_eq!(harness.launcher.launches(), 0);
    harness.finish.notify_one();
}

/// The own prompt of an external program for `browser_eval_js`.
fn eval_prompt(turn: &Turn) -> tokio::task::JoinHandle<BackendPermissionReply> {
    tokio::spawn((turn.on_permission)(BackendPermissionQuery {
        request_id: "1".to_string(),
        tool_name: "mcp__zeal__zeal_browser_eval_js".to_string(),
        input: json!({ "expression": "'EXPRMARKER'" }),
    }))
}

#[tokio::test]
async fn a_question_of_a_queued_task_shows_the_expression_and_does_not_store_it() {
    let mut harness = Harness::new(BackendKind::Claude, AutonomyMode::Supervised).await;
    let workspace_root = harness.dir.path().join("ws").to_string_lossy().into_owned();
    harness
        .command(ClientCommand::EnqueueTask {
            workspace_root,
            prompt: "go".to_string(),
            backend: Some(BackendKind::Claude),
            model: None,
            acp_agent: None,
            isolation: TaskIsolation::Local,
            autonomy_mode: AutonomyMode::Supervised,
            verification_gate: None,
        })
        .await;
    let turn = harness.external_turn().await;
    let asked = eval_prompt(&turn);
    let event = harness
        .wait_event(|event| matches!(event, ServerEvent::PermissionRequested { .. }))
        .await;
    let ServerEvent::PermissionRequested {
        request_id,
        session_id,
        detail,
        ..
    } = event
    else {
        unreachable!("filtered above");
    };
    assert!(detail.contains("EXPRMARKER"), "{detail}");
    let replayed = harness.engine.events_since(&session_id, 0).await;
    assert!(format!("{replayed:?}").contains("EXPRMARKER"));
    let stored = harness.store.events_since(&session_id, 0).expect("events");
    assert!(!format!("{stored:?}").contains("EXPRMARKER"));

    harness.approve(request_id).await;
    let reply = tokio::time::timeout(WAIT, asked)
        .await
        .expect("answered")
        .expect("reply");
    assert!(matches!(reply, BackendPermissionReply::Allow { .. }));
    let replayed = harness.engine.events_since(&session_id, 0).await;
    assert!(!format!("{replayed:?}").contains("EXPRMARKER"));
    harness.finish.notify_one();
}

#[tokio::test]
async fn the_expression_of_a_dropped_question_is_forgotten() {
    let mut harness = Harness::new(BackendKind::Claude, AutonomyMode::Supervised).await;
    harness.prompt().await;
    let turn = harness.external_turn().await;
    let asked = eval_prompt(&turn);
    harness.question().await;
    asked.abort();
    harness
        .wait_event(|event| matches!(event, ServerEvent::PermissionResolved { .. }))
        .await;
    let replayed = harness.engine.events_since(&harness.session_id, 0).await;
    assert!(!format!("{replayed:?}").contains("EXPRMARKER"));
    harness.finish.notify_one();
}

#[tokio::test]
async fn an_unanswered_bridge_question_ends_after_5_minutes() {
    let mut harness = Harness::new(BackendKind::Claude, AutonomyMode::Supervised).await;
    harness.prompt().await;
    let turn = harness.external_turn().await;
    let endpoint = turn.endpoint.expect("bridge");
    let open = call(
        &endpoint,
        "zeal_browser_open",
        json!({ "url": "http://a.test/" }),
    );
    harness.question().await;

    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(299)).await;
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    assert!(!open.is_finished(), "the question ended early");
    tokio::time::advance(Duration::from_secs(2)).await;
    tokio::time::resume();

    let (is_error, text) = finished(open).await;
    assert!(is_error);
    assert!(text.contains("in time"), "{text}");
    harness
        .wait_event(|event| matches!(event, ServerEvent::PermissionResolved { .. }))
        .await;
    assert_eq!(harness.launcher.launches(), 0);
    harness.finish.notify_one();
}

/// Opens `http://a.test/` with approval and leaves a click waiting for its answer.
async fn open_then_ask_to_click(harness: &mut Harness) -> String {
    harness.script(&[
        ("browser_open", json!({ "url": "http://a.test/" })),
        ("browser_dom_snapshot", json!({})),
        ("browser_click", json!({ "ref": 1 })),
    ]);
    harness.prompt().await;
    harness.approve_next().await;
    let (request_id, tool_name, _) = harness.question().await;
    assert_eq!(tool_name, "browser_click");
    request_id
}

#[tokio::test]
async fn approval_after_the_page_moved_does_nothing() {
    let mut harness = Harness::new(BackendKind::Native, AutonomyMode::Supervised).await;
    let request_id = open_then_ask_to_click(&mut harness).await;

    let mut pages = harness.engine.subscribe_browser_events();
    let browser = harness.launcher.browser(0);
    browser.commit(&browser.page_session(0), "http://b.test/");
    tokio::time::timeout(WAIT, async {
        loop {
            let envelope = pages.recv().await.expect("browser event");
            if let ServerEvent::BrowserStatus { url, .. } = envelope.event
                && url.expose().contains("b.test")
            {
                return;
            }
        }
    })
    .await
    .expect("the page moved");
    harness.approve(request_id).await;
    harness.turn_done().await;

    assert_eq!(harness.commands_sent("Input.dispatchMouseEvent"), 0);
    let results = harness.tool_results();
    assert!(results[2].contains("the page changed"), "{results:?}");
}

#[tokio::test]
async fn takeover_while_a_question_is_open_does_nothing() {
    let mut harness = Harness::new(BackendKind::Native, AutonomyMode::Supervised).await;
    let request_id = open_then_ask_to_click(&mut harness).await;
    harness
        .command(ClientCommand::BrowserTakeover {
            session_id: harness.session_id.clone(),
            take: true,
        })
        .await;
    harness.approve(request_id).await;
    harness.turn_done().await;

    assert_eq!(harness.commands_sent("Input.dispatchMouseEvent"), 0);
    let results = harness.tool_results();
    assert!(
        results[2].contains("the user has control of the browser"),
        "{results:?}"
    );
}

#[tokio::test]
async fn the_first_input_of_the_user_pauses_the_agent_and_is_sent_once() {
    let mut harness = Harness::new(BackendKind::Native, AutonomyMode::Supervised).await;
    let request_id = open_then_ask_to_click(&mut harness).await;
    let outcome = harness
        .command(ClientCommand::BrowserUserInput {
            session_id: harness.session_id.clone(),
            input: BrowserInput::Text {
                text: SecretText::new("hunter2"),
            },
        })
        .await;
    assert!(
        matches!(outcome, CommandOutcome::Accepted { .. }),
        "{outcome:?}"
    );
    harness
        .launcher
        .browser(0)
        .wait_count("Input.insertText", 1)
        .await;
    harness.approve(request_id).await;
    harness.turn_done().await;

    assert_eq!(harness.commands_sent("Input.insertText"), 1);
    assert_eq!(harness.commands_sent("Input.dispatchMouseEvent"), 0);
    let results = harness.tool_results();
    assert!(
        results[2].contains("the user has control of the browser"),
        "{results:?}"
    );
    let stored = format!("{:?}", harness.stored());
    assert!(!stored.contains("hunter2"), "{stored}");
    for record in harness.audit() {
        assert!(!record.args_json.contains("hunter2"), "{record:?}");
    }
}

#[tokio::test]
async fn a_pre_tool_hook_can_deny_a_browser_call() {
    let command = if cfg!(windows) {
        r#"["cmd", "/C", "exit 1"]"#
    } else {
        r#"["sh", "-c", "exit 1"]"#
    };
    let hooks = format!(
        "[[pre_tool]]\nname = \"no-browser\"\ncommand = {command}\ntools = [\"browser_open\"]\n"
    );
    let setup = || Setup {
        hooks: Some(hooks.clone()),
        ..Setup::default()
    };
    let url = json!({ "url": "http://a.test/" });

    let mut native = Harness::with(BackendKind::Native, AutonomyMode::Yolo, setup()).await;
    native.script(&[("browser_open", url.clone())]);
    native.prompt().await;
    native.turn_done().await;
    let results = native.tool_results();
    assert!(
        results[0].contains("blocked by hook 'no-browser'"),
        "{results:?}"
    );
    assert_eq!(native.launcher.launches(), 0);
    assert_eq!(native.audit()[0].rule_matched, "hook:no-browser");

    let mut bridge = Harness::with(BackendKind::Claude, AutonomyMode::Yolo, setup()).await;
    bridge.prompt().await;
    let turn = bridge.external_turn().await;
    let (is_error, text) = finished(call(
        &turn.endpoint.expect("bridge"),
        "zeal_browser_open",
        url,
    ))
    .await;
    assert!(is_error);
    assert!(text.contains("blocked by hook 'no-browser'"), "{text}");
    assert_eq!(bridge.launcher.launches(), 0);
    bridge.finish.notify_one();
}

#[tokio::test]
async fn browser_results_are_framed_and_taint_the_session() {
    let frame = "<zeal-context kind=\"browser\" trust=\"data\">";
    let url = json!({ "url": "http://localhost:3000/" });

    let mut native = Harness::new(BackendKind::Native, AutonomyMode::AutoWorkspace).await;
    native.script(&[
        ("browser_open", url.clone()),
        ("browser_dom_snapshot", json!({})),
    ]);
    native.prompt().await;
    native.turn_done().await;
    let results = native.tool_results();
    assert_eq!(results.len(), 2);
    for result in &results {
        assert!(result.starts_with(frame), "{result}");
    }
    assert!(results[0].contains("Fake title"), "{results:?}");
    assert!(native.tainted());
    assert_eq!(native.questions_asked(), 0);

    let mut bridge = Harness::new(BackendKind::Claude, AutonomyMode::AutoWorkspace).await;
    bridge.prompt().await;
    let turn = bridge.external_turn().await;
    let (is_error, text) = finished(call(
        &turn.endpoint.expect("bridge"),
        "zeal_browser_open",
        url,
    ))
    .await;
    assert!(!is_error, "{text}");
    assert!(text.contains("zeal-context kind="), "{text}");
    assert!(bridge.tainted());
    bridge.finish.notify_one();
}

/// Collects everything that is logged on this thread.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<String>>);

impl tracing::field::Visit for Log {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        let _ = write!(self.0.lock().expect("log"), " {}={value:?}", field.name());
    }
}

impl tracing::Subscriber for Log {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, attributes: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        attributes.record(&mut self.clone());
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, values: &tracing::span::Record<'_>) {
        values.record(&mut self.clone());
    }

    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        event.record(&mut self.clone());
    }

    fn enter(&self, _: &tracing::span::Id) {}

    fn exit(&self, _: &tracing::span::Id) {}
}

#[tokio::test]
async fn typed_text_and_query_tokens_are_nowhere() {
    const MARKERS: [&str; 3] = ["TYPEDMARKER", "EXPRMARKER", "QUERYMARKER"];
    let log = Log::default();
    // For the whole process: a subscriber of this thread alone can miss a call site that a
    // parallel test reached first, which leaves the log empty.
    tracing::subscriber::set_global_default(log.clone()).expect("only subscriber");
    let url = json!({ "url": "http://a.test/?q=QUERYMARKER#QUERYMARKER" });
    let typed = json!({ "ref": 1, "text": "TYPEDMARKER", "submit": true });
    let script = json!({ "expression": "'EXPRMARKER'" });

    let mut native = Harness::new(BackendKind::Native, AutonomyMode::Supervised).await;
    native.script(&[
        ("browser_open", url.clone()),
        ("browser_dom_snapshot", json!({})),
        ("browser_type", typed.clone()),
        ("browser_eval_js", script.clone()),
    ]);
    native.prompt().await;
    native.approve_next().await;
    let (_, detail) = native.approve_next().await;
    assert!(detail.contains("Type 11 characters"), "{detail}");
    let (request_id, tool_name, detail) = native.question().await;
    assert_eq!(tool_name, "browser_eval_js");
    // The user sees what would run, also after a reconnect, but it is not stored.
    assert!(detail.contains("EXPRMARKER"), "{detail}");
    let replayed = native
        .engine
        .events_since(&native.session_id, 0)
        .await
        .expect("replay");
    assert!(format!("{replayed:?}").contains("EXPRMARKER"));
    assert!(!format!("{:?}", native.stored()).contains("EXPRMARKER"));
    native.approve(request_id).await;
    native.turn_done().await;
    let timing = log.0.lock().expect("log").clone();
    for field in [
        "turn timing",
        "checkpointed_ms",
        "first_event_ms",
        "complete_ms",
    ] {
        assert!(timing.contains(field), "{field}: {timing}");
    }
    let replayed = native
        .engine
        .events_since(&native.session_id, 0)
        .await
        .expect("replay");
    assert!(!format!("{replayed:?}").contains("EXPRMARKER"));
    assert!(native.commands_sent("Runtime.evaluate") > 0);

    let mut bridge = Harness::new(BackendKind::Claude, AutonomyMode::Supervised).await;
    bridge.prompt().await;
    let turn = bridge.external_turn().await;
    // The external program's own prompt for the tool.
    for (tool_name, input) in [
        ("mcp__zeal__zeal_browser_type", typed.clone()),
        ("mcp__zeal__zeal_browser_eval_js", script.clone()),
    ] {
        let asked = tokio::spawn((turn.on_permission)(BackendPermissionQuery {
            request_id: "1".to_string(),
            tool_name: tool_name.to_string(),
            input: input.clone(),
        }));
        let (request_id, _, detail) = bridge.question().await;
        assert_eq!(
            detail.contains("EXPRMARKER"),
            tool_name.ends_with("eval_js")
        );
        assert!(!detail.contains("TYPEDMARKER"), "{detail}");
        bridge.approve(request_id).await;
        let reply = tokio::time::timeout(WAIT, asked)
            .await
            .expect("answered")
            .expect("reply");
        // The call itself keeps its input.
        assert!(matches!(
            reply,
            BackendPermissionReply::Allow { updated_input: Some(updated) } if updated == input
        ));
    }
    let endpoint = turn.endpoint.expect("bridge");
    let open = call(&endpoint, "zeal_browser_open", url);
    bridge.approve_next().await;
    finished(open).await;
    finished(call(&endpoint, "zeal_browser_dom_snapshot", json!({}))).await;
    let typing = call(&endpoint, "zeal_browser_type", typed);
    bridge.approve_next().await;
    finished(typing).await;
    bridge.finish.notify_one();
    bridge.turn_done().await;

    // A search of the user.
    let mut pages = native.engine.subscribe_browser_events();
    native
        .command(ClientCommand::SearchBrowser {
            session_id: native.session_id.clone(),
            query: SecretText::from("QUERYMARKER"),
        })
        .await;
    page_status(&mut pages, |phase, address, _| {
        phase == BrowserPhase::Ready && address.contains("google.com")
    })
    .await;

    for harness in [&native, &bridge] {
        let stored = format!("{:?}", harness.stored());
        let audit = format!("{:?}", harness.audit());
        let mut database = Vec::new();
        for name in ["zeal.db", "zeal.db-wal"] {
            let path = harness.dir.path().join("state").join(name);
            database.extend(std::fs::read(path).unwrap_or_default());
        }
        assert!(!database.is_empty());
        let database = String::from_utf8_lossy(&database);
        for marker in MARKERS {
            assert!(!stored.contains(marker), "{marker} in events: {stored}");
            assert!(!audit.contains(marker), "{marker} in audit: {audit}");
            assert!(!database.contains(marker), "{marker} in the database");
        }
    }
    let logged = log.0.lock().expect("log").clone();
    for marker in MARKERS {
        assert!(!logged.contains(marker), "{marker} was logged");
    }
}

impl Harness {
    /// Opens `url` as the user and waits until the page has loaded. The commands of the
    /// user run in order, so all before it are done then.
    async fn user_opens(&self, url: &str, pages: &mut broadcast::Receiver<EventEnvelope>) {
        self.command(ClientCommand::BrowserNavigate {
            session_id: self.session_id.clone(),
            url: SecretText::from(url),
        })
        .await;
        page_status(pages, |_, address, _| address == url).await;
    }

    fn navigations(&self) -> Vec<String> {
        (0..self.launcher.launches())
            .flat_map(|index| self.launcher.browser(index).calls())
            .filter(|call| call.method == "Page.navigate")
            .filter_map(|call| call.params["url"].as_str().map(str::to_string))
            .collect()
    }
}

async fn page_status(
    pages: &mut broadcast::Receiver<EventEnvelope>,
    wanted: impl Fn(BrowserPhase, &str, Option<&str>) -> bool,
) {
    tokio::time::timeout(WAIT, async {
        loop {
            let envelope = pages.recv().await.expect("status");
            if let ServerEvent::BrowserStatus {
                phase,
                url,
                message,
                ..
            } = envelope.event
                && wanted(phase, url.expose(), message.as_deref())
            {
                return;
            }
        }
    })
    .await
    .expect("status in time");
}

#[tokio::test]
async fn a_new_tab_opens_the_start_page_only_without_a_page() {
    for start in ["https://www.google.com/", "http://a.test/start"] {
        let browser_toml = if start.contains("a.test") {
            format!("new_tab_url = \"{start}\"")
        } else {
            String::new()
        };
        let setup = Setup {
            browser_toml,
            ..Setup::default()
        };
        let harness = Harness::with(BackendKind::Native, AutonomyMode::Yolo, setup).await;
        let mut pages = harness.engine.subscribe_browser_events();
        let open = || ClientCommand::OpenBrowserTab {
            session_id: harness.session_id.clone(),
        };
        harness.command(open()).await;
        harness.command(open()).await;
        harness.user_opens("http://b.test/", &mut pages).await;
        harness.command(open()).await;
        harness.user_opens("http://c.test/", &mut pages).await;
        assert_eq!(
            harness.navigations(),
            [start, "http://b.test/", "http://c.test/"]
        );
    }
}

#[tokio::test]
async fn a_search_uses_the_provider_and_the_network_policy() {
    let setup = |browser_toml: &str, sandbox_toml: &str| Setup {
        browser_toml: browser_toml.to_string(),
        sandbox_toml: sandbox_toml.to_string(),
        ..Setup::default()
    };
    let provider = "search_provider = \"duckduckgo\"";
    let blocked = format!("{provider}\nblocked_origins = [\"duckduckgo.com\"]");
    for (setup, allowed) in [
        (setup(provider, ""), true),
        (setup(&blocked, ""), false),
        (setup(provider, "network_allowlist = [\"a.test\"]"), false),
    ] {
        let harness = Harness::with(BackendKind::Native, AutonomyMode::Yolo, setup).await;
        let mut pages = harness.engine.subscribe_browser_events();
        harness
            .command(ClientCommand::SearchBrowser {
                session_id: harness.session_id.clone(),
                query: SecretText::from("a&b=c #d é"),
            })
            .await;
        if allowed {
            page_status(&mut pages, |phase, _, _| phase == BrowserPhase::Ready).await;
            assert_eq!(
                harness.navigations(),
                ["https://duckduckgo.com/?q=a%26b%3Dc+%23d+%C3%A9"]
            );
        } else {
            page_status(&mut pages, |phase, _, message| {
                phase == BrowserPhase::Failed
                    && message.is_some_and(|message| message.contains("is not allowed"))
            })
            .await;
            assert!(harness.navigations().is_empty());
        }
    }
}

#[tokio::test]
async fn a_browser_that_is_off_says_so_in_its_pane() {
    let setup = Setup {
        browser_toml: "enabled = false".to_string(),
        ..Setup::default()
    };
    let harness = Harness::with(BackendKind::Native, AutonomyMode::Yolo, setup).await;
    let mut pages = harness.engine.subscribe_browser_events();
    let outcome = harness
        .command(ClientCommand::OpenBrowserTab {
            session_id: harness.session_id.clone(),
        })
        .await;
    assert!(
        matches!(outcome, CommandOutcome::Accepted { .. }),
        "{outcome:?}"
    );
    page_status(&mut pages, |phase, _, message| {
        phase == BrowserPhase::Closed && message.is_some_and(|message| message.contains("disabled"))
    })
    .await;
}

#[tokio::test]
async fn the_zoom_applies_to_the_open_page_and_after_a_restart() {
    const METRICS: &str = "Emulation.setDeviceMetricsOverride";
    let setup = Setup {
        browser_toml: "zoom_percent = 200".to_string(),
        ..Setup::default()
    };
    // A new engine takes the stored zoom, as after a restart.
    let harness = Harness::with(BackendKind::Native, AutonomyMode::Yolo, setup).await;
    let mut pages = harness.engine.subscribe_browser_events();
    harness.user_opens("http://a.test/", &mut pages).await;
    let browser = harness.launcher.browser(0);
    let widths = || {
        browser
            .calls()
            .into_iter()
            .filter(|call| call.method == METRICS)
            .map(|call| call.params["width"].clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(widths(), [json!(640)]);

    let program = harness.dir.path().join("browser.exe");
    let toml = format!(
        "[browser]\nexecutable = {}\nzoom_percent = 50\n",
        toml_path(&program)
    );
    harness
        .command(ClientCommand::UpdateSettings {
            raw_toml: SecretText::new(toml),
            expected_sha256: None,
        })
        .await;
    tokio::time::timeout(WAIT, browser.wait_count(METRICS, 2))
        .await
        .expect("zoomed");
    assert_eq!(widths(), [json!(640), json!(2560)]);
}

#[tokio::test]
async fn resize_browser_reaches_the_open_page() {
    const METRICS: &str = "Emulation.setDeviceMetricsOverride";
    let harness = Harness::new(BackendKind::Native, AutonomyMode::Yolo).await;
    let mut pages = harness.engine.subscribe_browser_events();
    harness.user_opens("http://a.test/", &mut pages).await;
    let browser = harness.launcher.browser(0);
    harness
        .command(ClientCommand::ResizeBrowser {
            session_id: harness.session_id.clone(),
            width: 640,
            height: 720,
            scale_percent: 150,
        })
        .await;
    tokio::time::timeout(WAIT, browser.wait_count(METRICS, 2))
        .await
        .expect("resized");
    let last = browser
        .calls()
        .into_iter()
        .rfind(|call| call.method == METRICS)
        .expect("metrics")
        .params;
    assert_eq!(last["width"], 640);
    assert_eq!(last["height"], 720);
    assert_eq!(last["deviceScaleFactor"], 1.5);
}

#[tokio::test]
async fn browser_events_are_not_stored() {
    let mut harness = Harness::new(BackendKind::Native, AutonomyMode::AutoWorkspace).await;
    let mut pages = harness.engine.subscribe_browser_events();
    harness.script(&[("browser_open", json!({ "url": "http://localhost:3000/" }))]);
    harness.prompt().await;
    harness.turn_done().await;
    let first = tokio::time::timeout(WAIT, pages.recv())
        .await
        .expect("status in time")
        .expect("status");
    assert!(matches!(first.event, ServerEvent::BrowserStatus { .. }));
    assert_eq!(first.seq, 0);
    assert!(harness.stored().iter().all(|event| !matches!(
        event,
        ServerEvent::BrowserStatus { .. }
            | ServerEvent::BrowserFrame { .. }
            | ServerEvent::BrowserConsoleEvent { .. }
            | ServerEvent::BrowserInfo { .. }
            | ServerEvent::BrowserHistory { .. }
    )));
}

#[tokio::test]
async fn changed_lists_apply_to_a_running_browser() {
    let mut harness = Harness::new(BackendKind::Native, AutonomyMode::Yolo).await;
    harness.script(&[("browser_open", json!({ "url": "http://localhost:3000/" }))]);
    harness.prompt().await;
    harness.turn_done().await;
    assert_eq!(harness.launcher.launches(), 1);

    let program = harness.dir.path().join("browser.exe");
    let toml = format!(
        "[browser]\nexecutable = {}\nblocked_origins = [\"a.test\"]\n",
        toml_path(&program)
    );
    let outcome = harness
        .command(ClientCommand::UpdateSettings {
            raw_toml: SecretText::new(toml),
            expected_sha256: None,
        })
        .await;
    assert!(
        !matches!(outcome, CommandOutcome::Rejected { .. }),
        "{outcome:?}"
    );

    harness.script(&[("browser_open", json!({ "url": "http://a.test/" }))]);
    harness.prompt().await;
    harness.turn_done().await;
    let results = harness.tool_results();
    let last = results.last().expect("result");
    assert!(last.contains("is not allowed"), "{last}");
    assert_eq!(harness.commands_sent("Page.navigate"), 1);
}

#[tokio::test]
async fn shutdown_closes_browsers() {
    let mut harness = Harness::new(BackendKind::Native, AutonomyMode::Yolo).await;
    harness.script(&[("browser_open", json!({ "url": "http://localhost:3000/" }))]);
    harness.prompt().await;
    harness.turn_done().await;
    let browser = harness.launcher.browser(0);
    assert_eq!(browser.count("Browser.close"), 0);
    tokio::time::timeout(WAIT, harness.engine.shutdown())
        .await
        .expect("shutdown in time");
    assert_eq!(browser.count("Browser.close"), 1);
}

#[tokio::test]
async fn tools_are_hidden_without_browser_or_network() {
    let missing = Setup {
        browser_toml: "executable = 'no-such-browser'".to_string(),
        ..Setup::default()
    };
    let offline = Setup {
        sandbox_toml: "allow_network = false".to_string(),
        ..Setup::default()
    };
    let disabled = Setup {
        browser_toml: "enabled = false".to_string(),
        ..Setup::default()
    };
    for (setup, offered) in [
        (Setup::default(), true),
        (missing, false),
        (offline, false),
        (disabled, false),
    ] {
        let mut harness = Harness::with(BackendKind::Native, AutonomyMode::Yolo, setup).await;
        harness.prompt().await;
        harness.turn_done().await;
        let requests = harness.requests.lock().expect("requests");
        let has = requests[0]
            .tools
            .iter()
            .any(|tool| tool.name == "browser_open");
        assert_eq!(has, offered);
    }
}

/// The stored history of the harness workspace, once it has an entry.
async fn history(harness: &Harness) -> Vec<(String, String)> {
    let workspace_root = harness.dir.path().join("ws").to_string_lossy().into_owned();
    tokio::time::timeout(WAIT, async {
        loop {
            let outcome = harness
                .command(ClientCommand::GetBrowserHistory {
                    workspace_root: workspace_root.clone(),
                    query: SecretText::from(""),
                })
                .await;
            let CommandOutcome::Direct(ServerEvent::BrowserHistory { entries, .. }) = outcome
            else {
                panic!("unexpected {outcome:?}");
            };
            if !entries.is_empty() {
                return entries
                    .iter()
                    .map(|entry| {
                        (
                            entry.origin.expose().to_string(),
                            entry.title.expose().to_string(),
                        )
                    })
                    .collect();
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("history in time")
}

#[tokio::test]
async fn visits_are_recorded_only_after_opting_in_and_never_from_a_temporary_profile() {
    // A load reports ready twice: once to the command, and once from the page, after
    // its visit.
    async fn open(harness: &Harness, url: &str) {
        let mut pages = harness.engine.subscribe_browser_events();
        harness
            .command(ClientCommand::BrowserNavigate {
                session_id: harness.session_id.clone(),
                url: SecretText::from(url),
            })
            .await;
        for _ in 0..2 {
            page_status(&mut pages, |phase, _, _| phase == BrowserPhase::Ready).await;
        }
    }
    for ephemeral in [false, true] {
        let setup = Setup {
            browser_toml: format!("ephemeral_profile = {ephemeral}"),
            ..Setup::default()
        };
        let harness = Harness::with(BackendKind::Native, AutonomyMode::Yolo, setup).await;
        open(&harness, "http://off.test/").await;

        let program = toml_path(&harness.dir.path().join("browser.exe"));
        let toml = format!(
            "[browser]\nexecutable = {program}\nephemeral_profile = {ephemeral}\nsave_history = true\n"
        );
        harness
            .command(ClientCommand::UpdateSettings {
                raw_toml: SecretText::new(toml),
                expected_sha256: None,
            })
            .await;
        open(&harness, "http://on.test/reset/token?q=1").await;
        if ephemeral {
            let outcome = harness
                .command(ClientCommand::GetBrowserHistory {
                    workspace_root: harness.dir.path().join("ws").to_string_lossy().into_owned(),
                    query: SecretText::from(""),
                })
                .await;
            assert!(matches!(
                outcome,
                CommandOutcome::Direct(ServerEvent::BrowserHistory { entries, .. })
                    if entries.is_empty()
            ));
        } else {
            let recorded = history(&harness).await;
            assert_eq!(
                recorded,
                [("http://on.test".to_string(), "Fake title".to_string())]
            );
        }
    }
}

#[tokio::test]
async fn old_temporary_profiles_are_removed() {
    let dir = TempDir::new().expect("tempdir");
    let mut ended = std::process::Command::new(if cfg!(windows) { "cmd" } else { "true" });
    if cfg!(windows) {
        ended.args(["/C", "exit 0"]);
    }
    let mut child = ended.spawn().expect("spawn");
    let dead = child.id();
    child.wait().expect("wait");
    drop(child);

    let browsers = dir.path().join("state").join("browser").join("abc");
    let gone = browsers.join(format!("ephemeral-{dead}-1-0"));
    let own = browsers.join(format!("ephemeral-{}-1-0", std::process::id()));
    let kept = browsers.join("profile");
    for path in [&gone, &own, &kept] {
        std::fs::create_dir_all(path).expect("profile");
    }
    let store = EventStore::open(&dir.path().join("zeal.db")).expect("db");
    let _engine = CoreEngine::with_backends(
        store,
        ZealConfig::default(),
        dir.path().join("state"),
        BackendRegistry::echo_only(),
        BackendKind::Echo,
    )
    .with_browser_launcher(Arc::new(FakeLauncher::default()));

    tokio::time::timeout(WAIT, async {
        while gone.exists() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("removed");
    assert!(own.exists() && kept.exists());
}

#[tokio::test]
async fn live_frames_stop_with_the_last_watcher() {
    let mut harness = Harness::new(BackendKind::Native, AutonomyMode::Yolo).await;
    harness.script(&[("browser_open", json!({ "url": "http://localhost:3000/" }))]);
    harness.prompt().await;
    harness.turn_done().await;
    let browser = harness.launcher.browser(0);
    let watch = ClientCommand::WatchBrowser {
        session_id: harness.session_id.clone(),
        watch: true,
    };
    let mut first = harness.engine.browser_watcher();
    let mut second = harness.engine.browser_watcher();
    for watcher in [&mut first, &mut second] {
        assert!(watcher.forward(&watch));
    }
    harness.command(watch).await;
    tokio::time::timeout(WAIT, browser.wait_count("Page.startScreencast", 1))
        .await
        .expect("frames");

    drop(first);
    assert_eq!(browser.count("Page.stopScreencast"), 0);
    drop(second);
    browser.wait_count("Page.stopScreencast", 1).await;
}

/// Approves every question of the running turn and returns the tools that asked.
async fn approve_all(harness: &mut Harness) -> Vec<String> {
    let mut asked = Vec::new();
    loop {
        let event = harness
            .wait_event(|event| {
                matches!(
                    event,
                    ServerEvent::PermissionRequested { .. } | ServerEvent::TurnCompleted
                )
            })
            .await;
        let ServerEvent::PermissionRequested {
            request_id,
            tool_name,
            ..
        } = event
        else {
            return asked;
        };
        asked.push(tool_name);
        harness.approve(request_id).await;
    }
}

/// Waits until a status of the page satisfies `wanted`, and returns how many statuses of
/// loading came before it.
async fn wait_status(
    pages: &mut broadcast::Receiver<EventEnvelope>,
    wanted: impl Fn(BrowserPhase, &str) -> bool,
) -> usize {
    tokio::time::timeout(WAIT, async {
        let mut loading = 0;
        loop {
            let envelope = pages.recv().await.expect("browser event");
            if let ServerEvent::BrowserStatus { phase, url, .. } = envelope.event {
                if wanted(phase, url.expose()) {
                    return loading;
                }
                loading += usize::from(phase == BrowserPhase::Loading);
            }
        }
    })
    .await
    .expect("status in time")
}

#[tokio::test]
async fn a_network_list_approves_no_origin() {
    for mode in [AutonomyMode::AutoWorkspace, AutonomyMode::Yolo] {
        let setup = Setup {
            sandbox_toml: "network_allowlist = ['a.test', 'b.test', 'c.test']".to_string(),
            ..Setup::default()
        };
        let mut harness = Harness::with(BackendKind::Native, mode, setup).await;
        harness.script(&[("browser_open", json!({ "url": "http://localhost:3000/" }))]);
        harness.prompt().await;
        assert!(approve_all(&mut harness).await.is_empty());
        let browser = harness.launcher.browser(0);

        // Opening asks, and a redirect to another listed origin is not followed.
        browser.redirect("http://a.test/", &["http://b.test/"]);
        harness.script(&[("browser_open", json!({ "url": "http://a.test/" }))]);
        harness.prompt().await;
        assert_eq!(
            approve_all(&mut harness).await,
            ["browser_open"],
            "{mode:?}"
        );
        let results = harness.tool_results();
        let last = results.last().expect("result");
        assert!(last.contains("call browser_open"), "{mode:?}: {last}");

        // What the user opened still needs the approval of the user.
        let mut pages = harness.engine.subscribe_browser_events();
        harness
            .command(ClientCommand::BrowserNavigate {
                session_id: harness.session_id.clone(),
                url: SecretText::new("http://c.test/"),
            })
            .await;
        wait_status(&mut pages, |phase, url| {
            phase == BrowserPhase::Ready && url.contains("c.test")
        })
        .await;
        harness.script(&[
            ("browser_dom_snapshot", json!({})),
            ("browser_click", json!({ "ref": 7 })),
            ("browser_eval_js", json!({ "expression": "1" })),
        ]);
        harness.prompt().await;
        assert_eq!(
            approve_all(&mut harness).await,
            ["browser_dom_snapshot", "browser_click", "browser_eval_js"],
            "{mode:?}"
        );
    }
}

#[tokio::test]
async fn closing_the_browser_does_not_wait_for_a_loading_page() {
    let harness = Harness::new(BackendKind::Native, AutonomyMode::Yolo).await;
    let mut pages = harness.engine.subscribe_browser_events();
    let navigate = |url: &str| ClientCommand::BrowserNavigate {
        session_id: harness.session_id.clone(),
        url: SecretText::new(url),
    };
    harness.command(navigate("about:blank")).await;
    wait_status(&mut pages, |phase, _| phase == BrowserPhase::Ready).await;
    let browser = harness.launcher.browser(0);
    browser.no_load_event();
    harness.command(navigate("http://localhost:3000/")).await;
    wait_status(&mut pages, |_, url| url.contains("localhost")).await;

    for command in [
        ClientCommand::BrowserTakeover {
            session_id: harness.session_id.clone(),
            take: true,
        },
        ClientCommand::CloseBrowser {
            session_id: harness.session_id.clone(),
        },
    ] {
        harness.command(command).await;
    }
    // The load that was given up reports nothing more: one status for taking control, and
    // then the end.
    let loading = wait_status(&mut pages, |phase, _| phase == BrowserPhase::Closed).await;
    assert_eq!(loading, 0);
    browser.wait_count("Browser.close", 1).await;
}
