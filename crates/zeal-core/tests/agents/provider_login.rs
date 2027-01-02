use crate::fake_login::{
    self, FAKE_CLAUDE_AUTH_URL, FAKE_CODEX_AUTH_URL, FAKE_CODEX_DEVICE_URL, FAKE_CODEX_USER_CODE,
    FAKE_EMAIL, claude_program, codex_program,
};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;
use zeal_agents::login::CliProgram;
use zeal_agents::{
    AgentBackend, AgentError, BackendEvent, BackendTurnRequest, ChildPidCallback,
    PermissionCallback,
};
use zeal_core::engine::CallerId;
use zeal_core::{BackendRegistry, CommandOutcome, CoreEngine, EventStore, ZealConfig};
use zeal_llm::{InMemorySecretStore, SecretStore as _, SecretString};
use zeal_protocol::{
    AutonomyMode, BackendKind, CliAuthMethod, CliInstallState, CliSignIn, ClientCommand,
    EventEnvelope, LlmProviderKind, ModelCatalog, ProviderHealthEntry, ProviderHealthStatus,
    ProviderLoginAction, ProviderLoginFailure, ProviderLoginMethod, ProviderLoginPhase,
    ServerEvent, TaskIsolation,
};

struct FailingBackend {
    kind: BackendKind,
    mode: FailMode,
}

#[derive(Clone, Copy)]
enum FailMode {
    Auth,
    RateLimit,
}

impl AgentBackend for FailingBackend {
    fn kind(&self) -> BackendKind {
        self.kind
    }

    fn run_turn<'a>(
        &'a self,
        _req: BackendTurnRequest,
        event_tx: mpsc::Sender<BackendEvent>,
        _on_permission: PermissionCallback,
        _on_spawn: Option<ChildPidCallback>,
        _cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>> {
        let mode = self.mode;
        Box::pin(async move {
            match mode {
                FailMode::Auth => Err(AgentError::Protocol("HTTP 401 unauthorized".to_string())),
                FailMode::RateLimit => {
                    let _ = event_tx
                        .send(BackendEvent::RateLimitHit {
                            reset_at_unix: Some(1_900_000_000),
                            message: "HTTP 429 rate limit".to_string(),
                        })
                        .await;
                    Err(AgentError::Protocol("HTTP 429 rate limit".to_string()))
                }
            }
        })
    }
}

/// Records the effort of each turn.
struct EffortBackend(mpsc::UnboundedSender<Option<String>>);

impl AgentBackend for EffortBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Claude
    }

    fn run_turn<'a>(
        &'a self,
        req: BackendTurnRequest,
        _event_tx: mpsc::Sender<BackendEvent>,
        _on_permission: PermissionCallback,
        _on_spawn: Option<ChildPidCallback>,
        _cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>> {
        let _ = self.0.send(req.effort);
        Box::pin(async { Ok(()) })
    }
}

/// Only ends a hung test. A busy machine needs many seconds to start a fake CLI.
const HANG_GUARD: Duration = Duration::from_secs(90);

/// A dead loopback port, so no test lists models from a real provider.
const DEAD_LLM: &str = "[llm]\nopenai_base_url = \"http://127.0.0.1:1\"\n";

fn build_test_engine(
    dir: &TempDir,
    claude: CliProgram,
    codex: CliProgram,
    registry: BackendRegistry,
) -> CoreEngine {
    let secrets = Arc::new(InMemorySecretStore::default());
    secrets
        .set_api_key(
            LlmProviderKind::OpenAi,
            &SecretString::new("fake-key".to_string()),
        )
        .unwrap();
    engine_with(dir, claude, codex, registry, DEAD_LLM, secrets)
}

fn engine_with(
    dir: &TempDir,
    claude: CliProgram,
    codex: CliProgram,
    registry: BackendRegistry,
    llm_toml: &str,
    secrets: Arc<InMemorySecretStore>,
) -> CoreEngine {
    let db = dir.path().join("events.db");
    let config_dir = dir.path().join("config");
    let state_dir = dir.path().join("state");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::create_dir_all(&state_dir).unwrap();
    let store = EventStore::open(&db).expect("open store");
    std::fs::write(config_dir.join("config.toml"), llm_toml).unwrap();
    let config = ZealConfig::parse(&config_dir.join("config.toml"), llm_toml).unwrap();
    CoreEngine::with_shared_store(
        Arc::new(store),
        config,
        state_dir,
        registry,
        BackendKind::Codex,
    )
    .with_extensions(config_dir.clone(), secrets)
    .with_cli_sign_in_programs(claude, codex, config_dir)
}

async fn recv_until<F>(rx: &mut broadcast::Receiver<EventEnvelope>, mut pred: F) -> EventEnvelope
where
    F: FnMut(&EventEnvelope) -> bool,
{
    tokio::time::timeout(HANG_GUARD, async {
        loop {
            match rx.recv().await {
                Ok(env) => {
                    if pred(&env) {
                        return env;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => panic!("broadcast closed"),
            }
        }
    })
    .await
    .expect("timed out waiting for event")
}

/// Captures all `tracing` events emitted in this test binary for leak assertions.
#[derive(Clone, Default)]
struct LogCapture(Arc<Mutex<String>>);

impl LogCapture {
    fn global() -> &'static Self {
        static CAPTURE: OnceLock<LogCapture> = OnceLock::new();
        CAPTURE.get_or_init(|| {
            let capture = LogCapture::default();
            let _ = tracing::subscriber::set_global_default(capture.clone());
            capture
        })
    }

    fn snapshot(&self) -> String {
        self.0.lock().unwrap().clone()
    }
}

struct FieldFmt<'a>(&'a mut String);

impl tracing::field::Visit for FieldFmt<'_> {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        use std::fmt::Write as _;
        let _ = write!(self.0, " {}={value:?}", field.name());
    }
}

impl tracing::Subscriber for LogCapture {
    fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        let mut line = String::new();
        event.record(&mut FieldFmt(&mut line));
        line.push('\n');
        self.0.lock().unwrap().push_str(&line);
    }
    fn enter(&self, _span: &tracing::span::Id) {}
    fn exit(&self, _span: &tracing::span::Id) {}
}

