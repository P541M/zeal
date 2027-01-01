#[path = "../../../zeal-workspace/tests/support/git.rs"]
mod isolated_git;

use isolated_git::run_git;
use serde_json::json;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{broadcast, mpsc, watch};
use tokio_util::sync::CancellationToken;
use zeal_agents::{
    AgentBackend, AgentError, BackendEvent, BackendPermissionQuery, BackendPermissionReply,
    BackendTurnRequest, ChildPidCallback, PermissionCallback,
};
use zeal_core::{
    BackendRegistry, CommandOutcome, CoreEngine, EventStore, LiveConfig, LlmConfig,
    NativeAgentBackend, PermissionAuditRecord, WorkspaceTrust, WorktreeRecord, ZealConfig,
};
use zeal_llm::{
    InMemorySecretStore, LlmError, LlmProvider, LlmRequest, LlmStreamEvent, SecretStore,
    SecretString,
};
use zeal_protocol::{
    ApiKeySource, AutonomyMode, BackendKind, ClientCommand, ConnectionKey, ConnectionMutation,
    ConnectionRequirementStatus, ConnectionSourceKind, EventEnvelope, KeptWorktree,
    LlmProviderKind, PermissionDecision, SecretText, ServerEvent, SkillInfo, SkillState,
    TaskIsolation, TaskStatus, WorktreeStatus,
};
use zeal_workspace::{WorktreeInfo, WorktreeManager, find_git};

const WAIT: Duration = Duration::from_secs(30);

async fn within<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(WAIT, future)
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

struct Hub {
    dir: TempDir,
    config_dir: PathBuf,
    state_dir: PathBuf,
    store: Arc<EventStore>,
    secrets: Arc<InMemorySecretStore>,
    engine: Arc<CoreEngine>,
}

impl Hub {
    fn new() -> Self {
        Self::with(|_, _, _| BackendRegistry::echo_only())
    }

    fn with(
        backends: impl FnOnce(&Arc<EventStore>, &LiveConfig, &Path) -> BackendRegistry,
    ) -> Self {
        let dir = TempDir::new().expect("temp dir");
        Self::open(dir, Arc::new(InMemorySecretStore::new()), backends)
    }

    /// A new engine on the same directories, as after a daemon restart.
    fn reopen(
        self,
        backends: impl FnOnce(&Arc<EventStore>, &LiveConfig, &Path) -> BackendRegistry,
    ) -> Self {
        let Self { dir, secrets, .. } = self;
        Self::open(dir, secrets, backends)
    }

    fn open(
        dir: TempDir,
        secrets: Arc<InMemorySecretStore>,
        backends: impl FnOnce(&Arc<EventStore>, &LiveConfig, &Path) -> BackendRegistry,
    ) -> Self {
        let config_dir = dir.path().join("config");
        let state_dir = dir.path().join("state");
        std::fs::create_dir_all(&config_dir).expect("config dir");
        std::fs::create_dir_all(&state_dir).expect("state dir");
        let store = Arc::new(EventStore::open(&state_dir.join("zeal.db")).expect("open store"));
        let config = LiveConfig::new(
            ZealConfig::load_or_default(&config_dir.join("config.toml")).expect("config"),
        );
        let registry = backends(&store, &config, &config_dir);
        let default = if registry.get(BackendKind::Claude).is_some() {
            BackendKind::Claude
        } else {
            registry.kinds()[0]
        };
        let engine = CoreEngine::with_shared_store(
            Arc::clone(&store),
            config,
            state_dir.clone(),
            registry,
            default,
        )
        .with_extensions(config_dir.clone(), Arc::clone(&secrets) as _);
        Self {
            dir,
            config_dir,
            state_dir,
            store,
            secrets,
            engine: Arc::new(engine),
        }
    }

    fn folder(&self, name: &str) -> PathBuf {
        let path = self.dir.path().join(name);
        std::fs::create_dir_all(&path).expect("folder");
        path
    }

    async fn send(&self, command: ClientCommand) -> CommandOutcome {
        within("a command", self.engine.handle_command(command, true))
            .await
            .expect("command")
    }

    async fn direct(&self, command: ClientCommand) -> ServerEvent {
        match self.send(command).await {
            CommandOutcome::Direct(event) => event,
            other => panic!("expected an answer, got {other:?}"),
        }
    }

    async fn accept(&self, command: ClientCommand) {
        match self.send(command).await {
            CommandOutcome::Accepted { .. } => {}
            other => panic!("expected Accepted, got {other:?}"),
        }
    }

    async fn reject(&self, command: ClientCommand) -> String {
        match self.send(command).await {
            CommandOutcome::Rejected { reason } => reason,
            other => panic!("expected Rejected, got {other:?}"),
        }
    }

    async fn update(&self, raw_toml: &str) {
        self.accept(update(raw_toml, None)).await;
    }

    async fn session(&self, workspace: &Path, mode: AutonomyMode) -> String {
        match self
            .send(ClientCommand::CreateSession {
                account: None,
                workspace_root: text(workspace),
                title: None,
                backend: None,
                model: None,
                autonomy_mode: Some(mode),
                acp_agent: None,
                reasoning_effort: None,
            })
            .await
        {
            CommandOutcome::Accepted {
                session_id: Some(id),
            } => id,
            other => panic!("expected a session, got {other:?}"),
        }
    }

    async fn prompt(&self, session_id: &str, content: &str) {
        self.accept(ClientCommand::SendMessage {
            session_id: session_id.to_string(),
            content: content.to_string(),
        })
        .await;
    }

    async fn skills(&self, session_id: &str) -> Vec<SkillInfo> {
        match self
            .direct(ClientCommand::ListExtensions {
                session_id: session_id.to_string(),
            })
            .await
        {
            ServerEvent::ExtensionList { skills, .. } => skills,
            other => panic!("expected ExtensionList, got {other:?}"),
        }
    }

    async fn clean_up(&self, repo: &Path) -> (u32, Vec<KeptWorktree>) {
        match self
            .direct(ClientCommand::CleanupOrphanWorktrees {
                workspace_root: text(repo),
            })
            .await
        {
            ServerEvent::OrphanWorktreesCleaned { removed, kept } => (removed, kept),
            other => panic!("expected OrphanWorktreesCleaned, got {other:?}"),
        }
    }
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn update(raw_toml: &str, expected_sha256: Option<String>) -> ClientCommand {
    ClientCommand::UpdateSettings {
        raw_toml: SecretText::from(raw_toml),
        expected_sha256,
    }
}

fn state_of(skills: &[SkillInfo], name: &str) -> SkillState {
    skills
        .iter()
        .find(|skill| skill.name == name)
        .unwrap_or_else(|| panic!("no skill {name}"))
        .state
}

async fn event_where(
    rx: &mut broadcast::Receiver<EventEnvelope>,
    mut wanted: impl FnMut(&ServerEvent) -> bool,
) -> ServerEvent {
    within("an event", async {
        loop {
            let envelope = rx.recv().await.expect("broadcast");
            if wanted(&envelope.event) {
                return envelope.event;
            }
        }
    })
    .await
}

fn link_dir(link: &Path, target: &Path) {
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
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).expect("symlink");
}

fn git(dir: &Path, args: &[&str]) {
    run_git(dir, args);
}

fn init_git_repo(dir: &Path) {
    git(dir, &["init", "-b", "main"]);
    git(dir, &["config", "user.email", "test@zeal.local"]);
    git(dir, &["config", "user.name", "Zeal Test"]);
    std::fs::write(dir.join("README.md"), "hello\n").expect("readme");
    std::fs::write(dir.join(".gitignore"), "*.log\n").expect("gitignore");
    git(dir, &["add", "."]);
    git(dir, &["commit", "--quiet", "-m", "initial"]);
}

/// A turn that a [`Gated`] backend has started.
struct Started {
    request: BackendTurnRequest,
    /// Whether a shell command was allowed, for prompts that name one as `run: <command>`.
    allowed: Option<bool>,
}

/// Reports each turn and keeps it running until the test opens the gate.
struct Gated {
    kind: BackendKind,
    started: mpsc::UnboundedSender<Started>,
    open: watch::Receiver<bool>,
}

impl Gated {
    fn new(
        kind: BackendKind,
    ) -> (
        Arc<Self>,
        mpsc::UnboundedReceiver<Started>,
        watch::Sender<bool>,
    ) {
        let (started, started_rx) = mpsc::unbounded_channel();
        let (gate, open) = watch::channel(false);
        let backend = Arc::new(Self {
            kind,
            started,
            open,
        });
        (backend, started_rx, gate)
    }
}

impl AgentBackend for Gated {
    fn kind(&self) -> BackendKind {
        self.kind
    }

    fn run_turn<'a>(
        &'a self,
        request: BackendTurnRequest,
        event_tx: mpsc::Sender<BackendEvent>,
        on_permission: PermissionCallback,
        _on_spawn: Option<ChildPidCallback>,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>> {
        Box::pin(async move {
            let mut allowed = None;
            if let Some(command) = request.prompt.trim().strip_prefix("run: ") {
                let reply = on_permission(BackendPermissionQuery {
                    request_id: "shell".to_string(),
                    tool_name: "run_shell".to_string(),
                    input: json!({ "command": command }),
                })
                .await;
                allowed = Some(matches!(reply, BackendPermissionReply::Allow { .. }));
            }
            let _ = self.started.send(Started { request, allowed });
            let mut open = self.open.clone();
            tokio::select! {
                _ = open.wait_for(|open| *open) => {}
                () = cancel.cancelled() => return Err(AgentError::Cancelled),
            }
            let _ = event_tx.send(BackendEvent::TokenDelta("[]".into())).await;
            let _ = event_tx.send(BackendEvent::TurnCompleted).await;
            Ok(())
        })
    }
}

