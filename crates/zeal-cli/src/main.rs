use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;
use zeal_core::{CoreEngine, EventStore, InProcessClient, ZealConfig, ZealPaths};
use zeal_daemon::{DaemonClient, DaemonServer};
use zeal_protocol::{ClientCommand, ClientKind, ServerEvent};
use zeal_tui::{ClientConnection, TuiLaunchOptions, run_tui};

/// Quiet window used to drain historical replay events when attaching to an
/// existing session in headless `zeal send --session <id>` mode.
const REPLAY_DRAIN_WINDOW: Duration = Duration::from_millis(50);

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

async fn connect_client(
    paths: &ZealPaths,
    config: ZealConfig,
    no_daemon: bool,
    client_kind: ClientKind,
) -> Result<ClientConnection> {
    if no_daemon {
        paths.ensure_dirs()?;
        let store = EventStore::open(&paths.db_file)?;
        let engine = Arc::new(CoreEngine::new(store, config));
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
    paths.ensure_dirs()?;
    let store = EventStore::open(&paths.db_file)?;
    let engine = Arc::new(CoreEngine::new(store, config));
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

async fn run_send(
    mut conn: ClientConnection,
    session: Option<String>,
    workspace_root: String,
    message: String,
) -> Result<()> {
    let session_id = match session {
        Some(sid) => {
            conn.send_command(ClientCommand::SubscribeSession {
                session_id: sid.clone(),
                last_seen_seq: 0,
            })
            .await?;

            // Drain historical replay frames before sending the new message so
            // TurnCompleted from prior turns cannot terminate this turn early.
            loop {
                match tokio::time::timeout(REPLAY_DRAIN_WINDOW, conn.recv_event()).await {
                    Ok(Ok(Some(env))) => {
                        if let ServerEvent::CommandRejected { reason } = env.event {
                            bail!("command rejected: {reason}");
                        }
                    }
                    Ok(Ok(None)) => bail!("connection closed while subscribing to session"),
                    Ok(Err(err)) => return Err(err.into()),
                    Err(_) => break,
                }
            }

            sid
        }
        None => {
            conn.send_command(ClientCommand::CreateSession {
                workspace_root,
                title: None,
                backend: None,
                model: None,
                autonomy_mode: None,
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

            sid
        }
    };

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
                ServerEvent::TurnCompleted => break,
                ServerEvent::CommandRejected { reason } => {
                    bail!("command rejected: {reason}");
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

    match cli.command {
        Some(Commands::Daemon { background }) => run_daemon(paths, config, background).await,
        Some(Commands::Send { message }) => {
            let workspace_root = current_workspace_root()?;
            let conn = connect_client(&paths, config, cli.no_daemon, ClientKind::Cli).await?;
            run_send(conn, cli.session, workspace_root, message).await
        }
        None => {
            let workspace_root = current_workspace_root()?;
            let conn = connect_client(&paths, config, cli.no_daemon, ClientKind::Tui).await?;
            run_tui(
                conn,
                TuiLaunchOptions {
                    session_id: cli.session,
                    workspace_root,
                    backend: None,
                    model: None,
                    autonomy_mode: None,
                },
            )
            .await?;
            Ok(())
        }
    }
}
