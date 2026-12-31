mod hidden;
mod update;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
use std::io::{IsTerminal, Read, Write};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::util::SubscriberInitExt as _;
use zeal_agents::{
    AcpServerHandler, AcpServerUpdate, ClaudeCodeConfig, CodexConfig, run_acp_server,
};
use zeal_core::{
    BackendRegistry, CoreEngine, CoreError, EventStore, InProcessClient, LiveConfig, OsNotifier,
    RateLimitTracker, ReleaseCheck, SandboxSettings, ZealConfig, ZealPaths, evaluate_health_report,
    overlay_runtime_health,
};
use zeal_daemon::{DaemonClient, DaemonServer};
#[cfg(feature = "gui")]
use zeal_gui::{
    GuiLaunchOptions, StartupErrorReport, SurfaceStyle, ThemeMode, about::BuildInfo, run_gui,
    run_startup_error_window,
};
use zeal_llm::{KeyringSecretStore, SecretStore, SecretString};
use zeal_protocol::{
    AutonomyMode, BackendKind, CliInstallState, ClientCommand, ClientKind, DiffLineKind, FileDiff,
    FileDiffStatus, LlmProviderKind, ProviderHealthStatus, SandboxMode, ServerEvent, TaskIsolation,
    UsageRow, WorkspaceRef, WorkspaceTrustState,
};
use zeal_sandbox::{SandboxCapabilities, SandboxRunner};
use zeal_tui::{
    ClientConnection, TrustReview, TuiLaunchOptions, TuiReconnectConfig, escape_untrusted, run_tui,
};

/// CLI value enum selecting the agent backend for a session or queued task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum BackendArg {
    /// Automatic backend selection (default backend for sessions, fallback routing for queue).
    Auto,
    Native,
    Claude,
    Codex,
    Acp,
    Echo,
}

impl BackendArg {
    const fn to_backend(self) -> Option<BackendKind> {
        match self {
            Self::Auto => None,
            Self::Native => Some(BackendKind::Native),
            Self::Claude => Some(BackendKind::Claude),
            Self::Codex => Some(BackendKind::Codex),
            Self::Acp => Some(BackendKind::Acp),
            Self::Echo => Some(BackendKind::Echo),
        }
    }
}

/// CLI value enum selecting a direct LLM provider for `zeal auth`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum ProviderArg {
    Anthropic,
    Openai,
    Gemini,
}

impl From<ProviderArg> for LlmProviderKind {
    fn from(value: ProviderArg) -> Self {
        match value {
            ProviderArg::Anthropic => Self::Anthropic,
            ProviderArg::Openai => Self::OpenAi,
            ProviderArg::Gemini => Self::Gemini,
        }
    }
}

/// CLI value enum selecting the autonomy mode for a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum ModeArg {
    Plan,
    Supervised,
    AutoWorkspace,
}

impl From<ModeArg> for AutonomyMode {
    fn from(value: ModeArg) -> Self {
        match value {
            ModeArg::Plan => Self::Plan,
            ModeArg::Supervised => Self::Supervised,
            ModeArg::AutoWorkspace => Self::AutoWorkspace,
        }
    }
}

/// CLI value enum selecting isolation mode for queued background tasks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum IsolationArg {
    Worktree,
    Local,
}

impl From<IsolationArg> for TaskIsolation {
    fn from(value: IsolationArg) -> Self {
        match value {
            IsolationArg::Worktree => Self::Worktree,
            IsolationArg::Local => Self::Local,
        }
    }
}

/// Zeal local-first AI coding workspace CLI.
#[derive(Debug, Parser)]
#[command(
    name = "zeal",
    version = env!("ZEAL_VERSION_STRING"),
    about = "Zeal local-first AI coding workspace"
)]
struct Cli {
    /// Run in-process without connecting to or spawning zeal-daemon.
    #[arg(long, global = true)]
    no_daemon: bool,

    /// Attach to an existing session ID instead of creating a new one.
    #[arg(long, global = true, value_name = "ID")]
    session: Option<String>,

    /// Agent backend to use for newly created sessions.
    #[arg(long, global = true, value_enum)]
    backend: Option<BackendArg>,

    /// Optional model name passed to the selected backend.
    #[arg(long, global = true, value_name = "NAME")]
    model: Option<String>,

    /// ACP agent preset or configured custom agent name (e.g. agy, gemini, opencode).
    #[arg(long, global = true, value_name = "AGENT")]
    acp_agent: Option<String>,

    /// Autonomy mode for newly created sessions.
    #[arg(long, global = true, value_enum)]
    mode: Option<ModeArg>,

    /// Named Claude Code or Codex account from config.toml, for newly created sessions.
    #[arg(long, global = true, value_name = "NAME")]
    account: Option<String>,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Run the local Zeal IPC daemon server.
    Daemon {
        /// Run in background mode (used by client auto-spawn).
        #[arg(long)]
        background: bool,
        #[command(subcommand)]
        action: Option<DaemonAction>,
    },
    /// Install the newest release, if it is newer than this program.
    Update {
        /// Only say whether a newer version exists.
        #[arg(long)]
        check: bool,
        /// Interrupt running turns, tasks and terminals.
        #[arg(long)]
        force: bool,
    },
    /// Execute a prompt headlessly (reads piped stdin when non-TTY).
    Run {
        /// Emit newline-delimited JSON EventEnvelope objects to stdout.
        #[arg(long)]
        json: bool,
        /// Optional prompt text (combined with piped stdin when present).
        prompt: Option<String>,
    },
    /// Send a single message headlessly and print the session ID and reply.
    Send {
        /// Message text to send to the session.
        message: String,
    },
    /// Review and trust the project configuration of the current directory.
    Trust {
        #[command(subcommand)]
        action: TrustAction,
    },
    /// Manage LLM provider API keys stored in the OS Keychain.
    Auth {
        #[command(subcommand)]
        action: AuthAction,
    },
    /// Serve Zeal over ACP v1 JSON-RPC 2.0 stdio (pure JSON-RPC on stdout, logs on stderr).
    /// Note: tool permission requests currently fail closed (denied) until client elicitation is wired.
    AcpServe,
    /// Manage isolated Smart Git worktrees and hunk-by-hunk diffs.
    Worktree {
        #[command(subcommand)]
        action: WorktreeAction,
    },
    /// Report provider readiness, active rate-limit cooldowns, and sandbox capabilities.
    Health {
        /// Emit machine-readable JSON to stdout.
        #[arg(long)]
        json: bool,
    },
    /// Show token and cost usage totals grouped by backend and model.
    Usage {
        /// Number of days to include (clamped to 1..=3650).
        #[arg(long, default_value_t = 30)]
        days: u32,
    },
    /// Manage the unattended background task queue.
    Queue {
        #[command(subcommand)]
        action: QueueAction,
    },
    /// Run a read-only cross-agent diff review for a worktree.
    Review {
        /// Worktree ID to review.
        worktree_id: String,
        /// Optional reviewer backend override (defaults to a different provider than author).
        #[arg(long, value_enum)]
        reviewer: Option<BackendArg>,
        /// Optional model override passed to the reviewer backend.
        #[arg(long, value_name = "NAME")]
        model: Option<String>,
        /// Emit machine-readable JSON to stdout.
        #[arg(long)]
        json: bool,
    },
    /// Launch the native GPUI desktop application.
    Gui {
        /// Launched from the Start menu or a desktop shortcut (do not open cwd as a workspace).
        #[arg(long)]
        launcher: bool,
        /// Optional project directory to open.
        workspace: Option<std::path::PathBuf>,
    },
    /// Manage what the sandbox changed on this computer.
    Sandbox {
        #[command(subcommand)]
        action: SandboxAction,
    },
}

#[derive(Debug, Subcommand)]
enum SandboxAction {
    /// Remove the file permissions that `app_container` added (Windows).
    Revoke,
}

#[derive(Debug, Subcommand)]
enum DaemonAction {
    /// Stop the running daemon.
    Stop {
        /// Interrupt running turns, tasks and terminals.
        #[arg(long)]
        force: bool,
    },
}

#[derive(Debug, Subcommand)]
enum QueueAction {
    /// Enqueue a new unattended background task.
    Add {
        /// Task prompt to execute.
        prompt: String,
        /// Isolation mode (`worktree` default keeps the primary checkout untouched).
        #[arg(long, value_enum, default_value_t = IsolationArg::Worktree)]
        isolation: IsolationArg,
        /// Optional verification gate command recorded with the task.
        #[arg(long, value_name = "CMD")]
        verification_gate: Option<String>,
        /// Emit machine-readable JSON to stdout.
        #[arg(long)]
        json: bool,
    },
    /// List queued, running, parked, and completed background tasks.
    Ls {
        /// Emit machine-readable JSON to stdout.
        #[arg(long)]
        json: bool,
    },
    /// Cancel a queued, running, or parked background task.
    Cancel {
        /// Task ID to cancel.
        task_id: String,
    },
}

#[derive(Debug, Subcommand)]
enum WorktreeAction {
    /// Create a new isolated worktree for a session.
    Create {
        /// Optional human-readable label prefix for the worktree ID.
        #[arg(long)]
        label: Option<String>,
    },
    /// List worktrees associated with a session.
    Ls,
    /// Show the hunk diff of a worktree against its base commit.
    Diff {
        /// Worktree ID to inspect.
        worktree_id: String,
    },
    /// Merge selected hunks (or all hunks if none specified) into the primary checkout.
    Merge {
        /// Worktree ID to merge from.
        worktree_id: String,
        /// Specific hunk IDs to apply; defaults to all hunks when omitted.
        #[arg(long = "hunk")]
        hunks: Vec<String>,
    },
    /// Remove a managed worktree and delete its branch.
    Rm {
        /// Worktree ID to remove.
        worktree_id: String,
        /// Force removal even if the worktree has uncommitted edits.
        #[arg(long)]
        force: bool,
    },
}

#[derive(Debug, Subcommand)]
enum TrustAction {
    /// Show the trust state, the configuration files, and their hash.
    Status,
    /// Trust the configuration with the hash that `zeal trust status` printed.
    Grant {
        #[arg(long, value_name = "HASH")]
        sha256: String,
    },
    /// Withdraw trust.
    Revoke,
}

#[derive(Debug, Subcommand)]
enum AuthAction {
    /// Show which providers have an API key configured without printing secrets.
    Status,
    /// Store an API key for a provider in the OS Keychain (reads piped stdin or prompts).
    SetKey {
        #[arg(value_enum)]
        provider: ProviderArg,
    },
    /// Remove a stored API key for a provider from the OS Keychain.
    ClearKey {
        #[arg(value_enum)]
        provider: ProviderArg,
    },
    /// Store a secret for MCP servers and plugins in the OS Keychain (reads piped stdin or
    /// prompts). Configuration refers to it as `secret:<name>`.
    SetSecret { name: String },
    /// Remove a stored secret for MCP servers and plugins from the OS Keychain.
    ClearSecret { name: String },
}

/// Destination for diagnostic tracing output.
#[derive(Debug)]
enum TracingTarget {
    /// Standard error (non-TUI CLI subcommands and GUI fallback).
    Stderr,
    /// Plain-text log file under `state_dir` (TUI and GUI modes).
    File(std::fs::File),
    /// Silent sink used when TUI mode cannot open its log file so logs never
    /// draw over the alternate screen.
    Discard,
}

fn build_tracing_subscriber(
    level: &str,
    target: TracingTarget,
) -> Box<dyn tracing::Subscriber + Send + Sync> {
    let filter = EnvFilter::try_from_default_env()
        .or_else(|_| EnvFilter::try_new(level))
        .unwrap_or_else(|_| EnvFilter::new("info"));

    // Never write diagnostics to stdout (required for TUI and scriptable stdout
    // modes). Interactive TUI and desktop GUI modes write to files under
    // `state_dir` so logs do not draw over the terminal or require a console.
    let builder = tracing_subscriber::fmt().with_env_filter(filter);
    match target {
        TracingTarget::File(file) => Box::new(
            builder
                .with_ansi(false)
                .with_writer(std::sync::Mutex::new(file))
                .finish(),
        ),
        TracingTarget::Stderr => Box::new(builder.with_writer(std::io::stderr).finish()),
        TracingTarget::Discard => Box::new(builder.with_writer(std::io::sink).finish()),
    }
}

