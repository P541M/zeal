use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
use std::io::{IsTerminal, Read, Write};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;
use zeal_agents::ClaudeCodeConfig;
use zeal_core::{BackendRegistry, CoreEngine, EventStore, InProcessClient, ZealConfig, ZealPaths};
use zeal_daemon::{DaemonClient, DaemonServer};
use zeal_protocol::{AutonomyMode, BackendKind, ClientCommand, ClientKind, ServerEvent};
use zeal_tui::{ClientConnection, TuiLaunchOptions, run_tui};

/// CLI value enum selecting the agent backend for a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum BackendArg {
    Claude,
    Echo,
}

impl From<BackendArg> for BackendKind {
    fn from(value: BackendArg) -> Self {
        match value {
            BackendArg::Claude => Self::Claude,
            BackendArg::Echo => Self::Echo,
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

/// Zeal local-first AI coding workspace CLI.
#[derive(Debug, Parser)]
#[command(name = "zeal", version, about = "Zeal local-first AI coding workspace")]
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

    /// Autonomy mode for newly created sessions.
    #[arg(long, global = true, value_enum)]
    mode: Option<ModeArg>,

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
}

fn init_tracing(level: &str) {
    let filter = EnvFilter::try_from_default_env()
        .or_else(|_| EnvFilter::try_new(level))
        .unwrap_or_else(|_| EnvFilter::new("info"));

    // Always write diagnostics to stderr, never stdout (required for TUI and
    // scriptable stdout modes).
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(filter)
        .try_init();
}

fn current_workspace_root() -> Result<String> {
    let cwd = std::env::current_dir().context("failed to determine current working directory")?;
    Ok(cwd.to_string_lossy().into_owned())
}

fn build_engine(paths: &ZealPaths, config: ZealConfig) -> Result<Arc<CoreEngine>> {
    paths.ensure_dirs()?;
    let store = EventStore::open(&paths.db_file)?;
    let registry = BackendRegistry::default_with_claude_and_echo(ClaudeCodeConfig::default());
    Ok(Arc::new(CoreEngine::with_backends(
        store,
        config,
        paths.state_dir.clone(),
        registry,
        BackendKind::Claude,
    )))
}

async fn connect_client(
    paths: &ZealPaths,
    config: ZealConfig,
    no_daemon: bool,
    client_kind: ClientKind,
) -> Result<ClientConnection> {
    if no_daemon {
        let engine = build_engine(paths, config)?;
        let client = InProcessClient::connect(engine).await?;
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
    autonomy_mode: Option<AutonomyMode>,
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

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let paths = ZealPaths::resolve()?;
    let config = ZealConfig::load_or_default(&paths.config_file)?;
    init_tracing(&config.logging.level);

    let backend = cli.backend.map(Into::into);
    let autonomy_mode = cli.mode.map(Into::into);

    match cli.command {
        Some(Commands::Daemon { background }) => run_daemon(paths, config, background).await,
        Some(Commands::Run { json, prompt }) => {
            let combined_prompt = read_prompt(prompt)?;
            let workspace_root = current_workspace_root()?;
            let conn = connect_client(&paths, config, cli.no_daemon, ClientKind::Cli).await?;
            run_headless(
                conn,
                SessionTarget {
                    session: cli.session,
                    workspace_root,
                    backend,
                    model: cli.model,
                    autonomy_mode,
                },
                json,
                combined_prompt,
            )
            .await
        }
        Some(Commands::Send { message }) => {
            let workspace_root = current_workspace_root()?;
            let conn = connect_client(&paths, config, cli.no_daemon, ClientKind::Cli).await?;
            run_send(
                conn,
                SessionTarget {
                    session: cli.session,
                    workspace_root,
                    backend,
                    model: cli.model,
                    autonomy_mode,
                },
                message,
            )
            .await
        }
        None => {
            let workspace_root = current_workspace_root()?;
            let conn = connect_client(&paths, config, cli.no_daemon, ClientKind::Tui).await?;
            run_tui(
                conn,
                TuiLaunchOptions {
                    session_id: cli.session,
                    workspace_root,
                    backend,
                    model: cli.model,
                    autonomy_mode,
                },
            )
            .await?;
            Ok(())
        }
    }
}
