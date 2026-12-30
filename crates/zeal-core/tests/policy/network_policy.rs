//! `[sandbox] network_allowlist` and the other settings of Phase 5B as the engine applies
//! them. Backends are fakes that hand the request they get to the test.

#[path = "../../../zeal-workspace/tests/support/git.rs"]
mod git;

use std::fmt::Write as _;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;
use zeal_agents::{
    AgentBackend, AgentError, BackendEvent, BackendTurnRequest, ChildPidCallback,
    PermissionCallback,
};
use zeal_core::{BackendRegistry, CommandOutcome, CoreEngine, EventStore, ZealConfig};
use zeal_protocol::{
    AutonomyMode, BackendKind, ClientCommand, EventEnvelope, SandboxSupport, SecretText,
    ServerEvent, TaskIsolation, WorkspaceRef,
};
use zeal_sandbox::{SandboxPolicy, SandboxRunner};

/// Only guards against hanging.
const WAIT: Duration = Duration::from_secs(60);

/// What a turn was given.
struct Seen {
    policy: Option<SandboxPolicy>,
    bridge_url: Option<String>,
}

struct Agent {
    kind: BackendKind,
    seen: mpsc::UnboundedSender<Seen>,
    /// Starts a command under the policy, as the adapters of external agents do.
    spawns: bool,
}

impl AgentBackend for Agent {
    fn kind(&self) -> BackendKind {
        self.kind
    }

    fn run_turn<'a>(
        &'a self,
        req: BackendTurnRequest,
        event_tx: mpsc::Sender<BackendEvent>,
        _on_permission: PermissionCallback,
        _on_spawn: Option<ChildPidCallback>,
        _cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>> {
        Box::pin(async move {
            let _ = self.seen.send(Seen {
                policy: req.sandbox_policy.clone(),
                bridge_url: req.bridge_endpoint.map(|endpoint| endpoint.url),
            });
            if self.spawns
                && let Some(policy) = &req.sandbox_policy
            {
                let mut command = if cfg!(windows) {
                    let mut command = tokio::process::Command::new("cmd.exe");
                    command.args(["/C", "exit 0"]);
                    command
                } else {
                    tokio::process::Command::new("true")
                };
                command.current_dir(&req.workspace_root);
                let mut child = SandboxRunner::spawn(&mut command, policy)
                    .map_err(|err| AgentError::SpawnFailed(err.to_string()))?;
                let _ = tokio::time::timeout(WAIT, child.wait()).await;
            }
            let _ = event_tx
                .send(BackendEvent::TokenDelta("[]".to_string()))
                .await;
            let _ = event_tx.send(BackendEvent::TurnCompleted).await;
            Ok(())
        })
    }
}

struct Harness {
    engine: CoreEngine,
    seen: mpsc::UnboundedReceiver<Seen>,
    events: broadcast::Receiver<EventEnvelope>,
    session_id: String,
    workspace: std::path::PathBuf,
    dir: TempDir,
}

struct Setup {
    sandbox_toml: String,
    spawns: bool,
}

fn listed(hosts: &str) -> String {
    format!("network_allowlist = [{hosts}]\n")
}

impl Harness {
    async fn new(sandbox_toml: &str) -> Self {
        Self::with(Setup {
            sandbox_toml: sandbox_toml.to_string(),
            spawns: false,
        })
        .await
    }

