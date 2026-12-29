//! Measures the time budgets of the architecture spec (§9.2).
//!
//! `cargo bench -p zeal-cli --bench budgets [-- --enforce] [-- --json]`
//!
//! Needs no network, window or installed agent. See `docs/PERFORMANCE.md`.

#[path = "budgets/stats.rs"]
mod stats;

use std::error::Error;
use std::future::Future;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use stats::{Measurement, exit_code};
use tempfile::TempDir;
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use zeal_core::{BackendRegistry, CoreEngine, EventStore, ZealConfig, ZealPaths};
use zeal_daemon::{DaemonClient, DaemonServer};
use zeal_gui::state::{ChatBlock, GuiState};
use zeal_protocol::{BackendKind, ClientCommand, ClientKind, EventEnvelope, ServerEvent};
use zeal_tui::{ConnectionMode, TuiApp};

type BenchResult<T> = Result<T, Box<dyn Error>>;

/// Samples per measurement, after the first one, which is dropped.
const SAMPLES: usize = 50;
const LARGE_SESSION_SAMPLES: usize = 10;
/// Sessions in the list of the daemon, one of them the large one.
const SESSIONS: usize = 50;
const LARGE_SESSION_EVENTS: usize = 2_000;
/// Messages in the conversation of both clients, half of them by the user.
const MESSAGES: usize = 500;
const DELTAS: usize = 1_000;
/// Only guards against a hang.
const WAIT: Duration = Duration::from_secs(60);

fn main() -> BenchResult<ExitCode> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag = |name: &str| args.iter().any(|arg| arg == name);
    // `cargo bench` passes `--bench`. Test runs that build this target do not.
    if !flag("--bench") {
        println!("Run the measurements with `cargo bench -p zeal-cli --bench budgets`.");
        return Ok(ExitCode::SUCCESS);
    }

    let (attach, attach_large_session) = measure_attach()?;
    let measurements = [attach, attach_large_session, tui_frame()?, gui_deltas()?];
    if flag("--json") {
        println!("{}", to_json(&measurements));
    } else {
        print_table(&measurements);
    }
    Ok(ExitCode::from(exit_code(&measurements, flag("--enforce"))))
}

fn print_table(measurements: &[Measurement]) {
    println!(
        "{:<22} {:>11} {:>11} {:>11}",
        "measurement", "median ms", "p95 ms", "budget ms"
    );
    for m in measurements {
        let verdict = if m.within_budget() {
            ""
        } else {
            "  over budget"
        };
        println!(
            "{:<22} {:>11.3} {:>11.3} {:>11}{verdict}",
            m.name, m.median_ms, m.p95_ms, m.budget_ms
        );
    }
}

fn to_json(measurements: &[Measurement]) -> serde_json::Value {
    measurements
        .iter()
        .map(|m| {
            let values = serde_json::json!({
                "median_ms": m.median_ms,
                "p95_ms": m.p95_ms,
                "budget_ms": m.budget_ms,
            });
            (m.name.to_string(), values)
        })
        .collect::<serde_json::Map<_, _>>()
        .into()
}

/// Times `run` once for every sample and once more for the dropped first one.
fn sample(
    count: usize,
    mut run: impl FnMut(usize) -> BenchResult<Duration>,
) -> BenchResult<Vec<Duration>> {
    (0..=count).map(&mut run).collect()
}

// --- Attaching to a running daemon ------------------------------------------------------

struct Daemon {
    paths: ZealPaths,
    large_session: String,
    shutdown: CancellationToken,
    server: JoinHandle<Result<(), zeal_daemon::DaemonError>>,
}

fn measure_attach() -> BenchResult<(Measurement, Measurement)> {
    let dir = TempDir::new()?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let daemon = runtime.block_on(start_daemon(&dir))?;

    let attach = sample(SAMPLES, |_| {
        runtime.block_on(deadline(attach(&daemon.paths)))
    })?;
    let large = sample(LARGE_SESSION_SAMPLES, |_| {
        runtime.block_on(deadline(attach_session(&daemon)))
    })?;

    daemon.shutdown.cancel();
    runtime.block_on(deadline(async { Ok(daemon.server.await??) }))?;
    // Ends every task that still holds the database, so that the folder can be removed.
    drop(runtime);
    dir.close()?;

    Ok((
        Measurement::new("attach", 100, attach),
        Measurement::new("attach_large_session", 250, large),
    ))
}