#[tokio::test]
async fn update_settings_validates_rejects_secrets_and_broadcasts_reloaded() {
    let hub = Hub::new();
    let config_path = hub.config_dir.join("config.toml");

    let ServerEvent::SettingsSnapshot {
        raw_toml,
        sha256: initial_sha,
        provider_keys,
        available_backends: _,
        restart_required,
        problem: None,
        sandbox_support: _,
        setup_status: _,
        has_prior_sessions: _,
        provider_health: _,
    } = hub.direct(ClientCommand::GetSettings).await
    else {
        panic!("expected SettingsSnapshot");
    };
    assert_eq!(raw_toml.expose(), "");
    assert!(restart_required.is_empty());
    assert_eq!(provider_keys.len(), 3);
    assert!(
        provider_keys
            .iter()
            .all(|key| key.source == ApiKeySource::None)
    );

    // Every subscriber learns about the change.
    let mut first = hub.engine.subscribe_broadcast();
    let mut second = hub.engine.subscribe_broadcast();
    let valid = "# My settings\r\ncustom_key = \"keep-me\"\n\n[appearance]\ntheme_mode = \"light\"\nsurface_style = \"frosted\"\n\n[logging]\nlevel = \"debug\"\n";
    hub.accept(update(valid, Some(initial_sha.clone()))).await;

    // The text is kept as given, with comments and unknown keys.
    assert_eq!(
        std::fs::read_to_string(&config_path).expect("read config.toml"),
        valid
    );
    assert_eq!(hub.engine.config().appearance.theme_mode, "light");
    assert_eq!(hub.engine.config().appearance.surface_style, "frosted");
    let mut updated_sha = String::new();
    for rx in [&mut first, &mut second] {
        match event_where(rx, |_| true).await {
            ServerEvent::SettingsReloaded {
                raw_toml,
                sha256,
                restart_required,
                ..
            } => {
                assert_eq!(raw_toml.expose(), valid);
                assert_ne!(sha256, initial_sha);
                assert_eq!(restart_required, ["logging.level"]);
                updated_sha = sha256;
            }
            other => panic!("expected SettingsReloaded, got {other:?}"),
        }
    }

    let secret = "sk-ant-api03-leaksecret1234567890";
    let large = format!("# {}\n", "x".repeat(256 * 1024));
    for (raw, expected, why) in [
        // Another client has saved in between.
        (
            "[appearance]\ntheme_mode = \"dark\"\n".to_string(),
            Some(initial_sha),
            "changed in the meantime",
        ),
        (
            "[appearance\nfoo = \"marker-9911\"".to_string(),
            Some(updated_sha.clone()),
            "failed to parse",
        ),
        (
            "[appearance]\ntheme_mode = \"marker-9911\"\n".to_string(),
            Some(updated_sha.clone()),
            "theme_mode must be one of",
        ),
        (
            "[queue]\nmax_concurrent = \"marker-9911\"\n".to_string(),
            None,
            "failed to parse",
        ),
        (
            "[permissions]\ndefault_mode = \"marker-9911\"\n".to_string(),
            None,
            "failed to parse",
        ),
        (
            format!("\n[llm]\ndefault_model = \"{secret}\"\n"),
            Some(updated_sha.clone()),
            "secret in line 3",
        ),
        (large, Some(updated_sha.clone()), "larger than"),
    ] {
        let reason = hub.reject(update(&raw, expected)).await;
        assert!(reason.contains(why), "expected '{why}' in: {reason}");
        assert!(
            !reason.contains("marker-9911") && !reason.contains("leaksecret"),
            "an error must not repeat a value: {reason}"
        );
        assert_eq!(
            std::fs::read_to_string(&config_path).expect("read"),
            valid,
            "the file changed although: {reason}"
        );
        assert_eq!(hub.engine.config().appearance.theme_mode, "light");
    }
    assert!(first.try_recv().is_err(), "a rejected update was announced");
    let files: Vec<_> = std::fs::read_dir(&hub.config_dir)
        .expect("config dir")
        .flatten()
        .map(|entry| entry.file_name())
        .collect();
    assert_eq!(files, ["config.toml"], "temporary files were left");
}

#[tokio::test]
async fn an_appearance_change_is_saved_without_probing_the_system_again() {
    let hub = Hub::new();
    let mut rx = hub.engine.subscribe_broadcast();
    hub.direct(ClientCommand::GetSettings).await;
    hub.secrets
        .set_api_key(
            LlmProviderKind::Anthropic,
            &SecretString::new("sk-test".to_string()),
        )
        .expect("key");

    let frosted = "[appearance]\nsurface_style = \"frosted\"\n";
    let other = format!("{frosted}\n[llm]\nmax_steps = 7\n");
    for (raw, source) in [
        (frosted, ApiKeySource::None),
        (other.as_str(), ApiKeySource::Keychain),
    ] {
        hub.update(raw).await;
        match event_where(&mut rx, |_| true).await {
            ServerEvent::SettingsReloaded { provider_keys, .. } => {
                let anthropic = provider_keys
                    .iter()
                    .find(|key| key.provider == LlmProviderKind::Anthropic)
                    .expect("anthropic");
                assert_eq!(anthropic.source, source, "{raw}");
            }
            other => panic!("expected SettingsReloaded, got {other:?}"),
        }
    }
}

#[tokio::test]
async fn a_settings_file_that_was_edited_by_hand_takes_effect_when_it_is_shown() {
    let hub = Hub::new();
    let path = hub.config_dir.join("config.toml");
    let mut rx = hub.engine.subscribe_broadcast();
    let settings = async || match hub.direct(ClientCommand::GetSettings).await {
        ServerEvent::SettingsSnapshot {
            raw_toml, problem, ..
        } => (raw_toml.expose().to_string(), problem),
        other => panic!("expected SettingsSnapshot, got {other:?}"),
    };

    let edited = "[permissions]\nshell_denylist = [\"no-such-tool\"]\n";
    std::fs::write(&path, edited).expect("write");
    assert_eq!(settings().await, (edited.to_string(), None));
    assert_eq!(
        hub.engine.config().permissions.shell_denylist,
        ["no-such-tool"]
    );
    match event_where(&mut rx, |_| true).await {
        ServerEvent::SettingsReloaded { raw_toml, .. } => assert_eq!(raw_toml.expose(), edited),
        other => panic!("expected SettingsReloaded, got {other:?}"),
    }
    assert!(hub.engine.missed_settings().await.is_some());

    let invalid = "[permissions]\nshell_denylist = \"marker-9911\"\n";
    std::fs::write(&path, invalid).expect("write");
    let (raw, problem) = settings().await;
    assert_eq!(raw, invalid);
    let problem = problem.expect("a problem");
    assert!(problem.contains("not in effect"), "{problem}");
    assert!(!problem.contains("marker-9911"), "{problem}");
    assert_eq!(
        hub.engine.config().permissions.shell_denylist,
        ["no-such-tool"]
    );
    assert!(rx.try_recv().is_err(), "nothing was reloaded");
}

#[tokio::test]
async fn settings_that_cannot_be_written_do_not_take_effect() {
    let hub = Hub::new();
    let config_path = hub.config_dir.join("config.toml");
    let mut rx = hub.engine.subscribe_broadcast();
    let light = "[appearance]\ntheme_mode = \"light\"\n";

    // A folder in the place of the file.
    std::fs::create_dir(&config_path).expect("folder");
    hub.reject(update(light, None)).await;
    std::fs::remove_dir(&config_path).expect("remove folder");

    // No folder to write into.
    std::fs::remove_dir(&hub.config_dir).expect("remove config dir");
    hub.reject(update(light, None)).await;
    assert_eq!(hub.engine.config().appearance.theme_mode, "dark");
    assert!(rx.try_recv().is_err());

    std::fs::create_dir(&hub.config_dir).expect("config dir");
    hub.update(light).await;
    assert_eq!(hub.engine.config().appearance.theme_mode, "light");
}

#[tokio::test]
async fn permissions_and_sandbox_limits_apply_live_while_a_running_turn_keeps_its_own() {
    let (backend, mut started, gate) = Gated::new(BackendKind::Claude);
    let hub = Hub::with(|_, _, _| {
        let mut registry = BackendRegistry::new();
        registry.register(backend);
        registry
    });
    let workspace = hub.folder("ws");
    let session = hub.session(&workspace, AutonomyMode::Yolo).await;

    hub.prompt(&session, "run: my-custom-cmd --flag").await;
    let first = within("the first turn", started.recv())
        .await
        .expect("turn");
    assert_eq!(first.allowed, Some(true), "allowed before the change");
    let default_limit = ZealConfig::default().sandbox.max_processes;
    assert_eq!(
        first
            .request
            .sandbox_policy
            .as_ref()
            .expect("policy")
            .max_processes,
        default_limit
    );
    assert_ne!(default_limit, Some(64));

    hub.update(
        "[permissions]\nshell_denylist = [\"my-custom-cmd\"]\nextra_protected_globs = [\"private/**\"]\n\n[sandbox]\nmax_processes = 64\n",
    )
    .await;
    gate.send(true).expect("open the gate");

    hub.prompt(&session, "run: my-custom-cmd --flag").await;
    let second = within("the second turn", started.recv())
        .await
        .expect("turn");
    assert_eq!(second.allowed, Some(false), "denied after the change");
    assert_eq!(
        second
            .request
            .sandbox_policy
            .as_ref()
            .expect("policy")
            .max_processes,
        Some(64)
    );
    assert!(
        second
            .request
            .protected_globs
            .contains(&"private/**".to_string())
    );
}

#[tokio::test]
async fn a_raised_queue_limit_starts_a_waiting_task() {
    let (backend, mut started, gate) = Gated::new(BackendKind::Claude);
    let hub = Hub::with(|_, _, _| {
        let mut registry = BackendRegistry::new();
        registry.register(backend);
        registry
    });
    hub.update("[queue]\nmax_concurrent = 1\nmax_per_backend = 1\n")
        .await;
    let workspace = hub.folder("ws");
    let mut rx = hub.engine.subscribe_broadcast();
    for prompt in ["one", "two"] {
        hub.direct(ClientCommand::EnqueueTask {
            workspace_root: text(&workspace),
            prompt: prompt.to_string(),
            backend: Some(BackendKind::Claude),
            model: None,
            acp_agent: None,
            isolation: TaskIsolation::Local,
            autonomy_mode: AutonomyMode::AutoWorkspace,
            verification_gate: None,
        })
        .await;
    }
    within("the first task", started.recv())
        .await
        .expect("task");
    assert!(started.try_recv().is_err(), "the limit is one");

    // The first task still runs, so only the change can start the second.
    hub.update("[queue]\nmax_concurrent = 2\nmax_per_backend = 2\n")
        .await;
    within("the second task", started.recv())
        .await
        .expect("task");
    gate.send(true).expect("open the gate");
    event_where(&mut rx, |event| {
        let ServerEvent::TaskQueueUpdated { tasks } = event else {
            return false;
        };
        tasks.len() == 2 && tasks.iter().all(|task| task.status == TaskStatus::Done)
    })
    .await;
}