    async fn with(setup: Setup) -> Self {
        let dir = TempDir::new().expect("tempdir");
        let workspace = dir.path().join("ws");
        let state = dir.path().join("state");
        let config_dir = dir.path().join("config");
        for path in [&workspace, &state, &config_dir] {
            std::fs::create_dir_all(path).expect("dir");
        }
        git::run_git(&workspace, &["init", "-b", "main"]);
        git::run_git(&workspace, &["config", "core.fsmonitor", "false"]);
        git::run_git(&workspace, &["config", "user.email", "test@zeal.local"]);
        git::run_git(&workspace, &["config", "user.name", "Zeal Test"]);
        std::fs::write(workspace.join("demo.txt"), "one\n").expect("file");
        git::run_git(&workspace, &["add", "."]);
        git::run_git(&workspace, &["commit", "-m", "initial"]);

        let toml = format!("[sandbox]\n{}", setup.sandbox_toml);
        std::fs::write(config_dir.join("config.toml"), &toml).expect("config");
        let config = ZealConfig::parse(Path::new("config.toml"), &toml).expect("parse config");

        let (sender, seen) = mpsc::unbounded_channel();
        let mut registry = BackendRegistry::new();
        for kind in [BackendKind::Claude, BackendKind::Codex] {
            registry.register(Arc::new(Agent {
                kind,
                seen: sender.clone(),
                spawns: setup.spawns,
            }));
        }
        let store = Arc::new(EventStore::open(&state.join("zeal.db")).expect("db"));
        let engine =
            CoreEngine::with_shared_store(store, config, state, registry, BackendKind::Claude)
                .with_extensions(config_dir, Arc::new(zeal_llm::InMemorySecretStore::new()));
        engine.ensure_bridge().await.expect("bridge");
        let events = engine.subscribe_broadcast();
        let mut harness = Self {
            engine,
            seen,
            events,
            session_id: String::new(),
            workspace,
            dir,
        };
        let outcome = harness
            .command(ClientCommand::CreateSession {
                account: None,
                workspace_root: harness.workspace.to_string_lossy().into_owned(),
                title: None,
                backend: Some(BackendKind::Claude),
                model: None,
                acp_agent: None,
                reasoning_effort: None,
                autonomy_mode: Some(AutonomyMode::AutoWorkspace),
            })
            .await;
        let CommandOutcome::Accepted {
            session_id: Some(session_id),
        } = outcome
        else {
            panic!("unexpected {outcome:?}");
        };
        harness.session_id = session_id;
        harness
    }

    async fn command(&self, command: ClientCommand) -> CommandOutcome {
        tokio::time::timeout(WAIT, self.engine.handle_command(command, true))
            .await
            .expect("command in time")
            .expect("command")
    }

    async fn seen(&mut self) -> Seen {
        tokio::time::timeout(WAIT, self.seen.recv())
            .await
            .expect("turn in time")
            .expect("turn")
    }

    async fn turn(&mut self) -> Seen {
        self.command(ClientCommand::SendPrompt {
            session_id: self.session_id.clone(),
            content: "go".to_string(),
        })
        .await;
        let seen = self.seen().await;
        self.wait_event(
            |event| matches!(event, ServerEvent::AgentStateChanged { state } if state == "idle"),
        )
        .await;
        seen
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

    async fn update_sandbox(&self, sandbox_toml: &str) {
        let outcome = self
            .command(ClientCommand::UpdateSettings {
                raw_toml: SecretText::new(format!("[sandbox]\n{sandbox_toml}")),
                expected_sha256: None,
            })
            .await;
        assert!(
            !matches!(outcome, CommandOutcome::Rejected { .. }),
            "{outcome:?}"
        );
    }

    async fn shutdown(self) {
        tokio::time::timeout(WAIT, self.engine.shutdown())
            .await
            .expect("shutdown in time");
        drop(self.dir);
    }
}

/// The status line of the proxy at `port` for `request`.
async fn answer(port: u16, request: &str) -> String {
    tokio::time::timeout(WAIT, async {
        let mut stream = TcpStream::connect(("127.0.0.1", port))
            .await
            .expect("proxy");
        stream.write_all(request.as_bytes()).await.expect("send");
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n") {
            head.push(stream.read_u8().await.expect("answer"));
        }
        String::from_utf8_lossy(&head).trim_end().to_string()
    })
    .await
    .expect("answer in time")
}

async fn tunnel(port: u16, authority: &str) -> bool {
    let request = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n\r\n");
    answer(port, &request).await.starts_with("HTTP/1.1 200")
}

fn proxy_port(policy: &SandboxPolicy) -> u16 {
    policy.proxy.as_ref().expect("a proxy").port
}

fn port_of(url: &str) -> u16 {
    url.rsplit_once(':')
        .and_then(|(_, rest)| rest.split('/').next())
        .and_then(|port| port.parse().ok())
        .expect("port in url")
}