fn init_tracing(level: &str, target: TracingTarget) {
    let _ = build_tracing_subscriber(level, target).try_init();
}

fn open_state_log(
    paths: &ZealPaths,
    filename: &str,
    dirs_ok: bool,
) -> (Option<std::fs::File>, Option<std::path::PathBuf>) {
    // Only write inside `state_dir` once it already exists as a directory (or was
    // created with owner-only ACLs by `ensure_dirs`).
    if !dirs_ok && !paths.state_dir.is_dir() {
        return (None, None);
    }
    let log_path = paths.state_dir.join(filename);
    match std::fs::File::create(&log_path) {
        Ok(file) => (Some(file), Some(log_path)),
        Err(_) => (None, None),
    }
}

fn tracing_target_for_command(command: Option<&Commands>, paths: &ZealPaths) -> TracingTarget {
    if command.is_none() {
        let dirs_ok = paths.ensure_dirs().is_ok();
        let (log_file, _) = open_state_log(paths, "tui.log", dirs_ok);
        // Never fall back to stderr in interactive TUI mode: stderr shares the
        // terminal and would draw over the alternate screen.
        match log_file {
            Some(file) => TracingTarget::File(file),
            None => TracingTarget::Discard,
        }
    } else {
        TracingTarget::Stderr
    }
}

/// The console window that Windows opens for this program when it is started without
/// one, from the Start menu for example.
#[cfg(all(feature = "gui", windows))]
mod console {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetConsoleProcessList(process_list: *mut u32, process_count: u32) -> u32;
        fn FreeConsole() -> i32;
    }

    /// `true` if no other process uses the console of this one.
    pub fn is_own() -> bool {
        let mut processes = [0u32; 2];
        // SAFETY: the buffer holds as many IDs as the count says.
        unsafe { GetConsoleProcessList(processes.as_mut_ptr(), 2) == 1 }
    }

    /// Closes the console window.
    pub fn release() {
        // SAFETY: takes no arguments; later writes to the standard streams are discarded.
        unsafe {
            FreeConsole();
        }
    }
}

#[cfg(all(feature = "gui", not(windows)))]
mod console {
    pub fn is_own() -> bool {
        false
    }

    pub fn release() {}
}

fn current_workspace_root() -> Result<String> {
    let cwd = std::env::current_dir().context("failed to determine current working directory")?;
    Ok(cwd.to_string_lossy().into_owned())
}

fn build_engine(paths: &ZealPaths, config: ZealConfig) -> Result<Arc<CoreEngine>> {
    paths.ensure_dirs()?;
    let store = Arc::new(EventStore::open(&paths.db_file)?);
    let config = LiveConfig::new(config);
    let secrets: Arc<dyn SecretStore> = Arc::new(KeyringSecretStore::new());
    let engine_secrets = Arc::clone(&secrets);
    let registry = BackendRegistry::default_all(
        Arc::clone(&store),
        &config,
        paths.config_dir.clone(),
        ClaudeCodeConfig::default(),
        CodexConfig::default(),
        secrets,
    );
    let exe =
        std::env::current_exe().context("failed to determine current zeal executable path")?;
    let managed = update::detect_package_manager_with_state(&exe, Some(&paths.state_dir));
    let release_check =
        ReleaseCheck::github().managed_by(managed.map(update::PackageManager::upgrade_command));
    let engine = CoreEngine::with_shared_store(
        store,
        config,
        paths.state_dir.clone(),
        registry,
        BackendKind::Claude,
    )
    .with_notifier(Arc::new(OsNotifier))
    .with_safety_net()
    .with_code_intel()
    .with_global_hooks(paths.config_dir.clone())
    .with_updates(Arc::new(release_check))
    .with_extensions(paths.config_dir.clone(), engine_secrets)
    .with_cli_sign_in(paths.config_dir.clone())
    .with_browser(exe);
    Ok(Arc::new(engine))
}

fn run_sandbox_revoke(paths: &ZealPaths) -> Result<()> {
    #[cfg(windows)]
    let results = zeal_sandbox::GrantLedger::open(&paths.state_dir.join("sandbox"))?.revoke_all();
    // Only Windows has containers, and so permissions for them.
    #[cfg(not(windows))]
    let results: Vec<(std::path::PathBuf, Result<(), String>)> = {
        let _ = paths;
        Vec::new()
    };
    if results.is_empty() {
        println!("No file permissions to remove.");
        return Ok(());
    }
    let mut failed = 0;
    for (path, result) in results {
        let path = escape_untrusted(&path.to_string_lossy());
        match result {
            Ok(()) => println!("Removed the permission on {path}"),
            Err(err) => {
                failed += 1;
                println!("{path}: {}", escape_untrusted(&err));
            }
        }
    }
    if failed > 0 {
        bail!("{failed} file permissions could not be removed");
    }
    Ok(())
}

fn read_hidden_line() -> Result<String> {
    use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
    use crossterm::terminal::{disable_raw_mode, enable_raw_mode};

    struct RawModeGuard;
    impl Drop for RawModeGuard {
        fn drop(&mut self) {
            let _ = disable_raw_mode();
        }
    }

    enable_raw_mode().context("failed to disable terminal echo")?;
    let _guard = RawModeGuard;
    let mut buf = String::new();
    loop {
        if let Event::Key(key) = event::read().context("failed to read key event")?
            && key.kind == KeyEventKind::Press
        {
            match key.code {
                KeyCode::Enter => return Ok(buf),
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    bail!("cancelled");
                }
                KeyCode::Backspace => {
                    buf.pop();
                }
                KeyCode::Char(c)
                    if !key.modifiers.contains(KeyModifiers::CONTROL)
                        && !key.modifiers.contains(KeyModifiers::ALT) =>
                {
                    buf.push(c);
                }
                _ => {}
            }
        }
    }
}

/// Reads a secret from piped stdin, or from a hidden prompt in a terminal.
fn read_secret(what: &str, name: &str) -> Result<SecretString> {
    let raw = if std::io::stdin().is_terminal() {
        eprint!("Enter {what} for {name} (hidden): ");
        std::io::stderr().flush()?;
        let entered = read_hidden_line()?;
        eprintln!();
        entered
    } else {
        let mut buf = String::new();
        std::io::stdin()
            .read_to_string(&mut buf)
            .with_context(|| format!("failed to read {what} from stdin"))?;
        buf
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("{what} must not be empty");
    }
    Ok(SecretString::new(trimmed.to_string()))
}

fn check_secret_name(name: &str) -> Result<()> {
    if name.is_empty() || name.chars().any(|c| c.is_whitespace() || c.is_control()) {
        bail!("a secret name must not be empty or contain spaces");
    }
    Ok(())
}

fn run_auth(action: AuthAction) -> Result<()> {
    let store = KeyringSecretStore::new();
    match action {
        AuthAction::Status => {
            for provider in [
                LlmProviderKind::Anthropic,
                LlmProviderKind::OpenAi,
                LlmProviderKind::Gemini,
            ] {
                match store.key_source(provider) {
                    Ok(Some(source)) => {
                        println!("{}: configured ({source})", provider.as_str());
                    }
                    Ok(None) => {
                        println!("{}: not configured", provider.as_str());
                    }
                    Err(err) => {
                        println!("{}: unavailable ({err})", provider.as_str());
                    }
                }
            }
            Ok(())
        }
        AuthAction::SetKey { provider } => {
            let kind: LlmProviderKind = provider.into();
            let secret = read_secret("API key", kind.as_str())?;
            store
                .set_api_key(kind, &secret)
                .context("failed to store API key in OS Keychain")?;
            println!("{}: saved to OS Keychain", kind.as_str());
            Ok(())
        }
        AuthAction::ClearKey { provider } => {
            let kind: LlmProviderKind = provider.into();
            store
                .delete_api_key(kind)
                .context("failed to delete API key from OS Keychain")?;
            println!("{}: cleared from OS Keychain", kind.as_str());
            Ok(())
        }
        AuthAction::SetSecret { name } => {
            check_secret_name(&name)?;
            let secret = read_secret("secret", &name)?;
            store
                .set_named(&name, &secret)
                .context("failed to store the secret in OS Keychain")?;
            println!("{name}: saved to OS Keychain");
            Ok(())
        }
        AuthAction::ClearSecret { name } => {
            check_secret_name(&name)?;
            store
                .delete_named(&name)
                .context("failed to delete the secret from OS Keychain")?;
            println!("{name}: cleared from OS Keychain");
            Ok(())
        }
    }
}

/// The engine of `--no-daemon`, kept so that its MCP servers are stopped at the end.
type LocalEngine = std::sync::OnceLock<Arc<CoreEngine>>;

async fn connect_client(
    paths: &ZealPaths,
    config: ZealConfig,
    no_daemon: bool,
    client_kind: ClientKind,
    local: &LocalEngine,
) -> Result<ClientConnection> {
    if no_daemon {
        let engine = build_engine(paths, config)?;
        let _ = local.set(Arc::clone(&engine));
        let client = InProcessClient::connect_as(engine, client_kind).await?;
        Ok(ClientConnection::InProcess(client))
    } else {
        let exe_path =
            std::env::current_exe().context("failed to determine current zeal executable path")?;
        let client = DaemonClient::connect_or_spawn(paths, &exe_path, client_kind).await?;
        Ok(ClientConnection::Daemon(client))
    }
}

async fn run_daemon(paths: ZealPaths, config: ZealConfig, background: bool) -> Result<()> {
    let engine = build_engine(&paths, config)?;
    let server = DaemonServer::bind(paths, engine)?;
    // Left behind by an update that replaced a running program.
    if let Ok(exe) = std::env::current_exe() {
        zeal_update::remove_old_programs(&exe);
    }

    info!(
        endpoint = %server.paths().ipc_endpoint,
        background,
        "starting zeal daemon"
    );

    let shutdown = CancellationToken::new();
    let shutdown_on_signal = shutdown.clone();
    tokio::spawn(async move {
        if let Err(err) = tokio::signal::ctrl_c().await {
            warn!(error = %err, "failed to listen for Ctrl+C signal");
            return;
        }
        info!("received Ctrl+C; shutting down zeal daemon");
        shutdown_on_signal.cancel();
    });

    server.serve(shutdown).await?;
    Ok(())
}

struct SessionTarget {
    session: Option<String>,
    workspace_root: String,
    backend: Option<BackendKind>,
    model: Option<String>,
    acp_agent: Option<String>,
    autonomy_mode: Option<AutonomyMode>,
    account: Option<String>,
}

async fn attach_or_create_session(
    conn: &mut ClientConnection,
    target: SessionTarget,
) -> Result<String> {
    match target.session {
        Some(sid) => {
            conn.send_command(ClientCommand::SubscribeSession {
                session_id: sid.clone(),
                last_seen_seq: 0,
            })
            .await?;

            // Wait deterministically for ReplayComplete before sending the new turn.
            loop {
                match conn.recv_event().await? {
                    Some(env) => match env.event {
                        ServerEvent::ReplayComplete { .. } => break,
                        ServerEvent::CommandRejected { reason } => {
                            bail!("command rejected: {reason}");
                        }
                        ServerEvent::Error { message } => {
                            bail!("error while subscribing: {message}");
                        }
                        _ => {}
                    },
                    None => bail!("connection closed while subscribing to session"),
                }
            }

            Ok(sid)
        }
        None => {
            conn.send_command(ClientCommand::CreateSession {
                workspace_root: target.workspace_root,
                title: None,
                backend: target.backend,
                model: target.model,
                autonomy_mode: target.autonomy_mode,
                acp_agent: target.acp_agent,
                reasoning_effort: None,
                account: target.account,
            })
            .await?;

            let (sid, created_seq) = loop {
                match conn.recv_event().await? {
                    Some(env) => match env.event {
                        ServerEvent::SessionCreated { session_id, .. } => {
                            break (session_id, env.seq);
                        }
                        ServerEvent::CommandRejected { reason } => {
                            bail!("command rejected: {reason}");
                        }
                        ServerEvent::Error { message } => {
                            bail!("error creating session: {message}");
                        }
                        _ => {}
                    },
                    None => bail!("connection closed before session was created"),
                }
            };

            conn.send_command(ClientCommand::SubscribeSession {
                session_id: sid.clone(),
                last_seen_seq: created_seq,
            })
            .await?;

            // Drain the empty ReplayComplete acknowledgement.
            loop {
                match conn.recv_event().await? {
                    Some(env) => match env.event {
                        ServerEvent::ReplayComplete { .. } => break,
                        ServerEvent::CommandRejected { reason } => {
                            bail!("command rejected: {reason}");
                        }
                        _ => {}
                    },
                    None => bail!("connection closed while subscribing to created session"),
                }
            }

            Ok(sid)
        }
    }
}

