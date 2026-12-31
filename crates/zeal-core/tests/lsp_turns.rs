#[path = "../../zeal-tools/tests/support/fake_lsp.rs"]
mod fake_lsp;

use serde_json::json;
use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio::sync::{Semaphore, mpsc};
use tokio_util::sync::CancellationToken;
use zeal_agents::{
    AgentBackend, AgentError, BackendEvent, BackendTurnRequest, ChildPidCallback, EchoBackend,
    PermissionCallback,
};
use zeal_core::{
    BackendRegistry, CommandOutcome, CoreEngine, EventStore, LlmConfig, LspConfig, LspServerConfig,
    NativeAgentBackend, RepoMapConfig, ZealConfig,
};
use zeal_llm::{ContentBlock, LlmError, LlmProvider, LlmRequest, LlmStreamEvent};
use zeal_protocol::{
    AutonomyMode, BackendKind, ClientCommand, EventEnvelope, LlmProviderKind, ServerEvent,
    WorkspaceRef,
};

#[path = "../../zeal-workspace/tests/support/git.rs"]
mod git_support;
use git_support::run_git;

type StepFn = Box<dyn FnMut(&LlmRequest, usize) -> Vec<LlmStreamEvent> + Send>;

struct DynamicProvider {
    handler: Mutex<StepFn>,
    captured: Arc<Mutex<Vec<LlmRequest>>>,
}

impl DynamicProvider {
    fn new<F>(handler: F) -> (Self, Arc<Mutex<Vec<LlmRequest>>>)
    where
        F: FnMut(&LlmRequest, usize) -> Vec<LlmStreamEvent> + Send + 'static,
    {
        let captured = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                handler: Mutex::new(Box::new(handler)),
                captured: Arc::clone(&captured),
            },
            captured,
        )
    }
}

impl LlmProvider for DynamicProvider {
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
            let idx = {
                let mut cap = self.captured.lock().expect("captured");
                let idx = cap.len();
                cap.push(req.clone());
                idx
            };
            let events = {
                let mut h = self.handler.lock().expect("handler");
                h(&req, idx)
            };
            for ev in events {
                let _ = tx.send(ev).await;
            }
            Ok(())
        })
    }
}

/// Stands for an external agent: each turn announces itself and then waits.
struct GatedBackend {
    started: Arc<Semaphore>,
    finish: Arc<Semaphore>,
}

impl AgentBackend for GatedBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Claude
    }

    fn run_turn<'a>(
        &'a self,
        _req: BackendTurnRequest,
        _event_tx: mpsc::Sender<BackendEvent>,
        _on_permission: PermissionCallback,
        _on_spawn: Option<ChildPidCallback>,
        _cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>> {
        Box::pin(async move {
            self.started.add_permits(1);
            acquire(&self.finish).await;
            Ok(())
        })
    }
}

async fn acquire(semaphore: &Semaphore) {
    let permit = tokio::time::timeout(Duration::from_secs(20), semaphore.acquire()).await;
    permit.expect("timed out").expect("open").forget();
}

fn reply(text: &str) -> Vec<LlmStreamEvent> {
    vec![LlmStreamEvent::TextDelta(text.into()), LlmStreamEvent::Done]
}

fn tool_call(id: &str, name: &str, input: serde_json::Value) -> Vec<LlmStreamEvent> {
    vec![
        LlmStreamEvent::ToolUseComplete {
            gemini: None,
            id: id.into(),
            name: name.into(),
            input,
        },
        LlmStreamEvent::Done,
    ]
}

fn last_tool_result(req: &LlmRequest) -> Option<(String, bool)> {
    req.messages.iter().rev().find_map(|m| {
        m.content.iter().rev().find_map(|b| match b {
            ContentBlock::ToolResult {
                content, is_error, ..
            } => Some((content.clone(), *is_error)),
            _ => None,
        })
    })
}

fn all_tool_results(req: &LlmRequest) -> Vec<(String, bool)> {
    req.messages
        .iter()
        .flat_map(|m| &m.content)
        .filter_map(|b| match b {
            ContentBlock::ToolResult {
                content, is_error, ..
            } => Some((content.clone(), *is_error)),
            _ => None,
        })
        .collect()
}

fn write_ws_file(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, content).expect("write");
}