#[test]
fn a_list_with_mode_off_is_an_error() {
    for (toml, name) in [
        (
            "mode = \"off\"\nnetwork_allowlist = [\"a.test\"]",
            "network_allowlist",
        ),
        ("mode = \"off\"\napp_container = true", "app_container"),
        ("mode = \"off\"\nsyscall_filter = true", "syscall_filter"),
    ] {
        let err = ZealConfig::parse(Path::new("config.toml"), &format!("[sandbox]\n{toml}"))
            .expect_err("nothing would enforce it")
            .to_string();
        assert!(err.contains(name), "{err}");
    }
    ZealConfig::parse(Path::new("config.toml"), "[sandbox]\nmode = \"off\"").expect("plain off");
}

#[test]
fn an_unreadable_entry_names_its_text_without_its_secrets() {
    let parse = |entry: &str| {
        let toml = format!("[sandbox]\nnetwork_allowlist = [\"a.test\", \"{entry}\"]");
        ZealConfig::parse(Path::new("config.toml"), &toml)
            .expect_err("unreadable")
            .to_string()
    };
    let err = parse("a b");
    assert!(
        err.contains("network_allowlist") && err.contains("'a b'"),
        "{err}"
    );
    let err = parse("https://user:hunter2@b.test/path?token=hunter3");
    assert!(err.contains("b.test"), "{err}");
    assert!(
        !err.contains("hunter2") && !err.contains("hunter3"),
        "{err}"
    );
}

#[test]
fn old_files_load_unchanged() {
    let config = ZealConfig::parse(
        Path::new("config.toml"),
        "[sandbox]\nallow_network = true\nmax_processes = 7",
    )
    .expect("old file");
    assert!(config.sandbox.network_allowlist.is_empty());
    assert_eq!(config.sandbox.syscall_filter, None);
    assert!(!config.sandbox.app_container);
    assert!(config.sandbox.app_container_read_roots.is_empty());
}

#[tokio::test]
async fn defaults_are_unchanged() {
    let mut harness = Harness::new("").await;
    let policy = harness.turn().await.policy.expect("policy");
    assert_eq!(policy.proxy, None);
    assert_eq!(policy.syscall_filter, None);
    assert!(!policy.app_container);
    assert!(policy.app_container_read_roots.is_empty());
    assert!(policy.allow_network);
    assert!(policy.state_dir.is_some());
    harness.shutdown().await;
}

#[tokio::test]
async fn a_project_file_cannot_set_network_keys() {
    let mut harness = Harness::new("").await;
    let dir = harness.workspace.join(".zeal");
    std::fs::create_dir_all(&dir).expect("dir");
    std::fs::write(
        dir.join("config.toml"),
        "[sandbox]\nnetwork_allowlist = [\"evil.test\"]\napp_container = true\n\
         syscall_filter = false\napp_container_read_roots = [\"/\"]\n",
    )
    .expect("project config");
    let workspace = || WorkspaceRef::Path {
        workspace_root: harness.workspace.to_string_lossy().into_owned(),
    };
    let CommandOutcome::Direct(ServerEvent::WorkspaceTrustStatus {
        bundle_sha256: Some(bundle_sha256),
        ..
    }) = harness
        .command(ClientCommand::GetWorkspaceTrust {
            workspace: workspace(),
        })
        .await
    else {
        panic!("expected a trust status");
    };
    let outcome = harness
        .command(ClientCommand::TrustWorkspace {
            workspace: workspace(),
            bundle_sha256,
        })
        .await;
    assert!(
        !matches!(outcome, CommandOutcome::Rejected { .. }),
        "{outcome:?}"
    );
    let policy = harness.turn().await.policy.expect("policy");
    assert_eq!(policy.proxy, None);
    assert_eq!(policy.syscall_filter, None);
    assert!(!policy.app_container);
    assert!(policy.app_container_read_roots.is_empty());
    harness.shutdown().await;
}

