use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zeal_core::native_agent::NativeAgentBackend;
use zeal_core::{BackendRegistry, CoreEngine, EventStore, LlmConfig, ZealConfig, ZealPaths};
use zeal_daemon::{DaemonClient, DaemonServer};
use zeal_gui::bridge::GuiBridge;
use zeal_gui::state::{ChatBlock, GuiState};
use zeal_llm::{LlmError, LlmProvider, LlmRequest, LlmStreamEvent};
use zeal_protocol::{
    BackendKind, ClientCommand, ClientKind, EventEnvelope, LlmProviderKind, MentionSuggestionKind,
    ServerEvent,
};

/// Upper limit for a wait. Waits end as soon as the event arrives; a busy machine
/// can need several seconds to open the store or start Git.
const EVENT_TIMEOUT: Duration = Duration::from_secs(30);

fn test_paths(dir: &TempDir) -> ZealPaths {
    let ipc_endpoint = if cfg!(windows) {
        format!(r"\\.\pipe\zeal-gui-bridge-test-{}", Uuid::new_v4())
    } else {
        // Short, because macOS allows only 104 bytes for the path of a socket.
        dir.path()
            .join("daemon.sock")
            .to_string_lossy()
            .into_owned()
    };
    ZealPaths {
        config_dir: dir.path().join("config"),
        config_file: dir.path().join("config").join("config.toml"),
        state_dir: dir.path().join("state"),
        db_file: dir.path().join("state").join("zeal.db"),
        control_token_file: dir.path().join("state").join("control.token"),
        ipc_endpoint,
    }
}

fn echo_engine(paths: &ZealPaths) -> Arc<CoreEngine> {
    paths.ensure_dirs().expect("ensure dirs");
    let store = Arc::new(EventStore::open(&paths.db_file).expect("open store"));
    Arc::new(CoreEngine::with_shared_store(
        store,
        ZealConfig::default(),
        paths.state_dir.clone(),
        BackendRegistry::echo_only(),
        BackendKind::Echo,
    ))
}

