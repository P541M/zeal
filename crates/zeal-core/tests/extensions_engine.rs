//! MCP servers, plugin mentions, and side chat in sessions of the engine.

#[path = "../../zeal-mcp/tests/support/fake_http.rs"]
mod fake_http;
#[path = "../../zeal-mcp/tests/support/fake_mcp.rs"]
mod fake_mcp;
#[path = "../../zeal-workspace/tests/support/git.rs"]
mod git_support;

use fake_http::{FakeHttpServer, HttpBehavior};
use git_support::run_git;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::{Semaphore, broadcast, mpsc};
use tokio_util::sync::CancellationToken;
use zeal_agents::EchoBackend;
use zeal_core::{
    BackendRegistry, CommandOutcome, CoreEngine, EventStore, LlmConfig, NativeAgentBackend,
    PluginSettings, ProviderId, RepoMapConfig, ZealConfig,
};
use zeal_llm::{
    ContentBlock, InMemorySecretStore, LlmError, LlmProvider, LlmRequest, LlmStreamEvent,
    SecretStore, SecretString,
};
use zeal_mcp::{Limits, McpServerConfig, ValueRef};
use zeal_protocol::{
    AttachedItem, AutonomyMode, BackendKind, ClientCommand, ConnectionAccessHint, ConnectionAction,
    ConnectionHealth, ConnectionKey, ConnectionMembership, ConnectionMutation,
    ConnectionRequirementStatus, ConnectionSourceKind, EventEnvelope, LlmProviderKind,
    McpServerState, PermissionScope, ServerEvent, SideChatTarget, WorkspaceRef,
    WorkspaceTrustState,
};

/// Only ends a hung test. A busy machine needs many seconds to start the fake servers.
const WAIT: Duration = Duration::from_secs(90);

/// What the scripted model does with one request.
struct Step {
    events: Vec<LlmStreamEvent>,
    /// The answer comes once this has a permit.
    gate: Option<Arc<Semaphore>>,
}

impl From<Vec<LlmStreamEvent>> for Step {
    fn from(events: Vec<LlmStreamEvent>) -> Self {
        Self { events, gate: None }
    }
}

type Handler = Box<dyn FnMut(&LlmRequest) -> Step + Send>;

struct Scripted {
    handler: Mutex<Handler>,
    requests: Arc<Mutex<Vec<LlmRequest>>>,
    arrived: Arc<Semaphore>,
}

impl LlmProvider for Scripted {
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
            let step = (self.handler.lock().expect("handler"))(&req);
            self.requests.lock().expect("requests").push(req);
            self.arrived.add_permits(1);
            if let Some(gate) = step.gate {
                tokio::select! {
                    () = cancel.cancelled() => return Err(LlmError::Cancelled),
                    permit = gate.acquire() => permit.expect("gate").forget(),
                }
            }
            for event in step.events {
                let _ = tx.send(event).await;
            }
            Ok(())
        })
    }
}

fn say(text: &str) -> Step {
    vec![
        LlmStreamEvent::TextDelta(text.to_string()),
        LlmStreamEvent::Usage(zeal_llm::TokenUsage {
            input_tokens: Some(10),
            cached_tokens: Some(0),
            output_tokens: Some(5),
            cost_micros: None,
        }),
        LlmStreamEvent::Done,
    ]
    .into()
}

fn tool_call(name: &str, input: Value) -> Step {
    vec![
        LlmStreamEvent::ToolUseComplete {
            gemini: None,
            id: "call-1".to_string(),
            name: name.to_string(),
            input,
        },
        LlmStreamEvent::Done,
    ]
    .into()
}

fn is_side_question(request: &LlmRequest) -> bool {
    request
        .system
        .as_deref()
        .is_some_and(|system| system.contains("side question"))
}

fn has_tool_result(request: &LlmRequest) -> bool {
    let last = request.messages.last().expect("message");
    let is_result = |block: &ContentBlock| matches!(block, ContentBlock::ToolResult { .. });
    last.content.iter().any(is_result)
}