#[tokio::test]
async fn login_success_phases_health_settings_and_no_secret_leaks() {
    let logs = LogCapture::global();
    let dir = TempDir::new().unwrap();
    let log = dir.path().join("fake.jsonl");
    let codex_state = dir.path().join("codex.state");
    let claude_state = dir.path().join("claude.state");
    std::fs::write(&codex_state, "signed_out").unwrap();
    std::fs::write(&claude_state, "signed_out").unwrap();

    let engine = build_test_engine(
        &dir,
        claude_program(
            "claude_ok",
            &log,
            &[("state", claude_state.display().to_string())],
        ),
        codex_program(
            "codex_device_ok",
            &log,
            &[("state", codex_state.display().to_string())],
        ),
        BackendRegistry::new(),
    );

    let mut rx = engine.subscribe_broadcast();
    let caller = engine.register_caller();

    // 1) Codex device-code login succeeds, emits phases + health + settings.
    let outcome = engine
        .handle_command_from_caller(
            ClientCommand::StartProviderLogin {
                backend: BackendKind::Codex,
                method: ProviderLoginMethod::DeviceCode,
                session_id: None,
                account: None,
            },
            true,
            caller.id(),
        )
        .await
        .expect("start codex login");
    let CommandOutcome::Direct(ServerEvent::ProviderLoginUpdated { status }) = outcome else {
        panic!("expected ProviderLoginUpdated, got {outcome:?}");
    };
    assert_eq!(status.phase, ProviderLoginPhase::Starting);

    let mut observed_broadcasts = Vec::new();
    let mut codex_phases = Vec::new();
    let mut saw_codex_health = false;
    let mut saw_settings_reloaded = false;
    tokio::time::timeout(HANG_GUARD, async {
        while !(codex_phases.contains(&ProviderLoginPhase::Succeeded)
            && saw_codex_health
            && saw_settings_reloaded)
        {
            let env = rx.recv().await.expect("recv");
            observed_broadcasts.push(serde_json::to_string(&env).unwrap());
            match &env.event {
                ServerEvent::ProviderLoginUpdated { status }
                    if status.backend == BackendKind::Codex =>
                {
                    codex_phases.push(status.phase);
                }
                ServerEvent::ProviderHealthUpdated { providers }
                    if providers.iter().any(|p| {
                        p.backend == BackendKind::Codex
                            && p.sign_in
                                == Some(CliSignIn::SignedIn {
                                    method: CliAuthMethod::Subscription,
                                })
                    }) =>
                {
                    saw_codex_health = true;
                }
                ServerEvent::SettingsReloaded { .. } => {
                    saw_settings_reloaded = true;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("codex login should succeed");

    assert!(codex_phases.contains(&ProviderLoginPhase::WaitingForDeviceCode));
    assert_eq!(codex_phases.last(), Some(&ProviderLoginPhase::Succeeded));

    // 2) Claude browser login succeeds with Starting -> Waiting -> Checking -> Succeeded.
    let outcome = engine
        .handle_command_from_caller(
            ClientCommand::StartProviderLogin {
                backend: BackendKind::Claude,
                method: ProviderLoginMethod::Browser,
                session_id: None,
                account: None,
            },
            true,
            caller.id(),
        )
        .await
        .expect("start claude login");
    assert!(matches!(
        outcome,
        CommandOutcome::Direct(ServerEvent::ProviderLoginUpdated { .. })
    ));

    let mut claude_phases = Vec::new();
    let mut saw_claude_health = false;
    tokio::time::timeout(HANG_GUARD, async {
        while !(claude_phases.contains(&ProviderLoginPhase::Succeeded) && saw_claude_health) {
            let env = rx.recv().await.expect("recv");
            observed_broadcasts.push(serde_json::to_string(&env).unwrap());
            match &env.event {
                ServerEvent::ProviderLoginUpdated { status }
                    if status.backend == BackendKind::Claude =>
                {
                    claude_phases.push(status.phase);
                }
                ServerEvent::ProviderHealthUpdated { providers }
                    if providers.iter().any(|p| {
                        p.backend == BackendKind::Claude
                            && p.sign_in
                                == Some(CliSignIn::SignedIn {
                                    method: CliAuthMethod::Subscription,
                                })
                    }) =>
                {
                    saw_claude_health = true;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("claude login should succeed");

    assert!(
        claude_phases.contains(&ProviderLoginPhase::WaitingForBrowser {
            prompt_ready: false
        })
    );
    assert!(claude_phases.contains(&ProviderLoginPhase::Checking));
    assert_eq!(claude_phases.last(), Some(&ProviderLoginPhase::Succeeded));

    let outcome = engine
        .handle_command_from_caller(
            ClientCommand::SignOutProvider {
                backend: BackendKind::Codex,
                session_id: None,
                account: None,
            },
            true,
            caller.id(),
        )
        .await
        .expect("start codex sign-out");
    let CommandOutcome::Direct(ServerEvent::ProviderLoginUpdated { status }) = outcome else {
        panic!("expected ProviderLoginUpdated, got {outcome:?}");
    };
    assert_eq!(status.terminal_command, "codex logout");

    // 3) Verify no URL, device code, or fake email leaked into any broadcast or SQLite DB.
    let all_broadcasts = observed_broadcasts.join("\n");
    for secret in [
        FAKE_CODEX_AUTH_URL,
        FAKE_CODEX_DEVICE_URL,
        FAKE_CODEX_USER_CODE,
        FAKE_CLAUDE_AUTH_URL,
        FAKE_EMAIL,
    ] {
        assert!(
            !all_broadcasts.contains(secret),
            "secret `{secret}` leaked into broadcast!"
        );
    }

    let db_bytes = std::fs::read(dir.path().join("events.db")).unwrap();
    let db_lossy = String::from_utf8_lossy(&db_bytes);
    for secret in [
        FAKE_CODEX_AUTH_URL,
        FAKE_CODEX_DEVICE_URL,
        FAKE_CODEX_USER_CODE,
        FAKE_CLAUDE_AUTH_URL,
        FAKE_EMAIL,
    ] {
        assert!(
            !db_lossy.contains(secret),
            "secret `{secret}` leaked into SQLite database!"
        );
    }

    let captured_logs = logs.snapshot();
    assert!(
        captured_logs.contains("provider sign-in flow finished"),
        "expected tracing log for sign-in flow, got:\n{captured_logs}"
    );
    for secret in [
        FAKE_CODEX_AUTH_URL,
        FAKE_CODEX_DEVICE_URL,
        FAKE_CODEX_USER_CODE,
        FAKE_CLAUDE_AUTH_URL,
        FAKE_EMAIL,
        "auth.example.test",
        "claude.example.test",
    ] {
        assert!(
            !captured_logs.contains(secret),
            "secret `{secret}` leaked into tracing logs!"
        );
    }

    engine.shutdown().await;
}

#[tokio::test]
async fn login_prompt_owner_only_dedup_cancel_and_disconnect() {
    let dir = TempDir::new().unwrap();
    let log = dir.path().join("fake.jsonl");
    let gate = dir.path().join("gate.txt");
    let ready = dir.path().join("ready.txt");

    let engine = build_test_engine(
        &dir,
        claude_program("claude_ok", &log, &[]),
        codex_program(
            "codex_wait_cancel",
            &log,
            &[
                ("gate", gate.display().to_string()),
                ("ready", ready.display().to_string()),
            ],
        ),
        BackendRegistry::new(),
    );

    let mut rx = engine.subscribe_broadcast();
    let owner = engine.register_caller();
    let other = engine.register_caller();

    let CommandOutcome::Direct(ServerEvent::ProviderLoginUpdated { status: first }) = engine
        .handle_command_from_caller(
            ClientCommand::StartProviderLogin {
                backend: BackendKind::Codex,
                method: ProviderLoginMethod::Browser,
                session_id: None,
                account: None,
            },
            true,
            owner.id(),
        )
        .await
        .unwrap()
    else {
        panic!("expected ProviderLoginUpdated");
    };

    // Wait until prompt is ready.
    recv_until(&mut rx, |env| {
        matches!(
            &env.event,
            ServerEvent::ProviderLoginUpdated { status }
                if status.login_id == first.login_id
                    && status.phase == ProviderLoginPhase::WaitingForBrowser { prompt_ready: true }
        )
    })
    .await;

    // Second start returns the exact same login_id without starting another process.
    let CommandOutcome::Direct(ServerEvent::ProviderLoginUpdated { status: second }) = engine
        .handle_command_from_caller(
            ClientCommand::StartProviderLogin {
                backend: BackendKind::Codex,
                method: ProviderLoginMethod::Browser,
                session_id: None,
                account: None,
            },
            true,
            other.id(),
        )
        .await
        .unwrap()
    else {
        panic!("expected ProviderLoginUpdated");
    };
    assert_eq!(second.login_id, first.login_id);

    // Another caller asking for the prompt is rejected.
    let other_prompt = engine
        .handle_command_from_caller(
            ClientCommand::GetProviderLoginPrompt {
                login_id: first.login_id.clone(),
            },
            true,
            other.id(),
        )
        .await
        .unwrap();
    assert!(matches!(other_prompt, CommandOutcome::Rejected { .. }));

    // Owner gets the prompt.
    let owner_prompt = engine
        .handle_command_from_caller(
            ClientCommand::GetProviderLoginPrompt {
                login_id: first.login_id.clone(),
            },
            true,
            owner.id(),
        )
        .await
        .unwrap();
    match owner_prompt {
        CommandOutcome::Direct(ServerEvent::ProviderLoginPrompt { url, .. }) => {
            assert_eq!(url.expose(), FAKE_CODEX_AUTH_URL);
        }
        other => panic!("expected ProviderLoginPrompt, got {other:?}"),
    }

    // Cancel while waiting succeeds, emits Cancelled, and allows a second start.
    let cancel_res = engine
        .handle_command_from_caller(
            ClientCommand::CancelProviderLogin {
                login_id: first.login_id.clone(),
            },
            true,
            other.id(),
        )
        .await
        .unwrap();
    assert!(matches!(
        cancel_res,
        CommandOutcome::Direct(ServerEvent::ProviderLoginUpdated {
            status: zeal_protocol::ProviderLoginStatus {
                phase: ProviderLoginPhase::Cancelled,
                ..
            }
        })
    ));

    // Second login starts fresh; dropping its owner disconnects and cancels it.
    let owner2 = engine.register_caller();
    let CommandOutcome::Direct(ServerEvent::ProviderLoginUpdated { status: third }) = engine
        .handle_command_from_caller(
            ClientCommand::StartProviderLogin {
                backend: BackendKind::Codex,
                method: ProviderLoginMethod::Browser,
                session_id: None,
                account: None,
            },
            true,
            owner2.id(),
        )
        .await
        .unwrap()
    else {
        panic!("expected ProviderLoginUpdated");
    };
    // The cancelled login is still ending, and must not come back.
    assert_ne!(third.login_id, first.login_id);

    // Late requests about it report its end instead of a rejection.
    for command in [
        ClientCommand::GetProviderLoginPrompt {
            login_id: first.login_id.clone(),
        },
        ClientCommand::CancelProviderLogin {
            login_id: first.login_id.clone(),
        },
    ] {
        let outcome = engine
            .handle_command_from_caller(command, true, owner.id())
            .await
            .unwrap();
        assert!(
            matches!(
                &outcome,
                CommandOutcome::Direct(ServerEvent::ProviderLoginUpdated { status })
                    if status.login_id == first.login_id
                        && status.phase == ProviderLoginPhase::Cancelled
            ),
            "{outcome:?}"
        );
    }

    recv_until(&mut rx, |env| {
        matches!(
            &env.event,
            ServerEvent::ProviderLoginUpdated { status }
                if status.login_id == third.login_id
                    && status.phase == ProviderLoginPhase::WaitingForBrowser { prompt_ready: true }
        )
    })
    .await;

    drop(owner2);

    recv_until(&mut rx, |env| {
        matches!(
            &env.event,
            ServerEvent::ProviderLoginUpdated { status }
                if status.login_id == third.login_id
                    && status.phase == ProviderLoginPhase::Cancelled
        )
    })
    .await;

    engine.shutdown().await;
}

#[tokio::test]
async fn failed_login_redacts_output_and_untrusted_program_is_refused() {
    let dir = TempDir::new().unwrap();
    let log = dir.path().join("fake.jsonl");
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();

    // 1) Failed Codex login reports CliFailed with no CLI error text in event.
    let engine = build_test_engine(
        &dir,
        claude_program("claude_fail", &log, &[]),
        codex_program("codex_fail", &log, &[]),
        BackendRegistry::new(),
    );
    let mut rx = engine.subscribe_broadcast();
    let _ = engine
        .handle_command(
            ClientCommand::StartProviderLogin {
                backend: BackendKind::Codex,
                method: ProviderLoginMethod::Browser,
                session_id: None,
                account: None,
            },
            true,
        )
        .await
        .unwrap();

    let failed = recv_until(&mut rx, |env| {
        matches!(
            &env.event,
            ServerEvent::ProviderLoginUpdated { status }
                if matches!(
                    status.phase,
                    ProviderLoginPhase::Failed {
                        reason: ProviderLoginFailure::CliFailed
                    }
                )
        )
    })
    .await;
    let serialized = serde_json::to_string(&failed).unwrap();
    assert!(!serialized.contains("secret cli error text"));
    engine.shutdown().await;

    // 2) Relative program path and program inside workspace are never started.
    // A runnable copy, so that the log would show it if it ever started.
    let in_ws = ws.join("fake_codex.exe");
    std::fs::copy(std::env::current_exe().unwrap(), &in_ws).unwrap();
    let repo_log = dir.path().join("repo.jsonl");
    let engine2 = build_test_engine(
        &dir,
        CliProgram {
            binary: PathBuf::from("relative/claude"),
            extra_args: Vec::new(),
        },
        CliProgram {
            binary: in_ws,
            ..codex_program("codex_browser_ok", &repo_log, &[])
        },
        BackendRegistry::new(),
    );
    let mut rx2 = engine2.subscribe_broadcast();
    let CommandOutcome::Accepted {
        session_id: Some(sid),
    } = engine2
        .handle_command(
            ClientCommand::CreateSession {
                account: None,
                workspace_root: ws.display().to_string(),
                title: None,
                backend: Some(BackendKind::Codex),
                model: None,
                autonomy_mode: None,
                acp_agent: None,
                reasoning_effort: None,
            },
            true,
        )
        .await
        .unwrap()
    else {
        panic!("expected session created");
    };

    for backend in [BackendKind::Claude, BackendKind::Codex] {
        let _ = engine2
            .handle_command(
                ClientCommand::StartProviderLogin {
                    backend,
                    method: ProviderLoginMethod::Browser,
                    session_id: Some(sid.clone()),
                    account: None,
                },
                true,
            )
            .await
            .unwrap();
        recv_until(&mut rx2, |env| {
            matches!(
                &env.event,
                ServerEvent::ProviderLoginUpdated { status }
                    if status.backend == backend
                        && matches!(
                            status.phase,
                            ProviderLoginPhase::Failed {
                                reason: ProviderLoginFailure::CliFailed
                            }
                        )
            )
        })
        .await;
    }
    // Without a session, the known workspaces are still excluded.
    let _ = engine2
        .handle_command(
            ClientCommand::StartProviderLogin {
                backend: BackendKind::Codex,
                method: ProviderLoginMethod::Browser,
                session_id: None,
                account: None,
            },
            true,
        )
        .await
        .unwrap();
    recv_until(&mut rx2, |env| {
        matches!(
            &env.event,
            ServerEvent::ProviderLoginUpdated { status }
                if matches!(status.phase, ProviderLoginPhase::Failed { .. })
        )
    })
    .await;
    assert!(!repo_log.exists(), "the repository's program was started");
    engine2.shutdown().await;
}

#[tokio::test]
async fn auth_failure_sets_expired_survives_probe_cleared_by_login_and_rate_limit_keeps_sign_in() {
    let dir = TempDir::new().unwrap();
    let log = dir.path().join("fake.jsonl");
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();

    let mut registry = BackendRegistry::new();
    registry.register(Arc::new(FailingBackend {
        kind: BackendKind::Codex,
        mode: FailMode::Auth,
    }));
    registry.register(Arc::new(FailingBackend {
        kind: BackendKind::Claude,
        mode: FailMode::RateLimit,
    }));

    let engine = build_test_engine(
        &dir,
        claude_program("claude_ok", &log, &[]),
        codex_program("codex_browser_ok", &log, &[]),
        registry,
    );
    let mut rx = engine.subscribe_broadcast();

    // Create a Codex session and trigger an Auth turn failure -> Expired.
    let CommandOutcome::Accepted {
        session_id: Some(codex_sid),
    } = engine
        .handle_command(
            ClientCommand::CreateSession {
                account: None,
                workspace_root: ws.display().to_string(),
                title: None,
                backend: Some(BackendKind::Codex),
                model: None,
                autonomy_mode: None,
                acp_agent: None,
                reasoning_effort: None,
            },
            true,
        )
        .await
        .unwrap()
    else {
        panic!("expected session");
    };

    let _ = engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: codex_sid,
                content: "hello".to_string(),
            },
            true,
        )
        .await
        .unwrap();

    recv_until(&mut rx, |env| {
        matches!(
            &env.event,
            ServerEvent::ProviderHealthUpdated { providers }
                if providers.iter().any(|p| p.backend == BackendKind::Codex
                    && p.sign_in == Some(CliSignIn::Expired))
        )
    })
    .await;

    // A CheckProviderHealth probe reports SignedIn from fake codex, but must NOT clear Expired.
    let _ = engine
        .handle_command(ClientCommand::CheckProviderHealth, true)
        .await
        .unwrap();

    // Wait for Claude's probe (which runs alongside Codex's) to finish and populate SignedIn.
    recv_until(&mut rx, |env| {
        matches!(
            &env.event,
            ServerEvent::ProviderHealthUpdated { providers }
                if providers.iter().any(|p| p.backend == BackendKind::Claude
                    && p.sign_in
                        == Some(CliSignIn::SignedIn {
                            method: CliAuthMethod::Subscription
                        }))
        )
    })
    .await;

    let CommandOutcome::Direct(ServerEvent::ProviderHealthUpdated { providers }) = engine
        .handle_command(ClientCommand::CheckProviderHealth, false)
        .await
        .unwrap()
    else {
        panic!("expected health");
    };
    let codex_entry = providers
        .iter()
        .find(|p| p.backend == BackendKind::Codex)
        .unwrap();
    assert_eq!(codex_entry.sign_in, Some(CliSignIn::Expired));

    // A successful Codex login clears Expired.
    let _ = engine
        .handle_command(
            ClientCommand::StartProviderLogin {
                backend: BackendKind::Codex,
                method: ProviderLoginMethod::Browser,
                session_id: None,
                account: None,
            },
            true,
        )
        .await
        .unwrap();
    recv_until(&mut rx, |env| {
        matches!(
            &env.event,
            ServerEvent::ProviderHealthUpdated { providers }
                if providers.iter().any(|p| p.backend == BackendKind::Codex
                    && p.sign_in
                        == Some(CliSignIn::SignedIn {
                            method: CliAuthMethod::Subscription
                        }))
        )
    })
    .await;

    // A rate limit on Claude preserves its cached `sign_in`.
    let CommandOutcome::Accepted {
        session_id: Some(claude_sid),
    } = engine
        .handle_command(
            ClientCommand::CreateSession {
                account: None,
                workspace_root: ws.display().to_string(),
                title: None,
                backend: Some(BackendKind::Claude),
                model: None,
                autonomy_mode: None,
                acp_agent: None,
                reasoning_effort: None,
            },
            true,
        )
        .await
        .unwrap()
    else {
        panic!("expected claude session");
    };
    let _ = engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: claude_sid.clone(),
                content: "trigger rate limit".to_string(),
            },
            true,
        )
        .await
        .unwrap();

    let rl_health = recv_until(&mut rx, |env| {
        matches!(
            &env.event,
            ServerEvent::ProviderHealthUpdated { providers }
                if providers.iter().any(|p| p.backend == BackendKind::Claude
                    && matches!(p.status, zeal_protocol::ProviderHealthStatus::RateLimited { .. }))
        )
    })
    .await;
    let ServerEvent::ProviderHealthUpdated { providers } = rl_health.event else {
        unreachable!();
    };
    let claude = providers
        .iter()
        .find(|p| p.backend == BackendKind::Claude)
        .unwrap();
    assert_eq!(
        claude.sign_in,
        Some(CliSignIn::SignedIn {
            method: CliAuthMethod::Subscription
        })
    );
    // Clients replace their list with it, so it is complete.
    assert!(providers.iter().any(|p| p.acp_agent.is_some()));

    // It is not stored, and a row an older version stored is not replayed.
    let db = dir.path().join("events.db");
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute(
            "INSERT INTO events (session_id, seq, event_type, payload_json, created_at)
             VALUES (?1, 100000, 'provider_health_updated', ?2, 0)",
            [
                &claude_sid,
                &serde_json::to_string(&ServerEvent::ProviderHealthUpdated {
                    providers: Vec::new(),
                })
                .unwrap(),
            ],
        )
        .unwrap();
    let replayed = EventStore::open(&db)
        .unwrap()
        .events_since(&claude_sid, 0)
        .unwrap();
    assert!(!replayed.is_empty());
    assert!(
        !replayed
            .iter()
            .any(|e| matches!(e.event, ServerEvent::ProviderHealthUpdated { .. }))
    );

    engine.shutdown().await;
}

#[tokio::test]
async fn health_check_reports_when_each_cli_check_ends() {
    let dir = TempDir::new().unwrap();
    let log = dir.path().join("fake.jsonl");
    let engine = build_test_engine(
        &dir,
        claude_program(
            "claude_signed_out",
            &log,
            &[("version", "fail".to_string())],
        ),
        codex_program("codex_unknown", &log, &[]),
        BackendRegistry::new(),
    );
    let mut rx = engine.subscribe_broadcast();
    let cli = |providers: &[ProviderHealthEntry], backend| {
        providers
            .iter()
            .find(|p| p.backend == backend)
            .cloned()
            .expect("CLI entry")
    };

    for round in 0..2 {
        // The last round's probe may still be listing models, and a running probe is not
        // started again. So ask until one reply shows both checks running.
        tokio::time::timeout(HANG_GUARD, async {
            loop {
                let CommandOutcome::Direct(ServerEvent::ProviderHealthUpdated { providers }) =
                    engine
                        .handle_command(ClientCommand::CheckProviderHealth, true)
                        .await
                        .unwrap()
                else {
                    panic!("expected health");
                };
                if cli(&providers, BackendKind::Claude).sign_in_checking
                    && cli(&providers, BackendKind::Codex).sign_in_checking
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("both CLI checks start");

        // Only the first check changes a sign-in state: one reload per CLI.
        let mut reloads = 0;
        let mut done = None;
        while done.is_none() || (round == 0 && reloads < 2) {
            let env = recv_until(&mut rx, |env| {
                matches!(
                    env.event,
                    ServerEvent::ProviderHealthUpdated { .. }
                        | ServerEvent::SettingsReloaded { .. }
                )
            })
            .await;
            match env.event {
                ServerEvent::ProviderHealthUpdated { providers }
                    if providers.iter().all(|p| !p.sign_in_checking) =>
                {
                    done = Some(providers);
                }
                ServerEvent::SettingsReloaded { .. } => reloads += 1,
                _ => {}
            }
        }
        let providers = done.unwrap();
        // A check that changed nothing still reports the stored API keys.
        let openai = providers
            .iter()
            .find(|p| p.llm_provider == Some(LlmProviderKind::OpenAi))
            .expect("OpenAI entry");
        assert_eq!(openai.status, ProviderHealthStatus::Ready);
        let claude = cli(&providers, BackendKind::Claude);
        assert_eq!(claude.sign_in, Some(CliSignIn::SignedOut));
        assert_eq!(claude.cli_version, None);
        let codex = cli(&providers, BackendKind::Codex);
        assert_eq!(codex.sign_in, Some(CliSignIn::Unknown));
        assert_eq!(codex.cli_version.as_deref(), Some("0.180.0"));
        if round == 1 {
            engine.shutdown().await;
            while let Ok(env) = rx.try_recv() {
                assert!(!matches!(env.event, ServerEvent::SettingsReloaded { .. }));
            }
            assert_eq!(reloads, 0);
        }
    }
}

#[tokio::test]
async fn codex_model_discovery_account_switch_and_settings_invalidation() {
    let dir = TempDir::new().unwrap();
    let log = dir.path().join("fake.jsonl");
    let codex_state = dir.path().join("codex.state");
    let models_file = dir.path().join("models.json");
    std::fs::write(&codex_state, "signed_in").unwrap();
    std::fs::write(
        &models_file,
        serde_json::json!({
            "account": { "type": "chatgpt", "email": FAKE_EMAIL },
            "result": {
                "data": [{
                    "id": "preset-a",
                    "model": "gpt-account-a",
                    "displayName": "GPT Account A",
                    "hidden": false,
                    "isDefault": true,
                    "supportedReasoningEfforts": [{ "reasoningEffort": "high", "description": "High" }],
                    "defaultReasoningEffort": "high",
                    "inputModalities": ["text"]
                }],
                "nextCursor": null
            }
        })
        .to_string(),
    )
    .unwrap();

    let engine = build_test_engine(
        &dir,
        claude_program("claude_signed_out", &log, &[]),
        codex_program(
            "codex_ok",
            &log,
            &[
                ("state", codex_state.display().to_string()),
                ("models", models_file.display().to_string()),
            ],
        ),
        BackendRegistry::new(),
    );

    let mut rx = engine.subscribe_broadcast();
    let caller = engine.register_caller();
    let mut broadcasts = Vec::new();

    // 1) CheckProviderHealth -> Live catalog for account A.
    let _ = engine
        .handle_command_from_caller(ClientCommand::CheckProviderHealth, true, caller.id())
        .await
        .expect("check health");

    let live_a = recv_until(&mut rx, |env| {
        broadcasts.push(serde_json::to_string(env).unwrap());
        matches!(
            &env.event,
            ServerEvent::ProviderModelsUpdated { providers }
                if providers.iter().any(|p| {
                    p.backend == BackendKind::Codex
                        && matches!(&p.catalog, ModelCatalog::Live { models } if models.iter().any(|m| m.id == "gpt-account-a"))
                })
        )
    })
    .await;
    assert!(live_a.event.is_privileged());

    // 2) Switch fake CLI to account B and log in -> first cleared (no Codex entry),
    // then Live for B with none of A's models.
    std::fs::write(
        &models_file,
        serde_json::json!({
            "account": { "type": "chatgpt", "email": "other@example.test" },
            "result": {
                "data": [{
                    "id": "preset-b",
                    "model": "gpt-account-b",
                    "displayName": "GPT Account B",
                    "hidden": false,
                    "isDefault": true,
                    "supportedReasoningEfforts": [{ "reasoningEffort": "low", "description": "Low" }],
                    "defaultReasoningEffort": "low",
                    "inputModalities": ["text"]
                }],
                "nextCursor": null
            }
        })
        .to_string(),
    )
    .unwrap();

    let _ = engine
        .handle_command_from_caller(
            ClientCommand::StartProviderLogin {
                backend: BackendKind::Codex,
                method: ProviderLoginMethod::Browser,
                session_id: None,
                account: None,
            },
            true,
            caller.id(),
        )
        .await
        .expect("start codex login");

    // Must observe an event without Codex models before account B's live list arrives.
    recv_until(&mut rx, |env| {
        broadcasts.push(serde_json::to_string(env).unwrap());
        matches!(
            &env.event,
            ServerEvent::ProviderModelsUpdated { providers }
                if !providers.iter().any(|p| p.backend == BackendKind::Codex)
        )
    })
    .await;

    let live_b = recv_until(&mut rx, |env| {
        broadcasts.push(serde_json::to_string(env).unwrap());
        matches!(
            &env.event,
            ServerEvent::ProviderModelsUpdated { providers }
                if providers.iter().any(|p| {
                    p.backend == BackendKind::Codex
                        && matches!(&p.catalog, ModelCatalog::Live { models } if models.iter().any(|m| m.id == "gpt-account-b"))
                })
        )
    })
    .await;
    let ServerEvent::ProviderModelsUpdated { providers } = live_b.event else {
        unreachable!();
    };
    let codex_b = providers
        .iter()
        .find(|p| p.backend == BackendKind::Codex)
        .expect("codex entry");
    let ModelCatalog::Live { models } = &codex_b.catalog else {
        panic!("expected Live catalog, got {:?}", codex_b.catalog);
    };
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].id, "gpt-account-b");

    // 3) Changing [codex] extra_args clears the list and triggers a fresh probe.
    let CommandOutcome::Direct(ServerEvent::SettingsSnapshot { sha256, .. }) = engine
        .handle_command_from_caller(ClientCommand::GetSettings, true, caller.id())
        .await
        .expect("get settings")
    else {
        panic!("expected SettingsSnapshot");
    };
    let updated_toml = format!("{DEAD_LLM}[codex]\nextra_args = [\"-c\", \"model=alt\"]\n");
    let _ = engine
        .handle_command_from_caller(
            ClientCommand::UpdateSettings {
                raw_toml: updated_toml.into(),
                expected_sha256: Some(sha256),
            },
            true,
            caller.id(),
        )
        .await
        .expect("update settings");

    recv_until(&mut rx, |env| {
        broadcasts.push(serde_json::to_string(env).unwrap());
        matches!(
            &env.event,
            ServerEvent::ProviderModelsUpdated { providers }
                if !providers.iter().any(|p| p.backend == BackendKind::Codex)
        )
    })
    .await;

    recv_until(&mut rx, |env| {
        broadcasts.push(serde_json::to_string(env).unwrap());
        matches!(
            &env.event,
            ServerEvent::ProviderModelsUpdated { providers }
                if providers.iter().any(|p| {
                    p.backend == BackendKind::Codex
                        && matches!(&p.catalog, ModelCatalog::Live { models } if models.iter().any(|m| m.id == "gpt-account-b"))
                })
        )
    })
    .await;

    let all_broadcasts = broadcasts.join("\n");
    assert!(
        !all_broadcasts.contains(FAKE_EMAIL),
        "FAKE_EMAIL leaked into broadcast!"
    );
    assert!(
        !all_broadcasts.contains("other@example.test"),
        "account B email leaked into broadcast!"
    );

    engine.shutdown().await;
}

#[tokio::test]
async fn claude_model_discovery_follows_the_account() {
    let dir = TempDir::new().unwrap();
    let log = dir.path().join("fake.jsonl");
    let claude_state = dir.path().join("claude.state");
    let models_file = dir.path().join("models.json");
    std::fs::write(&claude_state, "signed_in").unwrap();
    std::fs::write(
        &models_file,
        serde_json::json!({
            "email": FAKE_EMAIL,
            "models": [
                {
                    "value": "default",
                    "displayName": "Default (A)",
                    "description": "Account A default",
                    "supportedEffortLevels": ["low", "high"]
                },
                {
                    "value": "claude-account-a",
                    "displayName": "Claude Account A",
                    "description": "Only on A",
                    "supportedEffortLevels": ["high"]
                }
            ]
        })
        .to_string(),
    )
    .unwrap();

    let (effort_tx, mut efforts) = mpsc::unbounded_channel();
    let mut registry = BackendRegistry::new();
    registry.register(Arc::new(EffortBackend(effort_tx)));
    let engine = build_test_engine(
        &dir,
        claude_program(
            "claude_ok",
            &log,
            &[
                ("state", claude_state.display().to_string()),
                ("models", models_file.display().to_string()),
            ],
        ),
        codex_program("codex_signed_out", &log, &[]),
        registry,
    );

    let mut rx = engine.subscribe_broadcast();
    let caller = engine.register_caller();
    let mut broadcasts = Vec::new();

    // 1) CheckProviderHealth -> Live catalog for account A.
    let _ = engine
        .handle_command_from_caller(ClientCommand::CheckProviderHealth, true, caller.id())
        .await
        .expect("check health");

    let live_a = recv_until(&mut rx, |env| {
        broadcasts.push(serde_json::to_string(env).unwrap());
        matches!(
            &env.event,
            ServerEvent::ProviderModelsUpdated { providers }
                if providers.iter().any(|p| {
                    p.backend == BackendKind::Claude
                        && matches!(&p.catalog, ModelCatalog::Live { models } if models.iter().any(|m| m.id == "claude-account-a"))
                })
        )
    })
    .await;
    assert!(live_a.event.is_privileged());

    // 2) Switch fake CLI to account B and sign in -> first cleared, then Live for B without A's models.
    std::fs::write(
        &models_file,
        serde_json::json!({
            "email": "other@example.test",
            "models": [
                {
                    "value": "claude-account-b",
                    "displayName": "Claude Account B",
                    "description": "Only on B",
                    "supportedEffortLevels": ["low"]
                }
            ]
        })
        .to_string(),
    )
    .unwrap();

    let _ = engine
        .handle_command_from_caller(
            ClientCommand::StartProviderLogin {
                backend: BackendKind::Claude,
                method: ProviderLoginMethod::Browser,
                session_id: None,
                account: None,
            },
            true,
            caller.id(),
        )
        .await
        .expect("start claude login");

    recv_until(&mut rx, |env| {
        broadcasts.push(serde_json::to_string(env).unwrap());
        matches!(
            &env.event,
            ServerEvent::ProviderModelsUpdated { providers }
                if !providers.iter().any(|p| p.backend == BackendKind::Claude)
        )
    })
    .await;

    let live_b = recv_until(&mut rx, |env| {
        broadcasts.push(serde_json::to_string(env).unwrap());
        matches!(
            &env.event,
            ServerEvent::ProviderModelsUpdated { providers }
                if providers.iter().any(|p| {
                    p.backend == BackendKind::Claude
                        && matches!(&p.catalog, ModelCatalog::Live { models } if models.iter().any(|m| m.id == "claude-account-b"))
                })
        )
    })
    .await;
    let ServerEvent::ProviderModelsUpdated { providers } = live_b.event else {
        unreachable!();
    };
    let claude_b = providers
        .iter()
        .find(|p| p.backend == BackendKind::Claude)
        .expect("claude entry");
    let ModelCatalog::Live { models } = &claude_b.catalog else {
        panic!("expected Live catalog, got {:?}", claude_b.catalog);
    };
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].id, "claude-account-b");

    // Account B lists only "low", so a chat set to "xhigh" runs at the CLI's default.
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let CommandOutcome::Accepted {
        session_id: Some(sid),
    } = engine
        .handle_command(
            ClientCommand::CreateSession {
                account: None,
                workspace_root: ws.display().to_string(),
                title: None,
                backend: Some(BackendKind::Claude),
                model: None,
                autonomy_mode: None,
                acp_agent: None,
                reasoning_effort: Some("xhigh".to_string()),
            },
            true,
        )
        .await
        .unwrap()
    else {
        panic!("expected session created");
    };
    engine
        .handle_command(
            ClientCommand::SendPrompt {
                session_id: sid.clone(),
                content: "hi".to_string(),
            },
            true,
        )
        .await
        .unwrap();
    let sent = tokio::time::timeout(HANG_GUARD, efforts.recv())
        .await
        .expect("turn started");
    assert_eq!(sent, Some(None));
    let stored = EventStore::open(&dir.path().join("events.db"))
        .expect("open store")
        .get_session(&sid)
        .expect("session");
    assert_eq!(stored.reasoning_effort.as_deref(), Some("xhigh"));

    // 3) Sign out -> clears the Claude entry.
    let _ = engine
        .handle_command_from_caller(
            ClientCommand::SignOutProvider {
                backend: BackendKind::Claude,
                session_id: None,
                account: None,
            },
            true,
            caller.id(),
        )
        .await
        .expect("sign out claude");

    recv_until(&mut rx, |env| {
        broadcasts.push(serde_json::to_string(env).unwrap());
        matches!(
            &env.event,
            ServerEvent::ProviderModelsUpdated { providers }
                if !providers.iter().any(|p| p.backend == BackendKind::Claude)
        )
    })
    .await;

    let all_broadcasts = broadcasts.join("\n");
    assert!(
        !all_broadcasts.contains(FAKE_EMAIL),
        "FAKE_EMAIL leaked into broadcast!"
    );
    assert!(
        !all_broadcasts.contains("other@example.test"),
        "account B email leaked into broadcast!"
    );

    engine.shutdown().await;
}

/// An OpenAI model list that names the bearer key of each request.
async fn fake_model_list() -> (String, mpsc::UnboundedReceiver<String>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("address"));
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut reader = BufReader::new(&mut stream);
            let mut headers = String::new();
            while !headers.ends_with("\r\n\r\n") {
                if reader.read_line(&mut headers).await.expect("read header") == 0 {
                    break;
                }
            }
            let key = headers
                .lines()
                .find_map(|line| line.strip_prefix("authorization: Bearer "))
                .unwrap_or_default()
                .to_string();
            let body = format!(r#"{{"data":[{{"id":"from-{}"}}]}}"#, &key["sk-".len()..]);
            let _ = tx.send(key);
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes()).await;
        }
    });
    (url, rx)
}

/// The IDs of the OpenAI API list, if `env` is a model event with that list and Codex's.
fn api_and_codex_models(env: &EventEnvelope) -> Option<Vec<String>> {
    let ServerEvent::ProviderModelsUpdated { providers } = &env.event else {
        return None;
    };
    providers.iter().find(|p| p.backend == BackendKind::Codex)?;
    let ids = providers
        .iter()
        .find(|p| p.llm_provider == Some(LlmProviderKind::OpenAi))
        .and_then(|p| match &p.catalog {
            ModelCatalog::Live { models } => Some(models.iter().map(|m| m.id.clone()).collect()),
            _ => None,
        });
    Some(ids.unwrap_or_default())
}

#[tokio::test]
async fn api_model_lists_follow_the_key_and_stay_apart_from_cli_accounts() {
    let dir = TempDir::new().unwrap();
    let log = dir.path().join("fake.jsonl");
    let codex_state = dir.path().join("codex.state");
    std::fs::write(&codex_state, "signed_in").unwrap();
    let (url, mut keys) = fake_model_list().await;
    let secrets = Arc::new(InMemorySecretStore::default());
    let key = |name: &str| SecretString::new(format!("sk-{name}"));
    secrets
        .set_api_key(LlmProviderKind::OpenAi, &key("key-a"))
        .unwrap();
    let engine = engine_with(
        &dir,
        claude_program("claude_signed_out", &log, &[]),
        codex_program(
            "codex_ok",
            &log,
            &[("state", codex_state.display().to_string())],
        ),
        BackendRegistry::new(),
        &format!("[llm]\nopenai_base_url = \"{url}\"\n"),
        Arc::clone(&secrets),
    );
    let caller = engine.register_caller();
    let mut broadcasts = Vec::new();
    let mut rx = engine.subscribe_broadcast();
    engine
        .handle_command_from_caller(ClientCommand::CheckProviderHealth, true, caller.id())
        .await
        .expect("check health");
    recv_until(&mut rx, |env| {
        broadcasts.push(serde_json::to_string(env).unwrap());
        api_and_codex_models(env).is_some_and(|ids| ids == ["openai/from-key-a"])
    })
    .await;
    assert_eq!(keys.recv().await.as_deref(), Some("sk-key-a"));

    // A client without privileges starts no request, even after the key changed.
    secrets
        .set_api_key(LlmProviderKind::OpenAi, &key("key-b"))
        .unwrap();
    let outcome = engine
        .handle_command_from_caller(ClientCommand::CheckProviderHealth, false, caller.id())
        .await
        .expect("check health");
    let CommandOutcome::Direct(ServerEvent::ProviderHealthUpdated { providers }) = outcome else {
        panic!("expected health, got {outcome:?}");
    };
    assert!(
        providers
            .iter()
            .all(|p| p.llm_provider.is_none() || !p.sign_in_checking)
    );
    assert!(keys.try_recv().is_err());

    let mut rx = engine.subscribe_broadcast();
    engine
        .handle_command_from_caller(
            ClientCommand::SetProviderApiKey {
                provider: LlmProviderKind::OpenAi,
                api_key: "sk-key-b".into(),
            },
            true,
            caller.id(),
        )
        .await
        .expect("set key");
    let mut lists = Vec::new();
    recv_until(&mut rx, |env| {
        broadcasts.push(serde_json::to_string(env).unwrap());
        lists.extend(api_and_codex_models(env));
        lists.last().is_some_and(|ids| !ids.is_empty())
    })
    .await;
    assert_eq!(lists, [vec![], vec!["openai/from-key-b".to_string()]]);
    assert!(!broadcasts.join("\n").contains("sk-key-"));

    engine.shutdown().await;
}

#[tokio::test]
async fn removing_a_key_during_its_model_check_still_ends_the_check() {
    let dir = TempDir::new().unwrap();
    let log = dir.path().join("fake.jsonl");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let engine = engine_with(
        &dir,
        claude_program("claude_signed_out", &log, &[]),
        codex_program("codex_ok", &log, &[]),
        BackendRegistry::new(),
        &format!("[llm]\nopenai_base_url = \"{url}\"\n"),
        Arc::new(InMemorySecretStore::default()),
    );
    let caller = engine.register_caller();
    let provider = LlmProviderKind::OpenAi;
    let set = ClientCommand::SetProviderApiKey {
        provider,
        api_key: "sk-key-a".into(),
    };
    engine
        .handle_command_from_caller(set, true, caller.id())
        .await
        .expect("set key");
    let (request, _) = listener.accept().await.expect("list request");
    let mut rx = engine.subscribe_broadcast();
    let delete = ClientCommand::DeleteProviderApiKey { provider };
    engine
        .handle_command_from_caller(delete, true, caller.id())
        .await
        .expect("delete key");
    drop(request);
    // No CLI is probed here, so only the ended request can send this.
    recv_until(&mut rx, |env| {
        matches!(&env.event, ServerEvent::ProviderHealthUpdated { providers }
            if providers.iter().all(|p| !p.sign_in_checking))
    })
    .await;
    engine.shutdown().await;
}

/// The command proposed for a missing Claude Code when the package manager is found.
const INSTALL_CLAUDE: &str = if cfg!(windows) {
    "winget install --id Anthropic.ClaudeCode --exact --source winget"
} else if cfg!(target_os = "macos") {
    "brew install --cask claude-code"
} else {
    "npm install -g @anthropic-ai/claude-code@latest"
};

/// Holds its turn until released.
struct GateBackend {
    started: mpsc::UnboundedSender<()>,
    release: Arc<tokio::sync::Notify>,
}

impl AgentBackend for GateBackend {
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
        let _ = self.started.send(());
        Box::pin(async {
            self.release.notified().await;
            Ok(())
        })
    }
}