fn recv_gui_until<F>(bridge: &GuiBridge, timeout: Duration, mut pred: F) -> EventEnvelope
where
    F: FnMut(&EventEnvelope) -> bool,
{
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if let Some(env) = bridge.recv_event_timeout(remaining.min(Duration::from_millis(200)))
            && pred(&env)
        {
            return env;
        }
    }
    panic!("timed out waiting for expected event on GuiBridge");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gui_bridge_mirrors_tui_client_and_leaves_daemon_alive_on_drop() {
    let dir = TempDir::new().expect("temp dir");
    let ws = TempDir::new().expect("ws dir");
    let ws_str = ws.path().to_string_lossy().into_owned();
    let paths = test_paths(&dir);
    let engine = echo_engine(&paths);
    let server = DaemonServer::bind(paths.clone(), engine).expect("bind daemon");
    let shutdown = CancellationToken::new();
    let server_task = tokio::spawn(server.serve(shutdown.clone()));

    let mut tui = DaemonClient::connect(&paths, ClientKind::Tui)
        .await
        .expect("connect tui");
    let gui_bridge = GuiBridge::connect_daemon_existing(paths.clone()).expect("connect gui");

    // TUI creates a session.
    tui.send_command(ClientCommand::CreateSession {
        account: None,
        workspace_root: ws_str.clone(),
        title: Some("Mirror check".to_string()),
        backend: Some(BackendKind::Echo),
        model: None,
        autonomy_mode: None,
        acp_agent: None,
        reasoning_effort: None,
    })
    .await
    .expect("create session");
    let session_id = loop {
        let env = tui.recv_event().await.expect("tui recv").expect("tui eof");
        if let ServerEvent::SessionCreated { session_id, .. } = env.event {
            break session_id;
        }
    };

    // Both clients subscribe from seq 0.
    tui.send_command(ClientCommand::SubscribeSession {
        session_id: session_id.clone(),
        last_seen_seq: 0,
    })
    .await
    .expect("tui subscribe");
    gui_bridge
        .send(ClientCommand::SubscribeSession {
            session_id: session_id.clone(),
            last_seen_seq: 0,
        })
        .expect("gui subscribe");

    let mut tui_state = GuiState::new(ws_str.clone());
    tui_state.select_session(session_id.clone());
    let mut gui_state = GuiState::new(ws_str.clone());
    gui_state.select_session(session_id.clone());

    loop {
        let env = tui.recv_event().await.expect("tui recv").expect("tui eof");
        let done = matches!(env.event, ServerEvent::ReplayComplete { .. });
        tui_state.apply_event(env);
        if done {
            break;
        }
    }
    let deadline = Instant::now() + EVENT_TIMEOUT;
    while Instant::now() < deadline {
        if let Some(env) = gui_bridge.recv_event_timeout(Duration::from_millis(200)) {
            let done = matches!(env.event, ServerEvent::ReplayComplete { .. });
            gui_state.apply_event(env);
            if done {
                break;
            }
        }
    }

    // TUI sends a prompt; both TUI and GUI must observe the exact same turn.
    tui.send_command(ClientCommand::SendPrompt {
        session_id: session_id.clone(),
        content: "hello lockstep".to_string(),
    })
    .await
    .expect("tui send prompt");

    loop {
        let env = tui.recv_event().await.expect("tui recv").expect("tui eof");
        let done = matches!(env.event, ServerEvent::TurnCompleted);
        tui_state.apply_event(env);
        if done {
            break;
        }
    }
    let deadline = Instant::now() + EVENT_TIMEOUT;
    while Instant::now() < deadline {
        if let Some(env) = gui_bridge.recv_event_timeout(Duration::from_millis(200)) {
            let done = matches!(env.event, ServerEvent::TurnCompleted);
            gui_state.apply_event(env);
            if done {
                break;
            }
        }
    }
    assert_eq!(tui_state.blocks, gui_state.blocks);
    assert_eq!(tui_state.last_seq, gui_state.last_seq);

    // Closing the GUI window drops GuiBridge; daemon & TUI MUST stay alive.
    drop(gui_bridge);
    tui.send_command(ClientCommand::SendPrompt {
        session_id: session_id.clone(),
        content: "after gui closed".to_string(),
    })
    .await
    .expect("tui send after gui drop");
    loop {
        let env = tui.recv_event().await.expect("tui recv").expect("tui eof");
        let done = matches!(env.event, ServerEvent::TurnCompleted);
        tui_state.apply_event(env);
        if done {
            break;
        }
    }

    // Reopening a fresh GuiBridge replays both turns identically.
    let reopened = GuiBridge::connect_daemon_existing(paths.clone()).expect("reconnect gui");
    reopened
        .send(ClientCommand::SubscribeSession {
            session_id,
            last_seen_seq: 0,
        })
        .expect("reopen subscribe");
    let mut replayed_state = GuiState::new(ws_str);
    let deadline = Instant::now() + EVENT_TIMEOUT;
    while Instant::now() < deadline {
        if let Some(env) = reopened.recv_event_timeout(Duration::from_millis(200)) {
            let done = matches!(env.event, ServerEvent::ReplayComplete { .. });
            replayed_state.apply_event(env);
            if done {
                break;
            }
        }
    }
    assert_eq!(tui_state.blocks, replayed_state.blocks);

    drop(reopened);
    shutdown.cancel();
    let _ = server_task.await;
}