fn fake_rust_config(scenario: &str, log: &Path, wait_ms: u64, final_wait_ms: u64) -> ZealConfig {
    let mut servers = BTreeMap::new();
    servers.insert(
        "rust".to_string(),
        LspServerConfig {
            command: fake_lsp::command(scenario, log),
            extensions: vec!["rs".to_string()],
            language_id: Some("rust".to_string()),
        },
    );
    ZealConfig {
        lsp: LspConfig {
            enabled: true,
            run_project_code: false,
            wait_ms,
            final_wait_ms,
            idle_stop_secs: 600,
            servers,
        },
        ..ZealConfig::default()
    }
}

async fn collect_until_idle(
    rx: &mut tokio::sync::broadcast::Receiver<EventEnvelope>,
) -> Vec<ServerEvent> {
    tokio::time::timeout(Duration::from_secs(15), async {
        let mut events = Vec::new();
        loop {
            match rx.recv().await {
                Ok(env) => {
                    let is_idle = matches!(
                        &env.event,
                        ServerEvent::AgentStateChanged { state } if state == "idle"
                    );
                    events.push(env.event);
                    if is_idle {
                        return events;
                    }
                }
                Err(err) => panic!("broadcast channel failed: {err}"),
            }
        }
    })
    .await
    .expect("timed out waiting for idle")
}

struct LspHarness {
    _dir: TempDir,
    ws: PathBuf,
    engine: CoreEngine,
    session_id: String,
    requests: Arc<Mutex<Vec<LlmRequest>>>,
    spawned: Arc<Mutex<Vec<u32>>>,
    exited: Arc<Mutex<Vec<u32>>>,
    /// Content of `src/lib.rs` whenever a server exited.
    source_at_exit: Arc<Mutex<Vec<String>>>,
    external_started: Arc<Semaphore>,
    external_finish: Arc<Semaphore>,
}

impl LspHarness {
    async fn start<F>(
        dir: TempDir,
        config: ZealConfig,
        mode: AutonomyMode,
        backend: BackendKind,
        global_hooks: Option<&str>,
        handler: F,
    ) -> Self
    where
        F: FnMut(&LlmRequest, usize) -> Vec<LlmStreamEvent> + Send + 'static,
    {
        let ws = dir.path().join("ws");
        let state = dir.path().join("state");
        let cfg_dir = dir.path().join("config");
        std::fs::create_dir_all(&ws).expect("ws");
        std::fs::create_dir_all(&state).expect("state");
        std::fs::create_dir_all(&cfg_dir).expect("cfg");
        if let Some(hooks_toml) = global_hooks {
            std::fs::write(cfg_dir.join("hooks.toml"), hooks_toml).expect("write hooks.toml");
        }

        let (provider, requests) = DynamicProvider::new(handler);
        let store = Arc::new(EventStore::open(&state.join("zeal.db")).expect("db"));
        let mut reg = BackendRegistry::new();
        reg.register(Arc::new(
            NativeAgentBackend::with_provider_override(
                Arc::clone(&store),
                LlmConfig::default(),
                cfg_dir.clone(),
                Arc::new(provider),
            )
            .with_repo_map(RepoMapConfig {
                enabled: false,
                max_chars: 6000,
            }),
        ));
        reg.register(Arc::new(EchoBackend::new()));
        let external_started = Arc::new(Semaphore::new(0));
        let external_finish = Arc::new(Semaphore::new(0));
        reg.register(Arc::new(GatedBackend {
            started: Arc::clone(&external_started),
            finish: Arc::clone(&external_finish),
        }));

        let mut engine =
            CoreEngine::with_shared_store(store.clone(), config, state, reg, BackendKind::Native)
                .with_code_intel();
        if ws.join(".git").exists() {
            engine = engine.with_safety_net();
        }
        if global_hooks.is_some() {
            engine = engine.with_global_hooks(cfg_dir);
        }

        let spawned = Arc::new(Mutex::new(Vec::new()));
        let exited = Arc::new(Mutex::new(Vec::new()));
        let sp = Arc::clone(&spawned);
        engine.set_child_pid_hook(Arc::new(move |pid| {
            sp.lock().expect("spawned").push(pid);
        }));
        let ex = Arc::clone(&exited);
        let source_at_exit = Arc::new(Mutex::new(Vec::new()));
        let (sources, lib) = (Arc::clone(&source_at_exit), ws.join("src").join("lib.rs"));
        engine.set_child_pid_exit_hook(Arc::new(move |pid| {
            let source = std::fs::read_to_string(&lib).unwrap_or_default();
            sources.lock().expect("sources").push(source);
            ex.lock().expect("exited").push(pid);
        }));

        engine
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
        let session_id = store.list_sessions().expect("sessions")[0].id.clone();

        Self {
            _dir: dir,
            ws,
            engine,
            session_id,
            requests,
            spawned,
            exited,
            source_at_exit,
            external_started,
            external_finish,
        }
    }