async fn deadline<T>(future: impl Future<Output = BenchResult<T>>) -> BenchResult<T> {
    timeout(WAIT, future).await?
}

/// A real daemon server on its own endpoint, over a store that holds the sessions already.
async fn start_daemon(dir: &TempDir) -> BenchResult<Daemon> {
    let endpoint = if cfg!(windows) {
        format!(r"\\.\pipe\zeal-bench-{}", uuid::Uuid::new_v4())
    } else {
        // Short, because macOS allows only 104 bytes for the path of a socket.
        dir.path()
            .join("daemon.sock")
            .to_string_lossy()
            .into_owned()
    };
    let paths = ZealPaths::from_dirs(
        dir.path().join("config"),
        dir.path().join("state"),
        endpoint,
    );
    paths.ensure_dirs()?;

    let store = EventStore::open(&paths.db_file)?;
    let workspace = dir.path().to_string_lossy().into_owned();
    let mut large_session = String::new();
    for index in 0..SESSIONS {
        let title = format!("Session {index}");
        let session = store.create_session(&workspace, Some(&title))?;
        let events = if index == 0 {
            large_session.clone_from(&session.id);
            LARGE_SESSION_EVENTS
        } else {
            5
        };
        for event in history(&session.id, &title, events) {
            store.append_event(&session.id, None, &event)?;
        }
    }

    let engine = Arc::new(CoreEngine::with_backends(
        store,
        ZealConfig::default(),
        paths.state_dir.clone(),
        BackendRegistry::echo_only(),
        BackendKind::Echo,
    ));
    let server = DaemonServer::bind(paths.clone(), engine)?;
    let shutdown = CancellationToken::new();
    Ok(Daemon {
        paths,
        large_session,
        server: tokio::spawn(server.serve(shutdown.clone())),
        shutdown,
    })
}

/// `count` events of turns that stream an answer and use a tool.
fn history(session_id: &str, title: &str, count: usize) -> Vec<ServerEvent> {
    let created = ServerEvent::SessionCreated {
        session_id: session_id.to_string(),
        title: title.to_string(),
    };
    let turns = (0..).flat_map(|turn| {
        let call_id = format!("call-{turn}");
        let mut events = vec![
            ServerEvent::UserMessage {
                content: format!("Please look at part {turn} of the parser."),
            },
            ServerEvent::AgentStateChanged {
                state: "running".to_string(),
            },
            ServerEvent::ToolCallStarted {
                call_id: call_id.clone(),
                tool_name: "read_file".to_string(),
                input_summary: "src/parser.rs".to_string(),
                target: Some("src/parser.rs".to_string()),
                detail: None,
            },
            ServerEvent::ToolCallCompleted {
                call_id,
                is_error: false,
                summary: "240 lines".to_string(),
                status: Some(zeal_protocol::ToolCallStatus::Completed),
                duration_ms: Some(12),
                output_preview: None,
                total_output_bytes: None,
                truncated: false,
                has_more_output: false,
            },
        ];
        events.extend((0..40).map(|word| ServerEvent::TokenDelta {
            text: format!("word{word} "),
        }));
        events.push(ServerEvent::TurnCompleted);
        events.push(ServerEvent::AgentStateChanged {
            state: "idle".to_string(),
        });
        events
    });
    std::iter::once(created).chain(turns).take(count).collect()
}

/// Connect, `Hello` and the session list.
async fn attach(paths: &ZealPaths) -> BenchResult<Duration> {
    let start = Instant::now();
    let mut client = DaemonClient::connect(paths, ClientKind::Tui).await?;
    client.send_command(ClientCommand::ListSessions).await?;
    loop {
        let envelope = client.recv_event().await?.ok_or("the daemon hung up")?;
        if let ServerEvent::SessionList { sessions } = envelope.event {
            let elapsed = start.elapsed();
            if sessions.len() != SESSIONS {
                return Err(format!("{} sessions listed", sessions.len()).into());
            }
            return Ok(elapsed);
        }
    }
}