/// Sends a trust command and returns the status it replies with.
async fn trust_command(conn: &mut ClientConnection, command: ClientCommand) -> Result<TrustReview> {
    conn.send_command(command).await?;
    loop {
        match conn.recv_event().await? {
            Some(env) => match env.event {
                ServerEvent::WorkspaceTrustStatus {
                    workspace_root,
                    state,
                    bundle_sha256,
                    files,
                    notices,
                } => {
                    return Ok(TrustReview {
                        workspace_root,
                        state,
                        bundle_sha256,
                        files,
                        notices,
                    });
                }
                ServerEvent::CommandRejected { reason } => bail!("command rejected: {reason}"),
                _ => {}
            },
            None => bail!("connection closed before the trust status arrived"),
        }
    }
}

/// Fails if untrusted project configuration would silently make a headless turn
/// read-only. An explicit `--mode plan` accepts that.
async fn require_trust(conn: &mut ClientConnection, target: &SessionTarget) -> Result<()> {
    let workspace = match &target.session {
        Some(session_id) => WorkspaceRef::Session {
            session_id: session_id.clone(),
        },
        None => WorkspaceRef::Path {
            workspace_root: target.workspace_root.clone(),
        },
    };
    let review = trust_command(conn, ClientCommand::GetWorkspaceTrust { workspace }).await?;
    if review.state.is_restricted() && target.autonomy_mode != Some(AutonomyMode::Plan) {
        bail!(
            "the project configuration of this workspace is not trusted ({:?}). Review it with \
             `zeal trust status`, or pass `--mode plan` to run read-only",
            review.state
        );
    }
    Ok(())
}

async fn run_trust(mut conn: ClientConnection, action: TrustAction) -> Result<()> {
    let workspace = WorkspaceRef::Path {
        workspace_root: current_workspace_root()?,
    };
    let (command, show_files) = match action {
        TrustAction::Status => (ClientCommand::GetWorkspaceTrust { workspace }, true),
        TrustAction::Grant { sha256 } => (
            ClientCommand::TrustWorkspace {
                workspace,
                bundle_sha256: sha256,
            },
            false,
        ),
        TrustAction::Revoke => (ClientCommand::RevokeWorkspaceTrust { workspace }, false),
    };
    let review = trust_command(&mut conn, command).await?;

    let mut out = std::io::stdout().lock();
    let state = match review.state {
        WorkspaceTrustState::NotRequired => "no project configuration",
        WorkspaceTrustState::Trusted => "trusted",
        WorkspaceTrustState::Untrusted => "untrusted",
        WorkspaceTrustState::Changed => "changed since it was trusted",
        WorkspaceTrustState::Invalid => "invalid",
    };
    writeln!(out, "{}: {state}", escape_untrusted(&review.workspace_root))?;
    for notice in &review.notices {
        writeln!(out, "! {}", escape_untrusted(notice))?;
    }
    if show_files {
        for file in &review.files {
            writeln!(out, "\n--- {}", escape_untrusted(&file.path))?;
            for line in file.content.lines() {
                writeln!(out, "{}", escape_untrusted(line))?;
            }
        }
        if let Some(sha256) = review.grantable_sha256() {
            writeln!(out, "\nTo trust it: zeal trust grant --sha256 {sha256}")?;
        }
    }
    Ok(())
}

fn read_prompt(positional: Option<String>) -> Result<String> {
    let stdin_text = if !std::io::stdin().is_terminal() {
        let mut buf = String::new();
        std::io::stdin()
            .read_to_string(&mut buf)
            .context("failed to read piped stdin")?;
        let trimmed = buf.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    } else {
        None
    };

    match (positional, stdin_text) {
        (Some(p), Some(s)) if !p.trim().is_empty() => Ok(format!("{p}\n\n{s}")),
        (Some(p), _) if !p.trim().is_empty() => Ok(p),
        (_, Some(s)) => Ok(s),
        _ => bail!("no prompt provided (pass a positional prompt or pipe stdin)"),
    }
}

async fn run_headless(
    mut conn: ClientConnection,
    target: SessionTarget,
    json_mode: bool,
    prompt: String,
) -> Result<()> {
    require_trust(&mut conn, &target).await?;
    let session_id = attach_or_create_session(&mut conn, target).await?;

    conn.send_command(ClientCommand::SendMessage {
        session_id,
        content: prompt,
    })
    .await?;

    let mut stdout = std::io::stdout();
    let mut saw_error: Option<String> = None;

    loop {
        match conn.recv_event().await? {
            Some(env) => {
                if json_mode {
                    let line = serde_json::to_string(&env)
                        .context("failed to serialize EventEnvelope as JSON")?;
                    writeln!(stdout, "{line}")?;
                    stdout.flush()?;
                }

                match env.event {
                    ServerEvent::TokenDelta { text } => {
                        if !json_mode {
                            write!(stdout, "{text}")?;
                            stdout.flush()?;
                        }
                    }
                    ServerEvent::PermissionRequested { request_id, .. } => {
                        // Fail closed in non-interactive mode.
                        conn.send_command(ClientCommand::DenyPermission {
                            request_id,
                            reason: Some(
                                "non-interactive zeal run cannot prompt for approval".to_string(),
                            ),
                        })
                        .await?;
                    }
                    ServerEvent::TurnCompleted => {
                        if !json_mode {
                            writeln!(stdout)?;
                            stdout.flush()?;
                        }
                        break;
                    }
                    ServerEvent::AgentStateChanged { state } if state == "idle" => {
                        if !json_mode {
                            writeln!(stdout)?;
                            stdout.flush()?;
                        }
                        break;
                    }
                    ServerEvent::CommandRejected { reason } => {
                        saw_error = Some(format!("command rejected: {reason}"));
                        break;
                    }
                    ServerEvent::Error { message } => {
                        saw_error = Some(message);
                    }
                    _ => {}
                }
            }
            None => bail!("connection closed before turn completed"),
        }
    }

    if let Some(err) = saw_error {
        bail!("{err}");
    }
    Ok(())
}

async fn run_send(
    mut conn: ClientConnection,
    mut target: SessionTarget,
    message: String,
) -> Result<()> {
    require_trust(&mut conn, &target).await?;
    target.backend = Some(target.backend.unwrap_or(BackendKind::Echo));
    let session_id = attach_or_create_session(&mut conn, target).await?;

    conn.send_command(ClientCommand::SendMessage {
        session_id: session_id.clone(),
        content: message,
    })
    .await?;

    let mut response = String::new();
    loop {
        match conn.recv_event().await? {
            Some(env) => match env.event {
                ServerEvent::TokenDelta { text } => response.push_str(&text),
                ServerEvent::PermissionRequested { request_id, .. } => {
                    conn.send_command(ClientCommand::DenyPermission {
                        request_id,
                        reason: Some(
                            "non-interactive zeal send cannot prompt for approval".to_string(),
                        ),
                    })
                    .await?;
                }
                ServerEvent::TurnCompleted => break,
                ServerEvent::AgentStateChanged { state } if state == "idle" => break,
                ServerEvent::CommandRejected { reason } => {
                    bail!("command rejected: {reason}");
                }
                ServerEvent::Error { message } => {
                    bail!("{message}");
                }
                _ => {}
            },
            None => bail!("connection closed before turn completed"),
        }
    }

    println!("session: {session_id}");
    println!("{response}");
    Ok(())
}

type SessionEventRx =
    Arc<tokio::sync::Mutex<tokio::sync::mpsc::Receiver<zeal_protocol::EventEnvelope>>>;
type SessionRxMap = Arc<tokio::sync::Mutex<std::collections::HashMap<String, SessionEventRx>>>;
type SessionTxMap = Arc<
    tokio::sync::Mutex<
        std::collections::HashMap<String, tokio::sync::mpsc::Sender<zeal_protocol::EventEnvelope>>,
    >,
>;
type CreateWaiterSlot =
    Arc<tokio::sync::Mutex<Option<tokio::sync::oneshot::Sender<Result<(String, u64), String>>>>>;

struct ZealAcpHandler {
    account: Option<String>,
    cmd_tx: tokio::sync::mpsc::Sender<ClientCommand>,
    sessions: SessionRxMap,
    create_waiter: CreateWaiterSlot,
    create_lock: tokio::sync::Mutex<()>,
    backend: Option<BackendKind>,
    model: Option<String>,
    acp_agent: Option<String>,
    autonomy_mode: Option<AutonomyMode>,
}

impl ZealAcpHandler {
    fn spawn(
        mut conn: ClientConnection,
        backend: Option<BackendKind>,
        model: Option<String>,
        acp_agent: Option<String>,
        autonomy_mode: Option<AutonomyMode>,
        account: Option<String>,
    ) -> Arc<Self> {
        let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::channel::<ClientCommand>(256);
        let session_txs: SessionTxMap =
            Arc::new(tokio::sync::Mutex::new(std::collections::HashMap::new()));
        let sessions: SessionRxMap =
            Arc::new(tokio::sync::Mutex::new(std::collections::HashMap::new()));
        let create_waiter: CreateWaiterSlot = Arc::new(tokio::sync::Mutex::new(None));

        let tx_map = Arc::clone(&session_txs);
        let waiter_slot = Arc::clone(&create_waiter);
        let sessions_ref = Arc::clone(&sessions);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    maybe_cmd = cmd_rx.recv() => {
                        let Some(cmd) = maybe_cmd else {
                            break;
                        };
                        if conn.send_command(cmd).await.is_err() {
                            break;
                        }
                    }
                    recv = conn.recv_event() => {
                        let Ok(Some(env)) = recv else {
                            if let Some(tx) = waiter_slot.lock().await.take() {
                                let _ = tx.send(Err("connection closed".to_string()));
                            }
                            break;
                        };
                        match &env.event {
                            ServerEvent::SessionCreated { session_id, .. } => {
                                let (ev_tx, ev_rx) = tokio::sync::mpsc::channel(256);
                                tx_map.lock().await.insert(session_id.clone(), ev_tx);
                                sessions_ref
                                    .lock()
                                    .await
                                    .insert(session_id.clone(), Arc::new(tokio::sync::Mutex::new(ev_rx)));
                                if let Some(tx) = waiter_slot.lock().await.take() {
                                    let _ = tx.send(Ok((session_id.clone(), env.seq)));
                                }
                            }
                            ServerEvent::CommandRejected { reason } if env.session_id.is_empty() => {
                                if let Some(tx) = waiter_slot.lock().await.take() {
                                    let _ = tx.send(Err(reason.clone()));
                                }
                            }
                            _ => {
                                if let Some(ev_tx) = tx_map.lock().await.get(&env.session_id).cloned() {
                                    let _ = ev_tx.send(env).await;
                                }
                            }
                        }
                    }
                }
            }
        });

        Arc::new(Self {
            account,
            cmd_tx,
            sessions,
            create_waiter,
            create_lock: tokio::sync::Mutex::new(()),
            backend,
            model,
            acp_agent,
            autonomy_mode,
        })
    }
}