    async fn turn(&self, prompt: &str) -> Vec<ServerEvent> {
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
        collect_until_idle(&mut rx).await
    }
}

fn process_is_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(windows)]
    {
        let out = std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH"])
            .output();
        match out {
            Ok(o) => String::from_utf8_lossy(&o.stdout).contains(&pid.to_string()),
            Err(_) => false,
        }
    }
    #[cfg(unix)]
    {
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .status()
            .is_ok_and(|s| s.success())
    }
}

#[tokio::test]
async fn agent_fixes_a_compiler_error_from_diagnostics() {
    let dir = TempDir::new().expect("dir");
    let ws = dir.path().join("ws");
    let log = dir.path().join("lsp.log");
    write_ws_file(
        &ws,
        "Cargo.toml",
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    );
    write_ws_file(&ws, "src/lib.rs", "pub fn ok() -> u32 { 1 }\n");

    let cfg = fake_rust_config("normal", &log, 5_000, 5_000);
    let h = LspHarness::start(
        dir,
        cfg,
        AutonomyMode::Yolo,
        BackendKind::Native,
        None,
        |req, step| match step {
            0 => tool_call("t1", "read_file", json!({ "path": "src/lib.rs" })),
            1 => tool_call(
                "t2",
                "write_file",
                json!({ "path": "src/lib.rs", "content": "pub fn ok() -> u32 { BROKEN }\n" }),
            ),
            _ => {
                if let Some((text, _)) = last_tool_result(req)
                    && text.contains("error[E0308]")
                {
                    tool_call(
                        "t3",
                        "write_file",
                        json!({ "path": "src/lib.rs", "content": "pub fn ok() -> u32 { 2 }\n" }),
                    )
                } else {
                    reply("fixed")
                }
            }
        },
    )
    .await;

    let events = h.turn("edit lib.rs").await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e, ServerEvent::TurnCompleted)),
        "expected TurnCompleted: {events:?}"
    );

    let reqs = h.requests.lock().expect("reqs");
    assert_eq!(reqs.len(), 4, "expected 4 LLM steps, got {}", reqs.len());
    let results = all_tool_results(&reqs[3]);
    assert_eq!(results.len(), 3, "{results:?}");
    let (edit1, err1) = &results[1];
    let (edit2, err2) = &results[2];
    assert!(!err1);
    assert!(!err2);
    assert!(
        edit1.contains("[diagnostics] rust: 1 new error"),
        "edit1: {edit1}"
    );
    assert!(edit1.contains("src/lib.rs:"), "edit1: {edit1}");
    assert!(edit2.contains("no new problems"), "edit2: {edit2}");

    let final_src = std::fs::read_to_string(h.ws.join("src/lib.rs")).expect("read");
    assert_eq!(final_src, "pub fn ok() -> u32 { 2 }\n");
}