/// Answers every request with an error and reports the API key it came with.
async fn fake_llm_server() -> (String, mpsc::UnboundedReceiver<String>) {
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
            let headers = headers.to_ascii_lowercase();
            let request_header =
                |name: &str| headers.lines().find_map(|line| line.strip_prefix(name));
            let length = request_header("content-length: ")
                .expect("length")
                .parse::<usize>()
                .expect("numeric length");
            // Closing with unread POST data can trigger a transport retry on Windows.
            reader
                .read_exact(&mut vec![0; length])
                .await
                .expect("request body");
            let _ = tx.send(
                request_header("x-api-key: ")
                    .unwrap_or_default()
                    .to_string(),
            );
            let _ = stream
                .write_all(
                    b"HTTP/1.1 400 Bad Request\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}",
                )
                .await;
        }
    });
    (url, rx)
}

#[tokio::test]
async fn an_api_key_change_applies_to_the_next_native_request() {
    let (url, mut keys) = fake_llm_server().await;
    let dir = TempDir::new().expect("dir");
    let config_dir = dir.path().join("config");
    let state_dir = dir.path().join("state");
    let workspace = dir.path().join("ws");
    for dir in [&config_dir, &state_dir, &workspace] {
        std::fs::create_dir_all(dir).expect("folder");
    }
    let store = Arc::new(EventStore::open(&state_dir.join("zeal.db")).expect("store"));
    let secrets = Arc::new(InMemorySecretStore::new());
    let mut config = ZealConfig::default();
    config.llm.anthropic_base_url = Some(url);
    let live = LiveConfig::new(config.clone());
    let mut registry = BackendRegistry::new();
    registry.register(Arc::new(NativeAgentBackend::new(
        Arc::clone(&store),
        config.llm,
        config_dir.clone(),
        Arc::clone(&secrets) as _,
    )));
    let engine = CoreEngine::with_shared_store(
        Arc::clone(&store),
        live,
        state_dir.clone(),
        registry,
        BackendKind::Native,
    )
    .with_extensions(config_dir.clone(), Arc::clone(&secrets) as _);
    let hub = Hub {
        dir,
        config_dir,
        state_dir,
        store,
        secrets,
        engine: Arc::new(engine),
    };
    let mut rx = hub.engine.subscribe_broadcast();
    let session = hub.session(&workspace, AutonomyMode::Supervised).await;
    let set = |key: &str| ClientCommand::SetProviderApiKey {
        provider: LlmProviderKind::Anthropic,
        api_key: SecretText::from(key),
    };
    let anthropic = |event: ServerEvent| match event {
        ServerEvent::SettingsReloaded { provider_keys, .. } => {
            provider_keys
                .iter()
                .find(|key| key.provider == LlmProviderKind::Anthropic)
                .expect("anthropic")
                .source
        }
        other => panic!("expected SettingsReloaded, got {other:?}"),
    };
    let reloaded = |event: &ServerEvent| matches!(event, ServerEvent::SettingsReloaded { .. });

    for key in ["key-one", "key-two"] {
        hub.accept(set(&format!("  {key}\n"))).await;
        assert_eq!(
            anthropic(event_where(&mut rx, reloaded).await),
            ApiKeySource::Keychain
        );
        hub.prompt(&session, "hello").await;
        assert_eq!(within("a request", keys.recv()).await.as_deref(), Some(key));
        event_where(
            &mut rx,
            |event| matches!(event, ServerEvent::Error { message } if message.contains("HTTP 400")),
        )
        .await;
    }
    for bad in ["", "  ", "two words", "line\nbreak"] {
        let reason = hub.reject(set(bad)).await;
        assert!(!reason.contains("words"), "{reason}");
    }
    let stored = hub.secrets.get_api_key(LlmProviderKind::Anthropic);
    assert_eq!(
        stored.expect("read").expect("a key").expose_secret(),
        "key-two"
    );

    hub.accept(ClientCommand::DeleteProviderApiKey {
        provider: LlmProviderKind::Anthropic,
    })
    .await;
    assert_eq!(
        anthropic(event_where(&mut rx, reloaded).await),
        ApiKeySource::None
    );
    hub.prompt(&session, "hello").await;
    // The turns before failed too, because the server only answers with errors.
    event_where(&mut rx, |event| match event {
        ServerEvent::Error { message } => message.contains("missing API key"),
        _ => false,
    })
    .await;
    assert!(keys.try_recv().is_err(), "a request without a key was sent");
}

fn skill(name: &str, body: &str) -> String {
    format!("---\nname: {name}\ndescription: Test skill\n---\n{body}\n")
}

fn save(name: &str, content: &str) -> ClientCommand {
    replace_skill(name, content, None)
}

fn replace_skill(name: &str, content: &str, expected_sha256: Option<String>) -> ClientCommand {
    ClientCommand::SaveSkill {
        name: name.to_string(),
        content: SecretText::from(content),
        expected_sha256,
    }
}

fn toggle(name: &str, enabled: bool, workspace: Option<&Path>) -> ClientCommand {
    ClientCommand::ToggleSkill {
        skill_id: name.to_string(),
        enabled,
        workspace_root: workspace.map(text),
    }
}

fn content_of(name: &str, workspace: Option<&Path>) -> ClientCommand {
    ClientCommand::GetSkillContent {
        name: name.to_string(),
        workspace_root: workspace.map(text),
    }
}

fn trust(store: &EventStore, workspace: &Path) {
    let root = text(workspace);
    let sha = WorkspaceTrust::evaluate(store, &root)
        .bundle_sha256
        .expect("hash");
    WorkspaceTrust::grant(store, &root, &sha).expect("trust");
}

#[tokio::test]
async fn save_skill_validates_name_and_frontmatter_and_blocks_traversal() {
    let hub = Hub::new();
    let long_name = "a".repeat(65);
    for name in [
        "../escape",
        "a/b",
        "a\\b",
        "..",
        ".",
        "",
        "con",
        "nul",
        "com1",
        "lpt9",
        "NUL",
        "Review",
        "a b",
        "a.md",
        "ü",
        &long_name,
    ] {
        hub.reject(save(name, &skill(name, "Body"))).await;
    }
    let too_large = skill("review", &"x".repeat(64 * 1024));
    for content in [
        "# Just markdown\n",
        "---\nname: review\n---\nNo description\n",
        "---\nname: other\ndescription: Another name\n---\nBody\n",
        too_large.as_str(),
    ] {
        hub.reject(save("review", content)).await;
    }
    assert!(!hub.config_dir.join("skills").exists(), "nothing is saved");
    assert!(!hub.dir.path().join("escape").exists());

    let file = hub
        .config_dir
        .join("skills")
        .join("review")
        .join("SKILL.md");
    let mut saved = None;
    for body in ["First version", "Second version"] {
        let content = skill("review", body);
        match hub
            .direct(replace_skill("review", &content, saved.take()))
            .await
        {
            ServerEvent::SkillSaved { name, path, sha256 } => {
                saved = Some(sha256);
                assert_eq!(
                    (name.as_str(), PathBuf::from(path)),
                    ("review", file.clone())
                );
            }
            other => panic!("expected SkillSaved, got {other:?}"),
        }
        assert_eq!(std::fs::read_to_string(&file).expect("read"), content);
        assert_eq!(
            std::fs::read_dir(file.parent().expect("folder"))
                .expect("folder")
                .count(),
            1,
            "temporary files were left"
        );
    }
}

#[tokio::test]
async fn saving_a_skill_never_replaces_text_that_the_client_has_not_seen() {
    let hub = Hub::new();
    let skills = hub.config_dir.join("skills");
    // A skill is known by the name in its text, not by its folder.
    let by_hand = skills.join("my-folder").join("SKILL.md");
    std::fs::create_dir_all(by_hand.parent().expect("folder")).expect("folder");
    std::fs::write(&by_hand, skill("review", "By hand")).expect("skill");
    std::fs::create_dir_all(skills.join("broken")).expect("folder");
    std::fs::write(skills.join("broken").join("SKILL.md"), "Unfinished").expect("skill");
    let sha_of = |event| match event {
        ServerEvent::SkillContent { sha256, .. } | ServerEvent::SkillSaved { sha256, .. } => sha256,
        other => panic!("expected a skill, got {other:?}"),
    };

    let new = skill("review", "New");
    for name in ["review", "my-folder", "broken"] {
        let reason = hub.reject(save(name, &skill(name, "New"))).await;
        assert!(
            reason.contains("already") || reason.contains("another skill"),
            "{reason}"
        );
    }

    let first = sha_of(hub.direct(content_of("review", None)).await);
    let second = sha_of(
        hub.direct(replace_skill("review", &new, Some(first.clone())))
            .await,
    );
    assert_eq!(std::fs::read_to_string(&by_hand).expect("read"), new);
    assert!(!skills.join("review").exists(), "a second copy was made");

    // Another client still has the first text.
    let other = skill("review", "Other");
    let reason = hub
        .reject(replace_skill("review", &other, Some(first)))
        .await;
    assert!(reason.contains("changed in the meantime"), "{reason}");
    assert_eq!(std::fs::read_to_string(&by_hand).expect("read"), new);
    hub.direct(replace_skill("review", &other, Some(second.clone())))
        .await;

    std::fs::remove_file(&by_hand).expect("remove");
    hub.reject(replace_skill("review", &new, Some(second)))
        .await;
}

#[tokio::test]
async fn save_skill_never_writes_through_a_link() {
    let hub = Hub::new();
    let outside = hub.folder("outside");

    link_dir(&hub.config_dir.join("skills"), &outside);
    hub.reject(save("review", &skill("review", "Body"))).await;
    std::fs::remove_dir(hub.config_dir.join("skills"))
        .or_else(|_| std::fs::remove_file(hub.config_dir.join("skills")))
        .expect("remove link");

    std::fs::create_dir(hub.config_dir.join("skills")).expect("skills");
    link_dir(&hub.config_dir.join("skills").join("review"), &outside);
    hub.reject(save("review", &skill("review", "Body"))).await;
    assert_eq!(
        std::fs::read_dir(&outside).expect("outside").count(),
        0,
        "something was written through the link"
    );
}