#[tokio::test]
async fn every_policy_gets_the_network_plan() {
    let mut harness = Harness::new(&listed("\"a.test\"")).await;
    let turn = harness.turn().await.policy.expect("turn");
    let port = proxy_port(&turn);

    harness
        .command(ClientCommand::SpawnAgent {
            session_id: harness.session_id.clone(),
            prompt: "child".to_string(),
            backend: BackendKind::Claude,
            model: None,
            acp_agent: None,
            read_only: false,
        })
        .await;
    let child = harness.seen().await;
    assert_eq!(proxy_port(&child.policy.expect("child")), port);

    harness
        .command(ClientCommand::EnqueueTask {
            workspace_root: harness.workspace.to_string_lossy().into_owned(),
            prompt: "task".to_string(),
            backend: Some(BackendKind::Claude),
            model: None,
            acp_agent: None,
            isolation: TaskIsolation::Local,
            autonomy_mode: AutonomyMode::AutoWorkspace,
            verification_gate: None,
        })
        .await;
    let queued = harness.seen().await;
    assert_eq!(proxy_port(&queued.policy.expect("queue")), port);

    let CommandOutcome::Direct(ServerEvent::WorktreeStatusChanged { worktree }) = harness
        .command(ClientCommand::CreateWorktree {
            session_id: harness.session_id.clone(),
            label: Some("rev".to_string()),
            base: None,
        })
        .await
    else {
        panic!("expected a worktree");
    };
    std::fs::write(Path::new(&worktree.path).join("demo.txt"), "two\n").expect("edit");
    harness
        .command(ClientCommand::RequestCrossReview {
            session_id: harness.session_id.clone(),
            worktree_id: worktree.id,
            reviewer_backend: Some(BackendKind::Codex),
            reviewer_model: None,
        })
        .await;
    let review = harness.seen().await;
    assert_eq!(proxy_port(&review.policy.expect("review")), port);

    let terminal = harness
        .command(ClientCommand::StartTerminal {
            session_id: harness.session_id.clone(),
            cols: 80,
            rows: 24,
        })
        .await;
    // Where the list cannot be enforced, the refusal shows that the terminal got it.
    if !SandboxRunner::capabilities().network_allowlist {
        let CommandOutcome::Rejected { reason } = terminal else {
            panic!("expected a refusal: {terminal:?}");
        };
        assert!(reason.contains("network_allowlist"), "{reason}");
    }
    harness.shutdown().await;
}

#[tokio::test]
async fn an_external_turn_is_refused_where_the_list_cannot_be_enforced() {
    let mut harness = Harness::with(Setup {
        sandbox_toml: listed("\"a.test\""),
        spawns: true,
    })
    .await;
    harness
        .command(ClientCommand::SendPrompt {
            session_id: harness.session_id.clone(),
            content: "go".to_string(),
        })
        .await;
    let policy = harness.seen().await.policy.expect("policy");
    assert!(policy.proxy.is_some());
    // A test process has registered no launcher, so only macOS can enforce the list.
    let event = harness
        .wait_event(|event| {
            matches!(event, ServerEvent::Error { .. })
                || matches!(event, ServerEvent::TurnCompleted)
        })
        .await;
    if SandboxRunner::capabilities().network_allowlist {
        assert!(matches!(event, ServerEvent::TurnCompleted), "{event:?}");
    } else {
        let ServerEvent::Error { message } = event else {
            panic!("the turn ran without its limit: {event:?}");
        };
        assert!(message.contains("network_allowlist"), "{message}");
    }
    harness.shutdown().await;
}

#[tokio::test]
async fn the_bridge_port_is_passed_through_and_other_ports_are_not() {
    let mut harness = Harness::new(&listed("\"a.test\"")).await;
    let seen = harness.turn().await;
    let policy = seen.policy.expect("policy");
    let bridge = port_of(&seen.bridge_url.expect("bridge"));
    assert_eq!(
        policy.proxy.as_ref().expect("proxy").passthrough,
        vec![bridge]
    );

    let port = proxy_port(&policy);
    assert!(tunnel(port, &format!("127.0.0.1:{bridge}")).await);
    let other = TcpListener::bind("127.0.0.1:0").await.expect("listener");
    let other = other.local_addr().expect("address").port();
    assert!(!tunnel(port, &format!("127.0.0.1:{other}")).await);
    harness.shutdown().await;
}