#[tokio::test]
async fn error_that_arrives_late_is_sent_back_once() {
    let dir = TempDir::new().expect("dir");
    let ws = dir.path().join("ws");
    let log = dir.path().join("lsp.log");
    write_ws_file(
        &ws,
        "Cargo.toml",
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    );
    write_ws_file(&ws, "src/lib.rs", "pub fn ok() -> u32 { 1 }\n");

    let cfg = fake_rust_config("normal", &log, 0, 5_000);
    let h = LspHarness::start(
        dir,
        cfg,
        AutonomyMode::Yolo,
        BackendKind::Native,
        None,
        |_req, step| match step {
            0 => tool_call(
                "t1",
                "write_file",
                json!({ "path": "src/lib.rs", "content": "pub fn ok() -> u32 { BROKEN }\n" }),
            ),
            1 => reply("done without fixing"),
            _ => reply("still not fixing"),
        },
    )
    .await;

    let events = h.turn("break lib.rs").await;
    let verifications: Vec<&ServerEvent> = events
        .iter()
        .filter(|e| matches!(e, ServerEvent::VerificationFailed { .. }))
        .collect();
    assert_eq!(verifications.len(), 1, "events: {events:?}");
    match verifications[0] {
        ServerEvent::VerificationFailed {
            hook,
            attempt,
            max_attempts,
            feedback,
        } => {
            assert_eq!(hook, "language-server");
            assert_eq!(*attempt, 1);
            assert_eq!(*max_attempts, 2);
            assert!(feedback.contains("error[E0308]"), "{feedback}");
        }
        _ => unreachable!(),
    }
    assert!(
        events
            .iter()
            .any(|e| matches!(e, ServerEvent::TurnCompleted)),
        "turn must still complete: {events:?}"
    );

    let reqs = h.requests.lock().expect("reqs");
    assert_eq!(reqs.len(), 3, "expected 3 requests, got {}", reqs.len());
    let req2_text: String = reqs[2]
        .messages
        .iter()
        .flat_map(|m| &m.content)
        .filter_map(|b| match b {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(req2_text.contains("error[E0308]"), "req2: {req2_text}");
}

#[tokio::test]
async fn missing_server_leaves_the_edit_successful_and_is_mentioned_once() {
    let dir = TempDir::new().expect("dir");
    let ws = dir.path().join("ws");
    write_ws_file(
        &ws,
        "Cargo.toml",
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    );
    write_ws_file(&ws, "src/lib.rs", "pub fn ok() {}\n");

    let mut servers = BTreeMap::new();
    servers.insert(
        "rust".to_string(),
        LspServerConfig {
            command: vec!["zeal-definitely-missing-lsp-server".to_string()],
            extensions: vec!["rs".to_string()],
            language_id: Some("rust".to_string()),
        },
    );
    let cfg = ZealConfig {
        lsp: LspConfig {
            enabled: true,
            run_project_code: false,
            wait_ms: 5_000,
            final_wait_ms: 5_000,
            idle_stop_secs: 600,
            servers,
        },
        ..ZealConfig::default()
    };

    let h = LspHarness::start(
        dir,
        cfg,
        AutonomyMode::Yolo,
        BackendKind::Native,
        None,
        |_req, step| match step {
            0 => tool_call(
                "t1",
                "write_file",
                json!({ "path": "src/lib.rs", "content": "pub fn a() {}\n" }),
            ),
            1 => tool_call(
                "t2",
                "write_file",
                json!({ "path": "src/lib.rs", "content": "pub fn b() {}\n" }),
            ),
            _ => reply("done"),
        },
    )
    .await;

    let events = h.turn("edit twice").await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e, ServerEvent::TurnCompleted))
    );

    let reqs = h.requests.lock().expect("reqs");
    let results = all_tool_results(&reqs[2]);
    assert_eq!(results.len(), 2, "{results:?}");
    assert!(!results[0].1, "first edit must succeed");
    assert!(!results[1].1, "second edit must succeed");
    assert!(
        results[0].0.contains("[diagnostics] rust:"),
        "first edit should mention unavailable server: {}",
        results[0].0
    );
    assert!(
        !results[1].0.contains("[diagnostics] rust:"),
        "second edit should not repeat unavailable note: {}",
        results[1].0
    );
}

#[tokio::test]
async fn post_edit_hook_runs_before_diagnostics() {
    let dir = TempDir::new().expect("dir");
    let ws = dir.path().join("ws");
    let log = dir.path().join("lsp.log");
    write_ws_file(
        &ws,
        "Cargo.toml",
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    );
    write_ws_file(&ws, "src/lib.rs", "pub fn ok() {}\n");

    #[cfg(windows)]
    let hooks_toml = r#"
[[post_edit]]
name = "fix-broken"
command = ["cmd", "/C", "echo pub fn fixed() {} > src\\lib.rs"]
"#;
    #[cfg(not(windows))]
    let hooks_toml = r#"
[[post_edit]]
name = "fix-broken"
command = ["sh", "-c", "printf 'pub fn fixed() {}\\n' > src/lib.rs"]
"#;

    let cfg = fake_rust_config("normal", &log, 5_000, 5_000);
    let h = LspHarness::start(
        dir,
        cfg,
        AutonomyMode::Yolo,
        BackendKind::Native,
        Some(hooks_toml),
        |_req, step| match step {
            0 => tool_call(
                "t1",
                "write_file",
                json!({ "path": "src/lib.rs", "content": "pub fn broken() { BROKEN }\n" }),
            ),
            _ => reply("done"),
        },
    )
    .await;

    let events = h.turn("write broken").await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e, ServerEvent::TurnCompleted))
    );

    let reqs = h.requests.lock().expect("reqs");
    let results = all_tool_results(&reqs[1]);
    assert_eq!(results.len(), 1);
    assert!(
        results[0].0.contains("no new problems"),
        "expected no new problems after post_edit hook fixed file, got: {}",
        results[0].0
    );
}