#[test]
fn gui_bridge_in_process_mode_roundtrips_search_mentions_and_workspace_info() {
    let dir = TempDir::new().expect("temp dir");
    let ws = TempDir::new().expect("ws dir");
    std::fs::create_dir_all(ws.path().join("src")).expect("mkdir src");
    std::fs::write(ws.path().join("src/widget.rs"), "pub fn draw_widget() {}\n")
        .expect("write widget.rs");
    std::fs::write(ws.path().join(".env"), "SECRET=123\n").expect("write .env");

    let paths = test_paths(&dir);
    let engine = echo_engine(&paths);
    let bridge = GuiBridge::connect_in_process(engine).expect("connect in-process");
    let ws_str = ws.path().to_string_lossy().into_owned();

    bridge
        .send(ClientCommand::CreateSession {
            account: None,
            workspace_root: ws_str.clone(),
            title: Some("In-process GUI check".to_string()),
            backend: Some(BackendKind::Echo),
            model: None,
            autonomy_mode: None,
            acp_agent: None,
            reasoning_effort: None,
        })
        .expect("create session");
    let created = recv_gui_until(&bridge, EVENT_TIMEOUT, |env| {
        matches!(env.event, ServerEvent::SessionCreated { .. })
    });
    let session_id = created.session_id;

    bridge
        .send(ClientCommand::SubscribeSession {
            session_id: session_id.clone(),
            last_seen_seq: created.seq,
        })
        .expect("subscribe");
    let _ = recv_gui_until(&bridge, EVENT_TIMEOUT, |env| {
        matches!(env.event, ServerEvent::ReplayComplete { .. })
    });

    bridge
        .send(ClientCommand::SendPrompt {
            session_id: session_id.clone(),
            content: "quantum pineapple message".to_string(),
        })
        .expect("send prompt");
    let _ = recv_gui_until(&bridge, EVENT_TIMEOUT, |env| {
        matches!(env.event, ServerEvent::TurnCompleted)
    });

    bridge
        .send(ClientCommand::SearchSessions {
            query: "pineapple".to_string(),
            limit: 10,
        })
        .expect("search");
    let search_env = recv_gui_until(&bridge, EVENT_TIMEOUT, |env| {
        matches!(env.event, ServerEvent::SessionSearchResults { .. })
    });
    let ServerEvent::SessionSearchResults { matches, .. } = search_env.event else {
        unreachable!();
    };
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].session_id, session_id);

    bridge
        .send(ClientCommand::ResolveMentionQuery {
            session_id: session_id.clone(),
            query: "widg".to_string(),
            limit: 10,
        })
        .expect("mentions");
    let mention_env = recv_gui_until(&bridge, EVENT_TIMEOUT, |env| {
        matches!(env.event, ServerEvent::MentionSuggestions { .. })
    });
    let ServerEvent::MentionSuggestions { items, .. } = mention_env.event else {
        unreachable!();
    };
    assert!(
        items
            .iter()
            .any(|i| i.kind == MentionSuggestionKind::File && i.label == "src/widget.rs"),
        "expected src/widget.rs in {items:?}"
    );

    bridge
        .send(ClientCommand::GetWorkspaceInfo {
            workspace_root: ws_str,
        })
        .expect("workspace info");
    let info_env = recv_gui_until(&bridge, EVENT_TIMEOUT, |env| {
        matches!(env.event, ServerEvent::WorkspaceInfo { .. })
    });
    let ServerEvent::WorkspaceInfo { hostname, .. } = info_env.event else {
        unreachable!();
    };
    assert!(!hostname.trim().is_empty());
}