impl AcpServerHandler for ZealAcpHandler {
    fn new_session<'a>(
        &'a self,
        cwd: String,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<String, zeal_agents::AgentError>> + Send + 'a>,
    > {
        Box::pin(async move {
            let _serial = self.create_lock.lock().await;
            let resolved_cwd = if cwd.trim().is_empty() || cwd == "." {
                current_workspace_root()
                    .map_err(|e| zeal_agents::AgentError::Protocol(e.to_string()))?
            } else {
                cwd
            };
            let (tx, rx) = tokio::sync::oneshot::channel();
            *self.create_waiter.lock().await = Some(tx);
            self.cmd_tx
                .send(ClientCommand::CreateSession {
                    workspace_root: resolved_cwd,
                    title: None,
                    backend: self.backend,
                    model: self.model.clone(),
                    acp_agent: self.acp_agent.clone(),
                    reasoning_effort: None,
                    autonomy_mode: self.autonomy_mode,
                    account: self.account.clone(),
                })
                .await
                .map_err(|_| zeal_agents::AgentError::Protocol("connection closed".to_string()))?;

            let (session_id, created_seq) = rx
                .await
                .map_err(|_| zeal_agents::AgentError::Protocol("connection closed".to_string()))?
                .map_err(zeal_agents::AgentError::Protocol)?;

            self.cmd_tx
                .send(ClientCommand::SubscribeSession {
                    session_id: session_id.clone(),
                    last_seen_seq: created_seq,
                })
                .await
                .map_err(|_| zeal_agents::AgentError::Protocol("connection closed".to_string()))?;

            let rx_arc = self
                .sessions
                .lock()
                .await
                .get(&session_id)
                .cloned()
                .ok_or_else(|| {
                    zeal_agents::AgentError::Protocol("session channel missing".to_string())
                })?;
            let mut ev_rx = rx_arc.lock().await;
            while let Some(env) = ev_rx.recv().await {
                match env.event {
                    ServerEvent::ReplayComplete { .. } => return Ok(session_id),
                    ServerEvent::CommandRejected { reason } => {
                        return Err(zeal_agents::AgentError::Protocol(reason));
                    }
                    _ => {}
                }
            }
            Err(zeal_agents::AgentError::Protocol(
                "connection closed while subscribing".to_string(),
            ))
        })
    }

    fn prompt<'a>(
        &'a self,
        session_id: String,
        prompt: String,
        update_tx: tokio::sync::mpsc::Sender<AcpServerUpdate>,
        cancel: CancellationToken,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<String, zeal_agents::AgentError>> + Send + 'a>,
    > {
        Box::pin(async move {
            let rx_arc = self
                .sessions
                .lock()
                .await
                .get(&session_id)
                .cloned()
                .ok_or_else(|| {
                    zeal_agents::AgentError::Protocol(format!("unknown session '{session_id}'"))
                })?;
            let mut ev_rx = rx_arc.lock().await;

            self.cmd_tx
                .send(ClientCommand::SendMessage {
                    session_id: session_id.clone(),
                    content: prompt,
                })
                .await
                .map_err(|_| zeal_agents::AgentError::Protocol("connection closed".to_string()))?;

            let mut saw_activity = false;
            let mut saw_error: Option<String> = None;

            loop {
                tokio::select! {
                    () = cancel.cancelled() => {
                        let _ = self.cmd_tx.send(ClientCommand::CancelTurn { session_id }).await;
                        return Ok("cancelled".to_string());
                    }
                    maybe_env = ev_rx.recv() => {
                        let Some(env) = maybe_env else {
                            return Err(zeal_agents::AgentError::Protocol("connection closed".to_string()));
                        };
                        match env.event {
                            ServerEvent::AgentStateChanged { state } if state == "streaming" => {
                                saw_activity = true;
                            }
                            ServerEvent::TokenDelta { text } => {
                                saw_activity = true;
                                let _ = update_tx.send(AcpServerUpdate::AgentMessageChunk(text)).await;
                            }
                            ServerEvent::ThinkingDelta { text } => {
                                saw_activity = true;
                                let _ = update_tx.send(AcpServerUpdate::AgentThoughtChunk(text)).await;
                            }
                            ServerEvent::ToolCallStarted {
                                call_id,
                                tool_name,
                                input_summary,
                                ..
                            } => {
                                saw_activity = true;
                                let _ = update_tx.send(AcpServerUpdate::ToolCall {
                                    call_id,
                                    title: format!("{tool_name} {input_summary}"),
                                    kind: tool_name.to_ascii_lowercase(),
                                }).await;
                            }
                            ServerEvent::ToolCallCompleted {
                                call_id,
                                is_error,
                                summary,
                                status,
                                ..
                            } => {
                                saw_activity = true;
                                let acp_status = match status {
                                    Some(zeal_protocol::ToolCallStatus::Cancelled) => "cancelled",
                                    Some(
                                        zeal_protocol::ToolCallStatus::Failed
                                        | zeal_protocol::ToolCallStatus::Denied,
                                    ) => "failed",
                                    Some(zeal_protocol::ToolCallStatus::Completed) => "completed",
                                    _ if is_error => "failed",
                                    _ => "completed",
                                };
                                let _ = update_tx.send(AcpServerUpdate::ToolCallUpdate {
                                    call_id,
                                    status: acp_status.to_string(),
                                    text: Some(summary),
                                }).await;
                            }
                            ServerEvent::PermissionRequested { request_id, .. } => {
                                let _ = self.cmd_tx.send(ClientCommand::DenyPermission {
                                    request_id,
                                    reason: Some("acp-serve fails closed on permission requests".to_string()),
                                }).await;
                            }
                            ServerEvent::TurnCompleted => {
                                saw_activity = true;
                            }
                            ServerEvent::AgentStateChanged { state } if state == "idle" && saw_activity => {
                                return match saw_error {
                                    Some(err) => Err(zeal_agents::AgentError::Protocol(err)),
                                    None => Ok("end_turn".to_string()),
                                };
                            }
                            ServerEvent::Error { message } => {
                                saw_activity = true;
                                saw_error = Some(message);
                            }
                            ServerEvent::CommandRejected { reason } => {
                                return Err(zeal_agents::AgentError::Protocol(reason));
                            }
                            _ => {}
                        }
                    }
                }
            }
        })
    }

    fn cancel<'a>(
        &'a self,
        session_id: String,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<(), zeal_agents::AgentError>> + Send + 'a>,
    > {
        Box::pin(async move {
            let _ = self
                .cmd_tx
                .send(ClientCommand::CancelTurn { session_id })
                .await;
            Ok(())
        })
    }
}

/// Renders a worktree diff. Paths, lines, and hunk IDs come from the repository, so
/// characters that could control the terminal or hide a change are made visible.
fn render_diff(files: &[FileDiff]) -> String {
    let mut out = String::new();
    for file in files {
        let tag = match file.status {
            FileDiffStatus::Added => "A",
            FileDiffStatus::Modified => "M",
            FileDiffStatus::Deleted => "D",
        };
        out.push_str(&format!("[{tag}] {}\n", escape_untrusted(&file.path)));
        for hunk in &file.hunks {
            out.push_str(&format!(
                "@@ -{},{} +{},{} @@ ({})\n",
                hunk.old_start,
                hunk.old_lines,
                hunk.new_start,
                hunk.new_lines,
                escape_untrusted(&hunk.id)
            ));
            for line in &hunk.lines {
                let prefix = match line.kind {
                    DiffLineKind::Context => " ",
                    DiffLineKind::Add => "+",
                    DiffLineKind::Remove => "-",
                };
                out.push_str(&format!("{prefix}{}\n", escape_untrusted(&line.content)));
            }
        }
    }
    out
}

/// Finds the hunks to merge, or all if `wanted` is empty. IDs are compared as
/// `render_diff` shows them, so an ID can be copied from the output.
fn select_hunks(files: &[FileDiff], wanted: &[String]) -> Result<Vec<String>> {
    let ids: Vec<&String> = files
        .iter()
        .flat_map(|file| file.hunks.iter().map(|hunk| &hunk.id))
        .collect();
    if wanted.is_empty() {
        return Ok(ids.into_iter().cloned().collect());
    }
    let mut selected = Vec::new();
    for want in wanted {
        let shown = escape_untrusted(want);
        let mut matching = ids.iter().filter(|id| escape_untrusted(id) == shown);
        match (matching.next(), matching.next()) {
            (Some(id), None) => selected.push((*id).clone()),
            (None, _) => bail!("unknown hunk '{shown}'"),
            (Some(_), Some(_)) => bail!("hunk '{shown}' is ambiguous"),
        }
    }
    Ok(selected)
}

async fn run_worktree_cmd(
    mut conn: ClientConnection,
    session: Option<String>,
    action: WorktreeAction,
) -> Result<()> {
    match action {
        WorktreeAction::Create { label } => {
            let session_id = session.context("`zeal worktree create` requires --session <ID>")?;
            conn.send_command(ClientCommand::CreateWorktree {
                session_id,
                label,
                base: None,
            })
            .await?;
            loop {
                match conn.recv_event().await? {
                    Some(env) => match env.event {
                        ServerEvent::WorktreeStatusChanged { worktree } => {
                            println!("id: {}", escape_untrusted(&worktree.id));
                            println!("branch: {}", escape_untrusted(&worktree.branch));
                            println!("path: {}", escape_untrusted(&worktree.path));
                            return Ok(());
                        }
                        ServerEvent::CommandRejected { reason } => {
                            bail!("command rejected: {}", escape_untrusted(&reason));
                        }
                        _ => {}
                    },
                    None => bail!("connection closed before worktree was created"),
                }
            }
        }
        WorktreeAction::Ls => {
            let session_id = session.context("`zeal worktree ls` requires --session <ID>")?;
            conn.send_command(ClientCommand::ListWorktrees { session_id })
                .await?;
            loop {
                match conn.recv_event().await? {
                    Some(env) => match env.event {
                        ServerEvent::WorktreeList { worktrees } => {
                            for wt in worktrees {
                                println!(
                                    "{}\t{:?}\t{}\tchanged={}\t{}",
                                    escape_untrusted(&wt.id),
                                    wt.status,
                                    escape_untrusted(&wt.branch),
                                    wt.changed_files,
                                    escape_untrusted(&wt.path)
                                );
                            }
                            return Ok(());
                        }
                        ServerEvent::CommandRejected { reason } => {
                            bail!("command rejected: {}", escape_untrusted(&reason));
                        }
                        _ => {}
                    },
                    None => bail!("connection closed before worktree list arrived"),
                }
            }
        }
        WorktreeAction::Diff { worktree_id } => {
            conn.send_command(ClientCommand::GetWorktreeDiff { worktree_id })
                .await?;
            loop {
                match conn.recv_event().await? {
                    Some(env) => match env.event {
                        ServerEvent::DiffUpdated { files, .. } => {
                            print!("{}", render_diff(&files));
                            return Ok(());
                        }
                        ServerEvent::CommandRejected { reason } => {
                            bail!("command rejected: {}", escape_untrusted(&reason));
                        }
                        _ => {}
                    },
                    None => bail!("connection closed before diff arrived"),
                }
            }
        }
        WorktreeAction::Merge { worktree_id, hunks } => {
            conn.send_command(ClientCommand::GetWorktreeDiff {
                worktree_id: worktree_id.clone(),
            })
            .await?;
            let selected_hunk_ids = loop {
                match conn.recv_event().await? {
                    Some(env) => match env.event {
                        ServerEvent::DiffUpdated { files, .. } => {
                            break select_hunks(&files, &hunks)?;
                        }
                        ServerEvent::CommandRejected { reason } => {
                            bail!("command rejected: {}", escape_untrusted(&reason));
                        }
                        _ => {}
                    },
                    None => bail!("connection closed before diff arrived"),
                }
            };
            conn.send_command(ClientCommand::ApplyWorktreeHunks {
                worktree_id,
                selected_hunk_ids,
            })
            .await?;
            loop {
                match conn.recv_event().await? {
                    Some(env) => match env.event {
                        ServerEvent::WorktreeMerged {
                            applied_files,
                            applied_hunks,
                            ..
                        } => {
                            println!(
                                "merged {applied_hunks} hunk(s) across {}",
                                escape_untrusted(&applied_files.join(", "))
                            );
                            return Ok(());
                        }
                        ServerEvent::CommandRejected { reason } => {
                            bail!("command rejected: {}", escape_untrusted(&reason));
                        }
                        _ => {}
                    },
                    None => bail!("connection closed before merge completed"),
                }
            }
        }
        WorktreeAction::Rm { worktree_id, force } => {
            conn.send_command(ClientCommand::RemoveWorktree { worktree_id, force })
                .await?;
            loop {
                match conn.recv_event().await? {
                    Some(env) => match env.event {
                        ServerEvent::WorktreeStatusChanged { worktree } => {
                            println!(
                                "removed {} ({:?})",
                                escape_untrusted(&worktree.id),
                                worktree.status
                            );
                            return Ok(());
                        }
                        ServerEvent::CommandRejected { reason } => {
                            bail!("command rejected: {}", escape_untrusted(&reason));
                        }
                        _ => {}
                    },
                    None => bail!("connection closed before remove completed"),
                }
            }
        }
    }
}