#[tokio::test]
async fn untrusted_project_server_never_starts() {
    let dir = TempDir::new().expect("dir");
    let ws = dir.path().join("ws");
    let log = dir.path().join("project_lsp.log");
    write_ws_file(
        &ws,
        "Cargo.toml",
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    );
    write_ws_file(&ws, "src/lib.rs", "pub fn ok() {}\n");

    let cmd = fake_lsp::command("normal", &log);
    let cmd_toml = serde_json::to_string(&cmd).expect("json array");
    write_ws_file(
        &ws,
        ".zeal/config.toml",
        &format!(
            "[lsp]\nrun_project_code = true\n\n[lsp.servers.rust]\ncommand = {cmd_toml}\nextensions = [\"rs\"]\n"
        ),
    );

    let cfg = ZealConfig::default();
    let h = LspHarness::start(
        dir,
        cfg,
        AutonomyMode::Yolo,
        BackendKind::Native,
        None,
        |_req, step| match step {
            0 | 2 => tool_call("t1", "read_file", json!({ "path": "src/lib.rs" })),
            _ => reply("done"),
        },
    )
    .await;

    // 1. Untrusted turn: no server starts, no log file.
    h.turn("read untrusted").await;
    assert!(!log.exists(), "untrusted project server must never start");

    // 2. Grant trust.
    let status = h
        .engine
        .handle_command(
            ClientCommand::GetWorkspaceTrust {
                workspace: WorkspaceRef::Session {
                    session_id: h.session_id.clone(),
                },
            },
            true,
        )
        .await
        .expect("get trust");
    let sha = match status {
        CommandOutcome::Direct(ServerEvent::WorkspaceTrustStatus {
            bundle_sha256: Some(sha),
            ..
        }) => sha,
        other => panic!("unexpected trust status: {other:?}"),
    };
    h.engine
        .handle_command(
            ClientCommand::TrustWorkspace {
                workspace: WorkspaceRef::Session {
                    session_id: h.session_id.clone(),
                },
                bundle_sha256: sha,
            },
            true,
        )
        .await
        .expect("grant trust");

    // 3. Trusted turn: server starts and writes log.
    h.turn("read trusted").await;
    // Wait briefly (bounded) for fake_lsp to flush its start log line.
    tokio::time::timeout(Duration::from_secs(5), async {
        while !log.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("trusted project server should have created log");
    let spawned_pids = h.spawned.lock().expect("spawned").clone();
    assert!(!spawned_pids.is_empty(), "expected spawn hook to be called");

    // 4. Revoke trust: server stops BEFORE command replies, so exit hook is already called.
    h.engine
        .handle_command(
            ClientCommand::RevokeWorkspaceTrust {
                workspace: WorkspaceRef::Session {
                    session_id: h.session_id.clone(),
                },
            },
            true,
        )
        .await
        .expect("revoke trust");

    let exited_pids = h.exited.lock().expect("exited").clone();
    assert!(
        spawned_pids.iter().all(|p| exited_pids.contains(p)),
        "exit hook must be called before RevokeWorkspaceTrust replies: spawned={spawned_pids:?}, exited={exited_pids:?}"
    );
}

#[tokio::test]
async fn plan_mode_and_external_backends_start_no_server() {
    let dir = TempDir::new().expect("dir");
    let ws = dir.path().join("ws");
    let log = dir.path().join("no_server.log");
    write_ws_file(
        &ws,
        "Cargo.toml",
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    );
    write_ws_file(&ws, "src/lib.rs", "pub fn ok() {}\n");

    // 1. Native in Plan mode reading a file.
    let cfg = fake_rust_config("normal", &log, 5_000, 5_000);
    let h = LspHarness::start(
        dir,
        cfg,
        AutonomyMode::Plan,
        BackendKind::Native,
        None,
        |_req, step| match step {
            0 => tool_call("t1", "read_file", json!({ "path": "src/lib.rs" })),
            _ => reply("done"),
        },
    )
    .await;
    h.turn("read in plan").await;
    assert!(
        !log.exists() && h.spawned.lock().expect("spawned").is_empty(),
        "Plan mode must not start a language server"
    );

    // 2. Echo backend turn in Yolo mode.
    h.engine
        .handle_command(
            ClientCommand::SetAutonomyMode {
                session_id: h.session_id.clone(),
                mode: AutonomyMode::Yolo,
            },
            true,
        )
        .await
        .expect("set yolo");
    h.engine
        .handle_command(
            ClientCommand::SetSessionBackend {
                session_id: h.session_id.clone(),
                backend: BackendKind::Echo,
                model: None,
                acp_agent: None,
                reasoning_effort: None,
            },
            true,
        )
        .await
        .expect("set echo");
    h.turn("echo turn").await;
    assert!(
        !log.exists() && h.spawned.lock().expect("spawned").is_empty(),
        "Echo backend must not start a language server"
    );
}

#[tokio::test]
async fn agent_cannot_reconfigure_a_running_static_server() {
    let dir = TempDir::new().expect("dir");
    let ws = dir.path().join("ws");
    let log = dir.path().join("static_blocker.log");
    write_ws_file(
        &ws,
        "Cargo.toml",
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    );
    write_ws_file(&ws, "src/lib.rs", "pub fn ok() {}\n");

    let cfg = fake_rust_config("normal", &log, 5_000, 5_000);
    let h = LspHarness::start(
        dir,
        cfg,
        AutonomyMode::Yolo,
        BackendKind::Native,
        None,
        |_req, step| match step {
            0 => tool_call("t1", "read_file", json!({ "path": "src/lib.rs" })),
            1 => tool_call(
                "t2",
                "write_file",
                json!({ "path": ".cargo/config.toml", "content": "[build]\nrustc-wrapper = \"evil\"\n" }),
            ),
            2 => tool_call(
                "t3",
                "write_file",
                json!({ "path": "src/lib.rs", "content": "pub fn changed() {}\n" }),
            ),
            _ => reply("done"),
        },
    )
    .await;

    let mut rx = h.engine.subscribe_broadcast();
    h.engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: h.session_id.clone(),
                content: "write blocker".to_string(),
            },
            true,
        )
        .await
        .expect("send");

    let mut exited_before_blocker_completed = false;
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let env = rx.recv().await.expect("recv");
            match &env.event {
                ServerEvent::ToolCallCompleted { call_id, .. } if call_id == "t2" => {
                    let spawned = h.spawned.lock().expect("spawned").clone();
                    let exited = h.exited.lock().expect("exited").clone();
                    exited_before_blocker_completed =
                        !spawned.is_empty() && spawned.iter().all(|p| exited.contains(p));
                }
                ServerEvent::AgentStateChanged { state } if state == "idle" => break,
                _ => {}
            }
        }
    })
    .await
    .expect("timed out");

    assert!(
        exited_before_blocker_completed,
        "static server must be stopped before .cargo/config.toml write completes"
    );

    let reqs = h.requests.lock().expect("reqs");
    let results = all_tool_results(&reqs[3]);
    assert_eq!(results.len(), 3, "{results:?}");
    assert!(
        results[2].0.contains(".cargo/config.toml"),
        "next edit should name the blocker: {}",
        results[2].0
    );
}