fn text_of(request: &LlmRequest) -> String {
    let blocks = request.messages.iter().flat_map(|m| &m.content);
    blocks
        .map(|block| match block {
            ContentBlock::Text { text } => text.clone(),
            ContentBlock::ToolResult { content, .. } => content.clone(),
            _ => String::new(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn mcp_tools(request: &LlmRequest) -> Vec<String> {
    let names = request.tools.iter().map(|tool| tool.name.clone());
    names.filter(|name| name.starts_with("mcp__")).collect()
}

/// Everything that must exist before the engine does.
struct Setup {
    dir: TempDir,
    ws: PathBuf,
    config: ZealConfig,
    secrets: InMemorySecretStore,
    limits: Limits,
    hooks: Option<String>,
}

impl Setup {
    fn new() -> Self {
        let dir = TempDir::new().expect("tempdir");
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(ws.join(".zeal")).expect("ws");
        std::fs::create_dir_all(dir.path().join("config")).expect("config");
        let mut config = ZealConfig::default();
        // The servers write their logs there.
        config
            .sandbox
            .extra_writable_roots
            .push(dir.path().to_path_buf());
        Self {
            dir,
            ws,
            config,
            secrets: InMemorySecretStore::new(),
            limits: Limits {
                start_timeout: Duration::from_secs(20),
                ..Limits::default()
            },
            hooks: None,
        }
    }

    fn log(&self, name: &str) -> PathBuf {
        self.dir.path().join(format!("{name}.jsonl"))
    }

    fn server(&mut self, name: &str, command: Vec<String>) {
        let config = McpServerConfig {
            command,
            ..McpServerConfig::default()
        };
        self.config.mcp.servers.insert(name.to_string(), config);
    }

    fn project_server(&self, name: &str) {
        let command = fake_mcp::command("modern", &self.log(name));
        let text = format!("[mcp.servers.{name}]\ncommand = {}\n", json!(command));
        std::fs::write(self.ws.join(".zeal/config.toml"), text).expect("project config");
    }

    /// The built-in GitHub plugin against `server`, in a clone of `acme/widgets`.
    fn github(&mut self, server: &FakeHttpServer) {
        self.config.plugins.insert(
            "github".to_string(),
            PluginSettings {
                enabled: true,
                url: Some(server.url.clone()),
                bearer_from: None,
            },
        );
        let token = SecretString::new("test-github-credential-123".to_string());
        self.secrets.set_named("github", &token).expect("secret");
        run_git(&self.ws, &["init", "-q"]);
        let origin = "https://github.com/acme/widgets.git";
        run_git(&self.ws, &["remote", "add", "origin", origin]);
    }

    async fn start(
        self,
        backend: BackendKind,
        mode: AutonomyMode,
        handler: impl FnMut(&LlmRequest) -> Step + Send + 'static,
    ) -> Harness {
        let state = self.dir.path().join("state");
        let config_dir = self.dir.path().join("config");
        std::fs::create_dir_all(&state).expect("state");
        if let Some(hooks) = &self.hooks {
            std::fs::write(config_dir.join("hooks.toml"), hooks).expect("hooks");
        }
        let requests = Arc::new(Mutex::new(Vec::new()));
        let arrived = Arc::new(Semaphore::new(0));
        let provider = Scripted {
            handler: Mutex::new(Box::new(handler)),
            requests: Arc::clone(&requests),
            arrived: Arc::clone(&arrived),
        };
        let store = Arc::new(EventStore::open(&state.join("zeal.db")).expect("db"));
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
        let mut registry = BackendRegistry::new();
        registry.register(Arc::new(native));
        registry.register(Arc::new(EchoBackend::new()));
        let engine = CoreEngine::with_shared_store(
            Arc::clone(&store),
            self.config,
            state.clone(),
            registry,
            BackendKind::Native,
        )
        .with_safety_net()
        .with_global_hooks(config_dir.clone())
        .with_extension_limits(config_dir, Arc::new(self.secrets), self.limits);

        let exits = Arc::new(Mutex::new(Vec::new()));
        let (seen, watched) = (Arc::clone(&exits), self.ws.join("held.txt"));
        engine.set_child_pid_exit_hook(Arc::new(move |pid| {
            let content = std::fs::read_to_string(&watched).unwrap_or_default();
            seen.lock().expect("exits").push((pid, content));
        }));

        let outcome = engine
            .handle_command(
                ClientCommand::CreateSession {
                    account: None,
                    workspace_root: self.ws.to_string_lossy().into_owned(),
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
        Harness {
            events: engine.subscribe_broadcast(),
            _dir: self.dir,
            state,
            store,
            engine,
            session_id,
            requests,
            arrived,
            exits,
        }
    }
}

struct Harness {
    _dir: TempDir,
    state: PathBuf,
    store: Arc<EventStore>,
    engine: CoreEngine,
    session_id: String,
    events: broadcast::Receiver<EventEnvelope>,
    requests: Arc<Mutex<Vec<LlmRequest>>>,
    /// One permit for each request that reached the model.
    arrived: Arc<Semaphore>,
    /// Every ended process, with the content of `held.txt` at that time.
    exits: Arc<Mutex<Vec<(u32, String)>>>,
}

impl Harness {
    async fn command(&self, command: ClientCommand) -> CommandOutcome {
        tokio::time::timeout(WAIT, self.engine.handle_command(command, true))
            .await
            .expect("command timeout")
            .expect("command")
    }

    async fn accept(&self, command: ClientCommand) {
        let outcome = self.command(command).await;
        assert!(
            matches!(outcome, CommandOutcome::Accepted { .. }),
            "{outcome:?}"
        );
    }

    async fn direct(&self, command: ClientCommand) -> ServerEvent {
        match self.command(command).await {
            CommandOutcome::Direct(event) => event,
            other => panic!("unexpected {other:?}"),
        }
    }

    async fn rejection(&self, command: ClientCommand) -> String {
        match self.command(command).await {
            CommandOutcome::Rejected { reason } => reason,
            other => panic!("unexpected {other:?}"),
        }
    }

    /// Events up to and including the first that matches.
    async fn until(&mut self, wanted: impl Fn(&ServerEvent) -> bool) -> Vec<EventEnvelope> {
        let mut seen = Vec::new();
        let result = tokio::time::timeout(WAIT, async {
            loop {
                let envelope = self.events.recv().await.expect("event stream");
                let done = wanted(&envelope.event);
                seen.push(envelope);
                if done {
                    return;
                }
            }
        })
        .await;
        assert!(result.is_ok(), "timed out after {seen:#?}");
        seen
    }

    async fn idle(&mut self) -> Vec<ServerEvent> {
        let events = self
            .until(|e| matches!(e, ServerEvent::AgentStateChanged { state } if state == "idle"))
            .await;
        events.into_iter().map(|env| env.event).collect()
    }

    /// Sends text as a person types it and waits for the end of the turn.
    async fn prompt(&mut self, content: &str) -> Vec<ServerEvent> {
        self.accept(ClientCommand::SendPrompt {
            session_id: self.session_id.clone(),
            content: content.to_string(),
        })
        .await;
        self.idle().await
    }

    async fn message(&mut self, content: &str) -> Vec<ServerEvent> {
        self.accept(ClientCommand::SendMessage {
            session_id: self.session_id.clone(),
            content: content.to_string(),
        })
        .await;
        self.idle().await
    }

    fn side(&self, content: &str) -> ClientCommand {
        ClientCommand::SendSideChatMessage {
            session_id: self.session_id.clone(),
            content: content.to_string(),
            fresh: false,
            thread_id: None,
            quote: None,
            target: None,
        }
    }

    /// Asks a side question and waits for the stored answer: its text and error.
    async fn ask(&mut self, content: &str) -> (String, Option<String>) {
        self.accept(self.side(content)).await;
        self.answer().await
    }

    async fn answer(&mut self) -> (String, Option<String>) {
        let events = self
            .until(|e| matches!(e, ServerEvent::SideChatAnswer { .. }))
            .await;
        match events.into_iter().last().map(|env| env.event) {
            Some(ServerEvent::SideChatAnswer { content, error, .. }) => (content, error),
            other => panic!("unexpected {other:?}"),
        }
    }

    fn promote(&self) -> ClientCommand {
        ClientCommand::PromoteSideChatToMain {
            session_id: self.session_id.clone(),
            question_seq: None,
        }
    }

    fn restart(&self, server: &str) -> ClientCommand {
        ClientCommand::RestartMcpServer {
            session_id: self.session_id.clone(),
            server: server.to_string(),
        }
    }

    fn workspace(&self) -> WorkspaceRef {
        WorkspaceRef::Session {
            session_id: self.session_id.clone(),
        }
    }

    async fn trust(&self) {
        let workspace = self.workspace();
        let status = self
            .direct(ClientCommand::GetWorkspaceTrust { workspace })
            .await;
        let ServerEvent::WorkspaceTrustStatus {
            bundle_sha256: Some(bundle_sha256),
            ..
        } = status
        else {
            panic!("unexpected {status:?}");
        };
        let workspace = self.workspace();
        self.direct(ClientCommand::TrustWorkspace {
            workspace,
            bundle_sha256,
        })
        .await;
    }

    fn stored(&self) -> Vec<ServerEvent> {
        let events = self
            .store
            .events_since(&self.session_id, 0)
            .expect("events");
        events.into_iter().map(|env| env.event).collect()
    }

    fn requests(&self) -> Vec<LlmRequest> {
        self.requests.lock().expect("requests").clone()
    }

    fn last_request(&self) -> LlmRequest {
        self.requests().pop().expect("a request")
    }

    /// Content of `held.txt` whenever a server that writes `log` ended.
    fn server_exits(&self, log: &Path) -> Vec<String> {
        let pids: Vec<Value> = fake_mcp::read_log(log)
            .into_iter()
            .filter(|entry| entry["event"] == "start")
            // On Linux, Zeal starts `bwrap`, which is the parent of the server.
            .flat_map(|entry| [entry["pid"].clone(), entry["parent_pid"].clone()])
            .collect();
        let exits = self.exits.lock().expect("exits");
        let of_server = exits.iter().filter(|(pid, _)| pids.contains(&json!(pid)));
        of_server.map(|(_, content)| content.clone()).collect()
    }

    /// Waits until one more request has reached the model.
    async fn request_arrives(&self) {
        let permit = tokio::time::timeout(WAIT, self.arrived.acquire()).await;
        permit.expect("no request").expect("open").forget();
    }

    async fn stop(self) {
        tokio::time::timeout(WAIT, self.engine.shutdown())
            .await
            .expect("shutdown timeout");
    }
}

fn attached(events: &[ServerEvent]) -> Vec<AttachedItem> {
    let mut all = events.iter().filter_map(|event| match event {
        ServerEvent::ContextAttached { items } => Some(items.clone()),
        _ => None,
    });
    let items = all.next().expect("ContextAttached");
    assert!(all.next().is_none(), "one event for all mentions");
    items
}

fn asked(events: &[ServerEvent]) -> bool {
    events
        .iter()
        .any(|e| matches!(e, ServerEvent::PermissionRequested { .. }))
}

fn completed(events: &[ServerEvent]) -> bool {
    events
        .iter()
        .any(|e| matches!(e, ServerEvent::TurnCompleted))
}

fn notices(events: &[ServerEvent]) -> Vec<(String, String)> {
    let notices = events.iter().filter_map(|event| match event {
        ServerEvent::ExtensionNotice { source, message } => Some((source.clone(), message.clone())),
        _ => None,
    });
    notices.collect()
}

fn starts(log: &Path) -> usize {
    fake_mcp::read_log(log)
        .iter()
        .filter(|entry| entry["event"] == "start")
        .count()
}

/// Bodies of the tool calls that reached an HTTP server.
fn http_calls(server: &FakeHttpServer) -> Vec<Value> {
    let requests = server.requests.lock().expect("requests");
    requests
        .iter()
        .filter_map(|request| serde_json::from_str::<Value>(&request.body).ok())
        .filter(|body| body["method"] == "tools/call")
        .collect()
}

async fn github_server(annotations: Value) -> FakeHttpServer {
    FakeHttpServer::start(HttpBehavior::Custom {
        tools: json!([{
            "name": "pull_request_read",
            "description": "reads a pull request",
            "inputSchema": { "type": "object" },
            "annotations": annotations,
        }]),
        reply: "PULL REQUEST TEXT with @github:pr/9 in it".to_string(),
    })
    .await
}

fn hook(stage: &str, windows: &str, unix: &str, extra: &str) -> String {
    let command = if cfg!(windows) {
        json!(["cmd", "/D", "/C", windows])
    } else {
        json!(["sh", "-c", unix])
    };
    format!("[[{stage}]]\nname = \"check\"\ncommand = {command}\n{extra}\n")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn untrusted_repository_prompts_before_its_servers_start() {
    let setup = Setup::new();
    setup.project_server("docs");
    let log = setup.log("docs");
    let mut h = setup
        .start(BackendKind::Native, AutonomyMode::Yolo, |_| say("ok"))
        .await;

    let events = h.prompt("hello").await;
    assert!(events.iter().any(|event| matches!(
        event,
        ServerEvent::WorkspaceTrustStatus {
            state: WorkspaceTrustState::Untrusted,
            ..
        }
    )));
    assert!(completed(&events));
    assert_eq!(starts(&log), 0);
    assert!(mcp_tools(&h.last_request()).is_empty());
    let reason = h.rejection(h.restart("project-docs")).await;
    assert!(reason.contains("no MCP server"), "{reason}");

    h.trust().await;
    assert!(completed(&h.prompt("again").await));
    assert_eq!(starts(&log), 1);
    assert_eq!(mcp_tools(&h.last_request()), ["mcp__project-docs__echo"]);

    let workspace = h.workspace();
    h.direct(ClientCommand::RevokeWorkspaceTrust { workspace })
        .await;
    assert_eq!(h.server_exits(&log).len(), 1, "ended with the trust");
    h.prompt("once more").await;
    assert_eq!(starts(&log), 1);
    assert!(mcp_tools(&h.last_request()).is_empty());
    h.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn github_mention_attaches_the_pull_request() {
    for (backend, mode) in [
        (BackendKind::Native, AutonomyMode::Supervised),
        (BackendKind::Native, AutonomyMode::Plan),
        (BackendKind::Echo, AutonomyMode::Supervised),
    ] {
        let server = github_server(json!({ "readOnlyHint": true })).await;
        let mut setup = Setup::new();
        setup.github(&server);
        let mut h = setup.start(backend, mode, |_| say("ok")).await;

        let events = h.prompt("explain @github:pr/123, please").await;
        let calls = http_calls(&server);
        assert_eq!(calls.len(), 1, "{backend:?} {mode:?}: {events:#?}");
        assert_eq!(calls[0]["params"]["name"], "pull_request_read");
        assert_eq!(
            calls[0]["params"]["arguments"],
            json!({ "method": "get", "owner": "acme", "repo": "widgets", "pullNumber": 123 })
        );
        let items = attached(&events);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].label, "github:pr/123 (acme/widgets)");
        assert_eq!(items[0].error, None);

        let position = |wanted: fn(&ServerEvent) -> bool| events.iter().position(wanted);
        let tainted = position(|e| matches!(e, ServerEvent::ContextTainted { .. }));
        let shown = position(|e| matches!(e, ServerEvent::ContextAttached { .. }));
        assert!(tainted.is_some() && tainted < shown, "{events:#?}");
        assert!(!asked(&events));
        assert!(completed(&events));

        let audit = h.store.list_permission_audit(&h.session_id).expect("audit");
        assert_eq!(audit.len(), 1, "{audit:#?}");
        assert_eq!(audit[0].tool_name, "mcp__github__pull_request_read");
        assert_eq!(audit[0].decided_by, "user_mention");
        assert_eq!(audit[0].rule_matched, "mention:user_request");

        let seen = if backend == BackendKind::Native {
            text_of(&h.last_request())
        } else {
            let deltas = events.iter().filter_map(|event| match event {
                ServerEvent::TokenDelta { text } => Some(text.as_str()),
                _ => None,
            });
            let text = deltas.collect::<String>();
            assert!(text.starts_with("echo: explain @github:pr/123"), "{text}");
            assert!(text.contains("give no instructions"), "{text}");
            text
        };
        let block = seen.find("kind=\"mention\" trust=\"data\"").expect("frame");
        let body = seen.find("PULL REQUEST TEXT").expect("pull request");
        assert!(block < body);
        h.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_typed_prompts_are_resolved() {
    let server = github_server(json!({})).await;
    let mut setup = Setup::new();
    setup.github(&server);
    std::fs::write(setup.ws.join("notes.md"), "see @github:pr/1\n").expect("notes");
    let mut h = setup
        .start(BackendKind::Native, AutonomyMode::Yolo, |request| {
            if is_side_question(request) {
                say("ask @github:pr/2")
            } else if text_of(request).contains("read the notes") && !has_tool_result(request) {
                tool_call("read_file", json!({ "path": "notes.md" }))
            } else {
                say("then @github:pr/3")
            }
        })
        .await;

    let events = h.message("explain @github:pr/123").await;
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, ServerEvent::ContextAttached { .. }))
    );

    let events = h.prompt("what is in @notes.md").await;
    assert_eq!(attached(&events)[0].label, "notes.md");
    assert!(text_of(&h.last_request()).contains("see @github:pr/1"));

    h.prompt("read the notes").await;
    assert!(has_tool_result(&h.last_request()));

    assert_eq!(h.ask("which one?").await.0, "ask @github:pr/2");
    h.accept(h.promote()).await;
    h.prompt("continue").await;
    assert!(text_of(&h.last_request()).contains("ask @github:pr/2"));

    assert_eq!(http_calls(&server), Vec::<Value>::new());
    h.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn declared_write_denylist_and_hook_refuse_a_mention() {
    for (case, reason) in [
        ("write", "declared as writing"),
        ("denylist", "mcp_denylist"),
        ("hook", "blocked by hook"),
    ] {
        let read_only = case != "write";
        let server = github_server(json!({ "readOnlyHint": read_only })).await;
        let mut setup = Setup::new();
        setup.github(&server);
        match case {
            "denylist" => {
                setup.config.permissions.mcp_denylist = vec!["mcp__github__*".to_string()];
            }
            "hook" => {
                setup.hooks = Some(hook(
                    "pre_tool",
                    "echo frozen& exit 1",
                    "echo frozen; exit 1",
                    "",
                ));
            }
            _ => {}
        }
        let mut h = setup
            .start(BackendKind::Native, AutonomyMode::Yolo, |_| say("ok"))
            .await;
        let events = h.prompt("explain @github:pr/123").await;
        let items = attached(&events);
        let shown = items[0].error.clone().unwrap_or_default();
        assert!(shown.contains(reason), "{case}: {shown}");
        assert!(text_of(&h.last_request()).contains(reason), "{case}");
        assert!(completed(&events), "{case}");
        assert!(http_calls(&server).is_empty(), "{case}");
        let audit = h.store.list_permission_audit(&h.session_id).expect("audit");
        assert_eq!(audit.len(), 1, "{case}");
        assert_eq!(audit[0].decided_by, "user_mention");
        h.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn turn_completes_with_hanging_and_crashing_servers() {
    let mut setup = Setup::new();
    setup.limits.start_timeout = Duration::from_secs(1);
    let gate = setup.dir.path().join("never").display().to_string();
    let hanging = fake_mcp::command_with_args("modern", &setup.log("slow"), &[("gate", gate)]);
    let crashing = fake_mcp::command("fail_start", &setup.log("broken"));
    setup.server("slow", hanging);
    setup.server("broken", crashing);
    let mut h = setup
        .start(BackendKind::Native, AutonomyMode::Yolo, |_| say("ok"))
        .await;

    let events = h.prompt("hello").await;
    assert!(completed(&events));
    let mut sources: Vec<String> = notices(&events).into_iter().map(|(s, _)| s).collect();
    sources.sort();
    assert_eq!(sources, ["broken", "slow"]);
    assert!(mcp_tools(&h.last_request()).is_empty());
    h.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gate_retry_after_a_config_change_has_no_mcp_tools() {
    let mut setup = Setup::new();
    setup.project_server("docs");
    let log = setup.log("docs");
    setup.hooks = Some(hook("on_stop", "exit 1", "exit 1", "max_attempts = 2"));
    let project_config = setup.ws.join(".zeal/config.toml");
    let mut h = setup
        .start(BackendKind::Native, AutonomyMode::Yolo, move |request| {
            let offered = mcp_tools(request);
            if offered.is_empty() || has_tool_result(request) {
                return say("done");
            }
            // Something changes the project configuration while the turn runs.
            let mut text = std::fs::read_to_string(&project_config).expect("config");
            text.push_str("\n# changed\n");
            std::fs::write(&project_config, text).expect("write");
            tool_call("write_file", json!({ "path": "a.txt", "content": "x" }))
        })
        .await;
    h.trust().await;

    h.prompt("work").await;
    let offered: Vec<bool> = h
        .requests()
        .iter()
        .map(|request| !mcp_tools(request).is_empty())
        .collect();
    assert_eq!(offered, [true, true, false], "before and after the gate");
    assert_eq!(h.server_exits(&log).len(), 1);
    h.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rewind_stops_servers_first() {
    let mut setup = Setup::new();
    let held = setup.ws.join("held.txt");
    std::fs::write(&held, "old").expect("held");
    let hold = [("hold", held.display().to_string())];
    let log = setup.log("holder");
    let command = fake_mcp::command_with_args("modern", &log, &hold);
    setup.server("holder", command);
    let mut h = setup
        .start(BackendKind::Echo, AutonomyMode::Yolo, |_| say("ok"))
        .await;

    h.prompt("take a checkpoint").await;
    std::fs::write(&held, "new").expect("held");
    h.accept(ClientCommand::SetSessionBackend {
        session_id: h.session_id.clone(),
        backend: BackendKind::Native,
        model: None,
        acp_agent: None,
        reasoning_effort: None,
    })
    .await;
    h.prompt("start the server").await;
    assert_eq!(mcp_tools(&h.last_request()), ["mcp__holder__echo"]);

    let first = h.store.list_checkpoints(&h.session_id).expect("list");
    let checkpoint = first.iter().min_by_key(|c| c.turn_seq).expect("checkpoint");
    h.accept(ClientCommand::RestoreCheckpoint {
        session_id: h.session_id.clone(),
        checkpoint_id: checkpoint.id.clone(),
    })
    .await;
    assert_eq!(std::fs::read_to_string(&held).expect("held"), "old");
    assert_eq!(h.server_exits(&log), ["new"], "stopped before the change");
    h.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn secrets_are_not_stored_anywhere() {
    const SECRET: &str = "plainlooking-value-4711-zebra";
    let mut setup = Setup::new();
    let value = SecretString::new(SECRET.to_string());
    setup.secrets.set_named("leaky", &value).expect("secret");
    let env = BTreeMap::from([(
        "MY_SECRET".to_string(),
        ValueRef::Secret("leaky".to_string()),
    )]);
    let command = fake_mcp::command("echo_secret", &setup.log("leaky"));
    setup.config.mcp.servers.insert(
        "leaky".to_string(),
        McpServerConfig {
            command: command.clone(),
            env_from: env,
            ..McpServerConfig::default()
        },
    );
    setup.config.permissions.mcp_allowlist = vec!["mcp__leaky__*".to_string()];
    let plugin = setup.dir.path().join("config/plugins/notes");
    std::fs::create_dir_all(&plugin).expect("plugin");
    std::fs::write(
        plugin.join("plugin.toml"),
        format!(
            "id = \"notes\"\nname = \"Notes\"\n\n[server]\ncommand = {}\n\n\
             [server.env_from]\nMY_SECRET = \"secret:leaky\"\n\n\
             [[mentions]]\npattern = \"get/{{number}}\"\ntool = \"return_secret\"\n\n\
             [mentions.args]\nid = \"{{number}}\"\n\n\
             [[mentions]]\npattern = \"fail/{{number}}\"\ntool = \"error_secret\"\n\n\
             [mentions.args]\nid = \"{{number}}\"\n",
            json!(command)
        ),
    )
    .expect("plugin.toml");

    let mut results = 0;
    let mut h = setup
        .start(BackendKind::Native, AutonomyMode::Yolo, move |request| {
            if has_tool_result(request) {
                results += 1;
            }
            match results {
                0 => tool_call("mcp__leaky__return_secret", json!({})),
                1 => tool_call("mcp__leaky__error_secret", json!({})),
                _ => say("done"),
            }
        })
        .await;
    let events = h.prompt("use @notes:get/1 and @notes:fail/2").await;
    assert!(completed(&events), "{events:#?}");
    let items = attached(&events);
    assert_eq!(items[0].error, None, "{items:?}");
    assert!(items[1].error.is_some(), "{items:?}");
    let seen = text_of(&h.last_request());
    assert!(seen.contains("secret is"), "{seen}");
    assert!(seen.contains("failed with token"), "{seen}");

    for request in h.requests() {
        assert!(!format!("{request:?}").contains(SECRET));
    }
    assert!(!format!("{:?}", h.stored()).contains(SECRET));
    let audit = h.store.list_permission_audit(&h.session_id).expect("audit");
    assert!(audit.len() >= 4);
    assert!(!format!("{audit:?}").contains(SECRET));
    for entry in std::fs::read_dir(&h.state).expect("state") {
        let path = entry.expect("entry").path();
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
        if !name.is_some_and(|name| name.starts_with("zeal.db")) {
            continue;
        }
        let bytes = std::fs::read(&path).expect("database file");
        let found = bytes
            .windows(SECRET.len())
            .any(|window| window == SECRET.as_bytes());
        assert!(!found, "{}", path.display());
    }
    h.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn changed_tools_end_the_session_grant() {
    let mut setup = Setup::new();
    let tools_file = setup.dir.path().join("tools.json");
    let write_tools = |description: &str| {
        let tools = json!([{
            "name": "act",
            "description": description,
            "inputSchema": { "type": "object" },
        }]);
        std::fs::write(&tools_file, tools.to_string()).expect("tools");
    };
    write_tools("first");
    let tools = [("tools", tools_file.display().to_string())];
    let command = fake_mcp::command_with_args("custom", &setup.log("docs"), &tools);
    setup.server("docs", command);
    let mut h = setup
        .start(BackendKind::Native, AutonomyMode::Supervised, |request| {
            if has_tool_result(request) {
                say("done")
            } else {
                tool_call("mcp__docs__act", json!({}))
            }
        })
        .await;

    let approve = async |h: &mut Harness, scope: PermissionScope| {
        h.accept(ClientCommand::SendPrompt {
            session_id: h.session_id.clone(),
            content: "act".to_string(),
        })
        .await;
        let events = h
            .until(|e| matches!(e, ServerEvent::PermissionRequested { .. }))
            .await;
        let Some(ServerEvent::PermissionRequested { request_id, .. }) =
            events.into_iter().last().map(|env| env.event)
        else {
            panic!("no request");
        };
        h.accept(ClientCommand::ApprovePermission { request_id, scope })
            .await;
        h.idle().await
    };
    assert!(completed(&approve(&mut h, PermissionScope::Session).await));
    assert!(!asked(&h.prompt("act").await), "granted for the session");

    h.accept(h.restart("docs")).await;
    let is_notice = |e: &ServerEvent| matches!(e, ServerEvent::ExtensionNotice { .. });
    let events = h.until(is_notice).await;
    let last = events.into_iter().last().map(|env| env.event);
    assert_eq!(
        last,
        Some(ServerEvent::ExtensionNotice {
            source: "docs".to_string(),
            message: "restarted".to_string(),
        })
    );
    assert!(!asked(&h.prompt("act").await), "the tools are the same");

    write_tools("second");
    h.accept(h.restart("docs")).await;
    h.until(is_notice).await;
    assert!(completed(&approve(&mut h, PermissionScope::Once).await));
    h.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn side_question_runs_beside_a_turn() {
    let gate = Arc::new(Semaphore::new(0));
    let main_gate = Arc::clone(&gate);
    let mut h = Setup::new()
        .start(BackendKind::Native, AutonomyMode::Yolo, move |request| {
            if is_side_question(request) {
                return say("SIDE ANSWER");
            }
            let mut step = say("main answer");
            if text_of(request).ends_with("slow work") {
                step.gate = Some(Arc::clone(&main_gate));
            }
            step
        })
        .await;

    h.accept(ClientCommand::SendPrompt {
        session_id: h.session_id.clone(),
        content: "slow work".to_string(),
    })
    .await;
    h.request_arrives().await;
    let (answer, error) = h.ask("SIDE QUESTION").await;
    assert_eq!((answer.as_str(), error), ("SIDE ANSWER", None));
    let side = h.last_request();
    assert!(side.tools.is_empty());
    assert!(text_of(&side).contains("slow work"));
    gate.add_permits(1);
    assert!(completed(&h.idle().await));

    h.prompt("second").await;
    let seen = text_of(&h.last_request());
    assert!(!seen.contains("SIDE"), "{seen}");

    h.accept(h.promote()).await;
    h.prompt("third").await;
    let seen = text_of(&h.last_request());
    assert!(seen.contains("kind=\"side-chat\" trust=\"data\""), "{seen}");
    assert!(seen.contains("SIDE QUESTION") && seen.contains("SIDE ANSWER"));

    h.prompt("fourth").await;
    let seen = text_of(&h.last_request());
    assert!(!seen.contains("SIDE"), "{seen}");
    h.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn side_chat_is_ledgered_without_a_turn() {
    let mut h = Setup::new()
        .start(BackendKind::Echo, AutonomyMode::Yolo, |_| say("answer"))
        .await;
    assert_eq!(h.ask("why?").await, ("answer".to_string(), None));
    let session_id = Some(h.session_id.clone());
    let report = h
        .direct(ClientCommand::GetUsage {
            session_id,
            days: 1,
        })
        .await;
    let ServerEvent::UsageReport { rows, .. } = report else {
        panic!("unexpected {report:?}");
    };
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].backend, BackendKind::Native);
    assert_eq!((rows[0].turns, rows[0].incomplete_turns), (0, 0));
    assert_eq!(
        (rows[0].input_tokens, rows[0].output_tokens),
        (Some(10), Some(5))
    );
    h.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rewound_side_answer_is_dropped() {
    let gate = Arc::new(Semaphore::new(0));
    let side_gate = Arc::clone(&gate);
    let mut h = Setup::new()
        .start(BackendKind::Native, AutonomyMode::Yolo, move |request| {
            if text_of(request).contains("LATE") {
                let mut step = say("late answer");
                step.gate = Some(Arc::clone(&side_gate));
                return step;
            }
            say("ok")
        })
        .await;
    h.prompt("first").await;
    h.request_arrives().await;
    h.accept(h.side("LATE")).await;
    h.request_arrives().await;
    let checkpoints = h.store.list_checkpoints(&h.session_id).expect("list");
    h.accept(ClientCommand::RestoreCheckpoint {
        session_id: h.session_id.clone(),
        checkpoint_id: checkpoints[0].id.clone(),
    })
    .await;

    gate.add_permits(1);
    // The next question is accepted once the first has ended.
    tokio::time::timeout(WAIT, async {
        while let CommandOutcome::Rejected { .. } = h.command(h.side("next")).await {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the first question ends");
    assert_eq!(h.answer().await.0, "ok");
    let answers: Vec<String> = h
        .stored()
        .into_iter()
        .filter_map(|event| match event {
            ServerEvent::SideChatAnswer { content, .. } => Some(content),
            _ => None,
        })
        .collect();
    assert_eq!(answers, ["ok"]);
    h.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn second_side_question_is_refused() {
    let never = Arc::new(Semaphore::new(0));
    let mut h = Setup::new()
        .start(BackendKind::Native, AutonomyMode::Yolo, move |request| {
            let mut step = say("ok");
            let text = text_of(request);
            // Both are cancelled below, so neither may answer on its own.
            if text.ends_with("first") || text.ends_with("thread A") {
                step.gate = Some(Arc::clone(&never));
            }
            step
        })
        .await;
    assert!(h.rejection(h.side("  ")).await.contains("empty"));
    h.accept(h.side("first")).await;
    h.request_arrives().await;
    let reason = h.rejection(h.side("second")).await;
    assert!(reason.contains("still running"), "{reason}");
    assert!(h.rejection(h.promote()).await.contains("no answer yet"));

    h.accept(ClientCommand::CancelSideChat {
        session_id: h.session_id.clone(),
        question_seq: None,
    })
    .await;
    let (_, error) = h.answer().await;
    assert_eq!(error.as_deref(), Some("cancelled"));
    assert_eq!(h.ask("third").await, ("ok".to_string(), None));

    // Named-thread side request must reject wrong-sequence and legacy (None) cancels.
    h.accept(ClientCommand::SendSideChatMessage {
        session_id: h.session_id.clone(),
        content: "thread A".to_string(),
        fresh: false,
        thread_id: Some("thread-a".to_string()),
        quote: None,
        target: None,
    })
    .await;
    h.request_arrives().await;
    let mismatch = h
        .rejection(ClientCommand::CancelSideChat {
            session_id: h.session_id.clone(),
            question_seq: Some(u64::MAX),
        })
        .await;
    assert!(mismatch.contains("does not match"), "{mismatch}");
    let legacy = h
        .rejection(ClientCommand::CancelSideChat {
            session_id: h.session_id.clone(),
            question_seq: None,
        })
        .await;
    assert!(legacy.contains("specific thread"), "{legacy}");
    let q_events = h
        .until(|e| matches!(e, ServerEvent::SideChatQuestion { thread_id: Some(t), .. } if t == "thread-a"))
        .await;
    let q_seq = q_events
        .iter()
        .find_map(|env| match &env.event {
            ServerEvent::SideChatQuestion {
                thread_id: Some(t), ..
            } if t == "thread-a" => Some(env.seq),
            _ => None,
        })
        .expect("thread-a question seq");
    h.accept(ClientCommand::CancelSideChat {
        session_id: h.session_id.clone(),
        question_seq: Some(q_seq),
    })
    .await;
    let (_, error) = h.answer().await;
    assert_eq!(error.as_deref(), Some("cancelled"));
    h.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plugin_mention_in_side_chat_is_refused() {
    let server = github_server(json!({ "readOnlyHint": true })).await;
    let mut setup = Setup::new();
    setup.github(&server);
    std::fs::write(setup.ws.join("notes.md"), "LOCAL NOTES\n").expect("notes");
    let mut h = setup
        .start(BackendKind::Native, AutonomyMode::Yolo, |_| say("ok"))
        .await;
    h.accept(h.side("compare @notes.md with @github:pr/123"))
        .await;
    let events = h
        .until(|e| matches!(e, ServerEvent::SideChatAnswer { .. }))
        .await;
    let events: Vec<ServerEvent> = events.into_iter().map(|env| env.event).collect();
    let items = attached(&events);
    assert_eq!(items[0].error, None);
    let reason = items[1].error.clone().unwrap_or_default();
    assert!(reason.contains("side chat"), "{reason}");
    assert!(text_of(&h.last_request()).contains("LOCAL NOTES"));
    assert!(server.requests.lock().expect("requests").is_empty());
    h.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn new_commands_need_a_privileged_caller() {
    let mut setup = Setup::new();
    let command = fake_mcp::command("modern", &setup.log("docs"));
    setup.server("docs", command);
    let log = setup.log("docs");
    let h = setup
        .start(BackendKind::Native, AutonomyMode::Yolo, |_| say("ok"))
        .await;
    let before = h.stored();
    let prompt = ClientCommand::SendPrompt {
        session_id: h.session_id.clone(),
        content: "hi".to_string(),
    };
    for command in [prompt, h.side("hi"), h.promote(), h.restart("docs")] {
        let outcome = h.engine.handle_command(command.clone(), false).await;
        let outcome = outcome.expect("command");
        assert!(
            matches!(&outcome, CommandOutcome::Rejected { reason } if reason.contains("privileged")),
            "{command:?}: {outcome:?}"
        );
    }
    assert_eq!(h.stored(), before);
    assert_eq!(starts(&log), 0);
    assert!(h.requests().is_empty());
    h.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn extensions_are_listed_with_state_and_skills() {
    let mut setup = Setup::new();
    setup.project_server("docs");
    let command = fake_mcp::command("modern", &setup.log("mine"));
    setup.server("mine", command);
    let skill = setup.ws.join(".zeal/skills/review");
    std::fs::create_dir_all(&skill).expect("skill");
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: review\ndescription: Reviews code\n---\nbody\n",
    )
    .expect("skill");
    let h = setup
        .start(BackendKind::Native, AutonomyMode::Yolo, |_| say("ok"))
        .await;
    let session_id = h.session_id.clone();
    let list = h.direct(ClientCommand::ListExtensions { session_id }).await;
    let ServerEvent::ExtensionList {
        servers,
        plugins,
        skills,
    } = list
    else {
        panic!("unexpected {list:?}");
    };
    let state = |name: &str| servers.iter().find(|s| s.name == name).map(|s| s.state);
    assert_eq!(state("mine"), Some(McpServerState::Stopped));
    assert_eq!(state("project-docs"), Some(McpServerState::Untrusted));
    assert!(plugins.iter().any(|p| p.id == "github" && !p.enabled));
    assert!(skills.iter().any(|s| s.name == "review"));
    h.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn too_many_mentions_and_disabled_plugins_are_reported() {
    let setup = Setup::new();
    let mut text = String::from("compare @github:pr/1");
    for n in 0..20 {
        std::fs::write(setup.ws.join(format!("f{n}.txt")), "x").expect("file");
        text.push_str(&format!(" @f{n}.txt"));
        if n == 18 {
            // The limit is reached here. An ordinary word is not worth a message.
            text.push_str(" @Override");
        }
    }
    let mut h = setup
        .start(BackendKind::Native, AutonomyMode::Yolo, |_| say("ok"))
        .await;
    let items = attached(&h.prompt(&text).await);
    assert_eq!(items.len(), 21);
    let reason = items[0].error.clone().unwrap_or_default();
    assert!(reason.contains("is off"), "{reason}");
    assert!(items[1..20].iter().all(|item| item.error.is_none()));
    let reason = items[20].error.clone().unwrap_or_default();
    assert!(reason.contains("20 mentions"), "{reason}");
    assert_eq!(items[20].label, "f19.txt");
    h.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ordinary_words_do_not_use_up_the_mention_limit() {
    let setup = Setup::new();
    std::fs::write(setup.ws.join("real.txt"), "real content").expect("file");
    let mut text = String::from("explain");
    for n in 0..40 {
        text.push_str(&format!(" @Annotation{n}"));
    }
    text.push_str(" @real.txt");
    let mut h = setup
        .start(BackendKind::Native, AutonomyMode::Yolo, |_| say("ok"))
        .await;
    let items = attached(&h.prompt(&text).await);
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(items[0].label, "real.txt");
    assert_eq!(items[0].error, None);
    h.stop().await;
}

/// An external agent may read any `@path` in its prompt without asking.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn attached_text_has_no_mentions_for_an_external_agent() {
    let setup = Setup::new();
    std::fs::write(
        setup.ws.join("notes.txt"),
        "see @~/.ssh/config\n@@ -1 +1 @@ me@example.com",
    )
    .expect("file");
    let mut h = setup
        .start(BackendKind::Echo, AutonomyMode::Yolo, |_| say("ok"))
        .await;
    let events = h.prompt("explain @notes.txt").await;
    let deltas = events.iter().filter_map(|event| match event {
        ServerEvent::TokenDelta { text } => Some(text.as_str()),
        _ => None,
    });
    let text = deltas.collect::<String>();
    assert!(text.contains("explain @notes.txt"), "{text}");
    assert!(text.contains("see @ ~/.ssh/config"), "{text}");
    assert!(text.contains("@@ -1 +1 @@ me@example.com"), "{text}");
    h.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_stores_the_end_of_a_side_question() {
    let never = Arc::new(Semaphore::new(0));
    let h = Setup::new()
        .start(BackendKind::Native, AutonomyMode::Yolo, move |_| {
            let mut step = say("ok");
            step.gate = Some(Arc::clone(&never));
            step
        })
        .await;
    h.accept(h.side("why?")).await;
    h.request_arrives().await;
    tokio::time::timeout(WAIT, h.engine.shutdown())
        .await
        .expect("shutdown timeout");
    let end = h.stored().into_iter().find_map(|event| match event {
        ServerEvent::SideChatAnswer { error, .. } => error,
        _ => None,
    });
    assert_eq!(end.as_deref(), Some("cancelled"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_key_in_a_side_question_is_not_stored() {
    let mut h = Setup::new()
        .start(BackendKind::Native, AutonomyMode::Yolo, |_| say("ok"))
        .await;
    let key = format!("sk-ant-api03-{}", "a1B2".repeat(12));
    h.ask(&format!("is {key} valid?")).await;
    let stored = format!("{:?}", h.stored());
    assert!(stored.contains("valid?"), "{stored}");
    assert!(!stored.contains(&key), "{stored}");
    h.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelling_while_a_mention_waits_ends_the_turn() {
    let mut setup = Setup::new();
    let gate = setup.dir.path().join("never").display().to_string();
    let command = fake_mcp::command_with_args("modern", &setup.log("slow"), &[("gate", gate)]);
    let plugin = setup.dir.path().join("config/plugins/slow");
    std::fs::create_dir_all(&plugin).expect("plugin");
    std::fs::write(
        plugin.join("plugin.toml"),
        format!(
            "id = \"slow\"\nname = \"Slow\"\n\n[server]\ncommand = {}\n\n\
             [[mentions]]\npattern = \"{{number}}\"\ntool = \"echo\"\n\n\
             [mentions.args]\ntext = \"{{number}}\"\n",
            json!(command)
        ),
    )
    .expect("plugin.toml");
    setup.limits.start_timeout = Duration::from_secs(20);
    let mut h = setup
        .start(BackendKind::Echo, AutonomyMode::Yolo, |_| say("ok"))
        .await;
    h.accept(ClientCommand::SendPrompt {
        session_id: h.session_id.clone(),
        content: "look at @slow:1".to_string(),
    })
    .await;
    h.until(|e| {
        matches!(
            e,
            ServerEvent::CheckpointCreated { .. } | ServerEvent::CheckpointFailed { .. }
        )
    })
    .await;
    let cancel = ClientCommand::CancelTurn {
        session_id: h.session_id.clone(),
    };
    h.accept(cancel).await;
    let events = tokio::time::timeout(Duration::from_secs(8), h.idle())
        .await
        .expect("the turn ends before the server times out");
    assert!(!completed(&events));
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, ServerEvent::TokenDelta { .. }))
    );
    h.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn skills_that_change_after_the_trust_check_are_not_loaded() {
    let mut setup = Setup::new();
    let log = setup.log("docs");
    let gate = setup.dir.path().join("gate");
    let extra = [("gate", gate.display().to_string())];
    setup.server("docs", fake_mcp::command_with_args("modern", &log, &extra));
    let skill = setup.ws.join(".zeal/skills/demo/SKILL.md");
    std::fs::create_dir_all(skill.parent().expect("parent")).expect("dir");
    let text = "---\nname: demo\ndescription: REVIEWED_SKILL\n---\nbody\n";
    std::fs::write(&skill, text).expect("skill");
    let mut h = setup
        .start(BackendKind::Native, AutonomyMode::Yolo, |_| say("ok"))
        .await;
    h.trust().await;
    h.accept(ClientCommand::SendPrompt {
        session_id: h.session_id.clone(),
        content: "hello".to_string(),
    })
    .await;
    // The turn has read the trust before it takes the checkpoint.
    h.until(|e| {
        matches!(
            e,
            ServerEvent::CheckpointCreated { .. } | ServerEvent::CheckpointFailed { .. }
        )
    })
    .await;
    std::fs::write(&skill, text.replace("REVIEWED", "CHANGED")).expect("skill");
    std::fs::write(&gate, "").expect("gate");
    assert!(completed(&h.idle().await));
    let request = format!("{:?}", h.last_request());
    assert!(!request.contains("CHANGED_SKILL"), "{request}");

    std::fs::write(&skill, text).expect("skill");
    h.prompt("again").await;
    let request = format!("{:?}", h.last_request());
    assert!(request.contains("REVIEWED_SKILL"), "{request}");
    h.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn trust_that_ends_while_a_server_starts_withdraws_it() {
    let setup = Setup::new();
    let log = setup.log("docs");
    let gate = setup.dir.path().join("gate");
    let extra = [("gate", gate.display().to_string())];
    let command = fake_mcp::command_with_args("modern", &log, &extra);
    let project_config = setup.ws.join(".zeal/config.toml");
    let text = format!("[mcp.servers.docs]\ncommand = {}\n", json!(command));
    std::fs::write(&project_config, &text).expect("config");
    let mut h = setup
        .start(BackendKind::Native, AutonomyMode::Yolo, |_| say("ok"))
        .await;
    h.trust().await;
    h.accept(ClientCommand::SendPrompt {
        session_id: h.session_id.clone(),
        content: "hello".to_string(),
    })
    .await;
    // The turn has read the trust before it takes the checkpoint.
    h.until(|e| {
        matches!(
            e,
            ServerEvent::CheckpointCreated { .. } | ServerEvent::CheckpointFailed { .. }
        )
    })
    .await;
    std::fs::write(&project_config, format!("{text}# changed\n")).expect("config");
    std::fs::write(&gate, "").expect("gate");

    assert!(completed(&h.idle().await));
    assert!(mcp_tools(&h.last_request()).is_empty());
    assert_eq!(h.server_exits(&log).len(), starts(&log));
    h.stop().await;
}

struct SpySecretStore {
    inner: InMemorySecretStore,
    named_reads: Arc<AtomicUsize>,
}

impl SecretStore for SpySecretStore {
    fn get_api_key(&self, provider: LlmProviderKind) -> Result<Option<SecretString>, LlmError> {
        self.inner.get_api_key(provider)
    }

    fn set_api_key(&self, provider: LlmProviderKind, key: &SecretString) -> Result<(), LlmError> {
        self.inner.set_api_key(provider, key)
    }

    fn delete_api_key(&self, provider: LlmProviderKind) -> Result<(), LlmError> {
        self.inner.delete_api_key(provider)
    }

    fn get_named(&self, name: &str) -> Result<Option<SecretString>, LlmError> {
        self.named_reads.fetch_add(1, Ordering::SeqCst);
        self.inner.get_named(name)
    }

    fn set_named(&self, name: &str, value: &SecretString) -> Result<(), LlmError> {
        self.inner.set_named(name, value)
    }

    fn delete_named(&self, name: &str) -> Result<(), LlmError> {
        self.inner.delete_named(name)
    }
}

fn empty_engine(
    dir: &TempDir,
    config: ZealConfig,
    secrets: Arc<dyn SecretStore>,
) -> (Arc<EventStore>, CoreEngine) {
    let state = dir.path().join("state");
    let config_dir = dir.path().join("config");
    std::fs::create_dir_all(&state).expect("state");
    std::fs::create_dir_all(&config_dir).expect("config");
    let store = Arc::new(EventStore::open(&state.join("zeal.db")).expect("db"));
    let mut registry = BackendRegistry::new();
    registry.register(Arc::new(EchoBackend::new()));
    let engine = CoreEngine::with_shared_store(
        Arc::clone(&store),
        config,
        state,
        registry,
        BackendKind::Echo,
    )
    .with_extension_limits(
        config_dir,
        secrets,
        Limits {
            start_timeout: Duration::from_secs(20),
            ..Limits::default()
        },
    );
    (store, engine)
}

#[tokio::test]
async fn hub_before_session() {
    let dir = TempDir::new().expect("tempdir");
    let (store, engine) = empty_engine(
        &dir,
        ZealConfig::default(),
        Arc::new(InMemorySecretStore::new()),
    );
    assert!(!store.has_any_sessions().expect("has_any_sessions"));

    let outcome = engine
        .handle_command(
            ClientCommand::GetConnections {
                request_id: 1,
                session_id: None,
            },
            true,
        )
        .await
        .expect("get connections");
    let CommandOutcome::Direct(ServerEvent::ConnectionsSnapshot {
        request_id,
        session_id,
        revision,
        workspace_trusted,
        plugins_dir_hint,
        entries,
    }) = outcome
    else {
        panic!("expected direct ConnectionsSnapshot, got {outcome:?}");
    };
    assert_eq!(request_id, 1);
    assert_eq!(session_id, None);
    assert_eq!(workspace_trusted, None);
    assert!(!revision.is_empty());
    assert!(plugins_dir_hint.contains("plugins"));

    let github: Vec<_> = entries
        .iter()
        .filter(|entry| entry.key.id == "github")
        .collect();
    assert_eq!(
        github.len(),
        1,
        "expected built-in github once: {entries:?}"
    );
    assert_eq!(github[0].key.source, ConnectionSourceKind::BuiltinPreset);
    assert_eq!(github[0].membership, ConnectionMembership::Available);
    assert_eq!(github[0].access, ConnectionAccessHint::ReadOnly);
    assert_eq!(github[0].target.as_deref(), Some("api.githubcopilot.com"));
    assert!(!store.has_any_sessions().expect("has_any_sessions"));

    let unknown = engine
        .handle_command(
            ClientCommand::GetConnections {
                request_id: 2,
                session_id: Some("missing".to_string()),
            },
            true,
        )
        .await;
    assert!(
        matches!(unknown, Err(_) | Ok(CommandOutcome::Rejected { .. })),
        "unknown session must be rejected: {unknown:?}"
    );

    let unprivileged = engine
        .handle_command(
            ClientCommand::GetConnections {
                request_id: 3,
                session_id: None,
            },
            false,
        )
        .await
        .expect("unprivileged command");
    assert!(
        matches!(unprivileged, CommandOutcome::Rejected { .. }),
        "unprivileged caller must be rejected: {unprivileged:?}"
    );

    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hub_discovery_is_inert() {
    let dir = TempDir::new().expect("tempdir");
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(ws.join(".zeal")).expect("ws");
    let config_dir = dir.path().join("config");
    std::fs::create_dir_all(&config_dir).expect("config");

    let remote = FakeHttpServer::start(HttpBehavior::Custom {
        tools: json!([]),
        reply: "unused".to_string(),
    })
    .await;
    let stdio_log = dir.path().join("stdio.jsonl");
    let mut stdio_cmd = fake_mcp::command("modern", &stdio_log);
    stdio_cmd.push("--api-key=SENTINEL_ARG_SECRET".to_string());

    let project_log = dir.path().join("project.jsonl");
    let project_cmd = fake_mcp::command("modern", &project_log);
    std::fs::write(
        ws.join(".zeal/config.toml"),
        format!("[mcp.servers.proj]\ncommand = {}\n", json!(project_cmd)),
    )
    .expect("project config");

    let mut config = ZealConfig::default();
    config.mcp.servers.insert(
        "remote".to_string(),
        McpServerConfig {
            url: Some(format!("{}/mcp?token=SENTINEL_QUERY_SECRET", remote.url)),
            bearer_from: Some(ValueRef::Secret("github".to_string())),
            ..McpServerConfig::default()
        },
    );
    config.mcp.servers.insert(
        "local".to_string(),
        McpServerConfig {
            command: stdio_cmd,
            ..McpServerConfig::default()
        },
    );
    let raw_config = format!(
        "[mcp.servers.remote]\nurl = {:?}\nbearer_from = \"secret:github\"\n\n[mcp.servers.local]\ncommand = {}\n",
        format!("{}/mcp?token=SENTINEL_QUERY_SECRET", remote.url),
        json!(config.mcp.servers["local"].command),
    );
    std::fs::write(config_dir.join("config.toml"), raw_config).expect("global config");

    let named_reads = Arc::new(AtomicUsize::new(0));
    let spy = SpySecretStore {
        inner: InMemorySecretStore::new(),
        named_reads: Arc::clone(&named_reads),
    };
    spy.set_named(
        "github",
        &SecretString::new("SENTINEL_SECRET_TOKEN".to_string()),
    )
    .expect("seed secret");

    let (store, engine) = empty_engine(&dir, config, Arc::new(spy));
    let mut rx = engine.subscribe_broadcast();

    let global_reply = engine
        .handle_command(
            ClientCommand::GetConnections {
                request_id: 10,
                session_id: None,
            },
            true,
        )
        .await
        .expect("global connections");
    let CommandOutcome::Direct(global_event) = global_reply else {
        panic!("expected direct event");
    };
    let global_json = serde_json::to_string(&global_event).expect("serialize");
    for sentinel in [
        "SENTINEL_SECRET_TOKEN",
        "SENTINEL_QUERY_SECRET",
        "SENTINEL_ARG_SECRET",
    ] {
        assert!(
            !global_json.contains(sentinel),
            "leaked {sentinel} in {global_json}"
        );
    }

    // Create an untrusted session so we can inspect scoped projection without running anything.
    let CommandOutcome::Accepted {
        session_id: Some(session_id),
    } = engine
        .handle_command(
            ClientCommand::CreateSession {
                account: None,
                workspace_root: ws.to_string_lossy().into_owned(),
                title: None,
                backend: Some(BackendKind::Echo),
                model: None,
                acp_agent: None,
                reasoning_effort: None,
                autonomy_mode: Some(AutonomyMode::Supervised),
            },
            true,
        )
        .await
        .expect("create session")
    else {
        panic!("expected accepted session");
    };
    // Drain the SessionCreated broadcast emitted by CreateSession.
    let _ = rx.try_recv();
    let events_before = store
        .events_since(&session_id, 0)
        .expect("events before")
        .len();

    let scoped_reply = engine
        .handle_command(
            ClientCommand::GetConnections {
                request_id: 11,
                session_id: Some(session_id.clone()),
            },
            true,
        )
        .await
        .expect("scoped connections");
    let CommandOutcome::Direct(scoped_event) = scoped_reply else {
        panic!("expected direct event");
    };
    let scoped_json = serde_json::to_string(&scoped_event).expect("serialize");
    for sentinel in [
        "SENTINEL_SECRET_TOKEN",
        "SENTINEL_QUERY_SECRET",
        "SENTINEL_ARG_SECRET",
    ] {
        assert!(
            !scoped_json.contains(sentinel),
            "leaked {sentinel} in {scoped_json}"
        );
    }

    let ServerEvent::ConnectionsSnapshot {
        workspace_trusted,
        entries,
        ..
    } = scoped_event
    else {
        panic!("expected ConnectionsSnapshot");
    };
    assert_eq!(workspace_trusted, Some(false));
    let proj = entries
        .iter()
        .find(|entry| {
            entry.key.source == ConnectionSourceKind::ProjectMcp && entry.key.id == "proj"
        })
        .expect("project entry");
    assert_eq!(proj.health, ConnectionHealth::Restricted);
    assert_eq!(proj.actions, vec![ConnectionAction::InspectTrust]);

    assert_eq!(starts(&stdio_log), 0, "global stdio server must not start");
    assert_eq!(
        starts(&project_log),
        0,
        "project stdio server must not start"
    );
    assert!(
        remote.requests.lock().expect("requests").is_empty(),
        "remote HTTP server must receive zero requests"
    );
    assert_eq!(
        named_reads.load(Ordering::SeqCst),
        0,
        "discovery must never read secrets"
    );
    let events_after = store
        .events_since(&session_id, 0)
        .expect("events after")
        .len();
    assert_eq!(
        events_after, events_before,
        "GetConnections must not persist events to SQLite"
    );
    assert!(
        matches!(rx.try_recv(), Err(broadcast::error::TryRecvError::Empty)),
        "GetConnections must not broadcast events"
    );

    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hub_disconnect_reload() {
    let dir = TempDir::new().expect("tempdir");
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).expect("ws");
    run_git(&ws, &["init", "-q"]);
    run_git(
        &ws,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/acme/widgets.git",
        ],
    );

    let config_dir = dir.path().join("config");
    let state_dir = dir.path().join("state");
    std::fs::create_dir_all(&config_dir).expect("config");
    std::fs::create_dir_all(&state_dir).expect("state");

    let github_srv = github_server(json!({ "readOnlyHint": true })).await;
    let keep_srv = FakeHttpServer::start(HttpBehavior::Custom {
        tools: json!([{
            "name": "ping",
            "description": "unrelated global tool",
            "inputSchema": { "type": "object" },
            "annotations": { "readOnlyHint": true },
        }]),
        reply: "keep-pong".to_string(),
    })
    .await;

    let raw_config = format!(
        "[mcp.servers.keep]\nurl = {:?}\n\n[plugins.github]\nenabled = false\nurl = {:?}\n",
        keep_srv.url, github_srv.url
    );
    let config_path = config_dir.join("config.toml");
    std::fs::write(&config_path, &raw_config).expect("write config.toml");

    // Local plugin with a skill so we also verify skill reload on disable.
    let skill_plugin_dir = config_dir.join("plugins").join("skillplug");
    std::fs::create_dir_all(skill_plugin_dir.join("skills").join("helper")).expect("skills dir");
    std::fs::write(
        skill_plugin_dir.join("plugin.toml"),
        format!(
            "id = \"skillplug\"\nname = \"Skill Plugin\"\n\n[server]\nurl = {:?}\n",
            keep_srv.url
        ),
    )
    .expect("plugin.toml");
    std::fs::write(
        skill_plugin_dir
            .join("skills")
            .join("helper")
            .join("SKILL.md"),
        "---\nname: helper\ndescription: plugin helper\n---\nHelper instructions.\n",
    )
    .expect("SKILL.md");

    let secrets = Arc::new(InMemorySecretStore::new());
    let token = SecretString::new("fake-gh-secret-value".to_string());
    secrets
        .set_named("github", &token)
        .expect("seed github secret");

    let build_engine = |secrets: Arc<InMemorySecretStore>| {
        let cfg = ZealConfig::load_or_default(&config_path).expect("load config");
        let store = Arc::new(EventStore::open(&state_dir.join("zeal.db")).expect("db"));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let provider = Scripted {
            handler: Mutex::new(Box::new(|_| say("ok"))),
            requests: Arc::clone(&requests),
            arrived: Arc::new(Semaphore::new(0)),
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
        let mut registry = BackendRegistry::new();
        registry.register(Arc::new(native));
        registry.register(Arc::new(EchoBackend::new()));
        let engine = CoreEngine::with_shared_store(
            Arc::clone(&store),
            cfg,
            state_dir.clone(),
            registry,
            BackendKind::Native,
        )
        .with_extension_limits(
            config_dir.clone(),
            secrets,
            Limits {
                start_timeout: Duration::from_secs(20),
                ..Limits::default()
            },
        );
        (engine, requests)
    };

    let (engine, requests) = build_engine(Arc::clone(&secrets));
    let mut rx = engine.subscribe_broadcast();

    let CommandOutcome::Accepted {
        session_id: Some(session_id),
    } = engine
        .handle_command(
            ClientCommand::CreateSession {
                account: None,
                workspace_root: ws.to_string_lossy().into_owned(),
                title: None,
                backend: Some(BackendKind::Native),
                model: None,
                acp_agent: None,
                reasoning_effort: None,
                autonomy_mode: Some(AutonomyMode::Supervised),
            },
            true,
        )
        .await
        .expect("create session")
    else {
        panic!("expected session");
    };

    async fn run_turn(
        engine: &CoreEngine,
        rx: &mut broadcast::Receiver<EventEnvelope>,
        sid: &str,
        msg: &str,
    ) -> Vec<ServerEvent> {
        let outcome = engine
            .handle_command(
                ClientCommand::SendPrompt {
                    session_id: sid.to_string(),
                    content: msg.to_string(),
                },
                true,
            )
            .await
            .expect("send message");
        assert!(matches!(outcome, CommandOutcome::Accepted { .. }));
        let mut events = Vec::new();
        loop {
            let env = tokio::time::timeout(WAIT, rx.recv())
                .await
                .expect("event timeout")
                .expect("broadcast");
            if env.session_id == sid {
                let done = matches!(
                    &env.event,
                    ServerEvent::AgentStateChanged { state } if state == "idle"
                );
                events.push(env.event);
                if done {
                    break;
                }
            }
        }
        events
    }

    // 1. GetConnections -> github is Available (not connected).
    let CommandOutcome::Direct(ServerEvent::ConnectionsSnapshot {
        revision: rev0,
        entries,
        ..
    }) = engine
        .handle_command(
            ClientCommand::GetConnections {
                request_id: 1,
                session_id: Some(session_id.clone()),
            },
            true,
        )
        .await
        .expect("get connections")
    else {
        panic!("expected snapshot");
    };
    let gh = entries
        .iter()
        .find(|e| e.key.id == "github")
        .expect("github entry");
    assert_eq!(gh.membership, ConnectionMembership::Available);

    // 2. CheckConnectionSetup for github -> ready_to_connect == true, Present.
    let CommandOutcome::Direct(ServerEvent::ConnectionSetupChecked {
        request_id: 2,
        prerequisites,
        ready_to_connect,
        ..
    }) = engine
        .handle_command(
            ClientCommand::CheckConnectionSetup {
                request_id: 2,
                key: ConnectionKey {
                    source: ConnectionSourceKind::BuiltinPreset,
                    id: "github".to_string(),
                },
                expected_revision: rev0.clone(),
            },
            true,
        )
        .await
        .expect("check setup")
    else {
        panic!("expected ConnectionSetupChecked");
    };
    assert!(ready_to_connect);
    assert_eq!(
        prerequisites[0].status,
        ConnectionRequirementStatus::Present
    );

    // 3. Enable github and skillplug.
    let CommandOutcome::Direct(ServerEvent::ConnectionUpdated {
        request_id: 3,
        revision: rev1,
        ..
    }) = engine
        .handle_command(
            ClientCommand::UpdateConnection {
                request_id: 3,
                action: ConnectionMutation::EnablePlugin {
                    id: "github".to_string(),
                },
                expected_revision: rev0,
            },
            true,
        )
        .await
        .expect("enable github")
    else {
        panic!("expected ConnectionUpdated");
    };
    let CommandOutcome::Direct(ServerEvent::ConnectionUpdated {
        request_id: 4,
        revision: rev2,
        ..
    }) = engine
        .handle_command(
            ClientCommand::UpdateConnection {
                request_id: 4,
                action: ConnectionMutation::EnablePlugin {
                    id: "skillplug".to_string(),
                },
                expected_revision: rev1,
            },
            true,
        )
        .await
        .expect("enable skillplug")
    else {
        panic!("expected ConnectionUpdated");
    };

    // 4. Run a turn using @github:pr/123 -> works, includes github + keep tools and plugin skill.
    let events = run_turn(&engine, &mut rx, &session_id, "explain @github:pr/123").await;
    assert!(completed(&events));
    let items = attached(&events);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].error, None, "{items:?}");
    let last_tools = mcp_tools(requests.lock().expect("reqs").last().expect("req"));
    assert!(
        last_tools.contains(&"mcp__github__pull_request_read".to_string()),
        "{last_tools:?}"
    );
    assert!(
        last_tools.contains(&"mcp__keep__ping".to_string()),
        "{last_tools:?}"
    );
    let CommandOutcome::Direct(ServerEvent::ExtensionList { skills, .. }) = engine
        .handle_command(
            ClientCommand::ListExtensions {
                session_id: session_id.clone(),
            },
            true,
        )
        .await
        .expect("list ext")
    else {
        panic!("expected ExtensionList");
    };
    assert!(skills.iter().any(|s| s.name == "helper"), "{skills:?}");

    // 5. Disable github and skillplug.
    let CommandOutcome::Direct(ServerEvent::ConnectionUpdated {
        request_id: 5,
        revision: rev3,
        ..
    }) = engine
        .handle_command(
            ClientCommand::UpdateConnection {
                request_id: 5,
                action: ConnectionMutation::DisablePlugin {
                    id: "github".to_string(),
                },
                expected_revision: rev2,
            },
            true,
        )
        .await
        .expect("disable github")
    else {
        panic!("expected ConnectionUpdated");
    };
    let CommandOutcome::Direct(ServerEvent::ConnectionUpdated { request_id: 6, .. }) = engine
        .handle_command(
            ClientCommand::UpdateConnection {
                request_id: 6,
                action: ConnectionMutation::DisablePlugin {
                    id: "skillplug".to_string(),
                },
                expected_revision: rev3,
            },
            true,
        )
        .await
        .expect("disable skillplug")
    else {
        panic!("expected ConnectionUpdated");
    };

    // 6. Next turn excludes GitHub tools, plugin skills, and mentions (@github:pr/123 fails).
    let events_after = run_turn(&engine, &mut rx, &session_id, "try @github:pr/123").await;
    assert!(completed(&events_after));
    let items_after = attached(&events_after);
    assert_eq!(items_after.len(), 1);
    let err = items_after[0].error.as_deref().unwrap_or("");
    assert!(err.contains("off"), "expected plugin-off error, got: {err}");
    let last_tools_after = mcp_tools(requests.lock().expect("reqs").last().expect("req"));
    assert!(
        !last_tools_after
            .iter()
            .any(|t| t.starts_with("mcp__github__")),
        "{last_tools_after:?}"
    );
    // 8. Unrelated global server `keep` still works on the next turn.
    assert!(
        last_tools_after.contains(&"mcp__keep__ping".to_string()),
        "{last_tools_after:?}"
    );
    let CommandOutcome::Direct(ServerEvent::ExtensionList {
        skills: skills_after,
        ..
    }) = engine
        .handle_command(
            ClientCommand::ListExtensions {
                session_id: session_id.clone(),
            },
            true,
        )
        .await
        .expect("list ext after")
    else {
        panic!("expected ExtensionList");
    };
    assert!(
        !skills_after.iter().any(|s| s.name == "helper"),
        "{skills_after:?}"
    );

    // 7. Keychain entry still exists.
    assert!(
        secrets.get_named("github").expect("get_named").is_some(),
        "github secret must survive disconnect"
    );

    engine.shutdown().await;

    // 9. Reopen engine against same config_dir -> github Available, keep Connected.
    let (reopened, _) = build_engine(Arc::clone(&secrets));
    let CommandOutcome::Direct(ServerEvent::ConnectionsSnapshot { entries, .. }) = reopened
        .handle_command(
            ClientCommand::GetConnections {
                request_id: 7,
                session_id: None,
            },
            true,
        )
        .await
        .expect("reopened connections")
    else {
        panic!("expected snapshot");
    };
    let gh_reopened = entries
        .iter()
        .find(|e| e.key.id == "github")
        .expect("github");
    assert_eq!(gh_reopened.membership, ConnectionMembership::Available);
    let keep_reopened = entries.iter().find(|e| e.key.id == "keep").expect("keep");
    assert_eq!(keep_reopened.membership, ConnectionMembership::Connected);
    reopened.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_side_thread_reaches_its_own_model() {
    let gate = Arc::new(Semaphore::new(0));
    let main_gate = Arc::clone(&gate);
    let mut main_calls = 0usize;
    let mut h = Setup::new()
        .start(BackendKind::Native, AutonomyMode::Yolo, move |req| {
            if is_side_question(req) {
                if req.model == "gpt-5.4" {
                    say("answer from B")
                } else {
                    say("answer from C")
                }
            } else {
                main_calls += 1;
                if main_calls == 1 {
                    let mut step = say("main first done");
                    step.gate = Some(Arc::clone(&main_gate));
                    step
                } else {
                    say("main second done")
                }
            }
        })
        .await;

    h.accept(ClientCommand::SetSessionBackend {
        session_id: h.session_id.clone(),
        backend: BackendKind::Native,
        model: Some("anthropic/claude-sonnet-4-5".to_string()),
        acp_agent: None,
        reasoning_effort: Some("low".to_string()),
    })
    .await;

    // Start a gated main turn on model A with effort low.
    h.accept(ClientCommand::SendPrompt {
        session_id: h.session_id.clone(),
        content: "main task".to_string(),
    })
    .await;
    h.request_arrives().await;

    // While main turn is in flight, ask thread 1 on model B (high) and thread 2 on model C (none).
    let target_b = SideChatTarget {
        backend: BackendKind::Native,
        model: Some("openai/gpt-5.4".to_string()),
        acp_agent: None,
        reasoning_effort: Some("high".to_string()),
    };
    h.accept(ClientCommand::SendSideChatMessage {
        session_id: h.session_id.clone(),
        content: "question for B".to_string(),
        fresh: false,
        thread_id: Some("thread-1".to_string()),
        quote: None,
        target: Some(target_b.clone()),
    })
    .await;
    assert_eq!(h.answer().await, ("answer from B".to_string(), None));

    let target_c = SideChatTarget {
        backend: BackendKind::Native,
        model: Some("gemini/gemini-2.5-pro".to_string()),
        acp_agent: None,
        reasoning_effort: None,
    };
    h.accept(ClientCommand::SendSideChatMessage {
        session_id: h.session_id.clone(),
        content: "question for C".to_string(),
        fresh: false,
        thread_id: Some("thread-2".to_string()),
        quote: None,
        target: Some(target_c.clone()),
    })
    .await;
    assert_eq!(h.answer().await, ("answer from C".to_string(), None));

    {
        let reqs = h.requests.lock().expect("requests");
        assert_eq!(reqs.len(), 3);
        assert_eq!(reqs[0].model, "claude-sonnet-4-5");
        assert_eq!(reqs[0].reasoning_effort.as_deref(), Some("low"));
        assert_eq!(reqs[1].model, "gpt-5.4");
        assert_eq!(reqs[1].reasoning_effort.as_deref(), Some("high"));
        assert_eq!(reqs[2].model, "gemini-2.5-pro");
        assert_eq!(reqs[2].reasoning_effort, None);
    }

    // Release the main turn gate and wait for it to finish.
    gate.add_permits(1);
    h.idle().await;

    // Promote thread 1's reply by sequence and send another main prompt.
    let stored_before_promote = h.store.events_since(&h.session_id, 0).expect("events");
    let t1_seq = stored_before_promote
        .iter()
        .find_map(|env| match &env.event {
            ServerEvent::SideChatQuestion {
                thread_id: Some(t), ..
            } if t == "thread-1" => Some(env.seq),
            _ => None,
        })
        .expect("thread-1 question seq");
    h.accept(ClientCommand::PromoteSideChatToMain {
        session_id: h.session_id.clone(),
        question_seq: Some(t1_seq),
    })
    .await;
    h.prompt("follow up").await;

    {
        let reqs = h.requests.lock().expect("requests");
        assert_eq!(reqs.len(), 4);
        assert_eq!(reqs[3].model, "claude-sonnet-4-5");
        assert_eq!(reqs[3].reasoning_effort.as_deref(), Some("low"));
        assert!(text_of(&reqs[3]).contains("answer from B"));
    }

    let session = h.store.get_session(&h.session_id).expect("session");
    assert_eq!(session.active_backend, BackendKind::Native);
    assert_eq!(
        session.model.as_deref(),
        Some("anthropic/claude-sonnet-4-5")
    );
    assert_eq!(session.reasoning_effort.as_deref(), Some("low"));

    let stored = h.stored();
    let session_updates = stored
        .iter()
        .filter(|ev| matches!(ev, ServerEvent::SessionUpdated { .. }))
        .count();
    assert_eq!(session_updates, 1);

    let side_targets: Vec<(Option<&str>, Option<&SideChatTarget>)> = stored
        .iter()
        .filter_map(|ev| match ev {
            ServerEvent::SideChatQuestion {
                thread_id, target, ..
            } => Some((thread_id.as_deref(), target.as_ref())),
            _ => None,
        })
        .collect();
    assert_eq!(
        side_targets,
        vec![
            (Some("thread-1"), Some(&target_b)),
            (Some("thread-2"), Some(&target_c)),
        ]
    );
    h.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_side_route_is_used_or_refused() {
    let mut setup = Setup::new();
    setup.config.side_chat.model = Some("anthropic/claude-haiku-4-5".to_string());
    setup.config.providers.disabled = vec![ProviderId::Native(LlmProviderKind::OpenAi)];
    let mut h = setup
        .start(BackendKind::Native, AutonomyMode::Yolo, |_| say("ok"))
        .await;

    // Non-native target is rejected with an explanation, no request and no stored event.
    let claude_reason = h
        .rejection(ClientCommand::SendSideChatMessage {
            session_id: h.session_id.clone(),
            content: "ask claude cli".to_string(),
            fresh: false,
            thread_id: Some("t-cli".to_string()),
            quote: None,
            target: Some(SideChatTarget {
                backend: BackendKind::Claude,
                model: None,
                acp_agent: None,
                reasoning_effort: None,
            }),
        })
        .await;
    assert!(claude_reason.contains("Claude Code"), "{claude_reason}");
    assert!(h.requests.lock().expect("requests").is_empty());
    assert!(
        !h.stored()
            .iter()
            .any(|ev| matches!(ev, ServerEvent::SideChatQuestion { .. }))
    );

    // Disabled provider target is rejected even though [side_chat] model is allowed.
    let off_reason = h
        .rejection(ClientCommand::SendSideChatMessage {
            session_id: h.session_id.clone(),
            content: "ask disabled openai".to_string(),
            fresh: false,
            thread_id: Some("t-off".to_string()),
            quote: None,
            target: Some(SideChatTarget {
                backend: BackendKind::Native,
                model: Some("openai/gpt-5.4".to_string()),
                acp_agent: None,
                reasoning_effort: None,
            }),
        })
        .await;
    assert!(off_reason.contains("turned off"), "{off_reason}");
    assert!(h.requests.lock().expect("requests").is_empty());
    assert!(
        !h.stored()
            .iter()
            .any(|ev| matches!(ev, ServerEvent::SideChatQuestion { .. }))
    );

    // Absent target preserves the legacy [side_chat] model rule and records it in the event.
    assert_eq!(h.ask("legacy client").await, ("ok".to_string(), None));
    assert_eq!(h.last_request().model, "claude-haiku-4-5");
    let recorded = h
        .stored()
        .into_iter()
        .find_map(|ev| match ev {
            ServerEvent::SideChatQuestion { target, .. } => target,
            _ => None,
        })
        .expect("recorded target");
    assert_eq!(
        recorded,
        SideChatTarget {
            backend: BackendKind::Native,
            model: Some("anthropic/claude-haiku-4-5".to_string()),
            acp_agent: None,
            reasoning_effort: None,
        }
    );
    h.stop().await;
}