/// The configured sandbox limits that this system cannot enforce, so that the processes they
/// apply to are refused.
fn unenforceable_limits(
    settings: &SandboxSettings,
    capabilities: SandboxCapabilities,
) -> Vec<&'static str> {
    if settings.mode == SandboxMode::Off {
        return Vec::new();
    }
    let container = settings.app_container && capabilities.app_container;
    let limits = [
        (
            "mode = \"read_only\"",
            settings.mode == SandboxMode::ReadOnly && !capabilities.fs_write_isolation,
        ),
        (
            "allow_network = false",
            !settings.allow_network && !(capabilities.network_block || container),
        ),
        (
            "network_allowlist",
            settings.allow_network
                && !settings.network_allowlist.is_empty()
                && !(capabilities.network_allowlist || container),
        ),
        (
            "syscall_filter",
            settings.syscall_filter == Some(true) && !capabilities.syscall_filter,
        ),
        (
            "app_container",
            settings.app_container && !capabilities.app_container,
        ),
    ];
    limits
        .into_iter()
        .filter_map(|(name, refused)| refused.then_some(name))
        .collect()
}

async fn run_health(
    paths: &ZealPaths,
    config: ZealConfig,
    default_backend: BackendKind,
    no_daemon: bool,
    json: bool,
    local: &LocalEngine,
) -> Result<()> {
    let sandbox_mode = config.sandbox.mode;
    let capabilities = SandboxRunner::capabilities();
    let not_enforceable = unenforceable_limits(&config.sandbox, capabilities);
    // Only Windows has containers, and `git` in one needs this device.
    let nul_device = cfg!(windows).then(|| zeal_sandbox::check_container().nul_device);
    let workspace_root = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));

    let mut conn = connect_client(paths, config.clone(), no_daemon, ClientKind::Cli, local).await?;
    conn.send_command(ClientCommand::CheckProviderHealth)
        .await?;
    let mut runtime_health = loop {
        match conn.recv_event().await? {
            Some(env) => match env.event {
                ServerEvent::ProviderHealthUpdated { providers } => break providers,
                ServerEvent::CommandRejected { reason } => {
                    bail!("command rejected: {reason}");
                }
                _ => {}
            },
            None => bail!("connection closed before health status arrived"),
        }
    };
    // Sign-in checks run in the background. Past the limit, report what is known.
    let checks_done = async {
        while runtime_health.iter().any(|entry| {
            entry.sign_in_checking || entry.named_accounts.iter().any(|acc| acc.sign_in_checking)
        }) {
            match conn.recv_event().await {
                Ok(Some(env)) => {
                    if let ServerEvent::ProviderHealthUpdated { providers } = env.event {
                        runtime_health = providers;
                    }
                }
                _ => break,
            }
        }
    };
    let _ = tokio::time::timeout(std::time::Duration::from_secs(20), checks_done).await;

    let secrets = KeyringSecretStore::new();
    let tracker = RateLimitTracker::new(config.routing.clone());
    let mut report = evaluate_health_report(
        &config,
        default_backend,
        Some(&secrets),
        &tracker,
        &workspace_root,
        now,
    );
    let custom_codex = config.codex.binary.as_deref().map(str::trim);
    overlay_runtime_health(
        &mut report,
        &runtime_health,
        custom_codex.filter(|binary| !binary.is_empty()),
    );

    if json {
        let mut enforced = serde_json::to_value(capabilities)?;
        if let Some(nul_device) = nul_device {
            enforced["nul_device"] = nul_device.into();
        }
        let payload = serde_json::json!({
            "defaults": report.defaults,
            "native_providers": report.native_providers,
            "providers": report.providers,
            "git": report.git,
            "sandbox": {
                "mode": sandbox_mode,
                "capabilities": enforced,
                "not_enforceable": not_enforceable,
            },
            "warnings": report.warnings,
            "recommendations": report.recommendations,
        });
        println!("{}", serde_json::to_string_pretty(&payload)?);
        return Ok(());
    }

    println!("Defaults:");
    println!(
        "  backend={} model={} (provider={}, ready={})",
        report.defaults.default_backend.as_str(),
        report.defaults.default_model,
        report.defaults.default_model_provider.as_str(),
        report.defaults.default_model_ready
    );

    println!("\nNative Providers:");
    for p in &report.native_providers {
        let state = if p.configured {
            match p.source.as_deref() {
                Some(src) => format!("configured ({src})"),
                None => "configured".to_string(),
            }
        } else {
            "not configured".to_string()
        };
        let marker = if p.selected_for_default_model {
            " [default model]"
        } else {
            ""
        };
        println!("  {:<12} {state}{marker}", p.provider.as_str());
    }

    println!("\nBackends & CLIs:");
    for entry in &report.providers {
        let name = match (entry.acp_agent.as_deref(), entry.llm_provider) {
            (Some(agent), _) => format!("{}:{agent}", entry.backend.as_str()),
            (None, Some(provider)) => format!("{}:{}", entry.backend.as_str(), provider.as_str()),
            (None, None) => entry.backend.as_str().to_string(),
        };
        let sign_in = entry.sign_in.map(|state| {
            let label = state.label();
            format!("{}{}", label[..1].to_lowercase(), &label[1..])
        });
        let status = match &entry.status {
            ProviderHealthStatus::ExecutableFound { .. } if sign_in.is_some() => {
                match entry.cli_version.as_deref() {
                    Some(version) => format!("installed {version}"),
                    None => "installed".to_string(),
                }
            }
            ProviderHealthStatus::Ready => match entry.detail.as_deref() {
                Some(detail) => format!("ready ({detail})"),
                None => "ready".to_string(),
            },
            ProviderHealthStatus::ExecutableFound { detail } => {
                format!("executable found ({detail})")
            }
            ProviderHealthStatus::RateLimited {
                reset_at_unix: Some(ts),
            } => format!("rate_limited (reset_at={ts})"),
            ProviderHealthStatus::RateLimited {
                reset_at_unix: None,
            } => "rate_limited".to_string(),
            ProviderHealthStatus::Unavailable { reason } => format!("unavailable ({reason})"),
        };
        match sign_in {
            Some(sign_in) if !matches!(entry.status, ProviderHealthStatus::Unavailable { .. }) => {
                println!("  {name:<18} {status}, {sign_in}");
            }
            _ => println!("  {name:<18} {status}"),
        }
        for account in &entry.named_accounts {
            let acc_sign_in = account.sign_in.map_or_else(
                || "not checked".to_string(),
                |state| {
                    let label = state.label();
                    format!("{}{}", label[..1].to_lowercase(), &label[1..])
                },
            );
            let rate = match account.rate_limited_until {
                Some(ts) => format!(", rate_limited (reset_at={ts})"),
                None => String::new(),
            };
            println!(
                "    account {:<12} {} ({}){rate}",
                account.name, acc_sign_in, account.dir
            );
        }
        if let Some(setup) = &entry.setup
            && setup.state != CliInstallState::Current
        {
            let indent = "";
            println!("  {indent:<18} {}", setup.state.label());
            if setup.state.needs_action() {
                match &setup.command {
                    Some(command) => println!("  {indent:<18} run: {command}"),
                    None => println!("  {indent:<18} see {}", setup.docs_url),
                }
            }
        }
    }

    println!("\nGit & Checkpoints:");
    if !report.git.checkpoints_enabled {
        println!("  checkpoints disabled");
    } else if report.git.git_ready {
        let path = report.git.git_path.as_deref().unwrap_or("git");
        println!("  ready ({path})");
    } else {
        let reason = report.git.reason.as_deref().unwrap_or("Git not found");
        println!("  unavailable ({reason})");
    }

    let mut enforced_list: Vec<&'static str> = Vec::new();
    if sandbox_mode != zeal_protocol::SandboxMode::Off {
        if capabilities.process_tree_kill {
            enforced_list.push("process_tree_kill");
        }
        if capabilities.resource_quotas {
            enforced_list.push("resource_quotas");
        }
        if capabilities.restricted_token {
            enforced_list.push("restricted_token");
        }
        if capabilities.fs_write_isolation {
            enforced_list.push("fs_write_isolation");
        }
        if capabilities.network_block {
            enforced_list.push("network_block");
        }
        if capabilities.network_allowlist {
            enforced_list.push("network_allowlist");
        }
        if capabilities.syscall_filter {
            enforced_list.push("syscall_filter");
        }
        if config.sandbox.app_container && capabilities.app_container {
            enforced_list.push("app_container (experimental)");
        }
    }
    let enforced_summary = if enforced_list.is_empty() {
        "none".to_string()
    } else {
        enforced_list.join(", ")
    };

    println!("\nSandbox mode: {sandbox_mode:?}");
    println!("  Enforced capabilities: {enforced_summary}");
    println!(
        "  process_tree_kill={} resource_quotas={} restricted_token={} fs_write_isolation={}",
        capabilities.process_tree_kill,
        capabilities.resource_quotas,
        capabilities.restricted_token,
        capabilities.fs_write_isolation
    );
    println!(
        "  network_block={} network_allowlist={} syscall_filter={} app_container={}",
        capabilities.network_block,
        capabilities.network_allowlist,
        capabilities.syscall_filter,
        capabilities.app_container
    );
    if sandbox_mode != zeal_protocol::SandboxMode::Off
        && !capabilities.fs_write_isolation
        && !config.sandbox.app_container
    {
        if capabilities.resource_quotas {
            println!(
                "  Default limits: OS filesystem write isolation and network blocking are not enforced in default mode on this system; Zeal enforces process-tree kill, resource quotas, environment scrubbing, and permission checks."
            );
        } else {
            println!(
                "  Default limits: OS filesystem write isolation and network blocking are not enforced in default mode on this system; Zeal enforces process-tree kill, environment scrubbing, and permission checks."
            );
        }
    }
    #[cfg(windows)]
    let os_context = zeal_sandbox::windows_version_label()
        .map(|label| format!(" [{label}]"))
        .unwrap_or_default();
    #[cfg(not(windows))]
    let os_context = String::new();
    match nul_device {
        Some(true) => println!("  NUL device in a container: yes{os_context}"),
        Some(false) => println!(
            "  NUL device in a container: no{os_context} (git and Git Bash do not work with app_container)"
        ),
        None => {}
    }
    if cfg!(windows) || config.sandbox.app_container {
        println!(
            "  AppContainer: experimental; AppContainer + external-agent combinations are unverified."
        );
    }
    for limit in not_enforceable {
        println!("  {limit} cannot be enforced on this system, so sandboxed processes are refused");
    }
    if !config.sandbox.network_allowlist.is_empty() {
        println!(
            "  The network list does not cover hooks, language servers, or requests of Zeal itself"
        );
    }

    if !report.warnings.is_empty() {
        println!("\nWarnings:");
        for warning in &report.warnings {
            println!("  - {warning}");
        }
    }
    if !report.recommendations.is_empty() {
        println!("\nRecommendations:");
        for rec in &report.recommendations {
            println!("  - {rec}");
        }
    }
    Ok(())
}