#[tokio::test]
async fn toggling_a_skill_works_for_every_scope_and_respects_trust() {
    let hub = Hub::new();
    hub.direct(save("review", &skill("review", "Review body")))
        .await;
    let plugin = hub.config_dir.join("plugins").join("demo");
    std::fs::create_dir_all(plugin.join("skills").join("plug")).expect("plugin");
    std::fs::write(
        plugin.join("plugin.toml"),
        "id = \"demo\"\nname = \"Demo\"\n\n[server]\nurl = \"http://127.0.0.1:9/mcp\"\n",
    )
    .expect("plugin.toml");
    std::fs::write(
        plugin.join("skills").join("plug").join("SKILL.md"),
        skill("plug", "Plugin body"),
    )
    .expect("plugin skill");
    let (a, b) = (hub.folder("a"), hub.folder("b"));
    for workspace in [&a, &b] {
        let folder = workspace.join(".zeal").join("skills").join("deploy");
        std::fs::create_dir_all(&folder).expect("project skill");
        std::fs::write(folder.join("SKILL.md"), skill("deploy", "Deploy body"))
            .expect("project skill");
    }

    // Nothing of an untrusted project is shown or changed.
    for command in [
        content_of("deploy", Some(&a)),
        toggle("deploy", false, Some(&a)),
    ] {
        let reason = hub.reject(command).await;
        assert!(reason.contains("trusted"), "{reason}");
        assert!(!reason.contains("Deploy body"));
    }
    hub.reject(content_of("deploy", None)).await;
    hub.reject(toggle("missing", false, Some(&a))).await;
    hub.reject(content_of("review", Some(Path::new("relative"))))
        .await;

    trust(&hub.store, &a);
    trust(&hub.store, &b);
    match hub.direct(content_of("deploy", Some(&a))).await {
        ServerEvent::SkillContent { content, .. } => {
            assert_eq!(content.expose(), skill("deploy", "Deploy body"));
        }
        other => panic!("expected SkillContent, got {other:?}"),
    }

    // The settings of `[plugins]` apply to skills at once, too.
    hub.update("[plugins.demo]\nenabled = true\n").await;
    let session_a = hub.session(&a, AutonomyMode::Supervised).await;
    let session_b = hub.session(&b, AutonomyMode::Supervised).await;
    for name in ["review", "plug", "deploy"] {
        assert_eq!(
            state_of(&hub.skills(&session_a).await, name),
            SkillState::Active
        );
    }

    hub.accept(toggle("Review", false, None)).await;
    hub.accept(toggle("plug", false, Some(&a))).await;
    hub.accept(toggle("deploy", false, Some(&a))).await;
    let skills = hub.skills(&session_a).await;
    for name in ["review", "plug", "deploy"] {
        assert_eq!(state_of(&skills, name), SkillState::Disabled, "{name}");
    }
    let skills = hub.skills(&session_b).await;
    assert_eq!(state_of(&skills, "review"), SkillState::Disabled);
    assert_eq!(state_of(&skills, "plug"), SkillState::Disabled);
    assert_eq!(
        state_of(&skills, "deploy"),
        SkillState::Active,
        "a project skill is turned off in one workspace only"
    );

    // The user can still read a disabled skill to edit it, but an agent cannot.
    hub.direct(content_of("review", None)).await;
    let as_agent = hub
        .engine
        .handle_command(content_of("review", None), false)
        .await
        .expect("command");
    assert!(matches!(as_agent, CommandOutcome::Rejected { .. }));

    hub.accept(toggle("review", true, None)).await;
    hub.accept(toggle("deploy", true, Some(&a))).await;
    let skills = hub.skills(&session_a).await;
    assert_eq!(state_of(&skills, "review"), SkillState::Active);
    assert_eq!(state_of(&skills, "deploy"), SkillState::Active);
    assert_eq!(state_of(&skills, "plug"), SkillState::Disabled);
}

/// Asks for the skill `review`, and reports every request.
struct SkillLoader(mpsc::UnboundedSender<LlmRequest>);

impl LlmProvider for SkillLoader {
    fn kind(&self) -> LlmProviderKind {
        LlmProviderKind::Anthropic
    }

    fn stream<'a>(
        &'a self,
        request: LlmRequest,
        tx: mpsc::Sender<LlmStreamEvent>,
        _cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<(), LlmError>> + Send + 'a>> {
        Box::pin(async move {
            let asked = format!("{:?}", request.messages.last()).contains("ToolResult");
            let _ = self.0.send(request);
            let event = if asked {
                LlmStreamEvent::TextDelta("done".into())
            } else {
                LlmStreamEvent::ToolUseComplete {
                    gemini: None,
                    id: "skill".into(),
                    name: "load_skill".into(),
                    input: json!({ "name": "review" }),
                }
            };
            let _ = tx.send(event).await;
            let _ = tx.send(LlmStreamEvent::Done).await;
            Ok(())
        })
    }
}

#[tokio::test]
async fn a_disabled_skill_is_neither_offered_to_the_native_agent_nor_loadable() {
    let (tx, mut requests) = mpsc::unbounded_channel();
    let hub = Hub::with(|store, _, config_dir| {
        let mut registry = BackendRegistry::new();
        registry.register(Arc::new(NativeAgentBackend::with_provider_override(
            Arc::clone(store),
            LlmConfig::default(),
            config_dir.to_path_buf(),
            Arc::new(SkillLoader(tx)),
        )));
        registry
    });
    hub.direct(save("review", &skill("review", "SKILL-BODY-MARKER")))
        .await;
    let workspace = hub.folder("ws");
    let session = hub.session(&workspace, AutonomyMode::Supervised).await;
    for enabled in [true, false, true] {
        hub.accept(toggle("review", enabled, None)).await;
        hub.prompt(&session, "hello").await;
        let first = within("the first request", requests.recv())
            .await
            .expect("request");
        let second = within("the second request", requests.recv())
            .await
            .expect("request");
        assert_eq!(
            format!("{:?}", first.system).contains("`review`"),
            enabled,
            "offered"
        );
        assert_eq!(
            format!("{:?}", second.messages.last()).contains("SKILL-BODY-MARKER"),
            enabled,
            "loaded"
        );
    }
}

/// A repository with worktrees that belong to one session.
struct Repo {
    root: PathBuf,
    session_id: String,
    manager: WorktreeManager,
}

impl Repo {
    async fn new(hub: &Hub) -> Self {
        let root = hub.folder("repo");
        init_git_repo(&root);
        let session_id = hub.session(&root, AutonomyMode::Supervised).await;
        let manager =
            WorktreeManager::new(find_git(None, &root).expect("git"), root.clone()).expect("repo");
        Self {
            root,
            session_id,
            manager,
        }
    }

    fn worktree(&self, hub: &Hub, id: &str) -> WorktreeInfo {
        let info = self.manager.create("sess", id).expect("worktree");
        hub.store
            .insert_worktree(&WorktreeRecord {
                id: info.id.clone(),
                session_id: self.session_id.clone(),
                path: text(&info.path),
                branch: info.branch.clone(),
                base_oid: info.base_oid.clone(),
                status: WorktreeStatus::Active,
                created_at: 1,
            })
            .expect("record");
        info
    }
}

fn reason<'a>(kept: &'a [KeptWorktree], id: &str) -> &'a str {
    kept.iter()
        .find(|worktree| worktree.worktree_id == id)
        .map_or("not kept", |worktree| &worktree.reason)
}

#[tokio::test]
async fn disk_usage_and_orphan_worktree_cleanup_report_accurate_counts() {
    let hub = Hub::new();
    let repo = Repo::new(&hub).await;
    let shadows = hub.state_dir.join("shadows").join("one");
    std::fs::create_dir_all(&shadows).expect("shadows");
    std::fs::write(shadows.join("pack"), vec![0; 4096]).expect("shadow");
    let large = hub.folder("large");
    std::fs::write(large.join("file"), vec![0; 100_000]).expect("large");
    link_dir(&shadows.join("link"), &large);

    let clean = repo.worktree(&hub, "wt-clean");
    let merged = repo.worktree(&hub, "wt-merged");
    std::fs::write(merged.path.join("merged.txt"), "merged").expect("write");
    git(&merged.path, &["add", "."]);
    git(&merged.path, &["commit", "--quiet", "-m", "merged work"]);
    git(&repo.root, &["merge", "--quiet", &merged.branch]);

    let untracked = repo.worktree(&hub, "wt-untracked");
    std::fs::write(untracked.path.join("new.txt"), "wip").expect("write");
    let edited = repo.worktree(&hub, "wt-edited");
    std::fs::write(edited.path.join("README.md"), "changed\n").expect("write");
    let ignored = repo.worktree(&hub, "wt-ignored");
    std::fs::write(ignored.path.join("notes.log"), "notes").expect("write");
    let unmerged = repo.worktree(&hub, "wt-unmerged");
    std::fs::write(unmerged.path.join("feature.txt"), "feature").expect("write");
    git(&unmerged.path, &["add", "."]);
    git(
        &unmerged.path,
        &["commit", "--quiet", "-m", "unmerged work"],
    );

    // Not made by Zeal, whatever it looks like.
    let stranger = repo.manager.create("sess", "stranger").expect("stranger");

    match hub
        .direct(ClientCommand::GetDiskUsage {
            workspace_root: text(&repo.root),
        })
        .await
    {
        ServerEvent::DiskUsageReportEvent { report } => {
            assert!(report.db_bytes > 0);
            assert_eq!(report.shadow_bytes, 4096, "links are not followed");
            assert_eq!(report.worktree_count, 6);
        }
        other => panic!("expected DiskUsageReportEvent, got {other:?}"),
    }

    let mut rx = hub.engine.subscribe_broadcast();
    let (removed, kept) = hub.clean_up(&repo.root).await;
    assert_eq!((removed, kept.len()), (2, 4), "{kept:?}");
    let mut announced = Vec::new();
    while let Ok(envelope) = rx.try_recv() {
        if let ServerEvent::WorktreeStatusChanged { worktree } = envelope.event {
            assert_eq!(envelope.session_id, repo.session_id);
            assert_eq!(worktree.status, WorktreeStatus::Discarded);
            announced.push(worktree.id);
        }
    }
    announced.sort();
    assert_eq!(announced, ["wt-clean", "wt-merged"]);
    for info in [&clean, &merged] {
        assert!(!info.path.exists(), "{} is still there", info.id);
        assert_eq!(
            hub.store.get_worktree(&info.id).expect("record").status,
            WorktreeStatus::Discarded
        );
    }
    for id in ["wt-untracked", "wt-edited"] {
        assert!(reason(&kept, id).contains("not committed"), "{kept:?}");
    }
    assert!(reason(&kept, "wt-ignored").contains("ignores"), "{kept:?}");
    assert!(
        reason(&kept, "wt-unmerged").contains("not merged"),
        "{kept:?}"
    );
    for info in [&untracked, &edited, &ignored, &unmerged, &stranger] {
        assert!(info.path.exists(), "{} is gone", info.id);
    }

    assert_eq!(hub.clean_up(&repo.root).await.0, 0, "nothing new to remove");
}