#[test]
fn gui_bridge_resync_restores_history_on_same_connection_and_mid_turn_attach() {
    let dir = TempDir::new().expect("temp dir");
    let ws = TempDir::new().expect("ws dir");
    let ws_str = ws.path().to_string_lossy().into_owned();
    let paths = test_paths(&dir);
    let store = Arc::new(EventStore::open(&paths.db_file).expect("open store"));
    let engine = Arc::new(CoreEngine::with_shared_store(
        Arc::clone(&store),
        ZealConfig::default(),
        paths.state_dir.clone(),
        BackendRegistry::echo_only(),
        BackendKind::Echo,
    ));
    let bridge = GuiBridge::connect_in_process(engine).expect("connect in-process");

    // Create two sessions via bridge.
    let s1 = store
        .create_session(&ws_str, Some("First thread"))
        .expect("s1");
    store
        .append_event(
            &s1.id,
            None,
            &ServerEvent::SessionCreated {
                session_id: s1.id.clone(),
                title: s1.title.clone(),
            },
        )
        .expect("s1 created");
    store
        .append_event(
            &s1.id,
            None,
            &ServerEvent::UserMessage {
                content: "first prompt".to_string(),
            },
        )
        .expect("s1 user");
    store
        .append_event(
            &s1.id,
            None,
            &ServerEvent::ToolCallStarted {
                call_id: "tc1".to_string(),
                tool_name: "read_file".to_string(),
                input_summary: "src/lib.rs".to_string(),
                target: Some("src/lib.rs".to_string()),
                detail: None,
            },
        )
        .expect("s1 tool");
    store
        .append_event(
            &s1.id,
            None,
            &ServerEvent::PermissionRequested {
                request_id: "perm-1".to_string(),
                session_id: s1.id.clone(),
                tool_name: "Bash".to_string(),
                summary: "run tests".to_string(),
                detail: "cargo test".to_string(),
                details: None,
            },
        )
        .expect("s1 perm");

    let s2 = store
        .create_session(&ws_str, Some("Second thread"))
        .expect("s2");
    store
        .append_event(
            &s2.id,
            None,
            &ServerEvent::SessionCreated {
                session_id: s2.id.clone(),
                title: s2.title.clone(),
            },
        )
        .expect("s2 created");
    store
        .append_event(
            &s2.id,
            None,
            &ServerEvent::UserMessage {
                content: "second prompt".to_string(),
            },
        )
        .expect("s2 user");

    let mut state = GuiState::new(ws_str);

    // Attach mid-turn to s1: must reconstruct tool group + pending permission card.
    state.select_session(s1.id.clone());
    bridge
        .send(ClientCommand::ResyncSession {
            session_id: s1.id.clone(),
        })
        .expect("resync s1");
    loop {
        let env = bridge.recv_event_timeout(EVENT_TIMEOUT).expect("s1 event");
        let done = matches!(env.event, ServerEvent::ReplayComplete { .. });
        state.apply_event(env);
        if done {
            break;
        }
    }
    let s1_blocks = state.blocks.clone();
    assert_eq!(s1_blocks.len(), 2, "expected user + tool group blocks");
    assert_eq!(
        state
            .pending_approvals
            .front()
            .map(|p| p.request_id.as_str()),
        Some("perm-1")
    );

    // Switch s1 -> s2 on the same connection.
    state.select_session(s2.id.clone());
    bridge
        .send(ClientCommand::ResyncSession {
            session_id: s2.id.clone(),
        })
        .expect("resync s2");
    loop {
        let env = bridge.recv_event_timeout(EVENT_TIMEOUT).expect("s2 event");
        let done = matches!(env.event, ServerEvent::ReplayComplete { .. });
        state.apply_event(env);
        if done {
            break;
        }
    }
    assert_eq!(state.blocks.len(), 1);
    assert!(state.pending_approvals.is_empty());

    // Switch BACK s2 -> s1 on the SAME connection via ResyncSession (C1 regression check).
    state.navigate_back();
    bridge
        .send(ClientCommand::ResyncSession {
            session_id: s1.id.clone(),
        })
        .expect("resync s1 again");
    loop {
        let env = bridge
            .recv_event_timeout(EVENT_TIMEOUT)
            .expect("s1 replay event");
        let done = matches!(env.event, ServerEvent::ReplayComplete { .. });
        state.apply_event(env);
        if done {
            break;
        }
    }
    assert_eq!(state.blocks, s1_blocks);
    assert_eq!(
        state
            .pending_approvals
            .front()
            .map(|p| p.request_id.as_str()),
        Some("perm-1")
    );
}