fn format_opt_tokens(value: Option<u64>, incomplete: bool) -> String {
    match value {
        None => "-".to_string(),
        Some(n) if incomplete => format!("{n}+"),
        Some(n) => n.to_string(),
    }
}

fn format_opt_cost(cost_micros: Option<u64>, incomplete: bool) -> String {
    match cost_micros {
        None => "-".to_string(),
        Some(micros) => {
            let dollars = micros / 1_000_000;
            let frac = (micros % 1_000_000) / 100;
            let suffix = if incomplete { "+" } else { "" };
            format!("${dollars}.{frac:04}{suffix}")
        }
    }
}

fn render_usage_table(rows: &[UsageRow]) -> String {
    if rows.is_empty() {
        return "no usage recorded\n".to_string();
    }
    let mut out = String::from("backend  model  turns  input  cached  output  cost\n");
    for row in rows {
        let incomplete = row.has_gaps;
        let model = row
            .model
            .as_deref()
            .map(escape_untrusted)
            .unwrap_or_else(|| "-".to_string());
        out.push_str(&format!(
            "{}  {}  {}  {}  {}  {}  {}\n",
            escape_untrusted(row.backend.as_str()),
            model,
            row.turns,
            format_opt_tokens(row.input_tokens, incomplete),
            format_opt_tokens(row.cached_tokens, incomplete),
            format_opt_tokens(row.output_tokens, incomplete),
            format_opt_cost(row.cost_micros, incomplete),
        ));
    }
    out
}

async fn run_usage(
    mut conn: ClientConnection,
    session_id: Option<String>,
    days: u32,
) -> Result<()> {
    conn.send_command(ClientCommand::GetUsage { session_id, days })
        .await?;
    loop {
        match conn.recv_event().await? {
            Some(env) => match env.event {
                ServerEvent::UsageReport { rows, .. } => {
                    print!("{}", render_usage_table(&rows));
                    return Ok(());
                }
                ServerEvent::CommandRejected { reason } => {
                    bail!("command rejected: {}", escape_untrusted(&reason));
                }
                _ => {}
            },
            None => bail!("connection closed before usage report arrived"),
        }
    }
}

/// Longest wait for blocking work after the command has finished.
const SHUTDOWN_LIMIT: std::time::Duration = std::time::Duration::from_secs(5);

#[cfg(feature = "gui")]
fn paths_refer_to_same_dir(a: &std::path::Path, b: &std::path::Path) -> bool {
    let key = |p: &std::path::Path| {
        let raw = zeal_core::workspace_key(p).unwrap_or_else(|_| p.to_string_lossy().into_owned());
        let normalized = raw.replace('\\', "/");
        let trimmed = if normalized.len() > 1 && !normalized.ends_with(":/") {
            normalized.trim_end_matches('/').to_string()
        } else {
            normalized
        };
        if cfg!(windows) {
            trimmed.to_ascii_lowercase()
        } else {
            trimmed
        }
    };
    key(a) == key(b)
}

#[cfg(feature = "gui")]
fn canonical_workspace_string(path: &std::path::Path) -> String {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let raw = resolved.to_string_lossy().into_owned();
    raw.strip_prefix(r"\\?\").unwrap_or(&raw).to_string()
}

#[cfg(feature = "gui")]
fn resolve_gui_workspace_root(
    explicit_path: Option<&std::path::Path>,
    launcher: bool,
    session_id: Option<&str>,
    cwd: &std::path::Path,
    exe_path: &std::path::Path,
    state_dir: &std::path::Path,
) -> Option<String> {
    if session_id.is_some() {
        return None;
    }
    if let Some(explicit) = explicit_path {
        if explicit.is_dir()
            && zeal_core::check_default_workspace(explicit, Some(state_dir)).is_ok()
        {
            return Some(canonical_workspace_string(explicit));
        }
        return None;
    }
    if launcher {
        return None;
    }
    if zeal_core::check_default_workspace(cwd, Some(state_dir)).is_err() {
        return None;
    }
    if let Some(exe_dir) = exe_path.parent()
        && paths_refer_to_same_dir(cwd, exe_dir)
    {
        return None;
    }
    Some(canonical_workspace_string(cwd))
}

#[cfg(feature = "gui")]
fn append_gui_diagnostic(log_path: Option<&std::path::Path>, text: &str) {
    let Some(path) = log_path else {
        return;
    };
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "\n{text}");
    }
}

#[cfg(feature = "gui")]
fn report_gui_startup_error(
    report: StartupErrorReport,
    paths: Option<ZealPaths>,
    open_window: bool,
) -> anyhow::Error {
    let diagnostic = report.format_diagnostic_text();
    let log_path = report.log_path.clone();
    tracing::error!(kind = report.kind.label(), "desktop startup failed");
    append_gui_diagnostic(log_path.as_deref(), &diagnostic);
    let _ = writeln!(std::io::stderr(), "{diagnostic}");
    if open_window && let Err(win_err) = run_startup_error_window(report, paths) {
        let secondary = format!("could not open startup error window: {win_err}");
        tracing::error!(error = %win_err, "could not open startup error window");
        append_gui_diagnostic(log_path.as_deref(), &secondary);
        let _ = writeln!(std::io::stderr(), "{secondary}");
    }
    anyhow::anyhow!("zeal gui failed to start")
}

#[cfg(not(feature = "gui"))]
fn format_config_startup_error(err: &CoreError, paths: &ZealPaths) -> String {
    let sanitize = zeal_protocol::redact_secrets;
    let detail = sanitize(&err.to_string());
    let (label, title, summary, config_path, hint) = match err {
        CoreError::ConfigParse { path, .. } => (
            "Invalid configuration",
            "Configuration could not be loaded",
            format!(
                "{detail}. Zeal left your configuration file unchanged and did not overwrite it."
            ),
            path.as_path(),
            format!(
                "Fix the error in {}, or move it aside to start with defaults.",
                path.display()
            ),
        ),
        CoreError::Io { path, .. } => {
            let target = path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "a required directory or file".to_string());
            (
                "Inaccessible directory",
                "Zeal could not access a required folder",
                format!(
                    "Could not access {target}: {detail}. Existing configuration files were not modified."
                ),
                paths.config_file.as_path(),
                "Check that the config and state paths exist as writable directories.".to_string(),
            )
        }
        CoreError::Acl(_) | CoreError::HomeDirUnavailable => (
            "Inaccessible directory",
            "Zeal could not access a required folder",
            format!("{detail}. Existing configuration files were not modified."),
            paths.config_file.as_path(),
            "Check folder permissions or set ZEAL_CONFIG_DIR and ZEAL_STATE_DIR to writable directories.".to_string(),
        ),
        _ => (
            "Startup error",
            "Zeal could not start",
            detail,
            paths.config_file.as_path(),
            "Fix the reported issue and restart Zeal.".to_string(),
        ),
    };
    sanitize(&format!(
        "Zeal Startup Error ({label}): {title}\n\n\
         {summary}\n\n\
         Paths:\n\
         Config file: {}\n\
         State directory: {}\n\
         IPC endpoint: {}\n\n\
         Recovery steps:\n\
         1. {hint}\n\
         2. If a background daemon is still running, run `zeal daemon stop` (works even with invalid config).\n\
         3. Restart Zeal.",
        config_path.display(),
        paths.state_dir.display(),
        paths.ipc_endpoint,
    ))
}

fn run_with_runtime<F>(fut: F) -> Result<()>
where
    F: std::future::Future<Output = Result<()>>,
{
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("failed to initialize tokio runtime")?;
    let result = rt.block_on(fut);
    // Dropping the runtime would wait for blocking work without a limit, such as a call to
    // the network that hangs.
    rt.shutdown_timeout(SHUTDOWN_LIMIT);
    result
}

/// Strips macOS LaunchServices `-psn_*` flags and opens the GUI when launched
/// from Finder/Spotlight/Dock with no CLI arguments.
#[cfg(any(test, target_os = "macos"))]
fn normalize_macos_launch_args(args: Vec<String>, is_launchservices: bool) -> Vec<String> {
    let mut iter = args.into_iter();
    let program = iter.next().unwrap_or_else(|| "zeal".to_string());
    let rest: Vec<String> = iter.filter(|arg| !arg.starts_with("-psn_")).collect();
    if cfg!(feature = "gui") && is_launchservices && rest.is_empty() {
        vec![program, "gui".to_string(), "--launcher".to_string()]
    } else {
        let mut out = Vec::with_capacity(1 + rest.len());
        out.push(program);
        out.extend(rest);
        out
    }
}