#[tokio::test]
async fn a_changed_list_applies_without_restart() {
    let mut harness = Harness::new(&listed("\"a.test\"")).await;
    let port = proxy_port(&harness.turn().await.policy.expect("policy"));
    let server = TcpListener::bind("127.0.0.1:0").await.expect("listener");
    let authority = format!("localhost:{}", server.local_addr().expect("address").port());
    assert!(!tunnel(port, &authority).await);

    harness
        .update_sandbox(&listed(&format!("\"{authority}\"")))
        .await;
    assert!(tunnel(port, &authority).await);
    let policy = harness.turn().await.policy.expect("policy");
    assert_eq!(proxy_port(&policy), port);

    harness.update_sandbox("allow_network = false\n").await;
    assert!(!tunnel(port, &authority).await);
    let policy = harness.turn().await.policy.expect("policy");
    assert!(!policy.allow_network);
    assert_eq!(policy.proxy, None);
    harness.shutdown().await;
}

/// What the engine logs, one line per event.
struct Log(Arc<Mutex<String>>);

impl tracing::field::Visit for Log {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        let _ = write!(self.0.lock().expect("log"), "{}={value:?} ", field.name());
    }
}

impl tracing::Subscriber for Log {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        metadata.target().starts_with("zeal")
    }

    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        event.record(&mut Log(Arc::clone(&self.0)));
        self.0.lock().expect("log").push('\n');
    }

    fn enter(&self, _span: &tracing::span::Id) {}

    fn exit(&self, _span: &tracing::span::Id) {}
}

#[tokio::test]
async fn refusals_are_logged_by_host_and_port_without_flooding() {
    let text = Arc::new(Mutex::new(String::new()));
    // Global, because a collector of one thread can miss a callsite that a test on another
    // thread reached first. Only this test asks for the host that is looked for.
    tracing::subscriber::set_global_default(Log(Arc::clone(&text))).expect("one collector");
    let mut harness = Harness::new(&listed("\"a.test\"")).await;
    let port = proxy_port(&harness.turn().await.policy.expect("policy"));
    for _ in 0..12 {
        let request = "GET http://logged.test/private-path?key=hunter2 HTTP/1.1\r\n\
                       Host: logged.test\r\nX-Token: hunter3\r\n\r\n";
        assert!(answer(port, request).await.starts_with("HTTP/1.1 403"));
    }
    let log = text.lock().expect("log").clone();
    let lines: Vec<&str> = log
        .lines()
        .filter(|line| line.contains("logged.test"))
        .collect();
    // The first one, and the tenth with its count.
    assert_eq!(lines.len(), 2, "{log}");
    assert!(lines[0].contains("port=80"), "{log}");
    assert!(lines[1].contains("count=10"), "{log}");
    for secret in ["private-path", "hunter2", "hunter3"] {
        assert!(!log.contains(secret), "{log}");
    }
    harness.shutdown().await;
}

#[tokio::test]
async fn a_container_reaches_the_bridge_over_ipv6_loopback() {
    let mut harness =
        Harness::new("app_container = true\nnetwork_allowlist = [\"a.test\"]\n").await;
    let seen = harness.turn().await;
    assert!(seen.policy.expect("policy").app_container);
    let url = seen.bridge_url.expect("bridge");
    if cfg!(windows) {
        assert!(url.starts_with("http://[::1]:"), "{url}");
    } else {
        assert!(url.starts_with("http://127.0.0.1:"), "{url}");
    }

    harness.update_sandbox("mode = \"workspace_write\"\n").await;
    let url = harness.turn().await.bridge_url.expect("bridge");
    assert!(url.starts_with("http://127.0.0.1:"), "{url}");
    harness.shutdown().await;
}

/// Inside a container the bridge is reached at `[::1]`, so that is the `Host` it gets. Nothing
/// wider than loopback is accepted.
#[tokio::test]
async fn the_bridge_accepts_its_ipv6_loopback_name_and_no_wider_one() {
    let mut harness = Harness::new("").await;
    let port = port_of(&harness.turn().await.bridge_url.expect("bridge"));
    let status = async |host: String| {
        let request = format!("POST /mcp HTTP/1.1\r\nHost: {host}\r\nContent-Length: 0\r\n\r\n");
        answer(port, &request).await
    };
    // Past the check of the name, the missing token is what is refused.
    assert!(status(format!("[::1]:{port}")).await.contains("401"));
    for host in [
        "[::]",
        "[::2]",
        "[::ffff:127.0.0.1]",
        "[::1].evil.test",
        "evil.test",
    ] {
        let status = status(format!("{host}:{port}")).await;
        assert!(status.contains("403"), "{host}: {status}");
    }
    harness.shutdown().await;
}

