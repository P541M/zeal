use crate::fake_login::{
    self, FAKE_CLAUDE_AUTH_URL, FAKE_CODEX_AUTH_URL, FAKE_CODEX_DEVICE_URL, FAKE_CODEX_USER_CODE,
    FAKE_EMAIL, claude_program, codex_program,
};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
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
    tokio::time::timeout(Duration::from_secs(10), async {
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

#[tokio::test]
async fn login_success_phases_health_settings_and_no_secret_leaks() {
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
    tokio::time::timeout(Duration::from_secs(10), async {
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
    tokio::time::timeout(Duration::from_secs(10), async {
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
        tokio::time::timeout(Duration::from_secs(20), async {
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
    let updated_toml = format!("{DEAD_LLM}[codex]\nextra_args = [\"--profile\", \"alt\"]\n");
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
    let sent = tokio::time::timeout(Duration::from_secs(20), efforts.recv())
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
        let path = tokio::time::timeout(std::time::Duration::from_secs(10), requests.recv()).await;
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