/// An engine whose Claude Code is not installed yet, in a folder with spaces.
/// `installer` is the fake scenario that stands in for the package manager.
fn setup_engine(
    dir: &TempDir,
    installer: &str,
    gate: Option<&std::path::Path>,
    registry: BackendRegistry,
    registry_url: Option<String>,
) -> CoreEngine {
    let log = dir.path().join("fake.jsonl");
    let name = if cfg!(windows) {
        "claude.exe"
    } else {
        "claude"
    };
    let target = dir.path().join("cli folder with spaces").join(name);
    let mut claude = claude_program("claude_ok", &log, &[]);
    claude.binary = target.clone();
    let mut extra = vec![("target", target.display().to_string())];
    if let Some(gate) = gate {
        extra.push(("gate", gate.display().to_string()));
    }
    let installer = claude_program(installer, &log, &extra);
    build_test_engine(dir, claude, codex_program("codex_ok", &log, &[]), registry)
        .with_cli_setup_hooks(Some(installer), registry_url)
}

fn entry(env: &EventEnvelope, backend: BackendKind) -> Option<&ProviderHealthEntry> {
    let ServerEvent::ProviderHealthUpdated { providers } = &env.event else {
        return None;
    };
    providers
        .iter()
        .find(|p| p.backend == backend && p.llm_provider.is_none())
}