/// A settings change made in the desktop app reaches an attached TUI at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn settings_update_from_gui_hot_reloads_attached_tui_client() {
    let dir = TempDir::new().expect("temp dir");
    let paths = test_paths(&dir);
    paths.ensure_dirs().expect("ensure dirs");
    let store = EventStore::open(&paths.db_file).expect("open store");
    let secrets = Arc::new(zeal_llm::InMemorySecretStore::new());
    let engine = CoreEngine::new(store, ZealConfig::default())
        .with_extensions(paths.config_dir.clone(), secrets);
    let server = DaemonServer::bind(paths.clone(), Arc::new(engine)).expect("bind daemon");
    let shutdown = CancellationToken::new();
    let server_task = tokio::spawn(server.serve(shutdown.clone()));

    let mut tui = DaemonClient::connect(&paths, ClientKind::Tui)
        .await
        .expect("connect tui");
    let gui_bridge = GuiBridge::connect_daemon_existing(paths.clone()).expect("connect gui");
    // The answer shows that the daemon has attached the GUI before the change is sent.
    gui_bridge
        .send(ClientCommand::GetSettings)
        .expect("get settings");
    recv_gui_until(&gui_bridge, EVENT_TIMEOUT, |env| {
        matches!(env.event, ServerEvent::SettingsSnapshot { .. })
    });

    let raw_toml = "[appearance]\ntheme_mode = \"light\"\n";
    gui_bridge
        .send(ClientCommand::UpdateSettings {
            raw_toml: raw_toml.into(),
            expected_sha256: None,
        })
        .expect("update settings");

    let seen_by_gui = recv_gui_until(&gui_bridge, EVENT_TIMEOUT, |env| {
        matches!(env.event, ServerEvent::SettingsReloaded { .. })
    });
    let seen_by_tui = tokio::time::timeout(EVENT_TIMEOUT, async {
        loop {
            let env = tui.recv_event().await.expect("tui recv").expect("tui eof");
            if matches!(env.event, ServerEvent::SettingsReloaded { .. }) {
                break env;
            }
        }
    })
    .await
    .expect("the TUI gets the change");
    for env in [seen_by_gui, seen_by_tui] {
        let ServerEvent::SettingsReloaded { raw_toml: text, .. } = env.event else {
            unreachable!("both waits return SettingsReloaded");
        };
        assert_eq!(text.expose(), raw_toml);
    }
    assert_eq!(
        std::fs::read_to_string(&paths.config_file).expect("read config"),
        raw_toml
    );

    shutdown.cancel();
    tokio::time::timeout(EVENT_TIMEOUT, server_task)
        .await
        .expect("server end")
        .expect("server join")
        .expect("server exit");
}

/// Streams the chunks that the test releases, until the turn is cancelled.
struct Released(tokio::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<&'static str>>);

impl LlmProvider for Released {
    fn kind(&self) -> LlmProviderKind {
        LlmProviderKind::Anthropic
    }

    fn stream<'a>(
        &'a self,
        _req: LlmRequest,
        tx: tokio::sync::mpsc::Sender<LlmStreamEvent>,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<(), LlmError>> + Send + 'a>> {
        Box::pin(async move {
            let mut chunks = self.0.lock().await;
            loop {
                tokio::select! {
                    () = cancel.cancelled() => return Ok(()),
                    chunk = chunks.recv() => {
                        let Some(chunk) = chunk else { return Ok(()) };
                        let _ = tx.send(LlmStreamEvent::TextDelta(chunk.into())).await;
                    }
                }
            }
        })
    }
}

/// Applies events to `state` until `done` holds.
fn apply_until(bridge: &GuiBridge, state: &mut GuiState, done: impl Fn(&GuiState) -> bool) {
    recv_gui_until(bridge, EVENT_TIMEOUT, |env| {
        state.apply_event(env.clone());
        done(state)
    });
}