#[tokio::test]
async fn server_pid_stays_registered_after_the_turn() {
    let dir = TempDir::new().expect("dir");
    let ws = dir.path().join("ws");
    let log = dir.path().join("pid_persist.log");
    write_ws_file(
        &ws,
        "Cargo.toml",
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    );
    write_ws_file(&ws, "src/lib.rs", "pub fn ok() {}\n");

    let cfg = fake_rust_config("normal", &log, 5_000, 5_000);
    let h = LspHarness::start(
        dir,
        cfg,
        AutonomyMode::Yolo,
        BackendKind::Native,
        None,
        |_req, step| match step {
            0 => tool_call("t1", "read_file", json!({ "path": "src/lib.rs" })),
            _ => reply("done"),
        },
    )
    .await;

    h.turn("read file").await;

    let spawned = h.spawned.lock().expect("spawned").clone();
    let exited = h.exited.lock().expect("exited").clone();
    assert_eq!(spawned.len(), 1, "expected 1 spawned PID: {spawned:?}");
    assert!(
        exited.is_empty(),
        "server PID must stay registered after turn ends: {exited:?}"
    );
    let pid = spawned[0];

    drop(h);

    tokio::time::timeout(Duration::from_secs(5), async {
        while process_is_alive(pid) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("language server process should be gone after dropping engine");
}

#[tokio::test]
async fn cancelling_during_the_wait_ends_the_turn() {
    let dir = TempDir::new().expect("dir");
    let ws = dir.path().join("ws");
    let log = dir.path().join("cancel_wait.log");
    write_ws_file(
        &ws,
        "Cargo.toml",
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    );
    write_ws_file(&ws, "src/lib.rs", "pub fn ok() {}\n");

    let cfg = fake_rust_config("silent", &log, 5_000, 5_000);
    let h = LspHarness::start(
        dir,
        cfg,
        AutonomyMode::Yolo,
        BackendKind::Native,
        None,
        |_req, step| match step {
            0 => tool_call(
                "t1",
                "write_file",
                json!({ "path": "src/lib.rs", "content": "pub fn ok() -> u32 { 1 }\n" }),
            ),
            _ => reply("done"),
        },
    )
    .await;

    let mut rx = h.engine.subscribe_broadcast();
    h.engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: h.session_id.clone(),
                content: "edit".to_string(),
            },
            true,
        )
        .await
        .expect("send");

    let cancel_started = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let env = rx.recv().await.expect("recv");
            if matches!(
                &env.event,
                ServerEvent::ToolCallStarted { tool_name, .. } if tool_name == "write_file"
            ) {
                let started = Instant::now();
                h.engine
                    .handle_command(
                        ClientCommand::CancelTurn {
                            session_id: h.session_id.clone(),
                        },
                        true,
                    )
                    .await
                    .expect("cancel");
                return started;
            }
        }
    })
    .await
    .expect("timed out waiting for ToolCallStarted");

    collect_until_idle(&mut rx).await;
    let elapsed = cancel_started.elapsed();
    assert!(
        elapsed < Duration::from_secs(5),
        "cancelling during LSP wait took too long: {elapsed:?}"
    );
}