/// Waits for the check of Claude Code to propose the install.
async fn await_install_plan(engine: &CoreEngine, rx: &mut broadcast::Receiver<EventEnvelope>) {
    engine
        .handle_command(ClientCommand::CheckProviderHealth, true)
        .await
        .expect("check health");
    recv_until(rx, |env| {
        entry(env, BackendKind::Claude).is_some_and(|claude| {
            !claude.sign_in_checking
                && claude.setup.as_ref().is_some_and(|setup| {
                    setup.state == CliInstallState::Missing
                        && setup.command.as_deref() == Some(INSTALL_CLAUDE)
                })
        })
    })
    .await;
}

async fn start_install(engine: &CoreEngine, command: &str, caller: CallerId) -> CommandOutcome {
    engine
        .handle_command_from_caller(
            ClientCommand::StartProviderSetup {
                backend: BackendKind::Claude,
                command: command.to_string(),
            },
            true,
            caller,
        )
        .await
        .expect("setup command")
}

fn rejection(outcome: CommandOutcome) -> String {
    let CommandOutcome::Rejected { reason } = outcome else {
        panic!("expected a rejection, got {outcome:?}");
    };
    reason
}

async fn setup_end(
    rx: &mut broadcast::Receiver<EventEnvelope>,
    seen: &mut Vec<String>,
) -> ProviderLoginPhase {
    let env = recv_until(rx, |env| {
        seen.push(serde_json::to_string(env).unwrap());
        matches!(&env.event, ServerEvent::ProviderLoginUpdated { status }
            if status.action == ProviderLoginAction::Install
                && !matches!(status.phase, ProviderLoginPhase::Starting | ProviderLoginPhase::Checking))
    })
    .await;
    let ServerEvent::ProviderLoginUpdated { status } = env.event else {
        unreachable!();
    };
    status.phase
}