#[tokio::test]
async fn cleanup_keeps_worktrees_that_a_task_or_link_uses() {
    let hub = Hub::new();
    let repo = Repo::new(&hub).await;
    let in_task = repo.worktree(&hub, "wt-task");
    hub.store
        .insert_task(&zeal_core::TaskRecord {
            id: "task".to_string(),
            workspace_id: hub
                .store
                .ensure_workspace(&text(&repo.root))
                .expect("workspace"),
            workspace_root: text(&repo.root),
            prompt: "keep my worktree".to_string(),
            backend: None,
            model: None,
            acp_agent: None,
            isolation: TaskIsolation::Worktree,
            autonomy_mode: AutonomyMode::Supervised,
            verification_gate: None,
            status: zeal_protocol::TaskStatus::Parked,
            session_id: Some(repo.session_id.clone()),
            worktree_id: Some(in_task.id.clone()),
            error: None,
            created_at: 1,
            finished_at: None,
        })
        .expect("task");

    // The folder was moved away, and a link stands in its place.
    let linked = repo.worktree(&hub, "wt-linked");
    let elsewhere = hub.dir.path().join("elsewhere");
    std::fs::rename(&linked.path, &elsewhere).expect("move");
    link_dir(&linked.path, &elsewhere);

    let (removed, kept) = hub.clean_up(&repo.root).await;
    assert_eq!(removed, 0);
    assert!(reason(&kept, "wt-task").contains("task"), "{kept:?}");
    assert!(reason(&kept, "wt-linked").contains("link"), "{kept:?}");
    assert!(in_task.path.exists());
    assert!(elsewhere.join("README.md").exists());
}

#[tokio::test]
async fn cleanup_keeps_worktrees_of_a_running_review_and_of_a_working_session() {
    let (author, mut turns, gate) = Gated::new(BackendKind::Claude);
    let (reviewer, mut reviews, reviewer_gate) = Gated::new(BackendKind::Codex);
    let hub = Hub::with(|_, _, _| {
        let mut registry = BackendRegistry::new();
        registry.register(author);
        registry.register(reviewer);
        registry
    });
    let repo = Repo::new(&hub).await;
    let info = repo.worktree(&hub, "wt-review");

    let review = tokio::spawn({
        let engine = Arc::clone(&hub.engine);
        let command = ClientCommand::RequestCrossReview {
            session_id: repo.session_id.clone(),
            worktree_id: info.id.clone(),
            reviewer_backend: Some(BackendKind::Codex),
            reviewer_model: None,
        };
        async move { engine.handle_command(command, true).await }
    });
    within("the review", reviews.recv()).await.expect("review");
    let (removed, kept) = hub.clean_up(&repo.root).await;
    assert_eq!(removed, 0);
    assert!(reason(&kept, "wt-review").contains("review"), "{kept:?}");
    reviewer_gate.send(true).expect("open the gate");
    within("the review result", review)
        .await
        .expect("join")
        .expect("review");

    let session = repo.session_id.clone();
    let mut rx = hub.engine.subscribe_broadcast();
    hub.prompt(&session, "work").await;
    within("the turn", turns.recv()).await.expect("turn");
    let (removed, kept) = hub.clean_up(&repo.root).await;
    assert_eq!(removed, 0);
    assert!(
        reason(&kept, "wt-review").contains("is using it"),
        "{kept:?}"
    );
    assert!(info.path.exists());

    gate.send(true).expect("open the gate");
    event_where(
        &mut rx,
        |event| matches!(event, ServerEvent::AgentStateChanged { state } if state == "idle"),
    )
    .await;
    let (removed, kept) = hub.clean_up(&repo.root).await;
    assert_eq!((removed, kept.len()), (1, 0), "{kept:?}");
    assert!(!info.path.exists());
}

#[tokio::test]
async fn cleanup_keeps_a_worktree_that_is_the_workspace_of_another_session() {
    let (agent, mut turns, gate) = Gated::new(BackendKind::Claude);
    let hub = Hub::with(|_, _, _| {
        let mut registry = BackendRegistry::new();
        registry.register(agent);
        registry
    });
    let repo = Repo::new(&hub).await;
    let info = repo.worktree(&hub, "wt-root");
    let inside = info.path.join("src");
    std::fs::create_dir_all(&inside).expect("folder");

    let session = hub.session(&inside, AutonomyMode::Supervised).await;
    let mut rx = hub.engine.subscribe_broadcast();
    hub.prompt(&session, "work").await;
    within("the turn", turns.recv()).await.expect("turn");
    let (removed, kept) = hub.clean_up(&repo.root).await;
    assert_eq!(removed, 0);
    assert!(
        reason(&kept, "wt-root").contains("working in it"),
        "{kept:?}"
    );
    assert!(inside.exists());

    gate.send(true).expect("open the gate");
    event_where(
        &mut rx,
        |event| matches!(event, ServerEvent::AgentStateChanged { state } if state == "idle"),
    )
    .await;
    let (removed, kept) = hub.clean_up(&repo.root).await;
    assert_eq!((removed, kept.len()), (1, 0), "{kept:?}");
}

#[tokio::test]
async fn cleanup_keeps_a_worktree_with_an_open_terminal() {
    let hub = Hub::new();
    let repo = Repo::new(&hub).await;
    let info = repo.worktree(&hub, "wt-terminal");
    let session = hub.session(&info.path, AutonomyMode::Supervised).await;
    hub.direct(ClientCommand::StartTerminal {
        session_id: session.clone(),
        cols: 80,
        rows: 24,
    })
    .await;
    let (removed, kept) = hub.clean_up(&repo.root).await;
    assert_eq!(removed, 0);
    assert!(
        reason(&kept, "wt-terminal").contains("working in it"),
        "{kept:?}"
    );
    hub.send(ClientCommand::CloseTerminal {
        session_id: session,
    })
    .await;
}

#[tokio::test]
async fn settings_and_audit_log_are_refused_to_child_processes() {
    let hub = Hub::new();
    let workspace = hub.folder("ws");
    let session = hub.session(&workspace, AutonomyMode::Supervised).await;
    hub.store
        .record_permission_audit(&PermissionAuditRecord {
            id: "audit".to_string(),
            session_id: session.clone(),
            agent_id: None,
            backend: "claude".to_string(),
            tool_name: "Bash".to_string(),
            args_json: "{\"command\":\"cargo test\"}".to_string(),
            decision: PermissionDecision::AllowOnce,
            rule_matched: "user_approved".to_string(),
            decided_by: "user".to_string(),
            created_at: 1_766_600_000,
        })
        .expect("audit");
    let audit = || ClientCommand::GetAuditLog {
        session_id: Some(session.clone()),
        limit: 10,
    };

    for command in [
        ClientCommand::GetSettings,
        audit(),
        update("", None),
        save("review", &skill("review", "Body")),
        toggle("review", false, None),
        ClientCommand::CleanupOrphanWorktrees {
            workspace_root: text(&workspace),
        },
        ClientCommand::GetGitPreferences {
            workspace_root: text(&workspace),
        },
        ClientCommand::SetRepoPullDiscovery {
            owner: "Acme".to_string(),
            repo: "Zeal".to_string(),
            policy: zeal_protocol::PullDiscoveryPolicy::On,
        },
    ] {
        let outcome = hub
            .engine
            .handle_command(command, false)
            .await
            .expect("command");
        assert!(
            matches!(outcome, CommandOutcome::Rejected { .. }),
            "{outcome:?}"
        );
    }
    match hub.direct(audit()).await {
        ServerEvent::AuditLogReport { entries } => {
            assert_eq!(entries.len(), 1);
            assert_eq!(
                (entries[0].id.as_str(), entries[0].tool_name.as_str()),
                ("audit", "Bash")
            );
        }
        other => panic!("expected AuditLogReport, got {other:?}"),
    }
}

#[tokio::test]
async fn setup_status_persists_preserves_keys_and_ignores_project_override() {
    use zeal_core::config::{SetupStatus, ZealConfig, set_setup_status_toml};
    use zeal_core::trust::WorkspaceTrust;

    let hub = Hub::new();
    let config_path = hub.config_dir.join("config.toml");

    // 1. Absent key means undecided (None) and has_prior_sessions == false.
    let ServerEvent::SettingsSnapshot {
        raw_toml,
        sha256: initial_sha,
        setup_status,
        has_prior_sessions,
        provider_health,
        ..
    } = hub.direct(ClientCommand::GetSettings).await
    else {
        panic!("expected SettingsSnapshot");
    };
    assert_eq!(setup_status, None);
    assert!(!has_prior_sessions);
    assert!(!provider_health.is_empty());
    assert!(
        provider_health
            .iter()
            .filter(|e| e.backend != zeal_protocol::BackendKind::Native)
            .all(|e| !matches!(e.status, zeal_protocol::ProviderHealthStatus::Ready)),
        "CLI executable presence must never report Ready"
    );

    // 2. Saving setup_status preserves unrelated keys and comments.
    let base = "# user comment\n[logging]\nlevel = \"warn\"\n";
    let with_status = set_setup_status_toml(base, SetupStatus::Dismissed).expect("set status");
    assert!(with_status.contains("# user comment"));
    assert!(with_status.contains("level = \"warn\""));
    assert!(with_status.contains("setup_status = \"dismissed\""));
    hub.accept(update(raw_toml.expose(), Some(initial_sha.clone())))
        .await;
    let saved_raw = set_setup_status_toml(base, SetupStatus::Complete).expect("complete");
    hub.accept(update(&saved_raw, Some(initial_sha.clone())))
        .await;
    let ServerEvent::SettingsSnapshot {
        sha256: updated_sha,
        setup_status,
        ..
    } = hub.direct(ClientCommand::GetSettings).await
    else {
        panic!("expected SettingsSnapshot");
    };
    assert_eq!(setup_status, Some(SetupStatus::Complete));

    // 3. Stale write is rejected without overwriting persisted status.
    let outcome = hub
        .engine
        .handle_command(update(&with_status, Some(initial_sha)), true)
        .await
        .expect("stale update");
    assert!(matches!(outcome, CommandOutcome::Rejected { .. }));
    let persisted = std::fs::read_to_string(&config_path).expect("read config");
    assert!(persisted.contains("setup_status = \"complete\""));
    assert!(ZealConfig::parse(&config_path, &persisted).is_ok());

    // 4. Malformed config on disk is reported as a problem and not overwritten.
    let broken = "[desktop]\nsetup_status = \"invalid_value\"\n";
    std::fs::write(&config_path, broken).expect("write broken");
    let ServerEvent::SettingsSnapshot {
        raw_toml, problem, ..
    } = hub.direct(ClientCommand::GetSettings).await
    else {
        panic!("expected SettingsSnapshot");
    };
    assert!(problem.is_some());
    assert_eq!(raw_toml.expose(), broken);
    assert_eq!(
        std::fs::read_to_string(&config_path).expect("read broken"),
        broken
    );
    assert!(set_setup_status_toml("[desktop\nbroken", SetupStatus::Complete).is_err());

    // 5. Creating a session flips has_prior_sessions to true.
    let ws = hub.dir.path().join("proj");
    std::fs::create_dir_all(&ws).expect("mkdir proj");
    hub.session(&ws, AutonomyMode::Supervised).await;
    let ServerEvent::SettingsSnapshot {
        has_prior_sessions, ..
    } = hub.direct(ClientCommand::GetSettings).await
    else {
        panic!("expected SettingsSnapshot");
    };
    assert!(has_prior_sessions);

    // 6. Project .zeal/config.toml cannot override [desktop] setup_status.
    std::fs::create_dir_all(ws.join(".zeal")).expect("mkdir .zeal");
    std::fs::write(
        ws.join(".zeal/config.toml"),
        "[desktop]\nsetup_status = \"dismissed\"\n",
    )
    .expect("write project config");
    let review = WorkspaceTrust::evaluate(&hub.store, &ws.to_string_lossy());
    assert!(
        review
            .notices
            .iter()
            .any(|n| n.contains("[desktop]") && n.contains("ignored")),
        "expected project [desktop] override to be ignored: {:?}",
        review.notices
    );
    // And updated_sha is valid for normal config saves.
    assert!(!updated_sha.is_empty());
}