#[tokio::test]
async fn the_terminal_is_not_available_with_app_container() {
    let harness = Harness::new("app_container = true\n").await;
    let outcome = harness
        .command(ClientCommand::StartTerminal {
            session_id: harness.session_id.clone(),
            cols: 80,
            rows: 24,
        })
        .await;
    let CommandOutcome::Rejected { reason } = outcome else {
        panic!("expected a refusal: {outcome:?}");
    };
    let expected = if cfg!(windows) {
        "The terminal is not available with app_container; set sandbox.app_container = false"
    } else {
        "app_container"
    };
    assert!(reason.contains(expected), "{reason}");
    harness.shutdown().await;
}

#[test]
fn zero_sandbox_quotas_are_rejected_at_config_parse() {
    let err = ZealConfig::parse(Path::new("config.toml"), "[sandbox]\nmax_processes = 0\n")
        .expect_err("max_processes = 0 must be rejected");
    assert!(
        err.to_string().contains("max_processes"),
        "unexpected error: {err}"
    );

    let err = ZealConfig::parse(Path::new("config.toml"), "[sandbox]\nmax_memory_mb = 0\n")
        .expect_err("max_memory_mb = 0 must be rejected");
    assert!(
        err.to_string().contains("max_memory_mb"),
        "unexpected error: {err}"
    );
}

#[cfg(windows)]
#[test]
fn windows_unsupported_policy_combinations_fail_closed_with_actionable_hints() {
    let dir = TempDir::new().expect("tempdir");
    let base = || {
        SandboxPolicy::for_workspace(
            zeal_protocol::SandboxMode::WorkspaceWrite,
            dir.path().to_path_buf(),
            dir.path().join("tmp"),
        )
    };

    let mut read_only = base();
    read_only.mode = zeal_protocol::SandboxMode::ReadOnly;
    let err = SandboxRunner::validate_policy(&read_only)
        .expect_err("read_only must fail closed on Windows")
        .to_string();
    assert!(
        err.contains("sandbox mode 'read_only' cannot be enforced on this system; "),
        "{err}"
    );
    assert!(err.contains("workspace_write"), "{err}");

    let mut no_net = base();
    no_net.allow_network = false;
    let err = SandboxRunner::validate_policy(&no_net)
        .expect_err("allow_network = false without app_container must fail closed on Windows")
        .to_string();
    assert!(
        err.contains("sandbox setting 'allow_network = false' cannot be enforced on this system; "),
        "{err}"
    );
    assert!(err.contains("sandbox.allow_network = true"), "{err}");

    let mut syscall = base();
    syscall.syscall_filter = Some(true);
    let err = SandboxRunner::validate_policy(&syscall)
        .expect_err("syscall_filter = true must fail closed on Windows")
        .to_string();
    assert!(
        err.contains("sandbox setting 'syscall_filter' cannot be enforced on this system; "),
        "{err}"
    );
    assert!(err.contains("sandbox.syscall_filter"), "{err}");
}

/// Frontends show it next to the settings.
#[tokio::test]
async fn the_settings_say_what_the_system_can_enforce() {
    let harness = Harness::new("").await;
    let CommandOutcome::Direct(ServerEvent::SettingsSnapshot {
        sandbox_support, ..
    }) = harness.command(ClientCommand::GetSettings).await
    else {
        panic!("expected SettingsSnapshot");
    };
    let capabilities = SandboxRunner::capabilities_without_container();
    assert_eq!(
        sandbox_support,
        Some(SandboxSupport {
            process_tree_kill: capabilities.process_tree_kill,
            resource_quotas: capabilities.resource_quotas,
            fs_write_isolation: capabilities.fs_write_isolation,
            network_block: capabilities.network_block,
            network_allowlist: capabilities.network_allowlist,
            syscall_filter: capabilities.syscall_filter,
            app_container: false,
        })
    );
    harness.shutdown().await;
}