fn installer_runs(dir: &TempDir) -> usize {
    fake_login::read_log(&dir.path().join("fake.jsonl"))
        .iter()
        .filter(|line| line["event"] == "installer")
        .count()
}

#[tokio::test]
async fn an_install_is_found_without_a_restart_and_survives_its_window() {
    let dir = TempDir::new().unwrap();
    let gate = dir.path().join("gate");
    let engine = setup_engine(
        &dir,
        "installer_ok",
        Some(&gate),
        BackendRegistry::new(),
        None,
    );
    let mut rx = engine.subscribe_broadcast();
    await_install_plan(&engine, &mut rx).await;

    let caller = engine.register_caller();
    // Text that is not the proposed action starts nothing.
    let changed = rejection(start_install(&engine, "echo owned", caller.id()).await);
    assert!(changed.contains("changed"), "{changed}");
    assert_eq!(installer_runs(&dir), 0);

    let outcome = start_install(&engine, INSTALL_CLAUDE, caller.id()).await;
    assert!(
        matches!(&outcome, CommandOutcome::Direct(ServerEvent::ProviderLoginUpdated { status })
            if status.action == ProviderLoginAction::Install),
        "{outcome:?}"
    );
    // Closing the window neither stops it nor frees the slot for a sign-in.
    drop(caller);
    let other = engine.register_caller();
    let busy = rejection(
        engine
            .handle_command_from_caller(
                ClientCommand::StartProviderLogin {
                    backend: BackendKind::Claude,
                    method: ProviderLoginMethod::Browser,
                    session_id: None,
                    account: None,
                },
                true,
                other.id(),
            )
            .await
            .unwrap(),
    );
    assert!(busy.contains("installed or updated"), "{busy}");
    assert_eq!(engine.activity().await.tasks, 1);

    std::fs::write(&gate, "go").unwrap();
    let phase = setup_end(&mut rx, &mut Vec::new()).await;
    assert_eq!(phase, ProviderLoginPhase::Succeeded);
    recv_until(&mut rx, |env| {
        entry(env, BackendKind::Claude).is_some_and(|claude| {
            claude.cli_version.as_deref() == Some("2.1.358")
                && claude.setup.as_ref().is_some_and(|setup| {
                    // Zeal does not know who owns this copy, so it proposes nothing.
                    setup.state == CliInstallState::Unknown && !setup.runnable
                })
        })
    })
    .await;
    assert_eq!(installer_runs(&dir), 1);
    engine.shutdown().await;
}

#[tokio::test]
async fn a_failed_or_empty_install_keeps_the_command_and_none_of_its_output() {
    for (scenario, expected) in [
        (
            "installer_fail",
            ProviderLoginPhase::Failed {
                reason: ProviderLoginFailure::CliFailed,
            },
        ),
        ("installer_no_cli", ProviderLoginPhase::Unconfirmed),
    ] {
        let dir = TempDir::new().unwrap();
        let engine = setup_engine(&dir, scenario, None, BackendRegistry::new(), None);
        let mut rx = engine.subscribe_broadcast();
        await_install_plan(&engine, &mut rx).await;
        let caller = engine.register_caller();
        let outcome = start_install(&engine, INSTALL_CLAUDE, caller.id()).await;
        assert!(matches!(outcome, CommandOutcome::Direct(_)), "{outcome:?}");
        let mut seen = Vec::new();
        assert_eq!(setup_end(&mut rx, &mut seen).await, expected, "{scenario}");
        recv_until(&mut rx, |env| {
            seen.push(serde_json::to_string(env).unwrap());
            entry(env, BackendKind::Claude).is_some_and(|claude| {
                claude.setup.as_ref().is_some_and(|setup| {
                    setup.state == CliInstallState::Missing
                        && setup.command.as_deref() == Some(INSTALL_CLAUDE)
                })
            })
        })
        .await;
        engine.shutdown().await;
        assert!(!seen.join("\n").contains("installer-secret-output"));
        for name in ["events.db", "events.db-wal"] {
            let bytes = std::fs::read(dir.path().join(name)).unwrap_or_default();
            assert!(!String::from_utf8_lossy(&bytes).contains("installer-secret-output"));
        }
    }
}