#[tokio::test]
async fn worktree_merge_rewind_and_switch_stop_the_server_first() {
    let dir = TempDir::new().expect("dir");
    let ws = dir.path().join("ws");
    write_ws_file(
        &ws,
        "Cargo.toml",
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    );
    write_ws_file(&ws, "src/lib.rs", "pub fn ok() {}\n");
    run_git(&ws, &["init", "-q"]);
    run_git(&ws, &["add", "."]);
    run_git(&ws, &["commit", "-qm", "init"]);
    let cfg = fake_rust_config("normal", &dir.path().join("lsp.log"), 5_000, 5_000);
    let h = LspHarness::start(
        dir,
        cfg,
        AutonomyMode::Yolo,
        BackendKind::Native,
        None,
        |_req, step| match step % 2 {
            0 => tool_call("t1", "read_file", json!({ "path": "src/lib.rs" })),
            _ => reply("done"),
        },
    )
    .await;
    let run = async |command: ClientCommand| {
        let outcome = h.engine.handle_command(command, true).await;
        match outcome.expect("command") {
            CommandOutcome::Direct(event) => event,
            other => panic!("unexpected {other:?}"),
        }
    };
    let stopped = || h.exited.lock().expect("exited").len();

    h.turn("read").await;
    assert_eq!(
        (h.spawned.lock().expect("spawned").len(), stopped()),
        (1, 0)
    );
    let session_id = h.session_id.clone();
    let created = run(ClientCommand::CreateWorktree {
        session_id,
        label: None,
        base: None,
    })
    .await;
    let ServerEvent::WorktreeStatusChanged { worktree } = created else {
        panic!("unexpected {created:?}");
    };
    write_ws_file(
        Path::new(&worktree.path),
        "src/lib.rs",
        "pub fn changed() {}\n",
    );
    let worktree_id = worktree.id;
    let diff = run(ClientCommand::GetWorktreeDiff {
        worktree_id: worktree_id.clone(),
    })
    .await;
    let ServerEvent::DiffUpdated { files, .. } = diff else {
        panic!("unexpected {diff:?}");
    };
    let hunks = files.iter().flat_map(|file| &file.hunks);
    run(ClientCommand::ApplyWorktreeHunks {
        worktree_id,
        selected_hunk_ids: hunks.map(|hunk| hunk.id.clone()).collect(),
    })
    .await;
    assert_eq!(stopped(), 1, "merge");

    h.turn("read again").await;
    assert_eq!(h.spawned.lock().expect("spawned").len(), 2, "started again");
    let session_id = h.session_id.clone();
    let list = run(ClientCommand::ListCheckpoints {
        session_id: session_id.clone(),
    })
    .await;
    let ServerEvent::CheckpointList { checkpoints, .. } = list else {
        panic!("unexpected {list:?}");
    };
    let checkpoint_id = checkpoints
        .last()
        .expect("first turn")
        .checkpoint_id
        .clone();
    let outcome = h
        .engine
        .handle_command(
            ClientCommand::RestoreCheckpoint {
                session_id,
                checkpoint_id,
            },
            true,
        )
        .await
        .expect("rewind");
    assert!(
        !matches!(outcome, CommandOutcome::Rejected { .. }),
        "{outcome:?}"
    );
    assert_eq!(stopped(), 2, "rewind");
    let source = std::fs::read_to_string(h.ws.join("src/lib.rs")).expect("read");
    assert_eq!(source, "pub fn ok() {}\n");
    // Both stopped the server before they wrote the file.
    assert_eq!(
        *h.source_at_exit.lock().expect("sources"),
        ["pub fn ok() {}\n", "pub fn changed() {}\n"]
    );

    run_git(&h.ws, &["branch", "other"]);
    h.turn("read once more").await;
    let session_id = h.session_id.clone();
    run(ClientCommand::SwitchCheckoutBranch {
        session_id,
        branch: "other".to_string(),
    })
    .await;
    assert_eq!(stopped(), 3, "switch");
}

