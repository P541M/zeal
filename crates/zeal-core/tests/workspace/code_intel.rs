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
use zeal_core::{
    BackendRegistry, CoreEngine, EventStore, LlmConfig, NativeAgentBackend, RepoMapConfig,
    ZealConfig,
};
use zeal_llm::{ContentBlock, LlmError, LlmProvider, LlmRequest, LlmStreamEvent, TokenUsage};
use zeal_protocol::{
    AutonomyMode, BackendKind, ClientCommand, EventEnvelope, LlmProviderKind, ServerEvent,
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

fn write_ws_file(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, content).expect("write");
}

fn reply(text: &str) -> Vec<LlmStreamEvent> {
    vec![LlmStreamEvent::TextDelta(text.into()), LlmStreamEvent::Done]
}

struct NativeSession {
    _dir: TempDir,
    engine: CoreEngine,
    session_id: String,
    requests: Arc<Mutex<Vec<LlmRequest>>>,
}

impl NativeSession {
    async fn start(
        dir: TempDir,
        config: ZealConfig,
        repo_map: RepoMapConfig,
        mode: AutonomyMode,
        steps: Vec<Vec<LlmStreamEvent>>,
    ) -> Self {
        let ws = dir.path().join("ws");
        let state = dir.path().join("state");
        let cfg_dir = dir.path().join("config");
        std::fs::create_dir_all(&ws).expect("ws");
        std::fs::create_dir_all(&state).expect("state");
        std::fs::create_dir_all(&cfg_dir).expect("cfg");

        let (provider, requests) = ScriptedProvider::new(steps);
        let store = Arc::new(EventStore::open(&state.join("zeal.db")).expect("db"));
        let mut reg = BackendRegistry::new();
        reg.register(Arc::new(
            NativeAgentBackend::with_provider_override(
                Arc::clone(&store),
                LlmConfig::default(),
                cfg_dir,
                Arc::new(provider),
            )
            .with_repo_map(repo_map),
        ));
        let engine =
            CoreEngine::with_shared_store(store.clone(), config, state, reg, BackendKind::Native);

        engine
            .handle_command(
                ClientCommand::CreateSession {
                    account: None,
                    workspace_root: ws.to_string_lossy().into_owned(),
                    title: None,
                    backend: Some(BackendKind::Native),
                    model: None,
                    acp_agent: None,
                    reasoning_effort: None,
                    autonomy_mode: Some(mode),
                },
                true,
            )
            .await
            .expect("create");
        let session_id = store.list_sessions().expect("sessions")[0].id.clone();
        Self {
            _dir: dir,
            engine,
            session_id,
            requests,
        }
    }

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
        recv_until(
            &mut rx,
            |env| matches!(&env.event, ServerEvent::AgentStateChanged { state } if state == "idle"),
        )
        .await;
    }

    fn request_tool_results(&self, idx: usize) -> Vec<String> {
        self.requests.lock().expect("requests")[idx]
            .messages
            .iter()
            .flat_map(|m| &m.content)
            .filter_map(|block| match block {
                ContentBlock::ToolResult { content, .. } => Some(content.clone()),
                _ => None,
            })
            .collect()
    }
}

#[tokio::test]
async fn repo_map_is_in_the_system_prompt_and_stable_within_a_turn() {
    let dir = TempDir::new().expect("dir");
    let ws = dir.path().join("ws");
    write_ws_file(
        &ws,
        "src/engine.rs",
        "pub struct Engine {\n    id: u32,\n}\n\nimpl Engine {\n    pub fn run(&self) -> u8 { 1 }\n}\n",
    );

    let session = NativeSession::start(
        dir,
        ZealConfig::default(),
        RepoMapConfig::default(),
        AutonomyMode::Plan,
        vec![
            vec![
                LlmStreamEvent::ToolUseComplete {
                    gemini: None,
                    id: "t1".into(),
                    name: "read_file".into(),
                    input: json!({ "path": "src/engine.rs" }),
                },
                LlmStreamEvent::Usage(TokenUsage::default()),
                LlmStreamEvent::Done,
            ],
            reply("done"),
        ],
    )
    .await;

    session.turn("inspect").await;

    let reqs = session.requests.lock().expect("reqs");
    assert_eq!(reqs.len(), 2);
    let sys0 = reqs[0].system.as_deref().expect("system 0");
    let sys1 = reqs[1].system.as_deref().expect("system 1");
    assert!(sys0.contains("## Repository Map"), "{sys0}");
    assert!(sys0.contains("pub struct Engine"), "{sys0}");
    assert_eq!(sys0, sys1);
}