fn main() -> Result<()> {
    if let Some(code) = hidden::dispatch(&std::env::args_os().collect::<Vec<_>>()) {
        std::process::exit(code);
    }
    #[cfg(target_os = "macos")]
    let cli = {
        let is_launchservices =
            std::env::var("XPC_SERVICE_NAME").is_ok_and(|v| v.starts_with("application."));
        let args = normalize_macos_launch_args(std::env::args().collect(), is_launchservices);
        Cli::parse_from(args)
    };
    #[cfg(not(target_os = "macos"))]
    let cli = Cli::parse();

    // Recovery-independent commands run without loading `config.toml` so users can
    // inspect credentials, revoke sandbox grants, update, or stop a running daemon
    // even when the configuration file is invalid or malformed.
    match cli.command {
        Some(Commands::Auth { action }) => {
            init_tracing("info", TracingTarget::Stderr);
            return run_auth(action);
        }
        Some(Commands::Sandbox {
            action: SandboxAction::Revoke,
        }) => {
            init_tracing("info", TracingTarget::Stderr);
            let paths = ZealPaths::resolve()?;
            return run_sandbox_revoke(&paths);
        }
        Some(Commands::Daemon {
            action: Some(DaemonAction::Stop { force }),
            ..
        }) => {
            init_tracing("info", TracingTarget::Stderr);
            let paths = ZealPaths::resolve()?;
            return run_with_runtime(
                async move { exit_with(update::stop_daemon(&paths, force).await) },
            );
        }
        Some(Commands::Update { check, force }) => {
            init_tracing("info", TracingTarget::Stderr);
            let paths = ZealPaths::resolve()?;
            return run_with_runtime(async move {
                exit_with(update::update(&paths, check, force).await?)
            });
        }
        #[cfg(feature = "gui")]
        Some(Commands::Gui {
            launcher: gui_launcher,
            workspace: gui_workspace,
        }) => {
            if cli.account.is_some() {
                bail!("--account is not supported by the desktop app");
            }
            let own_console = console::is_own();
            let paths = match ZealPaths::resolve() {
                Ok(paths) => paths,
                Err(err) => {
                    init_tracing("info", TracingTarget::Stderr);
                    return Err(report_gui_startup_error(
                        StartupErrorReport::from_paths_error(&err, None, None),
                        None,
                        true,
                    ));
                }
            };
            let dirs_result = paths.ensure_dirs();
            let (log_file, log_path) = open_state_log(&paths, "gui.log", dirs_result.is_ok());
            // Initialize logging before loading `config.toml` so parse/IO errors are captured.
            init_tracing(
                "info",
                log_file.map_or(TracingTarget::Stderr, TracingTarget::File),
            );
            if let Err(err) = dirs_result {
                return Err(report_gui_startup_error(
                    StartupErrorReport::from_core_error(&err, Some(&paths), log_path),
                    Some(paths),
                    true,
                ));
            }
            let config = match ZealConfig::load_or_default(&paths.config_file) {
                Ok(config) => config,
                Err(err) => {
                    return Err(report_gui_startup_error(
                        StartupErrorReport::from_core_error(&err, Some(&paths), log_path),
                        Some(paths),
                        true,
                    ));
                }
            };
            let exe_path = match std::env::current_exe() {
                Ok(exe) => exe,
                Err(err) => {
                    return Err(report_gui_startup_error(
                        StartupErrorReport::other(
                            "Zeal could not locate its executable",
                            &err.to_string(),
                            Some(&paths),
                            log_path,
                        ),
                        Some(paths),
                        true,
                    ));
                }
            };
            let workspace_root = std::env::current_dir().ok().and_then(|cwd| {
                resolve_gui_workspace_root(
                    gui_workspace.as_deref(),
                    gui_launcher,
                    cli.session.as_deref(),
                    &cwd,
                    &exe_path,
                    &paths.state_dir,
                )
            });
            let reduced_motion = config.appearance.reduced_motion;
            let privacy_mode = config.privacy.mode;
            let in_process_engine = if cli.no_daemon {
                match build_engine(&paths, config) {
                    Ok(engine) => Some(engine),
                    Err(err) => {
                        let report = match err.downcast_ref::<CoreError>() {
                            Some(core_err) => StartupErrorReport::from_core_error(
                                core_err,
                                Some(&paths),
                                log_path,
                            ),
                            None => StartupErrorReport::other(
                                "Zeal could not initialize its local engine",
                                &err.to_string(),
                                Some(&paths),
                                log_path,
                            ),
                        };
                        return Err(report_gui_startup_error(report, Some(paths), true));
                    }
                }
            } else {
                None
            };
            let recovery_paths = paths.clone();
            let managed =
                update::detect_package_manager_with_state(&exe_path, Some(&paths.state_dir));
            let build = BuildInfo::new(
                env!("CARGO_PKG_VERSION"),
                env!("ZEAL_BUILD_CHANNEL"),
                option_env!("ZEAL_BUILD_COMMIT"),
                option_env!("ZEAL_BUILD_DATE"),
                zeal_update::ReleaseKey::embedded().is_ok(),
                zeal_update::TARGET,
                managed.map(|pm| (pm.name(), pm.upgrade_command())),
            );
            let opts = GuiLaunchOptions {
                build,
                log_path: log_path.clone(),
                reduced_motion,
                privacy_mode,
                paths,
                exe_path,
                no_daemon: cli.no_daemon,
                in_process_engine,
                session_id: cli.session,
                workspace_root,
                backend: cli.backend.and_then(BackendArg::to_backend),
                model: cli.model,
                acp_agent: cli.acp_agent,
                autonomy_mode: cli.mode.map(Into::into),
                theme_mode: ThemeMode::Dark,
                surface_style: SurfaceStyle::Solid,
            };
            if own_console {
                console::release();
            }
            if let Err(err) = run_gui(opts) {
                let report =
                    StartupErrorReport::from_gui_error(&err, Some(&recovery_paths), log_path);
                return Err(report_gui_startup_error(
                    report,
                    Some(recovery_paths),
                    false,
                ));
            }
            return Ok(());
        }
        #[cfg(not(feature = "gui"))]
        Some(Commands::Gui { .. }) => {
            bail!(
                "This `zeal` binary was built without desktop GUI support (Cargo feature `gui` is disabled).\n\n\
                 Use the terminal UI or headless CLI instead:\n\
                 - Terminal UI: `zeal`\n\
                 - Headless CLI: `zeal run \"<prompt>\"`\n\n\
                 To use `zeal gui`, build or install with desktop support enabled:\n\
                 - From source: `cargo build --release -p zeal-cli` (default features include `gui`)\n\
                 - With Cargo install: `cargo install --path crates/zeal-cli --features gui`\n\
                 - Or download a prebuilt desktop release from https://github.com/P541M/zeal/releases"
            );
        }
        _ => {}
    }

    let paths = ZealPaths::resolve()?;
    let config = match ZealConfig::load_or_default(&paths.config_file) {
        Ok(config) => config,
        Err(err) => {
            #[cfg(feature = "gui")]
            let diagnostic = StartupErrorReport::from_core_error(&err, Some(&paths), None)
                .format_diagnostic_text();
            #[cfg(not(feature = "gui"))]
            let diagnostic = format_config_startup_error(&err, &paths);
            bail!("{diagnostic}");
        }
    };
    init_tracing(
        &config.logging.level,
        tracing_target_for_command(cli.command.as_ref(), &paths),
    );

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("failed to initialize tokio runtime")?;
    let result = rt.block_on(async move {
        let local = LocalEngine::new();
        let result = run_command(cli, paths, config, &local).await;
        if let Some(engine) = local.get() {
            engine.shutdown().await;
        }
        result
    });
    // Dropping the runtime would wait for blocking work without a limit, such as a call to
    // the network that hangs.
    rt.shutdown_timeout(SHUTDOWN_LIMIT);
    result
}

/// Ends the process with `code` if it is not success.
fn exit_with(code: i32) -> Result<()> {
    if code != 0 {
        let _ = std::io::stdout().flush();
        std::process::exit(code);
    }
    Ok(())
}

/// The backend and folder of `--account <name>`, which only new chats take.
fn resolve_account(cli: &Cli, config: &ZealConfig, name: &str) -> Result<(BackendKind, String)> {
    let creates_chat = matches!(
        cli.command,
        None | Some(Commands::Run { .. } | Commands::Send { .. } | Commands::AcpServe)
    );
    if !creates_chat || cli.session.is_some() {
        bail!("--account applies to new chats only (`zeal`, `run`, `send` and `acp-serve`)");
    }
    let Some(kind) = cli
        .backend
        .and_then(BackendArg::to_backend)
        .or(config.routing.default_backend)
    else {
        bail!("--account needs --backend claude or --backend codex");
    };
    let Some(dir) = config.accounts.dir_for_name(kind, name) else {
        bail!(
            "no {} account is named '{}' in config.toml",
            kind.as_str(),
            escape_untrusted(name)
        );
    };
    Ok((kind, dir.to_string_lossy().into_owned()))
}

async fn run_command(
    cli: Cli,
    paths: ZealPaths,
    config: ZealConfig,
    local: &LocalEngine,
) -> Result<()> {
    let mut backend = cli.backend.and_then(BackendArg::to_backend);
    let autonomy_mode = cli.mode.map(Into::into);
    let account = match cli.account.as_deref() {
        Some(name) => {
            let (kind, dir) = resolve_account(&cli, &config, name)?;
            backend = Some(kind);
            Some(dir)
        }
        None => None,
    };

    match cli.command {
        Some(Commands::Daemon {
            background,
            action: None,
        }) => run_daemon(paths, config, background).await,
        Some(Commands::Daemon {
            action: Some(DaemonAction::Stop { force }),
            ..
        }) => exit_with(update::stop_daemon(&paths, force).await),
        Some(Commands::Update { check, force }) => {
            exit_with(update::update(&paths, check, force).await?)
        }
        Some(Commands::Run { json, prompt }) => {
            let combined_prompt = read_prompt(prompt)?;
            let workspace_root = current_workspace_root()?;
            let conn =
                connect_client(&paths, config, cli.no_daemon, ClientKind::Cli, local).await?;
            run_headless(
                conn,
                SessionTarget {
                    session: cli.session,
                    workspace_root,
                    backend,
                    model: cli.model,
                    acp_agent: cli.acp_agent,
                    autonomy_mode,
                    account,
                },
                json,
                combined_prompt,
            )
            .await
        }
        Some(Commands::Send { message }) => {
            let workspace_root = current_workspace_root()?;
            let conn =
                connect_client(&paths, config, cli.no_daemon, ClientKind::Cli, local).await?;
            run_send(
                conn,
                SessionTarget {
                    session: cli.session,
                    workspace_root,
                    backend,
                    model: cli.model,
                    acp_agent: cli.acp_agent,
                    autonomy_mode,
                    account,
                },
                message,
            )
            .await
        }
        Some(Commands::Trust { action }) => {
            if cli.no_daemon && matches!(action, TrustAction::Grant { .. }) {
                // Only the daemon can tell whether an agent started this process (D18).
                bail!("`zeal trust grant` needs the daemon; run it without --no-daemon");
            }
            let conn =
                connect_client(&paths, config, cli.no_daemon, ClientKind::Cli, local).await?;
            run_trust(conn, action).await
        }
        Some(Commands::Auth { action }) => run_auth(action),
        Some(Commands::AcpServe) => {
            let conn =
                connect_client(&paths, config, cli.no_daemon, ClientKind::Cli, local).await?;
            let handler = ZealAcpHandler::spawn(
                conn,
                backend,
                cli.model,
                cli.acp_agent,
                autonomy_mode,
                account,
            );
            let stdin = tokio::io::BufReader::new(tokio::io::stdin());
            let stdout = tokio::io::stdout();
            run_acp_server(stdin, stdout, handler)
                .await
                .context("ACP server failed")?;
            Ok(())
        }
        Some(Commands::Worktree { action }) => {
            let conn =
                connect_client(&paths, config, cli.no_daemon, ClientKind::Cli, local).await?;
            run_worktree_cmd(conn, cli.session, action).await
        }
        Some(Commands::Health { json }) => {
            let default_backend =
                backend.unwrap_or_else(|| config.routing.default_backend.unwrap_or_default());
            run_health(&paths, config, default_backend, cli.no_daemon, json, local).await
        }
        Some(Commands::Usage { days }) => {
            let conn =
                connect_client(&paths, config, cli.no_daemon, ClientKind::Cli, local).await?;
            run_usage(conn, cli.session, days).await
        }
        Some(Commands::Queue { action }) => {
            let workspace_root = current_workspace_root()?;
            let conn =
                connect_client(&paths, config, cli.no_daemon, ClientKind::Cli, local).await?;
            run_queue_cmd(
                conn,
                workspace_root,
                backend,
                cli.model,
                autonomy_mode,
                cli.acp_agent,
                action,
            )
            .await
        }
        Some(Commands::Review {
            worktree_id,
            reviewer,
            model,
            json,
        }) => {
            let conn =
                connect_client(&paths, config, cli.no_daemon, ClientKind::Cli, local).await?;
            run_review_cmd(
                conn,
                cli.session,
                worktree_id,
                reviewer.and_then(BackendArg::to_backend),
                model,
                json,
            )
            .await
        }
        Some(Commands::Sandbox {
            action: SandboxAction::Revoke,
        }) => run_sandbox_revoke(&paths),
        Some(Commands::Gui { .. }) => {
            unreachable!("Commands::Gui is dispatched directly on the main OS thread")
        }
        None => {
            let workspace_root = current_workspace_root()?;
            let explicit_backend = backend.is_some() || cli.session.is_some();
            let conn =
                connect_client(&paths, config, cli.no_daemon, ClientKind::Tui, local).await?;
            let reconnect = if cli.no_daemon {
                None
            } else {
                Some(TuiReconnectConfig {
                    paths: paths.clone(),
                    exe_path: std::env::current_exe()
                        .context("failed to determine current zeal executable path")?,
                })
            };
            run_tui(
                conn,
                TuiLaunchOptions {
                    session_id: cli.session,
                    workspace_root,
                    backend,
                    model: cli.model,
                    acp_agent: cli.acp_agent,
                    autonomy_mode,
                    explicit_backend,
                    account,
                    reconnect,
                },
            )
            .await?;
            Ok(())
        }
    }
}