struct FailingSecretStore;

impl SecretStore for FailingSecretStore {
    fn get_api_key(&self, _provider: LlmProviderKind) -> Result<Option<SecretString>, LlmError> {
        Err(LlmError::Keyring("keychain locked".to_string()))
    }

    fn set_api_key(&self, _provider: LlmProviderKind, _key: &SecretString) -> Result<(), LlmError> {
        Err(LlmError::Keyring("keychain locked".to_string()))
    }

    fn delete_api_key(&self, _provider: LlmProviderKind) -> Result<(), LlmError> {
        Err(LlmError::Keyring("keychain locked".to_string()))
    }

    fn get_named(&self, _name: &str) -> Result<Option<SecretString>, LlmError> {
        Err(LlmError::Keyring("keychain locked".to_string()))
    }

    fn set_named(&self, _name: &str, _value: &SecretString) -> Result<(), LlmError> {
        Err(LlmError::Keyring("keychain locked".to_string()))
    }

    fn delete_named(&self, _name: &str) -> Result<(), LlmError> {
        Err(LlmError::Keyring("keychain locked".to_string()))
    }
}

fn hub_with_secrets(secrets: Arc<dyn SecretStore>) -> Hub {
    let dir = TempDir::new().expect("temp dir");
    let config_dir = dir.path().join("config");
    let state_dir = dir.path().join("state");
    std::fs::create_dir_all(&config_dir).expect("config dir");
    std::fs::create_dir_all(&state_dir).expect("state dir");
    let store = Arc::new(EventStore::open(&state_dir.join("zeal.db")).expect("open store"));
    let config = LiveConfig::new(ZealConfig::default());
    let engine = CoreEngine::with_shared_store(
        Arc::clone(&store),
        config,
        state_dir.clone(),
        BackendRegistry::echo_only(),
        BackendKind::Echo,
    )
    .with_extensions(config_dir.clone(), secrets);
    Hub {
        dir,
        config_dir,
        state_dir,
        store,
        secrets: Arc::new(InMemorySecretStore::new()),
        engine: Arc::new(engine),
    }
}

#[tokio::test]
async fn hub_edit_conflict() {
    let hub = Hub::new();
    let config_path = hub.config_dir.join("config.toml");
    let initial = concat!(
        "# global user comment\n",
        "[appearance]\n",
        "theme = \"dark\"\n",
        "\n",
        "[mcp.servers.keep]\n",
        "url = \"https://keep.example.com/mcp\"\n",
        "\n",
        "[mcp.servers.drop-me]\n",
        "url = \"https://drop.example.com/mcp\"\n",
        "\n",
        "[mcp.servers.drop-me.headers]\n",
        "X-Test = \"1\"\n",
        "\n",
        "[plugins.github]\n",
        "url = \"https://github.example.com/mcp\"\n",
        "bearer_from = \"secret:custom_gh\"\n",
    );
    std::fs::write(&config_path, initial).expect("write initial config");

    // Seed a valid local plugin and a broken neighbor.
    let good_dir = hub.config_dir.join("plugins").join("local-good");
    std::fs::create_dir_all(&good_dir).expect("good plugin dir");
    let good_manifest = good_dir.join("plugin.toml");
    std::fs::write(
        &good_manifest,
        "id = \"local-good\"\nname = \"Local Good\"\n\n[server]\nurl = \"https://good.example.com/mcp\"\n",
    )
    .expect("write good manifest");

    let bad_dir = hub.config_dir.join("plugins").join("broken-one");
    std::fs::create_dir_all(&bad_dir).expect("bad plugin dir");
    std::fs::write(bad_dir.join("plugin.toml"), "id = [broken").expect("write bad manifest");

    // Project MCP server must never be removable via RemoveGlobalMcp.
    let ws = hub.folder("proj");
    std::fs::create_dir_all(ws.join(".zeal")).expect("mkdir .zeal");
    std::fs::write(
        ws.join(".zeal/config.toml"),
        "[mcp.servers.proj-only]\nurl = \"https://proj.example.com/mcp\"\n",
    )
    .expect("write project config");
    let sid = hub.session(&ws, AutonomyMode::Supervised).await;

    let ServerEvent::ConnectionsSnapshot { revision, .. } = hub
        .direct(ClientCommand::GetConnections {
            request_id: 1,
            session_id: Some(sid.clone()),
        })
        .await
    else {
        panic!("expected ConnectionsSnapshot");
    };

    // 1. Stale revision -> failed, byte-for-byte unchanged.
    let res = hub
        .direct(ClientCommand::UpdateConnection {
            request_id: 2,
            action: ConnectionMutation::EnablePlugin {
                id: "github".to_string(),
            },
            expected_revision: "stale-rev".to_string(),
        })
        .await;
    assert!(
        matches!(&res, ServerEvent::ConnectionActionFailed { request_id: 2, reason } if reason.contains("changed")),
        "expected stale revision failure, got {res:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&config_path).expect("read"),
        initial
    );

    // 2. Modified local manifest on disk invalidates previous revision.
    std::fs::write(
        &good_manifest,
        "id = \"local-good\"\nname = \"Local Good v2\"\n\n[server]\nurl = \"https://good.example.com/mcp\"\n",
    )
    .expect("update manifest");
    let res = hub
        .direct(ClientCommand::UpdateConnection {
            request_id: 3,
            action: ConnectionMutation::EnablePlugin {
                id: "github".to_string(),
            },
            expected_revision: revision.clone(),
        })
        .await;
    assert!(
        matches!(&res, ServerEvent::ConnectionActionFailed { request_id: 3, reason } if reason.contains("changed")),
        "expected manifest revision mismatch, got {res:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&config_path).expect("read"),
        initial
    );

    // Refresh revision after manifest change.
    let ServerEvent::ConnectionsSnapshot { revision, .. } = hub
        .direct(ClientCommand::GetConnections {
            request_id: 4,
            session_id: Some(sid.clone()),
        })
        .await
    else {
        panic!("expected ConnectionsSnapshot");
    };

    // 3. Invalid/nonexistent/broken targets -> failed, byte-for-byte unchanged.
    for (req_id, action) in [
        (
            5,
            ConnectionMutation::EnablePlugin {
                id: "does-not-exist".to_string(),
            },
        ),
        (
            6,
            ConnectionMutation::EnablePlugin {
                id: "broken-one".to_string(),
            },
        ),
        (
            7,
            ConnectionMutation::RemoveGlobalMcp {
                name: "proj-only".to_string(),
            },
        ),
        (
            8,
            ConnectionMutation::RemoveGlobalMcp {
                name: "project-proj-only".to_string(),
            },
        ),
    ] {
        let res = hub
            .direct(ClientCommand::UpdateConnection {
                request_id: req_id,
                action,
                expected_revision: revision.clone(),
            })
            .await;
        assert!(
            matches!(res, ServerEvent::ConnectionActionFailed { request_id, .. } if request_id == req_id),
            "expected failure for req {req_id}, got {res:?}"
        );
        assert_eq!(
            std::fs::read_to_string(&config_path).expect("read"),
            initial
        );
    }

    // 4. Write failure (locked file on Windows, read-only dir on Unix) -> byte-for-byte unchanged.
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let _lock = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1) // FILE_SHARE_READ only: read succeeds, rename fails
            .open(&config_path)
            .expect("lock config.toml");
        let res = hub
            .direct(ClientCommand::UpdateConnection {
                request_id: 9,
                action: ConnectionMutation::EnablePlugin {
                    id: "github".to_string(),
                },
                expected_revision: revision.clone(),
            })
            .await;
        assert!(
            matches!(&res, ServerEvent::ConnectionActionFailed { request_id: 9, reason } if !reason.contains("changed")),
            "expected write failure, got {res:?}"
        );
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let orig = std::fs::metadata(&hub.config_dir)
            .expect("meta")
            .permissions();
        let mut ro = orig.clone();
        ro.set_mode(0o555);
        std::fs::set_permissions(&hub.config_dir, ro).expect("chmod ro");
        let res = hub
            .direct(ClientCommand::UpdateConnection {
                request_id: 9,
                action: ConnectionMutation::EnablePlugin {
                    id: "github".to_string(),
                },
                expected_revision: revision.clone(),
            })
            .await;
        std::fs::set_permissions(&hub.config_dir, orig).expect("restore perms");
        assert!(matches!(
            res,
            ServerEvent::ConnectionActionFailed { request_id: 9, .. }
        ));
    }
    assert_eq!(
        std::fs::read_to_string(&config_path).expect("read"),
        initial
    );

    // 5. CheckConnectionSetup distinguishes Missing vs Present, never leaks secrets,
    // and rejects invalid/project/nonexistent keys.
    for (req_id, key) in [
        (
            10,
            ConnectionKey {
                source: ConnectionSourceKind::InvalidPlugin,
                id: "broken-one".to_string(),
            },
        ),
        (
            11,
            ConnectionKey {
                source: ConnectionSourceKind::ProjectMcp,
                id: "proj-only".to_string(),
            },
        ),
        (
            12,
            ConnectionKey {
                source: ConnectionSourceKind::InstalledPlugin,
                id: "missing".to_string(),
            },
        ),
    ] {
        let res = hub
            .direct(ClientCommand::CheckConnectionSetup {
                request_id: req_id,
                key,
                expected_revision: revision.clone(),
            })
            .await;
        assert!(
            matches!(res, ServerEvent::ConnectionActionFailed { request_id, .. } if request_id == req_id),
            "expected failure for check {req_id}, got {res:?}"
        );
    }

    let res13 = hub
        .direct(ClientCommand::CheckConnectionSetup {
            request_id: 13,
            key: ConnectionKey {
                source: ConnectionSourceKind::BuiltinPreset,
                id: "github".to_string(),
            },
            expected_revision: revision.clone(),
        })
        .await;
    let ServerEvent::ConnectionSetupChecked {
        request_id: 13,
        prerequisites,
        ready_to_connect,
        ..
    } = res13
    else {
        panic!("expected ConnectionSetupChecked, got {res13:?}");
    };
    assert!(!ready_to_connect);
    assert_eq!(prerequisites.len(), 1);
    assert_eq!(prerequisites[0].requirement.name, "custom_gh");
    assert_eq!(
        prerequisites[0].status,
        ConnectionRequirementStatus::Missing
    );

    let sentinel = "SUPER_SECRET_SENTINEL_XYZ_987";
    hub.secrets
        .set_named("custom_gh", &SecretString::new(sentinel.to_string()))
        .expect("store secret");
    let checked = hub
        .direct(ClientCommand::CheckConnectionSetup {
            request_id: 14,
            key: ConnectionKey {
                source: ConnectionSourceKind::BuiltinPreset,
                id: "github".to_string(),
            },
            expected_revision: revision.clone(),
        })
        .await;
    let checked_json = serde_json::to_string(&checked).expect("serialize");
    assert!(
        !checked_json.contains(sentinel),
        "secret leaked: {checked_json}"
    );
    let ServerEvent::ConnectionSetupChecked {
        request_id: 14,
        prerequisites,
        ready_to_connect,
        ..
    } = checked
    else {
        panic!("expected ConnectionSetupChecked");
    };
    assert!(ready_to_connect);
    assert_eq!(
        prerequisites[0].status,
        ConnectionRequirementStatus::Present
    );

    // Unavailable secret store check.
    let broken_hub = hub_with_secrets(Arc::new(FailingSecretStore));
    let ServerEvent::ConnectionsSnapshot {
        revision: broken_rev,
        ..
    } = broken_hub
        .direct(ClientCommand::GetConnections {
            request_id: 15,
            session_id: None,
        })
        .await
    else {
        panic!("expected ConnectionsSnapshot");
    };
    let ServerEvent::ConnectionSetupChecked {
        request_id: 16,
        prerequisites,
        ready_to_connect,
        ..
    } = broken_hub
        .direct(ClientCommand::CheckConnectionSetup {
            request_id: 16,
            key: ConnectionKey {
                source: ConnectionSourceKind::BuiltinPreset,
                id: "github".to_string(),
            },
            expected_revision: broken_rev,
        })
        .await
    else {
        panic!("expected ConnectionSetupChecked");
    };
    assert!(!ready_to_connect);
    assert_eq!(
        prerequisites[0].status,
        ConnectionRequirementStatus::Unavailable
    );

    // 6. Valid EnablePlugin / DisablePlugin patches only plugins.<id>.enabled.
    let ServerEvent::ConnectionUpdated {
        request_id: 17,
        revision: rev_after_enable,
        ..
    } = hub
        .direct(ClientCommand::UpdateConnection {
            request_id: 17,
            action: ConnectionMutation::EnablePlugin {
                id: "github".to_string(),
            },
            expected_revision: revision,
        })
        .await
    else {
        panic!("expected ConnectionUpdated");
    };
    let enabled_text = std::fs::read_to_string(&config_path).expect("read");
    assert!(enabled_text.contains("# global user comment"));
    assert!(enabled_text.contains("[appearance]\ntheme = \"dark\""));
    assert!(enabled_text.contains("[mcp.servers.keep]\nurl = \"https://keep.example.com/mcp\""));
    assert!(enabled_text.contains("url = \"https://github.example.com/mcp\""));
    assert!(enabled_text.contains("bearer_from = \"secret:custom_gh\""));
    assert!(enabled_text.contains("enabled = true"));

    let ServerEvent::ConnectionUpdated {
        request_id: 18,
        revision: rev_after_disable,
        note: Some(_),
        ..
    } = hub
        .direct(ClientCommand::UpdateConnection {
            request_id: 18,
            action: ConnectionMutation::DisablePlugin {
                id: "github".to_string(),
            },
            expected_revision: rev_after_enable,
        })
        .await
    else {
        panic!("expected ConnectionUpdated");
    };
    let disabled_text = std::fs::read_to_string(&config_path).expect("read");
    assert!(disabled_text.contains("enabled = false"));
    assert!(disabled_text.contains("bearer_from = \"secret:custom_gh\""));
    assert!(disabled_text.contains("# global user comment"));

    // 7. Valid RemoveGlobalMcp removes only [mcp.servers.drop-me] and its subtables.
    let ServerEvent::ConnectionUpdated {
        request_id: 19,
        note: Some(_),
        ..
    } = hub
        .direct(ClientCommand::UpdateConnection {
            request_id: 19,
            action: ConnectionMutation::RemoveGlobalMcp {
                name: "drop-me".to_string(),
            },
            expected_revision: rev_after_disable,
        })
        .await
    else {
        panic!("expected ConnectionUpdated");
    };
    let removed_text = std::fs::read_to_string(&config_path).expect("read");
    assert!(removed_text.contains("# global user comment"));
    assert!(removed_text.contains("[appearance]\ntheme = \"dark\""));
    assert!(removed_text.contains("[mcp.servers.keep]\nurl = \"https://keep.example.com/mcp\""));
    assert!(!removed_text.contains("drop-me"));
    assert!(!removed_text.contains("X-Test"));
    assert!(removed_text.contains("[plugins.github]"));
}