#[tokio::test]
async fn a_cli_is_never_replaced_during_a_turn() {
    let dir = TempDir::new().unwrap();
    let gate = dir.path().join("gate");
    let (started, mut turns) = mpsc::unbounded_channel();
    let release = Arc::new(tokio::sync::Notify::new());
    let mut registry = BackendRegistry::new();
    registry.register(Arc::new(GateBackend {
        started,
        release: Arc::clone(&release),
    }));
    let engine = setup_engine(&dir, "installer_no_cli", Some(&gate), registry, None);
    let mut rx = engine.subscribe_broadcast();
    await_install_plan(&engine, &mut rx).await;
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let CommandOutcome::Accepted {
        session_id: Some(sid),
    } = engine
        .handle_command(
            ClientCommand::CreateSession {
                account: None,
                workspace_root: ws.display().to_string(),
                title: None,
                backend: Some(BackendKind::Claude),
                model: None,
                autonomy_mode: None,
                acp_agent: None,
                reasoning_effort: None,
            },
            true,
        )
        .await
        .unwrap()
    else {
        panic!("expected session created");
    };
    let prompt = || ClientCommand::SendPrompt {
        session_id: sid.clone(),
        content: "hi".to_string(),
    };
    let caller = engine.register_caller();

    engine.handle_command(prompt(), true).await.unwrap();
    turns.recv().await.expect("turn started");
    let busy = rejection(start_install(&engine, INSTALL_CLAUDE, caller.id()).await);
    assert!(busy.contains("working in Zeal"), "{busy}");
    release.notify_one();
    recv_until(&mut rx, |env| env.event == ServerEvent::TurnCompleted).await;

    // A turn or queued task that starts during an install waits for it, and
    // Stop still works.
    start_install(&engine, INSTALL_CLAUDE, caller.id()).await;
    let task = ClientCommand::EnqueueTask {
        workspace_root: ws.display().to_string(),
        prompt: "later".to_string(),
        backend: Some(BackendKind::Claude),
        model: None,
        acp_agent: None,
        isolation: TaskIsolation::Local,
        autonomy_mode: AutonomyMode::AutoWorkspace,
        verification_gate: None,
    };
    engine.handle_command(task, true).await.unwrap();
    engine.handle_command(prompt(), true).await.unwrap();
    let early = tokio::time::timeout(Duration::from_millis(500), turns.recv()).await;
    assert!(early.is_err(), "the CLI ran during an install");
    engine
        .handle_command(
            ClientCommand::CancelTurn {
                session_id: sid.clone(),
            },
            true,
        )
        .await
        .unwrap();
    recv_until(&mut rx, |env| {
        matches!(env.event, ServerEvent::TurnInterrupted { .. })
    })
    .await;

    std::fs::write(&gate, "go").unwrap();
    turns.recv().await.expect("the task runs after the install");
    release.notify_one();
    engine.shutdown().await;
}

/// Serves the recorded dist-tags and counts the requests.
async fn fake_registry() -> (String, mpsc::UnboundedReceiver<String>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("address"));
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut reader = BufReader::new(&mut stream);
            let mut request = String::new();
            while !request.ends_with("\r\n\r\n") {
                if reader.read_line(&mut request).await.expect("read header") == 0 {
                    break;
                }
            }
            let path = request.split_whitespace().nth(1).unwrap_or_default();
            let body = if path.contains("claude-code") {
                include_str!("../../../zeal-agents/tests/fixtures/npm_dist_tags_claude.json")
            } else {
                include_str!("../../../zeal-agents/tests/fixtures/npm_dist_tags_codex.json")
            };
            let _ = tx.send(path.to_string());
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes()).await;
        }
    });
    (url, rx)
}

#[tokio::test]
async fn the_registry_is_asked_only_on_request_and_a_failed_check_keeps_the_answer() {
    let dir = TempDir::new().unwrap();
    let log = dir.path().join("fake.jsonl");
    let (url, mut requests) = fake_registry().await;
    let engine = build_test_engine(
        &dir,
        claude_program("claude_ok", &log, &[]),
        codex_program("codex_ok", &log, &[]),
        BackendRegistry::new(),
    )
    .with_cli_setup_hooks(None, Some(url));
    let mut rx = engine.subscribe_broadcast();
    let versioned = |env: &EventEnvelope, state, failed| {
        entry(env, BackendKind::Claude).is_some_and(|claude| {
            !claude.sign_in_checking
                && claude.cli_version.is_some()
                && claude.setup.as_ref().is_some_and(|setup| {
                    setup.state == state
                        && setup.check_failed == failed
                        && (state != CliInstallState::UpdateAvailable
                            || setup.latest_version.as_deref() == Some("2.1.360"))
                })
        })
    };
    engine
        .handle_command(ClientCommand::CheckProviderHealth, true)
        .await
        .expect("check health");
    recv_until(&mut rx, |env| {
        versioned(env, CliInstallState::Unknown, false)
    })
    .await;
    assert!(
        requests.try_recv().is_err(),
        "a health check asked the registry"
    );

    engine
        .handle_command(ClientCommand::CheckCliUpdates, true)
        .await
        .expect("check updates");
    recv_until(&mut rx, |env| {
        versioned(env, CliInstallState::UpdateAvailable, false)
    })
    .await;
    // Claude's answer can be broadcast before Codex has been asked.
    let mut asked = Vec::new();
    for _ in 0..2 {
        let path = tokio::time::timeout(HANG_GUARD, requests.recv()).await;
        asked.push(path.expect("request in time").expect("request"));
    }
    assert_eq!(
        asked,
        [
            "/-/package/@anthropic-ai/claude-code/dist-tags",
            "/-/package/@openai/codex/dist-tags"
        ]
    );

    let engine = engine.with_cli_setup_hooks(None, Some("http://127.0.0.1:1".to_string()));
    engine
        .handle_command(ClientCommand::CheckCliUpdates, true)
        .await
        .expect("check updates again");
    recv_until(&mut rx, |env| {
        versioned(env, CliInstallState::UpdateAvailable, true)
    })
    .await;
    engine.shutdown().await;
}

/// Temp folders can have a short name or a link in their path, which accounts refuse.
fn real_path(dir: &TempDir) -> std::path::PathBuf {
    zeal_core::permissions::canonicalize_with_ancestors(dir.path())
}

fn link_dir(target: &std::path::Path, link: &std::path::Path) {
    #[cfg(windows)]
    {
        let output = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .expect("mklink /J");
        assert!(output.status.success(), "mklink /J failed");
    }
    #[cfg(not(windows))]
    std::os::unix::fs::symlink(target, link).expect("symlink");
}

async fn create_session(engine: &CoreEngine, workspace: &std::path::Path) {
    engine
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
        .expect("create session");
}

#[tokio::test]
async fn two_isolated_accounts_report_independent_status_and_models() {
    let dir = TempDir::new().unwrap();
    let log = dir.path().join("log.jsonl");
    let default_state = dir.path().join("default_state.txt");
    let default_models = dir.path().join("default_models.json");
    let work_dir = real_path(&dir).join("codex-work");
    let missing_dir = real_path(&dir).join("codex-missing");
    std::fs::create_dir_all(&work_dir).unwrap();

    std::fs::write(&default_state, "signed_in").unwrap();
    std::fs::write(
        &default_models,
        serde_json::json!({
            "account": { "type": "chatgpt", "email": "default@example.test" },
            "result": {
                "data": [{ "id": "default-model", "displayName": "Default Model" }],
                "nextCursor": null
            }
        })
        .to_string(),
    )
    .unwrap();

    std::fs::write(work_dir.join("fake_state.txt"), "signed_in").unwrap();
    std::fs::write(
        work_dir.join("fake_models.json"),
        serde_json::json!({
            "account": { "type": "chatgpt", "email": "work@example.test" },
            "result": {
                "data": [{ "id": "work-model", "displayName": "Work Model" }],
                "nextCursor": null
            }
        })
        .to_string(),
    )
    .unwrap();

    let work_str = work_dir.to_string_lossy().into_owned();
    let missing_str = missing_dir.to_string_lossy().into_owned();
    let config_toml = format!(
        "{DEAD_LLM}\n[accounts.codex]\nWork = {}\nMissing = {}\n",
        toml::Value::String(work_str.clone()),
        toml::Value::String(missing_str.clone()),
    );

    let codex = codex_program(
        "codex_ok",
        &log,
        &[
            ("state", default_state.display().to_string()),
            ("models", default_models.display().to_string()),
        ],
    );
    let claude = claude_program("claude_signed_out", &dir.path().join("claude.jsonl"), &[]);
    let secrets = Arc::new(InMemorySecretStore::default());
    let engine = engine_with(
        &dir,
        claude,
        codex,
        BackendRegistry::default(),
        &config_toml,
        secrets,
    );
    let mut rx = engine.subscribe_broadcast();

    engine
        .handle_command(ClientCommand::CheckProviderHealth, true)
        .await
        .expect("check health");

    // Wait for Default, Work (SignedIn), Missing (SignedOut without CLI spawn),
    // and both model lists to arrive on the broadcast channel.
    let mut saw_health = false;
    let mut saw_models = false;
    recv_until(&mut rx, |env| {
        match &env.event {
            ServerEvent::ProviderHealthUpdated { providers } => {
                if providers.iter().any(|p| {
                    p.backend == BackendKind::Codex
                        && p.sign_in
                            == Some(CliSignIn::SignedIn {
                                method: CliAuthMethod::Subscription,
                            })
                        && !p.sign_in_checking
                        && p.named_accounts.iter().any(|a| {
                            a.name == "Work"
                                && a.dir == work_str
                                && a.sign_in
                                    == Some(CliSignIn::SignedIn {
                                        method: CliAuthMethod::Subscription,
                                    })
                                && !a.sign_in_checking
                        })
                        && p.named_accounts.iter().any(|a| {
                            a.name == "Missing"
                                && a.dir == missing_str
                                && a.sign_in == Some(CliSignIn::SignedOut)
                                && !a.sign_in_checking
                        })
                }) {
                    saw_health = true;
                }
            }
            ServerEvent::ProviderModelsUpdated { providers } => {
                let has_default = providers.iter().any(|p| {
                    p.backend == BackendKind::Codex
                        && p.account.is_none()
                        && matches!(&p.catalog, ModelCatalog::Live { models } if models.iter().any(|m| m.id == "default-model"))
                });
                let has_work = providers.iter().any(|p| {
                    p.backend == BackendKind::Codex
                        && p.account.as_deref() == Some(work_str.as_str())
                        && matches!(&p.catalog, ModelCatalog::Live { models } if models.iter().any(|m| m.id == "work-model"))
                });
                if has_default && has_work {
                    saw_models = true;
                }
            }
            _ => {}
        }
        saw_health && saw_models
    })
    .await;

    // Default probe had no CODEX_HOME; Work probe had CODEX_HOME = work_dir; Missing never spawned a CLI.
    let entries = fake_login::read_log(&log);
    assert!(
        entries
            .iter()
            .any(|e| e["event"] == "started" && e["codex_home"].is_null()),
        "default probe must not set CODEX_HOME: {entries:?}"
    );
    assert!(
        entries.iter().any(|e| {
            e["event"] == "started"
                && e["codex_home"].as_str() == Some(work_str.as_str())
                && e["cred_var_names"].as_array().is_some_and(Vec::is_empty)
        }),
        "Work probe must set CODEX_HOME and strip credential overrides: {entries:?}"
    );
    assert!(
        !entries
            .iter()
            .any(|e| e["codex_home"].as_str() == Some(missing_str.as_str())),
        "missing folder must not spawn a CLI during probe"
    );
    assert!(
        !missing_dir.exists(),
        "probe must not create missing folder"
    );

    // Signing out of Work leaves Default signed in with its models intact.
    let caller = engine.register_caller();
    let out = engine
        .handle_command_from_caller(
            ClientCommand::SignOutProvider {
                backend: BackendKind::Codex,
                session_id: None,
                account: Some(work_str.clone()),
            },
            true,
            caller.id(),
        )
        .await
        .expect("sign out work");
    assert!(matches!(
        out,
        CommandOutcome::Direct(ServerEvent::ProviderLoginUpdated { ref status })
            if status.account.as_deref() == Some(work_str.as_str())
    ));

    recv_until(&mut rx, |env| {
        let ServerEvent::ProviderHealthUpdated { providers } = &env.event else {
            return false;
        };
        providers.iter().any(|p| {
            p.backend == BackendKind::Codex
                && p.sign_in
                    == Some(CliSignIn::SignedIn {
                        method: CliAuthMethod::Subscription,
                    })
                && p.named_accounts
                    .iter()
                    .any(|a| a.name == "Work" && a.sign_in == Some(CliSignIn::SignedOut))
        })
    })
    .await;

    // Signing in to Missing creates the folder owner-only and signs it in.
    let login = engine
        .handle_command_from_caller(
            ClientCommand::StartProviderLogin {
                backend: BackendKind::Codex,
                method: ProviderLoginMethod::Browser,
                session_id: None,
                account: Some(missing_str.clone()),
            },
            true,
            caller.id(),
        )
        .await
        .expect("login missing");
    assert!(matches!(
        login,
        CommandOutcome::Direct(ServerEvent::ProviderLoginUpdated { ref status })
            if status.account.as_deref() == Some(missing_str.as_str())
                && status.terminal_command.contains("CODEX_HOME")
    ));
    recv_until(&mut rx, |env| {
        matches!(
            &env.event,
            ServerEvent::ProviderLoginUpdated { status }
                if status.account.as_deref() == Some(missing_str.as_str())
                    && status.phase == ProviderLoginPhase::Succeeded
        )
    })
    .await;
    assert!(missing_dir.is_dir(), "sign-in must create missing folder");

    engine.shutdown().await;
}