/// Connect, `Hello` and the replay of the large session.
async fn attach_session(daemon: &Daemon) -> BenchResult<Duration> {
    let start = Instant::now();
    let mut client = DaemonClient::connect(&daemon.paths, ClientKind::Tui).await?;
    client
        .send_command(ClientCommand::SubscribeSession {
            session_id: daemon.large_session.clone(),
            last_seen_seq: 0,
        })
        .await?;
    let mut replayed = 0;
    loop {
        let envelope = client.recv_event().await?.ok_or("the daemon hung up")?;
        match envelope.event {
            ServerEvent::ReplayComplete { .. } => break,
            _ => replayed += 1,
        }
    }
    let elapsed = start.elapsed();
    if replayed != LARGE_SESSION_EVENTS {
        return Err(format!("{replayed} events replayed").into());
    }
    Ok(elapsed)
}

// --- The clients ------------------------------------------------------------------------

const SESSION: &str = "bench-session";

fn envelope(seq: u64, event: ServerEvent) -> EventEnvelope {
    EventEnvelope {
        session_id: SESSION.to_string(),
        seq,
        event,
    }
}

/// A conversation of [`MESSAGES`] messages, the answers with some Markdown.
fn conversation() -> Vec<EventEnvelope> {
    let mut events = vec![ServerEvent::SessionCreated {
        session_id: SESSION.to_string(),
        title: "Bench".to_string(),
    }];
    for turn in 0..MESSAGES / 2 {
        events.push(ServerEvent::UserMessage {
            content: format!("How does part {turn} of the parser work?"),
        });
        events.push(ServerEvent::TokenDelta {
            text: format!(
                "## Part {turn}\n\nIt reads **one token** at a time and calls `next` until the \
                 input ends.\n\n- numbers\n- names\n\n```rust\nfn next(&mut self) -> \
                 Option<Token> {{ None }}\n```\n"
            ),
        });
        events.push(ServerEvent::AgentStateChanged {
            state: "idle".to_string(),
        });
    }
    events.push(ServerEvent::ReplayComplete {
        session_id: SESSION.to_string(),
        last_seq: events.len() as u64,
    });
    (1..)
        .zip(events)
        .map(|(seq, event)| envelope(seq, event))
        .collect()
}

/// A key press and the frame that follows it.
fn tui_frame() -> BenchResult<Measurement> {
    let mut app = TuiApp::new(ConnectionMode::Daemon, Some(SESSION.to_string()));
    for event in conversation() {
        app.apply_event(event);
    }
    let mut terminal = Terminal::new(TestBackend::new(120, 40))?;
    terminal.draw(|frame| app.render(frame))?;
    let screen: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect();
    let last = format!("Part {}", MESSAGES / 2 - 1);
    if !screen.contains(&last) {
        return Err("the frame does not show the end of the conversation".into());
    }

    let samples = sample(SAMPLES, |index| {
        let start = Instant::now();
        if index % 2 == 0 {
            app.handle_input_char('a');
        } else {
            app.handle_backspace();
        }
        terminal.draw(|frame| app.render(frame))?;
        Ok(start.elapsed())
    })?;
    Ok(Measurement::new("tui_frame", 16, samples))
}

/// Applying the deltas of one long answer to a conversation that is open already.
fn gui_deltas() -> BenchResult<Measurement> {
    let history = conversation();
    let first_delta = history.len() as u64 + 2;
    let deltas: Vec<EventEnvelope> = (first_delta..)
        .take(DELTAS)
        .map(|seq| {
            let text = "word ".to_string();
            envelope(seq, ServerEvent::TokenDelta { text })
        })
        .collect();

    let samples = sample(SAMPLES, |_| {
        let mut state = GuiState::new("bench".to_string());
        for event in history.iter().cloned() {
            state.apply_event(event);
        }
        state.apply_event(envelope(
            first_delta - 1,
            ServerEvent::UserMessage {
                content: "Explain all of it.".to_string(),
            },
        ));
        let deltas = deltas.clone();
        let blocks = state.blocks.len();

        let start = Instant::now();
        for event in deltas {
            state.apply_event(event);
        }
        let elapsed = start.elapsed();

        match state.blocks.last() {
            Some(ChatBlock::Assistant { markdown, .. })
                if blocks == MESSAGES + 1 && markdown.len() == DELTAS * "word ".len() =>
            {
                Ok(elapsed)
            }
            _ => Err("the deltas did not reach the conversation".into()),
        }
    })?;
    Ok(Measurement::new("gui_deltas", 16, samples))
}