#[tokio::test]
async fn a_chosen_worktree_folder_is_checked_and_never_silently_replaced() {
    let hub = Hub::new();
    let repo = Repo::new(&hub).await;
    let old = repo.worktree(&hub, "old");
    let root = hub.folder("worktrees");
    let config_path = hub.config_dir.join("config.toml");
    let with_root =
        |root: &Path| format!("[worktrees]\nroot = {}\n", toml::Value::String(text(root)));
    let create = || ClientCommand::CreateWorktree {
        session_id: repo.session_id.clone(),
        label: None,
        base: None,
    };

    hub.update("[logging]\nlevel = \"info\"\n").await;
    let before = std::fs::read(&config_path).expect("config");
    let inside = repo.root.join("sub");
    std::fs::create_dir(&inside).expect("folder");
    for bad in [&inside, &hub.state_dir, &root.join("missing")] {
        let outcome = hub.send(update(&with_root(bad), None)).await;
        assert!(
            matches!(outcome, CommandOutcome::Rejected { .. }),
            "{outcome:?}"
        );
    }
    assert_eq!(std::fs::read(&config_path).expect("config"), before);

    // Agent files above the folder as written count, also when it is a link.
    let outer = hub.folder("outer");
    std::fs::write(outer.join(".mcp.json"), "{}").expect("agent file");
    link_dir(&outer.join("link"), &root);
    hub.update(&with_root(&outer.join("link"))).await;
    let CommandOutcome::Rejected { reason } = hub.send(create()).await else {
        panic!("expected a rejection");
    };
    assert!(reason.contains(".mcp.json"), "{reason}");

    hub.update(&with_root(&root)).await;
    let ServerEvent::WorktreeStatusChanged { worktree } = hub.direct(create()).await else {
        panic!("expected a worktree");
    };
    let chosen = std::fs::canonicalize(&root).expect("root");
    assert!(
        std::fs::canonicalize(&worktree.path)
            .expect("worktree")
            .starts_with(chosen)
    );
    let modified = || std::fs::metadata(&root).and_then(|meta| meta.modified());
    let before_reading = modified().expect("time");
    let ServerEvent::GitPreferences { worktrees, .. } = hub
        .direct(ClientCommand::GetGitPreferences {
            workspace_root: text(&repo.root),
        })
        .await
    else {
        panic!("expected preferences");
    };
    assert_eq!(worktrees.configured_root, Some(text(&root)));
    assert_eq!(worktrees.problem, None);
    assert_eq!(
        modified().expect("time"),
        before_reading,
        "reading the settings wrote into the folder"
    );

    // Worktrees of both locations are cleaned up.
    let cleaned = hub
        .direct(ClientCommand::CleanupOrphanWorktrees {
            workspace_root: text(&repo.root),
        })
        .await;
    let ServerEvent::OrphanWorktreesCleaned { removed, .. } = cleaned else {
        panic!("expected a cleanup, got {cleaned:?}");
    };
    assert_eq!(removed, 2);
    assert!(!old.path.exists() && !Path::new(&worktree.path).exists());

    // The folder disappears, as an unplugged drive would.
    std::fs::remove_dir_all(&root).expect("remove root");
    std::fs::remove_dir_all(repo.root.join(".zeal")).expect("remove default folder");
    let CommandOutcome::Rejected { reason } = hub.send(create()).await else {
        panic!("expected a rejection");
    };
    assert!(reason.contains("not available"), "{reason}");
    assert!(!repo.root.join(".zeal").exists());
    hub.update(&format!(
        "[logging]\nlevel = \"debug\"\n{}",
        with_root(&root)
    ))
    .await;

    // A worktree that was swapped for a link refuses the turn.
    hub.update("").await;
    let ServerEvent::WorktreeStatusChanged { worktree } = hub.direct(create()).await else {
        panic!("expected a worktree");
    };
    let path = PathBuf::from(&worktree.path);
    let moved = hub.dir.path().join("moved");
    std::fs::rename(&path, &moved).expect("move");
    link_dir(&path, &moved);
    let outcome = hub
        .send(ClientCommand::SendPrompt {
            session_id: repo.session_id.clone(),
            content: "hi".to_string(),
        })
        .await;
    let CommandOutcome::Rejected { reason } = outcome else {
        panic!("expected a rejection, got {outcome:?}");
    };
    assert!(reason.contains("link"), "{reason}");
}