#[tokio::test]
async fn login_conflict_rejects_second_account_with_running_name() {
    let dir = TempDir::new().unwrap();
    let log = dir.path().join("log.jsonl");
    let work_dir = real_path(&dir).join("codex-work");
    std::fs::create_dir_all(&work_dir).unwrap();
    let shared_gate = dir.path().join("release_login");
    let ready = dir.path().join("login_ready");
    let work_str = work_dir.to_string_lossy().into_owned();
    let config_toml = format!(
        "{DEAD_LLM}\n[accounts.codex]\nWork = {}\n",
        toml::Value::String(work_str.clone()),
    );

    let codex = codex_program(
        "codex_ok",
        &log,
        &[
            ("gate", shared_gate.display().to_string()),
            ("ready", ready.display().to_string()),
        ],
    );
    let claude = claude_program("claude_signed_out", &dir.path().join("claude.jsonl"), &[]);
    let secrets = Arc::new(InMemorySecretStore::default());
    let engine = engine_with(
        &dir,
        claude,
        codex,
        BackendRegistry::default(),
        &config_toml,
        secrets,
    );
    let mut rx = engine.subscribe_broadcast();
    let caller = engine.register_caller();

    // Start login for Work (held at shared_gate).
    let started = engine
        .handle_command_from_caller(
            ClientCommand::StartProviderLogin {
                backend: BackendKind::Codex,
                method: ProviderLoginMethod::Browser,
                session_id: None,
                account: Some(work_str.clone()),
            },
            true,
            caller.id(),
        )
        .await
        .expect("start work login");
    assert!(matches!(
        started,
        CommandOutcome::Direct(ServerEvent::ProviderLoginUpdated { .. })
    ));

    // Wait until Work's login is waiting for browser.
    recv_until(&mut rx, |env| {
        matches!(
            &env.event,
            ServerEvent::ProviderLoginUpdated { status }
                if status.account.as_deref() == Some(work_str.as_str())
                    && matches!(status.phase, ProviderLoginPhase::WaitingForBrowser { .. })
        )
    })
    .await;

    // Attempting login for Default while Work runs is rejected with Work's name.
    let conflict = engine
        .handle_command_from_caller(
            ClientCommand::StartProviderLogin {
                backend: BackendKind::Codex,
                method: ProviderLoginMethod::Browser,
                session_id: None,
                account: None,
            },
            true,
            caller.id(),
        )
        .await
        .expect("conflict check");
    match conflict {
        CommandOutcome::Rejected { reason } => {
            assert!(
                reason.contains("Work"),
                "expected running account name in: {reason}"
            );
        }
        other => panic!("expected rejection, got {other:?}"),
    }

    // Work's login does not stop checks of the default account.
    engine
        .handle_command(ClientCommand::CheckProviderHealth, true)
        .await
        .expect("check health");
    recv_until(&mut rx, |env| {
        matches!(
            &env.event,
            ServerEvent::ProviderHealthUpdated { providers }
                if providers.iter().any(|p| {
                    p.backend == BackendKind::Codex && p.sign_in.is_some() && !p.sign_in_checking
                })
        )
    })
    .await;

    // Releasing the gate lets Work's login finish cleanly.
    std::fs::write(&shared_gate, "go").unwrap();
    recv_until(&mut rx, |env| {
        matches!(
            &env.event,
            ServerEvent::ProviderLoginUpdated { status }
                if status.account.as_deref() == Some(work_str.as_str())
                    && status.phase == ProviderLoginPhase::Succeeded
        )
    })
    .await;

    engine.shutdown().await;
}

#[tokio::test]
async fn stale_discovery_dropped_when_account_removed_and_readded() {
    let dir = TempDir::new().unwrap();
    let log = dir.path().join("log.jsonl");
    let work_dir = real_path(&dir).join("codex-work");
    std::fs::create_dir_all(&work_dir).unwrap();
    std::fs::write(work_dir.join("fake_state.txt"), "signed_in").unwrap();
    std::fs::write(
        work_dir.join("fake_models.json"),
        serde_json::json!({
            "account": { "type": "chatgpt", "email": "work@example.test" },
            "result": {
                "data": [{ "id": "stale-work-model", "displayName": "Stale Work Model" }],
                "nextCursor": null
            }
        })
        .to_string(),
    )
    .unwrap();
    let hold_file = work_dir.join("fake_models_hold");
    let ready_file = work_dir.join("fake_models_ready");
    std::fs::write(&hold_file, "hold").unwrap();

    let work_str = work_dir.to_string_lossy().into_owned();
    let with_work = format!(
        "{DEAD_LLM}\n[accounts.codex]\nWork = {}\n",
        toml::Value::String(work_str.clone()),
    );

    let codex = codex_program("codex_signed_out", &log, &[]);
    let claude = claude_program("claude_signed_out", &dir.path().join("claude.jsonl"), &[]);
    let secrets = Arc::new(InMemorySecretStore::default());
    let engine = engine_with(
        &dir,
        claude,
        codex,
        BackendRegistry::default(),
        &with_work,
        secrets,
    );
    let mut rx = engine.subscribe_broadcast();

    // Start probe; Work's model/list is held at hold_file with "stale-work-model" already read.
    engine
        .handle_command(ClientCommand::CheckProviderHealth, true)
        .await
        .expect("check health");

    let deadline = tokio::time::Instant::now() + HANG_GUARD;
    while !ready_file.exists() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for fake_models_ready"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Remove Work via UpdateSettings (bumps generation, drops cached state).
    let remove_out = engine
        .handle_command(
            ClientCommand::UpdateSettings {
                raw_toml: DEAD_LLM.to_string().into(),
                expected_sha256: None,
            },
            true,
        )
        .await
        .expect("remove work");
    assert!(matches!(remove_out, CommandOutcome::Accepted { .. }));

    // Update fake_models.json for the re-added account, remove hold_file so the old probe
    // finishes and the new probe runs without blocking.
    std::fs::write(
        work_dir.join("fake_models.json"),
        serde_json::json!({
            "account": { "type": "chatgpt", "email": "work@example.test" },
            "result": {
                "data": [{ "id": "fresh-work-model", "displayName": "Fresh Work Model" }],
                "nextCursor": null
            }
        })
        .to_string(),
    )
    .unwrap();
    let readd_out = engine
        .handle_command(
            ClientCommand::UpdateSettings {
                raw_toml: with_work.into(),
                expected_sha256: None,
            },
            true,
        )
        .await
        .expect("re-add work");
    assert!(matches!(readd_out, CommandOutcome::Accepted { .. }));

    // Release the old probe; verify "stale-work-model" never appears and "fresh-work-model" does.
    std::fs::remove_file(&hold_file).unwrap();
    recv_until(&mut rx, |env| {
        let ServerEvent::ProviderModelsUpdated { providers } = &env.event else {
            return false;
        };
        for p in providers {
            if let ModelCatalog::Live { models } | ModelCatalog::Stale { models } = &p.catalog {
                assert!(
                    !models.iter().any(|m| m.id == "stale-work-model"),
                    "stale model list must never appear: {providers:?}"
                );
            }
        }
        providers.iter().any(|p| {
            p.backend == BackendKind::Codex
                && p.account.as_deref() == Some(work_str.as_str())
                && matches!(&p.catalog, ModelCatalog::Live { models } if models.iter().any(|m| m.id == "fresh-work-model"))
        })
    })
    .await;

    engine.shutdown().await;
}

