use std::sync::Arc;
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zeal_core::{BackendRegistry, CoreEngine, EventStore, ZealConfig, ZealPaths};
use zeal_daemon::{DaemonClient, DaemonServer};
use zeal_gui::bridge::GuiBridge;
use zeal_gui::state::GuiState;
use zeal_protocol::{
    BackendKind, ClientCommand, ClientKind, EventEnvelope, MentionSuggestionKind, ServerEvent,
};

fn test_paths(dir: &TempDir) -> ZealPaths {
    let id = Uuid::new_v4();
    let ipc_endpoint = if cfg!(windows) {
        format!(r"\\.\pipe\zeal-gui-bridge-test-{id}")
    } else {
        dir.path()
            .join(format!("daemon-{id}.sock"))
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
        workspace_root: ws_str.clone(),
        title: Some("Mirror check".to_string()),
        backend: Some(BackendKind::Echo),
        model: None,
        autonomy_mode: None,
        acp_agent: None,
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
    let deadline = Instant::now() + Duration::from_secs(3);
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
    let deadline = Instant::now() + Duration::from_secs(3);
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
    let deadline = Instant::now() + Duration::from_secs(3);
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
            workspace_root: ws_str.clone(),
            title: Some("In-process GUI check".to_string()),
            backend: Some(BackendKind::Echo),
            model: None,
            autonomy_mode: None,
            acp_agent: None,
        })
        .expect("create session");
    let created = recv_gui_until(&bridge, Duration::from_secs(3), |env| {
        matches!(env.event, ServerEvent::SessionCreated { .. })
    });
    let session_id = created.session_id;

    bridge
        .send(ClientCommand::SubscribeSession {
            session_id: session_id.clone(),
            last_seen_seq: created.seq,
        })
        .expect("subscribe");
    let _ = recv_gui_until(&bridge, Duration::from_secs(3), |env| {
        matches!(env.event, ServerEvent::ReplayComplete { .. })
    });

    bridge
        .send(ClientCommand::SendPrompt {
            session_id: session_id.clone(),
            content: "quantum pineapple message".to_string(),
        })
        .expect("send prompt");
    let _ = recv_gui_until(&bridge, Duration::from_secs(3), |env| {
        matches!(env.event, ServerEvent::TurnCompleted)
    });

    bridge
        .send(ClientCommand::SearchSessions {
            query: "pineapple".to_string(),
            limit: 10,
        })
        .expect("search");
    let search_env = recv_gui_until(&bridge, Duration::from_secs(3), |env| {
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
    let mention_env = recv_gui_until(&bridge, Duration::from_secs(3), |env| {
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
    let info_env = recv_gui_until(&bridge, Duration::from_secs(3), |env| {
        matches!(env.event, ServerEvent::WorkspaceInfo { .. })
    });
    let ServerEvent::WorkspaceInfo { hostname, .. } = info_env.event else {
        unreachable!();
    };
    assert!(!hostname.trim().is_empty());
}