const CODEX_OFF: &str = "[providers]\ndisabled = [\"codex\"]\n";

#[allow(clippy::type_complexity)]
fn gated_codex() -> (
    impl FnOnce(&Arc<EventStore>, &LiveConfig, &Path) -> BackendRegistry,
    mpsc::UnboundedReceiver<Started>,
    watch::Sender<bool>,
) {
    let (codex, started, gate) = Gated::new(BackendKind::Codex);
    let (claude, _, _) = Gated::new(BackendKind::Claude);
    let registry = |_: &Arc<EventStore>, _: &LiveConfig, _: &Path| {
        let mut registry = BackendRegistry::new();
        registry.register(codex);
        registry.register(claude);
        registry.register(Gated::new(BackendKind::Native).0);
        registry
    };
    (registry, started, gate)
}

fn on(session_id: &str, backend: BackendKind, effort: Option<&str>) -> ClientCommand {
    ClientCommand::SetSessionBackend {
        session_id: session_id.to_string(),
        backend,
        model: None,
        acp_agent: None,
        reasoning_effort: effort.map(str::to_string),
    }
}

fn task(workspace: &Path, prompt: &str, backend: Option<BackendKind>) -> ClientCommand {
    ClientCommand::EnqueueTask {
        workspace_root: text(workspace),
        prompt: prompt.to_string(),
        backend,
        model: None,
        acp_agent: None,
        isolation: TaskIsolation::Local,
        autonomy_mode: AutonomyMode::AutoWorkspace,
        verification_gate: None,
    }
}

#[tokio::test]
async fn a_turned_off_provider_takes_no_new_chat_but_keeps_existing_ones() {
    let (registry, mut started, gate) = gated_codex();
    gate.send(true).expect("open the gate");
    let hub = Hub::with(registry);
    let workspace = hub.folder("ws");
    let mut rx = hub.engine.subscribe_broadcast();
    let existing = hub.session(&workspace, AutonomyMode::Supervised).await;
    hub.accept(on(&existing, BackendKind::Codex, None)).await;
    hub.prompt(&existing, "one").await;
    event_where(&mut rx, |event| {
        matches!(event, ServerEvent::TurnSummary { .. })
    })
    .await;

    let fresh = hub.session(&workspace, AutonomyMode::Supervised).await;
    hub.accept(on(&fresh, BackendKind::Codex, None)).await;
    hub.update(CODEX_OFF).await;
    let message = |session_id: &str| ClientCommand::SendMessage {
        session_id: session_id.to_string(),
        content: "hello".to_string(),
    };
    assert!(hub.reject(message(&fresh)).await.contains("turned off"));
    assert!(!hub.store.has_user_message(&fresh).expect("events"));
    // Changing effort on the current provider is allowed, moving to it is not.
    hub.accept(on(&fresh, BackendKind::Codex, Some("high")))
        .await;
    hub.accept(on(&fresh, BackendKind::Claude, None)).await;
    assert!(
        hub.reject(on(&fresh, BackendKind::Codex, None))
            .await
            .contains("turned off")
    );
    hub.accept(on(&existing, BackendKind::Codex, Some("low")))
        .await;

    hub.update(
        "[providers]\ndisabled = [\"codex\", \"acp/first\", \"native/anthropic\"]\n\
         [acp.agents.first]\ncommand = \"zeal-missing\"\n\
         [acp.agents.second]\ncommand = \"zeal-missing\"\n",
    )
    .await;
    let acp = hub.session(&workspace, AutonomyMode::Supervised).await;
    let agent = |name: &str| ClientCommand::SetSessionBackend {
        session_id: acp.clone(),
        backend: BackendKind::Acp,
        model: None,
        acp_agent: Some(name.to_string()),
        reasoning_effort: None,
    };
    assert!(hub.reject(agent("first")).await.contains("turned off"));
    hub.accept(agent("second")).await;
    let side = ClientCommand::SendSideChatMessage {
        session_id: fresh.clone(),
        content: "why?".to_string(),
        fresh: true,
        thread_id: None,
        quote: None,
        target: None,
    };
    assert!(hub.reject(side).await.contains("Anthropic API"));
    let stored = hub.store.events_since(&fresh, 0).expect("events");
    assert!(
        !stored
            .iter()
            .any(|e| matches!(e.event, ServerEvent::SideChatQuestion { .. }))
    );
    let two_off = "[providers]\ndisabled = [\"codex\", \"acp/first\"]\n\
         [acp.agents.first]\ncommand = \"zeal-missing\"\n\
         [acp.agents.second]\ncommand = \"zeal-missing\"\n";
    hub.update(two_off).await;

    let (registry, mut restarted, gate) = gated_codex();
    gate.send(true).expect("open the gate");
    let hub = hub.reopen(registry);
    let other = hub.session(&workspace, AutonomyMode::Supervised).await;
    assert!(
        hub.reject(on(&other, BackendKind::Codex, None))
            .await
            .contains("turned off")
    );
    assert!(hub.reject(agent("first")).await.contains("turned off"));
    hub.accept(agent("second")).await;
    hub.prompt(&existing, "two").await;
    within("the existing chat", restarted.recv())
        .await
        .expect("turn");
    assert!(started.try_recv().is_ok(), "only the first turn ran before");
    hub.update(&two_off.replace("\"codex\", \"acp/first\"", ""))
        .await;
    hub.accept(agent("first")).await;
    hub.accept(on(&other, BackendKind::Codex, None)).await;
    hub.prompt(&other, "three").await;
}

#[tokio::test]
async fn a_queued_task_waits_while_its_provider_is_off() {
    let (registry, mut started, gate) = gated_codex();
    let hub = Hub::with(registry);
    hub.update("[queue]\nmax_concurrent = 1\nmax_per_backend = 1\n")
        .await;
    let workspace = hub.folder("ws");
    let mut rx = hub.engine.subscribe_broadcast();
    for prompt in ["one", "two"] {
        hub.direct(task(&workspace, prompt, Some(BackendKind::Codex)))
            .await;
    }
    within("the first task", started.recv())
        .await
        .expect("task");
    hub.update(CODEX_OFF).await;
    assert!(
        hub.reject(task(&workspace, "three", Some(BackendKind::Codex)))
            .await
            .contains("turned off")
    );
    assert_eq!(hub.store.list_tasks().expect("tasks").len(), 2);

    // The running task finishes and the waiting one stays queued.
    gate.send(true).expect("open the gate");
    let status = |tasks: &ServerEvent, done: usize| {
        matches!(tasks, ServerEvent::TaskQueueUpdated { tasks }
            if tasks.iter().filter(|t| t.status == TaskStatus::Done).count() == done)
    };
    event_where(&mut rx, |event| status(event, 1)).await;
    assert!(started.try_recv().is_err(), "the second task must wait");

    hub.update("").await;
    within("the second task", started.recv())
        .await
        .expect("task");
}

#[tokio::test]
async fn auto_tasks_already_queued_do_not_move_to_the_paid_api() {
    let (codex, _, _) = Gated::new(BackendKind::Codex);
    let (claude, mut on_claude, claude_gate) = Gated::new(BackendKind::Claude);
    let (native, mut on_native, native_gate) = Gated::new(BackendKind::Native);
    let hub = Hub::with(|_, _, _| {
        let mut registry = BackendRegistry::new();
        registry.register(codex);
        registry.register(claude);
        registry.register(native);
        registry
    });
    let settings = "[routing]\ndefault_backend = \"native\"\n\
                    [queue]\nmax_concurrent = 1\nmax_per_backend = 1\n";
    hub.update(settings).await;
    let workspace = hub.folder("ws");
    for prompt in ["one", "two"] {
        hub.direct(task(&workspace, prompt, None)).await;
    }
    within("the first task", on_claude.recv())
        .await
        .expect("task");
    hub.update(&format!(
        "{settings}[providers]\ndisabled = [\"claude\", \"codex\"]\n"
    ))
    .await;
    assert!(
        hub.reject(task(&workspace, "no", None))
            .await
            .contains("--backend native")
    );
    hub.direct(task(&workspace, "three", Some(BackendKind::Native)))
        .await;
    claude_gate.send(true).expect("open the gate");
    native_gate.send(true).expect("open the gate");
    // Tasks are dispatched oldest first, so the waiting one was passed over.
    let first = within("the explicit task", on_native.recv())
        .await
        .expect("task");
    assert!(first.request.prompt.contains("three"));
}

#[tokio::test]
async fn a_new_default_does_not_move_a_chat_onto_a_turned_off_provider() {
    let (native, _started, gate) = Gated::new(BackendKind::Native);
    gate.send(true).expect("open the gate");
    let hub = Hub::with(|_, _, _| {
        let mut registry = BackendRegistry::new();
        registry.register(native);
        registry
    });
    let workspace = hub.folder("ws");
    let mut rx = hub.engine.subscribe_broadcast();
    let chat = hub.session(&workspace, AutonomyMode::Supervised).await;
    hub.prompt(&chat, "one").await;
    event_where(
        &mut rx,
        |event| matches!(event, ServerEvent::AgentStateChanged { state } if state == "idle"),
    )
    .await;

    // The provider the chat ran on stays usable after it is turned off.
    hub.update("[providers]\ndisabled = [\"native/anthropic\"]\n")
        .await;
    hub.prompt(&chat, "two").await;
    event_where(
        &mut rx,
        |event| matches!(event, ServerEvent::AgentStateChanged { state } if state == "idle"),
    )
    .await;
    hub.update(
        "[llm]\ndefault_model = \"openai/gpt-5.4\"\n\
         [providers]\ndisabled = [\"native/openai\"]\n",
    )
    .await;
    let message = ClientCommand::SendMessage {
        session_id: chat.clone(),
        content: "three".to_string(),
    };
    assert!(hub.reject(message).await.contains("OpenAI API"));
    let compact = ClientCommand::CompactSession {
        session_id: chat.clone(),
    };
    assert!(hub.reject(compact).await.contains("OpenAI API"));

    // An ACP chat without an agent is given the default one, and stays with it.
    hub.accept(on(&chat, BackendKind::Acp, None)).await;
    let session = hub.store.get_session(&chat).expect("session");
    assert_eq!(
        session.acp_agent,
        Some(ZealConfig::default().acp.default_agent)
    );
}