#[tokio::test]
async fn account_folder_save_rules_reject_unsafe_paths() {
    let dir = TempDir::new().unwrap();
    let workspace = real_path(&dir).join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let a_dir = real_path(&dir).join("acct-a");
    let nested_dir = a_dir.join("nested");
    std::fs::create_dir_all(&nested_dir).unwrap();
    let in_workspace = workspace.join("claude-acct");
    let in_state = real_path(&dir).join("state").join("claude-acct");
    let file_path = real_path(&dir).join("not-a-dir");
    std::fs::write(&file_path, "x").unwrap();

    let codex = codex_program("codex_signed_out", &dir.path().join("codex.jsonl"), &[]);
    let claude = claude_program("claude_signed_out", &dir.path().join("claude.jsonl"), &[]);
    let secrets = Arc::new(InMemorySecretStore::default());
    let engine = engine_with(
        &dir,
        claude,
        codex,
        BackendRegistry::default(),
        DEAD_LLM,
        secrets,
    );

    // Record workspace in the store so D19 workspace containment check sees it.
    create_session(&engine, &workspace).await;

    let save = |toml_body: String| async {
        engine
            .handle_command(
                ClientCommand::UpdateSettings {
                    raw_toml: toml_body.into(),
                    expected_sha256: None,
                },
                true,
            )
            .await
            .expect("update settings")
    };

    // Inside workspace -> rejected (D19).
    let out = save(format!(
        "{DEAD_LLM}\n[accounts.claude]\nBad = {}\n",
        toml::Value::String(in_workspace.to_string_lossy().into_owned())
    ))
    .await;
    assert!(
        matches!(out, CommandOutcome::Rejected { ref reason } if reason.contains("workspace")),
        "{out:?}"
    );

    // Inside Zeal state dir -> rejected.
    let out = save(format!(
        "{DEAD_LLM}\n[accounts.claude]\nBad = {}\n",
        toml::Value::String(in_state.to_string_lossy().into_owned())
    ))
    .await;
    assert!(
        matches!(out, CommandOutcome::Rejected { ref reason } if reason.contains("state")),
        "{out:?}"
    );

    // Regular file instead of dir -> rejected.
    let out = save(format!(
        "{DEAD_LLM}\n[accounts.claude]\nBad = {}\n",
        toml::Value::String(file_path.to_string_lossy().into_owned())
    ))
    .await;
    assert!(matches!(out, CommandOutcome::Rejected { .. }), "{out:?}");

    // Nested with another account -> rejected.
    let out = save(format!(
        "{DEAD_LLM}\n[accounts.claude]\nA = {}\nB = {}\n",
        toml::Value::String(a_dir.to_string_lossy().into_owned()),
        toml::Value::String(nested_dir.to_string_lossy().into_owned()),
    ))
    .await;
    assert!(
        matches!(out, CommandOutcome::Rejected { ref reason } if reason.contains("nested")),
        "{out:?}"
    );

    // Containing a workspace -> rejected: its files could become trusted user settings.
    let parent = real_path(&dir).join("parent");
    let inner = parent.join("skills");
    std::fs::create_dir_all(&inner).unwrap();
    create_session(&engine, &inner).await;
    let out = save(format!(
        "{DEAD_LLM}\n[accounts.claude]\nBad = {}\n",
        toml::Value::String(parent.to_string_lossy().into_owned())
    ))
    .await;
    assert!(
        matches!(out, CommandOutcome::Rejected { ref reason } if reason.contains("workspace")),
        "{out:?}"
    );

    // A missing folder below a link -> rejected before anything is created there.
    let link = real_path(&dir).join("link");
    link_dir(&a_dir, &link);
    let out = save(format!(
        "{DEAD_LLM}\n[accounts.claude]\nBad = {}\n",
        toml::Value::String(link.join("missing").to_string_lossy().into_owned())
    ))
    .await;
    assert!(
        matches!(out, CommandOutcome::Rejected { ref reason } if reason.contains("link")),
        "{out:?}"
    );

    // Default ~/.claude folder -> rejected.
    if let Some(home) = dirs::home_dir() {
        let out = save(format!(
            "{DEAD_LLM}\n[accounts.claude]\nBad = {}\n",
            toml::Value::String(home.join(".claude").to_string_lossy().into_owned())
        ))
        .await;
        assert!(
            matches!(out, CommandOutcome::Rejected { ref reason } if reason.contains("default")),
            "{out:?}"
        );
    }

    // Valid folder outside workspace/state -> accepted.
    let out = save(format!(
        "{DEAD_LLM}\n[accounts.claude]\nWork = {}\n",
        toml::Value::String(a_dir.to_string_lossy().into_owned())
    ))
    .await;
    assert!(matches!(out, CommandOutcome::Accepted { .. }), "{out:?}");

    engine.shutdown().await;
}

/// Writes a script that runs `program` with its arguments, since the settings name
/// only a program.
fn cli_script(path: &Path, program: &CliProgram) -> PathBuf {
    let command: String = std::iter::once(program.binary.to_string_lossy().into_owned())
        .chain(program.extra_args.iter().cloned())
        .map(|arg| format!("\"{arg}\" "))
        .collect();
    #[cfg(windows)]
    {
        let path = path.with_extension("cmd");
        std::fs::write(&path, format!("@{command}%*\r\n")).expect("script");
        path
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::write(path, format!("#!/bin/sh\nexec {command}\"$@\"\n")).expect("script");
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        path.to_path_buf()
    }
}

#[tokio::test]
async fn claude_binary_setting_controls_provider_probes_sign_in_and_updates() {
    let dir = TempDir::new().unwrap();
    let config_dir = dir.path().join("config");
    let state_dir = dir.path().join("state");
    let db = dir.path().join("events.db");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::create_dir_all(&state_dir).unwrap();

    let missing_claude = dir.path().join("missing-claude-binary");
    let missing_codex = dir.path().join("missing-codex-binary");
    let initial_toml = format!(
        "{DEAD_LLM}\
         [providers]\ndisabled = [\"acp/agy\"]\n\
         [claude]\nbinary = {}\n\
         [codex]\nbinary = {}\n",
        toml::Value::String(missing_claude.to_string_lossy().into_owned()),
        toml::Value::String(missing_codex.to_string_lossy().into_owned()),
    );
    std::fs::write(config_dir.join("config.toml"), &initial_toml).unwrap();
    let config = ZealConfig::parse(&config_dir.join("config.toml"), &initial_toml).unwrap();

    let store = EventStore::open(&db).expect("open store");
    let secrets = Arc::new(InMemorySecretStore::default());
    let engine = CoreEngine::with_shared_store(
        Arc::new(store),
        config,
        state_dir,
        BackendRegistry::echo_only(),
        BackendKind::Claude,
    )
    .with_extensions(config_dir.clone(), secrets)
    .with_cli_sign_in(config_dir);

    let caller = engine.register_caller();
    let mut rx = engine.subscribe_broadcast();

    // 1) Opening Settings > Providers with [claude] binary pointing to a missing path
    //    must report Claude unavailable and must never run an installed `claude` on PATH.
    let CommandOutcome::Direct(ServerEvent::SettingsSnapshot {
        sha256,
        available_backends,
        provider_health,
        ..
    }) = engine
        .handle_command_from_caller(ClientCommand::GetSettings, true, caller.id())
        .await
        .expect("get settings")
    else {
        panic!("expected SettingsSnapshot");
    };

    let claude_avail = available_backends
        .iter()
        .find(|b| b.backend == BackendKind::Claude)
        .expect("claude availability");
    assert!(
        !claude_avail.available,
        "missing [claude] binary must not report available"
    );

    let claude_health = provider_health
        .iter()
        .find(|e| e.backend == BackendKind::Claude)
        .expect("claude health entry");
    assert!(
        matches!(
            claude_health.status,
            ProviderHealthStatus::Unavailable { .. }
        ),
        "expected Unavailable for missing [claude] binary, got {:?}",
        claude_health.status
    );
    assert!(
        claude_health.accounts.is_empty(),
        "missing [claude] binary must not report accounts: {:?}",
        claude_health.accounts
    );
    let claude_setup = claude_health.setup.as_ref().expect("claude setup");
    assert_eq!(claude_setup.state, CliInstallState::Missing);
    assert!(
        !claude_setup.runnable,
        "custom [claude] binary should not offer a generic install"
    );

    // 2) Pointing [claude] binary at our fake CLI must invalidate cache, run the
    //    configured binary, and report its account and models.
    let log = dir.path().join("fake-claude.log");
    let models_file = dir.path().join("claude-models.json");
    std::fs::write(
        &models_file,
        r#"{"models":[{"value":"claude-fake-custom","displayName":"Fake Custom"}]}"#,
    )
    .unwrap();
    let fake_claude = claude_program(
        "claude_signed_in",
        &log,
        &[("models", models_file.to_string_lossy().into_owned())],
    );
    let script = cli_script(&dir.path().join("fake claude"), &fake_claude);
    // Probes drop the `[codex] extra_args` that turns refuse.
    let codex_log = dir.path().join("fake-codex.log");
    let mut fake_codex = codex_program("codex_signed_in", &codex_log, &[]);
    fake_codex.extra_args.push("--".to_string());
    let codex_script = cli_script(&dir.path().join("fake codex"), &fake_codex);
    let updated_toml = format!(
        "{DEAD_LLM}\
         [providers]\ndisabled = [\"acp/agy\"]\n\
         [claude]\nbinary = {}\n\
         [codex]\nbinary = {}\nextra_args = [\"-c\", \"approvals_reviewer=auto_review\"]\n",
        toml::Value::String(script.to_string_lossy().into_owned()),
        toml::Value::String(codex_script.to_string_lossy().into_owned()),
    );
    let update_out = engine
        .handle_command_from_caller(
            ClientCommand::UpdateSettings {
                raw_toml: updated_toml.into(),
                expected_sha256: Some(sha256),
            },
            true,
            caller.id(),
        )
        .await
        .expect("update settings");
    assert!(
        matches!(update_out, CommandOutcome::Accepted { .. }),
        "{update_out:?}"
    );

    recv_until(&mut rx, |env| {
        matches!(
            &env.event,
            ServerEvent::ProviderModelsUpdated { providers }
                if providers.iter().any(|p| {
                    p.backend == BackendKind::Claude
                        && matches!(&p.catalog, ModelCatalog::Live { models } if models.iter().any(|m| m.id == "claude-fake-custom"))
                }) && providers.iter().any(|p| {
                    p.backend == BackendKind::Codex && matches!(&p.catalog, ModelCatalog::Empty)
                })
        )
    })
    .await;

    let codex_logged = fake_login::read_log(&codex_log);
    let codex_started: Vec<_> = codex_logged
        .iter()
        .filter(|entry| entry["event"] == "started")
        .collect();
    assert!(!codex_started.is_empty());
    for entry in codex_started {
        assert_eq!(entry["codex_args"], serde_json::json!([]), "{entry}");
    }

    let logged = fake_login::read_log(&log);
    assert!(
        logged.iter().any(|entry| entry["is_claude_status"] == true),
        "expected fake [claude] binary to be invoked for auth status: {logged:?}"
    );
    assert!(
        logged.iter().any(|entry| entry["is_claude_models"] == true),
        "expected fake [claude] binary to be invoked for models: {logged:?}"
    );

    // 3) Sign-out uses the configured [claude] binary and formats terminal_command with it.
    let sign_out_res = engine
        .handle_command_from_caller(
            ClientCommand::SignOutProvider {
                backend: BackendKind::Claude,
                session_id: None,
                account: None,
            },
            true,
            caller.id(),
        )
        .await
        .expect("sign out");
    let CommandOutcome::Direct(ServerEvent::ProviderLoginUpdated { status }) = sign_out_res else {
        panic!("expected ProviderLoginUpdated, got {sign_out_res:?}");
    };
    let expected_bin = script.to_string_lossy();
    assert!(
        status.terminal_command.contains(expected_bin.as_ref()),
        "expected custom [claude] binary in terminal_command, got {:?}",
        status.terminal_command
    );

    recv_until(&mut rx, |env| {
        matches!(
            &env.event,
            ServerEvent::ProviderLoginUpdated { status }
                if status.backend == BackendKind::Claude
                    && status.action == ProviderLoginAction::SignOut
                    && matches!(
                        status.phase,
                        ProviderLoginPhase::Succeeded
                            | ProviderLoginPhase::Unconfirmed
                            | ProviderLoginPhase::Failed { .. }
                            | ProviderLoginPhase::Cancelled
                    )
        )
    })
    .await;
    let logged_after = fake_login::read_log(&log);
    assert!(
        logged_after
            .iter()
            .any(|entry| entry["is_claude_logout"] == true),
        "expected fake [claude] binary to be invoked for logout: {logged_after:?}"
    );

    engine.shutdown().await;
}