fn replies(state: &GuiState) -> Vec<&str> {
    state
        .blocks
        .iter()
        .filter_map(|block| match block {
            ChatBlock::Assistant { markdown, .. } => Some(markdown.as_str()),
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn mid_stream_switch_reconnect_and_stop_keep_text_exact() {
    let dir = TempDir::new().expect("temp dir");
    let ws = TempDir::new().expect("ws dir");
    let ws_str = ws.path().to_string_lossy().into_owned();
    let paths = test_paths(&dir);
    paths.ensure_dirs().expect("ensure dirs");
    let store = Arc::new(EventStore::open(&paths.db_file).expect("open store"));
    let (release, chunks) = tokio::sync::mpsc::unbounded_channel();
    let mut registry = BackendRegistry::echo_only();
    registry.register(Arc::new(NativeAgentBackend::with_provider_override(
        Arc::clone(&store),
        LlmConfig::default(),
        paths.config_dir.clone(),
        Arc::new(Released(tokio::sync::Mutex::new(chunks))),
    )));
    let engine = Arc::new(CoreEngine::with_shared_store(
        store,
        ZealConfig::default(),
        paths.state_dir.clone(),
        registry,
        BackendKind::Native,
    ));
    let server = DaemonServer::bind(paths.clone(), engine).expect("bind daemon");
    let shutdown = CancellationToken::new();
    let server_task = tokio::spawn(server.serve(shutdown.clone()));

    let bridge = GuiBridge::connect_daemon_existing(paths.clone()).expect("connect gui");
    let create = |title: &str| ClientCommand::CreateSession {
        account: None,
        workspace_root: ws_str.clone(),
        title: Some(title.to_string()),
        backend: Some(BackendKind::Native),
        model: None,
        autonomy_mode: None,
        acp_agent: None,
        reasoning_effort: None,
    };
    let created = |bridge: &GuiBridge| {
        let env = recv_gui_until(bridge, EVENT_TIMEOUT, |env| {
            matches!(env.event, ServerEvent::SessionCreated { .. })
        });
        env.session_id
    };
    let open = |bridge: &GuiBridge, state: &mut GuiState, session_id: &str| {
        state.select_session(session_id.to_string());
        bridge
            .send(ClientCommand::SubscribeSession {
                session_id: session_id.to_string(),
                last_seen_seq: 0,
            })
            .expect("subscribe");
    };

    bridge.send(create("Streaming")).expect("create");
    let first = created(&bridge);
    bridge.send(create("Other")).expect("create");
    let second = created(&bridge);

    let mut state = GuiState::new(ws_str.clone());
    open(&bridge, &mut state, &first);
    bridge
        .send(ClientCommand::SendPrompt {
            session_id: first.clone(),
            content: "go".to_string(),
        })
        .expect("prompt");
    release.send("one\n").expect("release");
    apply_until(&bridge, &mut state, |s| replies(s) == ["one\n"]);

    // Switch away while more arrives, then back.
    open(&bridge, &mut state, &second);
    release.send("two\n").expect("release");
    // The connection still follows the chat, so the window asks for its history again.
    state.select_session(first.clone());
    bridge
        .send(ClientCommand::ResyncSession {
            session_id: first.clone(),
        })
        .expect("resync");
    apply_until(&bridge, &mut state, |s| {
        !s.replaying && replies(s) == ["one\ntwo\n"]
    });

    // A new window on the same running turn.
    drop(bridge);
    let bridge = GuiBridge::connect_daemon_existing(paths.clone()).expect("reconnect");
    let mut state = GuiState::new(ws_str.clone());
    open(&bridge, &mut state, &first);
    release.send("three\n").expect("release");
    apply_until(&bridge, &mut state, |s| {
        !s.replaying && replies(s) == ["one\ntwo\nthree\n"]
    });

    let stop = state.stop_turn().expect("running turn");
    bridge.send(stop).expect("stop");
    apply_until(&bridge, &mut state, |s| !s.streaming && !s.is_cancelling());
    assert_eq!(replies(&state), ["one\ntwo\nthree\n"]);

    shutdown.cancel();
    let _ = server_task.await;
}