#[tokio::test]
async fn repo_map_omits_protected_globs_and_can_be_disabled() {
    let dir1 = TempDir::new().expect("dir1");
    let ws1 = dir1.path().join("ws");
    write_ws_file(&ws1, "src/lib.rs", "pub struct PublicItem;\n");
    write_ws_file(&ws1, "private/x.rs", "pub struct SecretItem;\n");

    let mut cfg = ZealConfig::default();
    cfg.permissions.extra_protected_globs = vec!["private/**".to_string()];

    let s1 = NativeSession::start(
        dir1,
        cfg,
        RepoMapConfig::default(),
        AutonomyMode::Plan,
        vec![reply("ok")],
    )
    .await;
    s1.turn("hi").await;
    let sys1 = s1.requests.lock().expect("reqs")[0]
        .system
        .clone()
        .expect("system");
    assert!(sys1.contains("PublicItem"), "{sys1}");
    assert!(!sys1.contains("SecretItem"), "{sys1}");

    let dir2 = TempDir::new().expect("dir2");
    let ws2 = dir2.path().join("ws");
    write_ws_file(&ws2, "src/lib.rs", "pub struct PublicItem;\n");

    let disabled = RepoMapConfig {
        enabled: false,
        max_chars: 6000,
    };
    let s2 = NativeSession::start(
        dir2,
        ZealConfig::default(),
        disabled,
        AutonomyMode::Plan,
        vec![reply("ok")],
    )
    .await;
    s2.turn("hi").await;
    let sys2 = s2.requests.lock().expect("reqs")[0]
        .system
        .clone()
        .expect("system");
    assert!(!sys2.contains("## Repository Map"), "{sys2}");
}

#[tokio::test]
async fn agent_uses_symbol_search_and_ast_outline() {
    let dir = TempDir::new().expect("dir");
    let ws = dir.path().join("ws");
    write_ws_file(
        &ws,
        "src/lib.rs",
        "pub struct Engine;\n\nimpl Engine {\n    pub fn boot(&self) {}\n}\n",
    );

    let session = NativeSession::start(
        dir,
        ZealConfig::default(),
        RepoMapConfig::default(),
        AutonomyMode::Plan,
        vec![
            vec![
                LlmStreamEvent::ToolUseComplete {
                    gemini: None,
                    id: "t1".into(),
                    name: "symbol_search".into(),
                    input: json!({ "query": "Engine" }),
                },
                LlmStreamEvent::ToolUseComplete {
                    gemini: None,
                    id: "t2".into(),
                    name: "ast_outline".into(),
                    input: json!({ "path": "src/lib.rs" }),
                },
                LlmStreamEvent::Done,
            ],
            reply("found them"),
        ],
    )
    .await;

    session.turn("find Engine").await;

    let results = session.request_tool_results(1);
    assert_eq!(results.len(), 2, "{results:?}");
    assert!(results[0].contains("Engine"), "{}", results[0]);
    assert!(results[0].contains("src/lib.rs"), "{}", results[0]);
    assert!(results[0].contains("\"line\": 1"), "{}", results[0]);

    assert!(results[1].contains("boot"), "{}", results[1]);
    assert!(results[1].contains("src/lib.rs"), "{}", results[1]);
    assert!(results[1].contains("\"line\": 4"), "{}", results[1]);
}

#[tokio::test]
async fn symbol_index_works_in_an_untrusted_workspace() {
    let dir = TempDir::new().expect("dir");
    let ws = dir.path().join("ws");
    write_ws_file(&ws, "src/lib.rs", "pub fn untrusted_visible() {}\n");
    write_ws_file(
        &ws,
        ".zeal/config.toml",
        "[permissions]\nshell_denylist = [\"rm\"]\n",
    );

    let session = NativeSession::start(
        dir,
        ZealConfig::default(),
        RepoMapConfig::default(),
        AutonomyMode::Supervised,
        vec![
            vec![
                LlmStreamEvent::ToolUseComplete {
                    gemini: None,
                    id: "t1".into(),
                    name: "symbol_search".into(),
                    input: json!({ "query": "untrusted_visible" }),
                },
                LlmStreamEvent::Done,
            ],
            reply("done"),
        ],
    )
    .await;

    session.turn("search").await;

    let results = session.request_tool_results(1);
    assert_eq!(results.len(), 1, "{results:?}");
    assert!(results[0].contains("untrusted_visible"), "{}", results[0]);
    assert!(results[0].contains("src/lib.rs"), "{}", results[0]);
}

#[tokio::test]
async fn a_long_outline_is_cut_and_says_so() {
    let dir = TempDir::new().expect("dir");
    let ws = dir.path().join("ws");
    let source: String = (0..400).map(|i| format!("pub fn f{i}() {{}}\n")).collect();
    write_ws_file(&ws, "src/lib.rs", &source);
    let session = NativeSession::start(
        dir,
        ZealConfig::default(),
        RepoMapConfig::default(),
        AutonomyMode::Plan,
        vec![
            vec![
                LlmStreamEvent::ToolUseComplete {
                    gemini: None,
                    id: "t1".into(),
                    name: "ast_outline".into(),
                    input: json!({ "path": "src/lib.rs" }),
                },
                LlmStreamEvent::Done,
            ],
            reply("done"),
        ],
    )
    .await;

    session.turn("outline").await;

    let results = session.request_tool_results(1);
    assert!(results[0].contains("\"f299\""), "{}", results[0]);
    assert!(!results[0].contains("\"f300\""));
    assert!(results[0].contains("100 more symbols not shown"));
}