async fn run_queue_cmd(
    mut conn: ClientConnection,
    workspace_root: String,
    backend: Option<BackendKind>,
    model: Option<String>,
    autonomy_mode: Option<AutonomyMode>,
    acp_agent: Option<String>,
    action: QueueAction,
) -> Result<()> {
    let (cmd, json) = match action {
        QueueAction::Add {
            prompt,
            isolation,
            verification_gate,
            json,
        } => (
            ClientCommand::EnqueueTask {
                workspace_root,
                prompt,
                backend,
                model,
                acp_agent,
                isolation: isolation.into(),
                autonomy_mode: autonomy_mode.unwrap_or(AutonomyMode::Supervised),
                verification_gate,
            },
            json,
        ),
        QueueAction::Ls { json } => (ClientCommand::ListTasks, json),
        QueueAction::Cancel { task_id } => (ClientCommand::CancelTask { task_id }, false),
    };

    conn.send_command(cmd).await?;
    loop {
        let Some(env) = conn.recv_event().await? else {
            bail!("daemon closed connection before replying");
        };
        match env.event {
            ServerEvent::TaskQueueUpdated { tasks } => {
                if json {
                    println!("{}", serde_json::to_string_pretty(&tasks)?);
                } else if tasks.is_empty() {
                    println!("no queued tasks");
                } else {
                    for t in &tasks {
                        let backend = t.backend.map_or("auto", BackendKind::as_str);
                        let wt = t.worktree_id.as_deref().unwrap_or("local");
                        let prompt = escape_untrusted(t.prompt.lines().next().unwrap_or(""));
                        println!(
                            "{}\t{}\t{backend}\t{wt}\t{prompt}",
                            escape_untrusted(&t.id),
                            t.status.as_str()
                        );
                    }
                }
                return Ok(());
            }
            ServerEvent::CommandRejected { reason } => bail!("{reason}"),
            _ => {}
        }
    }
}

async fn run_review_cmd(
    mut conn: ClientConnection,
    session_id: Option<String>,
    worktree_id: String,
    reviewer_backend: Option<BackendKind>,
    reviewer_model: Option<String>,
    json: bool,
) -> Result<()> {
    let sid = match session_id {
        Some(sid) => sid,
        None => {
            conn.send_command(ClientCommand::ListSessions).await?;
            let sessions = loop {
                let Some(env) = conn.recv_event().await? else {
                    bail!("daemon closed connection while listing sessions");
                };
                match env.event {
                    ServerEvent::SessionList { sessions } => break sessions,
                    ServerEvent::CommandRejected { reason } => bail!("{reason}"),
                    _ => {}
                }
            };
            if sessions.is_empty() {
                bail!("no sessions found; pass --session <ID>");
            }
            let mut found_sid = None;
            for s in &sessions {
                conn.send_command(ClientCommand::ListWorktrees {
                    session_id: s.session_id.clone(),
                })
                .await?;
                loop {
                    let Some(env) = conn.recv_event().await? else {
                        bail!("daemon closed connection while locating worktree");
                    };
                    match env.event {
                        ServerEvent::WorktreeList { worktrees } => {
                            if worktrees.iter().any(|w| w.id == worktree_id) {
                                found_sid = Some(s.session_id.clone());
                            }
                            break;
                        }
                        ServerEvent::CommandRejected { .. } => break,
                        _ => {}
                    }
                }
                if found_sid.is_some() {
                    break;
                }
            }
            found_sid.ok_or_else(|| {
                anyhow::anyhow!(
                    "could not find session owning worktree '{worktree_id}'; pass --session <ID>"
                )
            })?
        }
    };

    conn.send_command(ClientCommand::RequestCrossReview {
        session_id: sid,
        worktree_id,
        reviewer_backend,
        reviewer_model,
    })
    .await?;

    loop {
        let Some(env) = conn.recv_event().await? else {
            bail!("daemon closed connection before review completed");
        };
        match env.event {
            ServerEvent::CrossReviewCompleted { review } => {
                if json {
                    println!("{}", serde_json::to_string_pretty(&review)?);
                } else {
                    println!(
                        "Review {} ({} -> {}): {} finding(s)",
                        escape_untrusted(&review.id),
                        review.author_backend.as_str(),
                        review.reviewer_backend.as_str(),
                        review.findings.len()
                    );
                    for f in &review.findings {
                        let loc = match f.line {
                            Some(line) => format!("{}:{line}", escape_untrusted(&f.file)),
                            None => escape_untrusted(&f.file),
                        };
                        println!(
                            "  [{:?}] {loc}: {}",
                            f.severity,
                            escape_untrusted(&f.comment)
                        );
                    }
                }
                return Ok(());
            }
            ServerEvent::CommandRejected { reason } => bail!("{reason}"),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeal_protocol::{DiffHunk, DiffLine};

    fn file(path: &str, hunk_id: &str, content: &str) -> FileDiff {
        FileDiff {
            path: path.to_string(),
            status: FileDiffStatus::Modified,
            hunks: vec![DiffHunk {
                id: hunk_id.to_string(),
                old_start: 1,
                old_lines: 0,
                new_start: 1,
                new_lines: 1,
                lines: vec![DiffLine {
                    kind: DiffLineKind::Add,
                    content: content.to_string(),
                }],
            }],
        }
    }

    #[test]
    fn a_diff_cannot_control_the_terminal_or_hide_text() {
        let files = [file(
            "a\u{202e}b.txt",
            "a\u{202e}b.txt#0:1",
            "x\u{1b}]0;title\u{7}y\u{1b}[2K",
        )];
        assert_eq!(
            render_diff(&files),
            "[M] a\\u{202e}b.txt\n@@ -1,0 +1,1 @@ (a\\u{202e}b.txt#0:1)\n\
             +x\\u{1b}]0;title\\u{7}y\\u{1b}[2K\n"
        );
    }

    #[test]
    fn hunks_are_selected_by_the_id_that_was_shown() {
        let files = [file("a", "\u{202e}a#0", ""), file("b", "b#0", "")];
        let select = |ids: &[&str]| {
            let ids: Vec<String> = ids.iter().map(ToString::to_string).collect();
            select_hunks(&files, &ids)
        };
        assert_eq!(select(&[]).expect("all"), ["\u{202e}a#0", "b#0"]);
        assert_eq!(select(&["\\u{202e}a#0"]).expect("shown"), ["\u{202e}a#0"]);
        assert_eq!(select(&["b#0"]).expect("plain"), ["b#0"]);
        assert!(select(&["c#0"]).is_err());

        // A second file whose real name is what the first one is shown as.
        let files = [file("a", "\u{202e}a#0", ""), file("b", "\\u{202e}a#0", "")];
        assert!(select_hunks(&files, &["\\u{202e}a#0".to_string()]).is_err());
    }

    #[cfg(feature = "gui")]
    #[test]
    fn resolve_gui_workspace_root_respects_launcher_and_unsafe_defaults() {
        let base = tempfile::TempDir::new().expect("tempdir");
        let project = base.path().join("project");
        let install_dir = base.path().join("install");
        let state_dir = base.path().join("state");
        std::fs::create_dir_all(&project).expect("project dir");
        std::fs::create_dir_all(&install_dir).expect("install dir");
        std::fs::create_dir_all(&state_dir).expect("state dir");
        let exe_path = install_dir.join("zeal.exe");

        // Start menu / launcher launch never picks cwd.
        assert_eq!(
            resolve_gui_workspace_root(None, true, None, &project, &exe_path, &state_dir),
            None
        );
        // Existing session attachment defers workspace resolution to SessionList.
        assert_eq!(
            resolve_gui_workspace_root(
                Some(&project),
                false,
                Some("s-1"),
                &project,
                &exe_path,
                &state_dir
            ),
            None
        );
        // Launching from the install directory never opens it as a workspace.
        assert_eq!(
            resolve_gui_workspace_root(None, false, None, &install_dir, &exe_path, &state_dir),
            None
        );
        // Launching from a filesystem root never opens it as a workspace.
        let fs_root = project.ancestors().last().expect("root");
        assert_eq!(
            resolve_gui_workspace_root(None, false, None, fs_root, &exe_path, &state_dir),
            None
        );
        // Launching from a folder containing state_dir never opens it.
        assert_eq!(
            resolve_gui_workspace_root(None, false, None, base.path(), &exe_path, &state_dir),
            None
        );
        // Launching from a valid project directory preserves it.
        let expected = canonical_workspace_string(&project);
        assert_eq!(
            resolve_gui_workspace_root(None, false, None, &project, &exe_path, &state_dir),
            Some(expected.clone())
        );
        // Explicit valid project directory works even with --launcher.
        assert_eq!(
            resolve_gui_workspace_root(
                Some(&project),
                true,
                None,
                &install_dir,
                &exe_path,
                &state_dir
            ),
            Some(expected)
        );
        // Launching from the user's home directory never opens it.
        if let Some(home) = zeal_core::workspace_key(&base.path().join("project"))
            .ok()
            .and_then(|_| {
                std::env::var_os("USERPROFILE")
                    .or_else(|| std::env::var_os("HOME"))
                    .map(std::path::PathBuf::from)
            })
            .filter(|p| p.is_dir())
        {
            assert_eq!(
                resolve_gui_workspace_root(None, false, None, &home, &exe_path, &state_dir),
                None
            );
            assert_eq!(
                resolve_gui_workspace_root(
                    Some(&home),
                    false,
                    None,
                    &project,
                    &exe_path,
                    &state_dir
                ),
                None
            );
        }
    }

    #[test]
    fn normalize_macos_launch_args_handles_psn_and_launchservices() {
        // Explicit CLI arguments pass through with -psn_* stripped.
        assert_eq!(
            normalize_macos_launch_args(
                vec![
                    "zeal".to_string(),
                    "-psn_0_12345".to_string(),
                    "--version".to_string()
                ],
                true
            ),
            vec!["zeal", "--version"]
        );
        // Non-LaunchServices invocation keeps bare args for TUI launch.
        assert_eq!(
            normalize_macos_launch_args(
                vec!["zeal".to_string(), "-psn_0_12345".to_string()],
                false
            ),
            vec!["zeal"]
        );
        // LaunchServices launch with no remaining args opens the GUI when enabled.
        let expected_empty = if cfg!(feature = "gui") {
            vec!["zeal", "gui", "--launcher"]
        } else {
            vec!["zeal"]
        };
        assert_eq!(
            normalize_macos_launch_args(vec!["zeal".to_string(), "-psn_0_12345".to_string()], true),
            expected_empty
        );
        assert_eq!(
            normalize_macos_launch_args(vec!["zeal".to_string()], true),
            expected_empty
        );
    }

    #[test]
    fn tui_tracing_writes_to_state_log_file_and_never_falls_back_to_stderr() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let paths = ZealPaths::from_dirs(
            dir.path().join("config"),
            dir.path().join("state"),
            "test-endpoint".to_string(),
        );

        // Non-TUI commands continue writing diagnostics to stderr and do not
        // create `tui.log`.
        let run_cmd = Commands::Run {
            json: true,
            prompt: None,
        };
        assert!(matches!(
            tracing_target_for_command(Some(&run_cmd), &paths),
            TracingTarget::Stderr
        ));
        let daemon_cmd = Commands::Daemon {
            background: false,
            action: None,
        };
        assert!(matches!(
            tracing_target_for_command(Some(&daemon_cmd), &paths),
            TracingTarget::Stderr
        ));
        assert!(!paths.state_dir.join("tui.log").exists());

        // Interactive TUI mode (including `--no-daemon`) writes tracing output
        // to `state_dir/tui.log` without ANSI codes.
        let target = tracing_target_for_command(None, &paths);
        assert!(matches!(target, TracingTarget::File(_)));
        let subscriber = build_tracing_subscriber("info", target);
        tracing::subscriber::with_default(subscriber, || {
            tracing::info!("provider sign-in flow finished");
        });
        let log_path = paths.state_dir.join("tui.log");
        let contents = std::fs::read_to_string(&log_path).expect("read tui.log");
        assert!(
            contents.contains("provider sign-in flow finished"),
            "expected tracing message in tui.log, got:\n{contents}"
        );
        assert!(
            !contents.contains('\x1b'),
            "expected plain-text log without ANSI escapes, got:\n{contents}"
        );

        // When `state_dir` cannot be created or opened, TUI mode discards logs
        // instead of falling back to stderr (which would draw over the TUI).
        let blocked_state = dir.path().join("state-blocker");
        std::fs::write(&blocked_state, b"not a directory").expect("write blocker file");
        let blocked_paths = ZealPaths::from_dirs(
            dir.path().join("config"),
            blocked_state,
            "test-endpoint".to_string(),
        );
        assert!(matches!(
            tracing_target_for_command(None, &blocked_paths),
            TracingTarget::Discard
        ));
    }
}