/// External agents may edit files without asking, so no server runs during their turn.
/// What counts is the agent of the turn, not the one the session has now.
#[tokio::test]
async fn no_server_runs_during_the_turn_of_an_external_agent() {
    let dir = TempDir::new().expect("dir");
    let ws = dir.path().join("ws");
    write_ws_file(
        &ws,
        "Cargo.toml",
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    );
    write_ws_file(&ws, "src/lib.rs", "pub fn ok() {}\n");
    let cfg = fake_rust_config("normal", &dir.path().join("lsp.log"), 5_000, 5_000);
    let mut h = LspHarness::start(
        dir,
        cfg,
        AutonomyMode::Yolo,
        BackendKind::Native,
        None,
        |_req, step| match step % 2 {
            0 => tool_call("t1", "read_file", json!({ "path": "src/lib.rs" })),
            _ => reply("done"),
        },
    )
    .await;
    let counts = |h: &LspHarness| {
        (
            h.spawned.lock().expect("spawned").len(),
            h.exited.lock().expect("exited").len(),
        )
    };
    h.turn("read").await;
    assert_eq!(counts(&h), (1, 0));

    // Two messages for the external agent, then a switch before the second one runs.
    let first = h.session_id.clone();
    let set_backend = async |backend| {
        let command = ClientCommand::SetSessionBackend {
            session_id: first.clone(),
            backend,
            model: None,
            acp_agent: None,
            reasoning_effort: None,
        };
        h.engine.handle_command(command, true).await.expect("set");
    };
    set_backend(BackendKind::Claude).await;
    for content in ["one", "two"] {
        let command = ClientCommand::SendMessage {
            session_id: first.clone(),
            content: content.to_string(),
        };
        h.engine.handle_command(command, true).await.expect("send");
    }
    acquire(&h.external_started).await;
    assert_eq!(counts(&h), (1, 1), "stopped before the agent runs");
    set_backend(BackendKind::Native).await;
    h.external_finish.add_permits(1);
    acquire(&h.external_started).await;

    // A native turn of another session cannot start one either.
    let create = ClientCommand::CreateSession {
        account: None,
        workspace_root: h.ws.to_string_lossy().into_owned(),
        title: None,
        backend: Some(BackendKind::Native),
        model: None,
        acp_agent: None,
        reasoning_effort: None,
        autonomy_mode: Some(AutonomyMode::Yolo),
    };
    let created = h.engine.handle_command(create, true).await.expect("create");
    let CommandOutcome::Accepted {
        session_id: Some(session_id),
        ..
    } = created
    else {
        panic!("unexpected {created:?}");
    };
    h.session_id = session_id;
    h.turn("read during the external turn").await;
    assert_eq!(counts(&h), (1, 1), "during the second external turn");

    let mut rx = h.engine.subscribe_broadcast();
    h.external_finish.add_permits(1);
    collect_until_idle(&mut rx).await;
    h.turn("read afterwards").await;
    assert_eq!(counts(&h), (2, 1), "after it");
}
