#[path = "../../zeal-mcp/tests/support/fake_mcp.rs"]
mod fake_mcp;

use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zeal_core::{CoreEngine, EventStore, ZealConfig, ZealPaths};
use zeal_daemon::{DaemonClient, DaemonError, DaemonServer, StopOutcome, ipc};
use zeal_protocol::{
    AutonomyMode, BackendKind, ClientCommand, ClientKind, EventEnvelope, Hello, HelloResponse,
    PROTOCOL_VERSION, SecretText, ServerEvent, WorkspaceRef, WorkspaceTrustState, read_frame,
    write_frame,
};

fn test_paths(dir: &TempDir) -> ZealPaths {
    let endpoint = if cfg!(windows) {
        format!(r"\\.\pipe\zeal-test-{}", Uuid::new_v4())
    } else {
        // Short, because macOS allows only 104 bytes for the path of a socket.
        dir.path()
            .join("daemon.sock")
            .to_string_lossy()
            .into_owned()
    };

    ZealPaths::from_dirs(
        dir.path().join("config"),
        dir.path().join("state"),
        endpoint,
    )
}

fn new_test_engine(paths: &ZealPaths) -> Arc<CoreEngine> {
    paths.ensure_dirs().expect("ensure dirs");
    let store = EventStore::open(&paths.db_file).expect("open event store");
    Arc::new(CoreEngine::new(store, ZealConfig::default()))
}

async fn recv_with_timeout(client: &mut DaemonClient) -> EventEnvelope {
    timeout(Duration::from_secs(5), client.recv_event())
        .await
        .expect("timed out waiting for event")
        .expect("recv_event failed")
        .expect("unexpected EOF on daemon stream")
}

async fn recv_without_activity(client: &mut DaemonClient) -> EventEnvelope {
    loop {
        let env = recv_with_timeout(client).await;
        if !matches!(env.event, ServerEvent::SessionActivityChanged { .. }) {
            return env;
        }
        assert!(env.session_id.is_empty());
        assert_eq!(env.seq, 0);
    }
}

async fn collect_until_idle(client: &mut DaemonClient) -> Vec<EventEnvelope> {
    let mut events = Vec::new();
    loop {
        let env = recv_without_activity(client).await;
        if matches!(env.event, ServerEvent::ReplayComplete { .. }) {
            continue;
        }
        let is_idle = matches!(
            &env.event,
            ServerEvent::AgentStateChanged { state } if state == "idle"
        );
        events.push(env);
        if is_idle {
            break;
        }
    }
    events
}

#[tokio::test]
async fn two_clients_mirror_live_echo_session_in_lockstep() {
    let dir = TempDir::new().expect("tempdir");
    let paths = test_paths(&dir);
    let engine = new_test_engine(&paths);

    let server = DaemonServer::bind(paths.clone(), Arc::clone(&engine)).expect("bind server");
    let shutdown = CancellationToken::new();
    let server_task = tokio::spawn(server.serve(shutdown.clone()));

    let mut client_a = DaemonClient::connect(&paths, ClientKind::Tui)
        .await
        .expect("connect client A");
    let mut client_b = DaemonClient::connect(&paths, ClientKind::Gui)
        .await
        .expect("connect client B");

    client_a
        .send_command(ClientCommand::CreateSession {
            account: None,
            workspace_root: dir.path().to_string_lossy().into_owned(),
            title: Some("Lockstep".to_string()),
            backend: None,
            model: None,
            autonomy_mode: None,
            acp_agent: None,
            reasoning_effort: None,
        })
        .await
        .expect("create session");

    let created = recv_with_timeout(&mut client_a).await;
    let session_id = match created.event {
        ServerEvent::SessionCreated { session_id, .. } => session_id,
        other => panic!("expected SessionCreated, got {other:?}"),
    };

    client_a
        .send_command(ClientCommand::SubscribeSession {
            session_id: session_id.clone(),
            last_seen_seq: 0,
        })
        .await
        .expect("subscribe A");
    client_b
        .send_command(ClientCommand::SubscribeSession {
            session_id: session_id.clone(),
            last_seen_seq: 0,
        })
        .await
        .expect("subscribe B");

    // Client B receives the replayed SessionCreated event (seq 1).
    let b_created = recv_with_timeout(&mut client_b).await;
    assert_eq!(b_created.seq, 1);
    assert!(matches!(
        b_created.event,
        ServerEvent::SessionCreated { .. }
    ));

    client_a
        .send_command(ClientCommand::SendMessage {
            session_id: session_id.clone(),
            content: "hello from A".to_string(),
        })
        .await
        .expect("send message");

    let (events_a, events_b) = tokio::join!(
        collect_until_idle(&mut client_a),
        collect_until_idle(&mut client_b)
    );

    assert_eq!(events_a, events_b);
    assert!(!events_a.is_empty());

    // Strict monotonic seq order starting after SessionCreated (seq 1).
    let mut echoed = String::new();
    let mut saw_turn_completed = false;
    for (expected_seq, env) in (2u64..).zip(events_a.iter()) {
        assert_eq!(env.session_id, session_id);
        assert_eq!(env.seq, expected_seq);
        match &env.event {
            ServerEvent::TokenDelta { text } => echoed.push_str(text),
            ServerEvent::TurnCompleted => saw_turn_completed = true,
            _ => {}
        }
    }
    assert_eq!(echoed, "echo: hello from A");
    assert!(saw_turn_completed);
    assert!(matches!(
        events_a.last().map(|e| &e.event),
        Some(ServerEvent::AgentStateChanged { state }) if state == "idle"
    ));

    shutdown.cancel();
    server_task
        .await
        .expect("server join")
        .expect("server exit");
}

#[tokio::test]
async fn late_client_replays_missed_events_and_joins_live() {
    let dir = TempDir::new().expect("tempdir");
    let paths = test_paths(&dir);
    let engine = new_test_engine(&paths);

    let server = DaemonServer::bind(paths.clone(), Arc::clone(&engine)).expect("bind server");
    let shutdown = CancellationToken::new();
    let server_task = tokio::spawn(server.serve(shutdown.clone()));

    let mut client_a = DaemonClient::connect(&paths, ClientKind::Tui)
        .await
        .expect("connect client A");

    client_a
        .send_command(ClientCommand::CreateSession {
            account: None,
            workspace_root: dir.path().to_string_lossy().into_owned(),
            title: Some("Replay".to_string()),
            backend: None,
            model: None,
            autonomy_mode: None,
            acp_agent: None,
            reasoning_effort: None,
        })
        .await
        .expect("create session");

    let created = recv_with_timeout(&mut client_a).await;
    let session_id = match created.event {
        ServerEvent::SessionCreated { session_id, .. } => session_id,
        other => panic!("expected SessionCreated, got {other:?}"),
    };

    client_a
        .send_command(ClientCommand::SubscribeSession {
            session_id: session_id.clone(),
            last_seen_seq: 0,
        })
        .await
        .expect("subscribe A");

    client_a
        .send_command(ClientCommand::SendMessage {
            session_id: session_id.clone(),
            content: "first turn".to_string(),
        })
        .await
        .expect("send first message");

    let first_turn_a = collect_until_idle(&mut client_a).await;
    let first_turn_last_seq = first_turn_a.last().expect("non-empty").seq;

    // Late client connects after first turn has completed.
    let mut client_b = DaemonClient::connect(&paths, ClientKind::Gui)
        .await
        .expect("connect client B");
    client_b
        .send_command(ClientCommand::SubscribeSession {
            session_id: session_id.clone(),
            last_seen_seq: 0,
        })
        .await
        .expect("subscribe B");

    let replayed_b = collect_until_idle(&mut client_b).await;
    assert_eq!(replayed_b.first().expect("first").seq, 1);
    assert_eq!(replayed_b.last().expect("last").seq, first_turn_last_seq);
    for (idx, env) in replayed_b.iter().enumerate() {
        assert_eq!(env.seq, (idx as u64) + 1);
    }

    // Now send a live second message from Client A; Client B must receive it with no gaps/dupes.
    client_a
        .send_command(ClientCommand::SendMessage {
            session_id: session_id.clone(),
            content: "second turn".to_string(),
        })
        .await
        .expect("send second message");

    let (second_a, second_b) = tokio::join!(
        collect_until_idle(&mut client_a),
        collect_until_idle(&mut client_b)
    );

    assert_eq!(second_a, second_b);
    assert_eq!(
        second_b.first().expect("first live").seq,
        first_turn_last_seq + 1
    );
    let mut echoed = String::new();
    for (idx, env) in second_b.iter().enumerate() {
        assert_eq!(env.seq, first_turn_last_seq + 1 + (idx as u64));
        if let ServerEvent::TokenDelta { text } = &env.event {
            echoed.push_str(text);
        }
    }
    assert_eq!(echoed, "echo: second turn");

    shutdown.cancel();
    server_task
        .await
        .expect("server join")
        .expect("server exit");
}

#[tokio::test]
async fn rejects_invalid_token_and_wrong_protocol_version() {
    let dir = TempDir::new().expect("tempdir");
    let paths = test_paths(&dir);
    let engine = new_test_engine(&paths);

    let server = DaemonServer::bind(paths.clone(), Arc::clone(&engine)).expect("bind server");
    let valid_token = server.control_token().as_str().to_string();
    let shutdown = CancellationToken::new();
    let server_task = tokio::spawn(server.serve(shutdown.clone()));

    // 1. Wrong control token -> HelloResponse::Rejected and immediate EOF.
    {
        let mut raw = ipc::connect_raw(&paths.ipc_endpoint)
            .await
            .expect("connect raw 1");
        write_frame(
            &mut raw,
            &Hello {
                protocol_version: PROTOCOL_VERSION,
                client_kind: ClientKind::Test,
                control_token: "0".repeat(64),
            },
        )
        .await
        .expect("write bad token hello");

        let resp: Option<HelloResponse> = read_frame(&mut raw).await.expect("read hello response");
        assert!(matches!(resp, Some(HelloResponse::Rejected { .. })));

        let eof: Option<EventEnvelope> = read_frame(&mut raw).await.expect("expect clean eof");
        assert!(eof.is_none());
    }

    // 2. Wrong protocol version with valid token -> HelloResponse::Rejected and immediate EOF.
    {
        let mut raw = ipc::connect_raw(&paths.ipc_endpoint)
            .await
            .expect("connect raw 2");
        write_frame(
            &mut raw,
            &Hello {
                protocol_version: 999,
                client_kind: ClientKind::Test,
                control_token: valid_token,
            },
        )
        .await
        .expect("write bad version hello");

        let resp: Option<HelloResponse> = read_frame(&mut raw).await.expect("read hello response");
        assert!(matches!(resp, Some(HelloResponse::Rejected { .. })));

        let eof: Option<EventEnvelope> = read_frame(&mut raw).await.expect("expect clean eof");
        assert!(eof.is_none());
    }

    shutdown.cancel();
    server_task
        .await
        .expect("server join")
        .expect("server exit");
}

#[tokio::test]
async fn rejects_privileged_command_from_registered_child_descendant() {
    let dir = TempDir::new().expect("tempdir");
    let paths = test_paths(&dir);
    let engine = new_test_engine(&paths);

    let server = DaemonServer::bind(paths.clone(), Arc::clone(&engine)).expect("bind server");
    server.child_registry().register_child(std::process::id());
    let shutdown = CancellationToken::new();
    let server_task = tokio::spawn(server.serve(shutdown.clone()));

    let mut client = DaemonClient::connect(&paths, ClientKind::Test)
        .await
        .expect("connect client");

    // Non-privileged commands still succeed.
    client
        .send_command(ClientCommand::CreateSession {
            account: None,
            workspace_root: dir.path().to_string_lossy().into_owned(),
            title: Some("ChildTest".to_string()),
            backend: None,
            model: None,
            autonomy_mode: None,
            acp_agent: None,
            reasoning_effort: None,
        })
        .await
        .expect("create session");

    let created = recv_with_timeout(&mut client).await;
    let session_id = match created.event {
        ServerEvent::SessionCreated { session_id, .. } => session_id,
        other => panic!("expected SessionCreated, got {other:?}"),
    };

    client
        .send_command(ClientCommand::SubscribeSession {
            session_id: session_id.clone(),
            last_seen_seq: 0,
        })
        .await
        .expect("subscribe");

    let replay_done = recv_with_timeout(&mut client).await;
    assert_eq!(
        replay_done.event,
        ServerEvent::ReplayComplete {
            session_id: session_id.clone(),
            last_seq: 1,
        }
    );

    // Privileged command must be rejected and leave SQLite autonomy_mode unchanged.
    client
        .send_command(ClientCommand::SetAutonomyMode {
            session_id: session_id.clone(),
            mode: AutonomyMode::Yolo,
        })
        .await
        .expect("send privileged command");

    let rejected = recv_with_timeout(&mut client).await;
    assert!(
        matches!(rejected.event, ServerEvent::CommandRejected { .. }),
        "expected CommandRejected, got {:?}",
        rejected.event
    );

    let sessions = engine.list_sessions().await.expect("list sessions");
    let record = sessions
        .into_iter()
        .find(|s| s.id == session_id)
        .expect("session exists");
    assert_eq!(record.autonomy_mode, AutonomyMode::Supervised);

    // An agent process may read the trust state but can never grant trust itself.
    let zeal_dir = dir.path().join(".zeal");
    std::fs::create_dir_all(&zeal_dir).expect("mkdir");
    std::fs::write(zeal_dir.join("config.toml"), "[permissions]\n").expect("write");
    let workspace = WorkspaceRef::Session {
        session_id: session_id.clone(),
    };
    client
        .send_command(ClientCommand::GetWorkspaceTrust {
            workspace: workspace.clone(),
        })
        .await
        .expect("get trust");
    let bundle_sha256 = match recv_with_timeout(&mut client).await.event {
        ServerEvent::WorkspaceTrustStatus {
            state: WorkspaceTrustState::Untrusted,
            bundle_sha256: Some(sha),
            ..
        } => sha,
        other => panic!("expected untrusted status, got {other:?}"),
    };
    client
        .send_command(ClientCommand::TrustWorkspace {
            workspace: workspace.clone(),
            bundle_sha256,
        })
        .await
        .expect("send trust");
    assert!(matches!(
        recv_with_timeout(&mut client).await.event,
        ServerEvent::CommandRejected { .. }
    ));
    client
        .send_command(ClientCommand::GetWorkspaceTrust { workspace })
        .await
        .expect("get trust");
    assert!(matches!(
        recv_with_timeout(&mut client).await.event,
        ServerEvent::WorkspaceTrustStatus {
            state: WorkspaceTrustState::Untrusted,
            ..
        }
    ));

    // Provider sign-in commands are privileged (D18) and must be rejected from descendants.
    for cmd in [
        ClientCommand::StartProviderLogin {
            backend: zeal_protocol::BackendKind::Codex,
            method: zeal_protocol::ProviderLoginMethod::Browser,
            session_id: Some(session_id.clone()),
            account: None,
        },
        ClientCommand::GetProviderLoginPrompt {
            login_id: "login-1".to_string(),
        },
        ClientCommand::CheckCliUpdates,
        ClientCommand::StartProviderSetup {
            backend: zeal_protocol::BackendKind::Claude,
            command: "npm install -g @anthropic-ai/claude-code@latest".to_string(),
        },
    ] {
        client.send_command(cmd).await.expect("send login cmd");
        assert!(matches!(
            recv_with_timeout(&mut client).await.event,
            ServerEvent::CommandRejected { .. }
        ));
    }

    shutdown.cancel();
    server_task
        .await
        .expect("server join")
        .expect("server exit");
}

#[cfg(windows)]
#[tokio::test]
async fn windows_first_pipe_instance_prevents_squatting() {
    let dir = TempDir::new().expect("tempdir");
    let paths = test_paths(&dir);
    let engine_a = new_test_engine(&paths);
    let engine_b = new_test_engine(&paths);

    let _server_a = DaemonServer::bind(paths.clone(), engine_a).expect("first bind succeeds");

    let err = match DaemonServer::bind(paths.clone(), engine_b) {
        Ok(_) => panic!("second bind on the same named pipe must fail"),
        Err(err) => err,
    };
    assert!(
        matches!(err, DaemonError::PipeAlreadyBound(_)),
        "expected PipeAlreadyBound, got {err:?}"
    );
}

#[tokio::test]
async fn recv_event_is_cancel_safe_across_timeout_and_select() {
    let dir = TempDir::new().expect("tempdir");
    let paths = test_paths(&dir);
    let engine = new_test_engine(&paths);

    let server = DaemonServer::bind(paths.clone(), Arc::clone(&engine)).expect("bind server");
    let shutdown = CancellationToken::new();
    let server_task = tokio::spawn(server.serve(shutdown.clone()));

    let mut client = DaemonClient::connect(&paths, ClientKind::Tui)
        .await
        .expect("connect client");

    // Repeatedly cancel `recv_event()` via `timeout` and `select!` while idle.
    for _ in 0..3 {
        let timed_out = timeout(Duration::from_millis(10), client.recv_event()).await;
        assert!(timed_out.is_err(), "expected idle recv_event to time out");
    }

    tokio::select! {
        _ = client.recv_event() => panic!("unexpected event on idle stream"),
        () = tokio::time::sleep(Duration::from_millis(10)) => {}
    }

    // Stream must remain completely uncorrupted after repeated cancellations.
    client
        .send_command(ClientCommand::CreateSession {
            account: None,
            workspace_root: dir.path().to_string_lossy().into_owned(),
            title: Some("CancelSafe".to_string()),
            backend: None,
            model: None,
            autonomy_mode: None,
            acp_agent: None,
            reasoning_effort: None,
        })
        .await
        .expect("create session");

    let created = recv_with_timeout(&mut client).await;
    let session_id = match created.event {
        ServerEvent::SessionCreated { session_id, .. } => session_id,
        other => panic!("expected SessionCreated, got {other:?}"),
    };

    client
        .send_command(ClientCommand::SubscribeSession {
            session_id: session_id.clone(),
            last_seen_seq: created.seq,
        })
        .await
        .expect("subscribe session");

    let replay_done = recv_with_timeout(&mut client).await;
    assert_eq!(
        replay_done.event,
        ServerEvent::ReplayComplete {
            session_id: session_id.clone(),
            last_seq: created.seq,
        }
    );

    // Cancel `recv_event()` again before sending a message.
    let timed_out = timeout(Duration::from_millis(10), client.recv_event()).await;
    assert!(timed_out.is_err(), "expected quiet subscribe to time out");

    client
        .send_command(ClientCommand::SendMessage {
            session_id,
            content: "cancel safe".to_string(),
        })
        .await
        .expect("send message");

    let events = collect_until_idle(&mut client).await;
    let mut echoed = String::new();
    for env in &events {
        if let ServerEvent::TokenDelta { text } = &env.event {
            echoed.push_str(text);
        }
    }
    assert_eq!(echoed, "echo: cancel safe");

    shutdown.cancel();
    server_task
        .await
        .expect("server join")
        .expect("server exit");
}

#[tokio::test]
async fn subscribe_emits_replay_complete_after_backlog() {
    let dir = TempDir::new().expect("tempdir");
    let paths = test_paths(&dir);
    let engine = new_test_engine(&paths);

    let server = DaemonServer::bind(paths.clone(), Arc::clone(&engine)).expect("bind server");
    let shutdown = CancellationToken::new();
    let server_task = tokio::spawn(server.serve(shutdown.clone()));

    let mut client = DaemonClient::connect(&paths, ClientKind::Cli)
        .await
        .expect("connect");

    client
        .send_command(ClientCommand::CreateSession {
            account: None,
            workspace_root: dir.path().to_string_lossy().into_owned(),
            title: Some("ReplayComplete".to_string()),
            backend: None,
            model: None,
            autonomy_mode: None,
            acp_agent: None,
            reasoning_effort: None,
        })
        .await
        .expect("create");
    let created = recv_with_timeout(&mut client).await;
    let session_id = match created.event {
        ServerEvent::SessionCreated { session_id, .. } => session_id,
        other => panic!("expected SessionCreated, got {other:?}"),
    };

    // A separate client subscribing from seq 0 receives the backlog followed by ReplayComplete.
    let mut client_b = DaemonClient::connect(&paths, ClientKind::Cli)
        .await
        .expect("connect client B");
    client_b
        .send_command(ClientCommand::SubscribeSession {
            session_id: session_id.clone(),
            last_seen_seq: 0,
        })
        .await
        .expect("subscribe B");

    let replayed = recv_with_timeout(&mut client_b).await;
    assert_eq!(replayed.seq, 1);
    assert!(matches!(replayed.event, ServerEvent::SessionCreated { .. }));

    let done = recv_with_timeout(&mut client_b).await;
    assert_eq!(
        done.event,
        ServerEvent::ReplayComplete {
            session_id,
            last_seq: 1,
        }
    );

    shutdown.cancel();
    server_task
        .await
        .expect("server join")
        .expect("server exit");
}

#[tokio::test]
async fn registered_child_pid_cannot_approve_pending_permission() {
    let dir = TempDir::new().expect("tempdir");
    let paths = test_paths(&dir);
    let engine = new_test_engine(&paths);

    let server = DaemonServer::bind(paths.clone(), Arc::clone(&engine)).expect("bind server");
    server.child_registry().register_child(std::process::id());
    let shutdown = CancellationToken::new();
    let server_task = tokio::spawn(server.serve(shutdown.clone()));

    let mut client = DaemonClient::connect(&paths, ClientKind::Test)
        .await
        .expect("connect");

    client
        .send_command(ClientCommand::ApprovePermission {
            request_id: "req-fake".to_string(),
            scope: zeal_protocol::PermissionScope::Once,
        })
        .await
        .expect("send approve");

    let rejected = recv_with_timeout(&mut client).await;
    assert!(
        matches!(rejected.event, ServerEvent::CommandRejected { .. }),
        "expected CommandRejected for child PID, got {:?}",
        rejected.event
    );

    shutdown.cancel();
    server_task
        .await
        .expect("server join")
        .expect("server exit");
}

#[tokio::test]
async fn child_descendant_cannot_pin_compact_or_save_memory() {
    let dir = TempDir::new().expect("tempdir");
    let paths = test_paths(&dir);
    let engine = new_test_engine(&paths);

    let server = DaemonServer::bind(paths.clone(), Arc::clone(&engine)).expect("bind server");
    server.child_registry().register_child(std::process::id());
    let shutdown = CancellationToken::new();
    let server_task = tokio::spawn(server.serve(shutdown.clone()));

    let mut client = DaemonClient::connect(&paths, ClientKind::Test)
        .await
        .expect("connect");

    let commands = vec![
        ClientCommand::PinContext {
            session_id: "sess-1".to_string(),
            source: zeal_protocol::PinSource::Text {
                content: "injected".to_string(),
            },
        },
        ClientCommand::UnpinContext {
            session_id: "sess-1".to_string(),
            pin_id: "pin-1".to_string(),
        },
        ClientCommand::CompactSession {
            session_id: "sess-1".to_string(),
        },
        ClientCommand::SaveMemory {
            session_id: "sess-1".to_string(),
            scope: zeal_protocol::MemoryScope::Workspace,
            content: "injected memory".to_string(),
        },
        ClientCommand::ApproveMemory {
            session_id: "sess-1".to_string(),
            memory_id: "deadbeef".to_string(),
        },
        ClientCommand::DeleteMemory {
            session_id: "sess-1".to_string(),
            memory_id: "deadbeef".to_string(),
        },
    ];

    for cmd in commands {
        client.send_command(cmd).await.expect("send privileged cmd");
        let rejected = recv_with_timeout(&mut client).await;
        match rejected.event {
            ServerEvent::CommandRejected { reason } => {
                assert!(
                    reason.contains("privileged"),
                    "expected privileged rejection, got: {reason}"
                );
            }
            other => panic!("expected CommandRejected for child PID, got {other:?}"),
        }
    }

    shutdown.cancel();
    server_task
        .await
        .expect("server join")
        .expect("server exit");
}

#[tokio::test]
async fn resync_replays_from_the_start_over_ipc() {
    let dir = TempDir::new().expect("tempdir");
    let paths = test_paths(&dir);
    let engine = new_test_engine(&paths);
    let server = DaemonServer::bind(paths.clone(), Arc::clone(&engine)).expect("bind server");
    let shutdown = CancellationToken::new();
    let server_task = tokio::spawn(server.serve(shutdown.clone()));
    let mut client = DaemonClient::connect(&paths, ClientKind::Tui)
        .await
        .expect("connect");

    client
        .send_command(ClientCommand::CreateSession {
            account: None,
            workspace_root: dir.path().to_string_lossy().into_owned(),
            title: None,
            backend: None,
            model: None,
            autonomy_mode: None,
            acp_agent: None,
            reasoning_effort: None,
        })
        .await
        .expect("create");
    let session_id = recv_with_timeout(&mut client).await.session_id;

    for _ in 0..2 {
        client
            .send_command(ClientCommand::ResyncSession {
                session_id: session_id.clone(),
            })
            .await
            .expect("resync");
        let created = recv_with_timeout(&mut client).await;
        assert_eq!(created.seq, 1);
        assert!(matches!(created.event, ServerEvent::SessionCreated { .. }));
        assert_eq!(
            recv_with_timeout(&mut client).await.event,
            ServerEvent::ReplayComplete {
                session_id: session_id.clone(),
                last_seq: 1,
            }
        );
    }

    shutdown.cancel();
    server_task.await.expect("join").expect("serve");
}

#[tokio::test]
async fn child_descendant_cannot_prompt_promote_or_restart() {
    let dir = TempDir::new().expect("tempdir");
    let paths = test_paths(&dir);
    let engine = new_test_engine(&paths);
    let server = DaemonServer::bind(paths.clone(), Arc::clone(&engine)).expect("bind server");
    server.child_registry().register_child(std::process::id());
    let shutdown = CancellationToken::new();
    let server_task = tokio::spawn(server.serve(shutdown.clone()));
    let mut client = DaemonClient::connect(&paths, ClientKind::Test)
        .await
        .expect("connect");

    let session_id = "sess-1".to_string();
    let commands = vec![
        ClientCommand::SendPrompt {
            session_id: session_id.clone(),
            content: "@github:pr/1".to_string(),
        },
        ClientCommand::RetryTurn {
            session_id: session_id.clone(),
            turn_seq: 1,
        },
        ClientCommand::SendSideChatMessage {
            session_id: session_id.clone(),
            content: "question".to_string(),
            fresh: false,
            thread_id: None,
            quote: None,
            target: None,
        },
        ClientCommand::PromoteSideChatToMain {
            session_id: session_id.clone(),
            question_seq: None,
        },
        ClientCommand::RestartMcpServer {
            session_id: session_id.clone(),
            server: "docs".to_string(),
        },
        ClientCommand::ListSubagents {
            session_id: Some(session_id.clone()),
        },
        ClientCommand::ListSubagents { session_id: None },
        ClientCommand::CancelAgent {
            session_id,
            agent_id: "ag-1".to_string(),
        },
    ];
    for command in commands {
        client.send_command(command.clone()).await.expect("send");
        let reply = recv_with_timeout(&mut client).await;
        assert!(
            matches!(&reply.event, ServerEvent::CommandRejected { reason } if reason.contains("privileged")),
            "{command:?}: {reply:?}"
        );
    }

    shutdown.cancel();
    timeout(Duration::from_secs(10), server_task)
        .await
        .expect("server end")
        .expect("server join")
        .expect("server result");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_child_is_registered_as_descendant() {
    let dir = TempDir::new().expect("tempdir");
    let paths = test_paths(&dir);
    paths.ensure_dirs().expect("ensure dirs");
    let log = dir.path().join("docs.jsonl");
    let mut config = ZealConfig::default();
    config.mcp.servers.insert(
        "docs".to_string(),
        zeal_mcp::McpServerConfig {
            command: fake_mcp::command("modern", &log),
            ..Default::default()
        },
    );
    let store = EventStore::open(&paths.db_file).expect("open event store");
    let secrets = Arc::new(zeal_llm::InMemorySecretStore::new());
    let engine = CoreEngine::new(store, config).with_extensions(paths.config_dir.clone(), secrets);
    let server = DaemonServer::bind(paths.clone(), Arc::new(engine)).expect("bind server");
    let registry = server.child_registry();
    let shutdown = CancellationToken::new();
    let server_task = tokio::spawn(server.serve(shutdown.clone()));

    let mut client = DaemonClient::connect(&paths, ClientKind::Test)
        .await
        .expect("connect");
    client
        .send_command(ClientCommand::CreateSession {
            account: None,
            workspace_root: dir.path().to_string_lossy().into_owned(),
            title: None,
            backend: None,
            model: None,
            autonomy_mode: None,
            acp_agent: None,
            reasoning_effort: None,
        })
        .await
        .expect("create");
    let ServerEvent::SessionCreated { session_id, .. } = recv_with_timeout(&mut client).await.event
    else {
        panic!("expected SessionCreated");
    };
    client
        .send_command(ClientCommand::SubscribeSession {
            session_id: session_id.clone(),
            last_seen_seq: 0,
        })
        .await
        .expect("subscribe");
    client
        .send_command(ClientCommand::RestartMcpServer {
            session_id,
            server: "docs".to_string(),
        })
        .await
        .expect("restart");
    let message = timeout(Duration::from_secs(20), async {
        loop {
            let envelope = client.recv_event().await.expect("event").expect("open");
            if let ServerEvent::ExtensionNotice { message, .. } = envelope.event {
                return message;
            }
        }
    })
    .await
    .expect("notice");
    assert_eq!(message, "restarted");

    let started = fake_mcp::read_log(&log);
    let pid = started
        .iter()
        .find(|entry| entry["event"] == "start")
        .and_then(|entry| entry["pid"].as_u64())
        .expect("pid");
    let pid = u32::try_from(pid).expect("pid");
    assert!(registry.is_descendant(pid));

    // The daemon stops its servers before it ends.
    shutdown.cancel();
    timeout(Duration::from_secs(15), server_task)
        .await
        .expect("server end")
        .expect("server join")
        .expect("server result");
    assert!(!registry.is_descendant(pid));
}

#[tokio::test]
async fn terminal_events_reach_only_subscribed_privileged_clients_never_descendants() {
    let dir = TempDir::new().expect("tempdir");
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).expect("mkdir ws");
    let paths = test_paths(&dir);
    let engine = new_test_engine(&paths);

    let server = DaemonServer::bind(paths.clone(), Arc::clone(&engine)).expect("bind server");
    let registry = server.child_registry();
    let shutdown = CancellationToken::new();
    let server_task = tokio::spawn(server.serve(shutdown.clone()));

    // Connect two privileged clients BEFORE registering our PID as a descendant.
    let mut priv_sub = DaemonClient::connect(&paths, ClientKind::Gui)
        .await
        .expect("connect priv_sub");
    let mut priv_unsub = DaemonClient::connect(&paths, ClientKind::Tui)
        .await
        .expect("connect priv_unsub");

    // Now simulate a child descendant connecting to the daemon.
    registry.register_child(std::process::id());
    let mut descendant_sub = DaemonClient::connect(&paths, ClientKind::Test)
        .await
        .expect("connect descendant_sub");

    priv_sub
        .send_command(ClientCommand::CreateSession {
            account: None,
            workspace_root: ws.to_string_lossy().into_owned(),
            title: Some("Terminal Isolation".to_string()),
            backend: None,
            model: None,
            autonomy_mode: None,
            acp_agent: None,
            reasoning_effort: None,
        })
        .await
        .expect("create session");

    let created = recv_with_timeout(&mut priv_sub).await;
    let session_id = match created.event {
        ServerEvent::SessionCreated { session_id, .. } => session_id,
        other => panic!("expected SessionCreated, got {other:?}"),
    };

    // Subscribe both priv_sub and descendant_sub; leave priv_unsub unsubscribed.
    priv_sub
        .send_command(ClientCommand::SubscribeSession {
            session_id: session_id.clone(),
            last_seen_seq: 0,
        })
        .await
        .expect("subscribe priv_sub");
    let _ = recv_with_timeout(&mut priv_sub).await; // ReplayComplete

    descendant_sub
        .send_command(ClientCommand::SubscribeSession {
            session_id: session_id.clone(),
            last_seen_seq: 0,
        })
        .await
        .expect("subscribe descendant_sub");
    // Drain SessionCreated + ReplayComplete on descendant_sub.
    loop {
        let env = recv_with_timeout(&mut descendant_sub).await;
        if matches!(env.event, ServerEvent::ReplayComplete { .. }) {
            break;
        }
    }

    // Descendant cannot start or write to the terminal.
    descendant_sub
        .send_command(ClientCommand::StartTerminal {
            session_id: session_id.clone(),
            cols: 80,
            rows: 24,
        })
        .await
        .expect("descendant start terminal");
    let rej = recv_with_timeout(&mut descendant_sub).await;
    assert!(matches!(rej.event, ServerEvent::CommandRejected { .. }));

    // Privileged client starts terminal and runs an echo command.
    priv_sub
        .send_command(ClientCommand::StartTerminal {
            session_id: session_id.clone(),
            cols: 100,
            rows: 30,
        })
        .await
        .expect("priv start terminal");

    #[cfg(windows)]
    let cmd_line = "echo DAEMON_%OS%_77\r\n";
    #[cfg(windows)]
    let marker = "DAEMON_Windows_NT_77";
    #[cfg(not(windows))]
    let cmd_line = "echo DAEMON_$((70+7))\n";
    #[cfg(not(windows))]
    let marker = "DAEMON_77";

    priv_sub
        .send_command(ClientCommand::RunTerminalInput {
            session_id: session_id.clone(),
            data: SecretText::from(cmd_line),
        })
        .await
        .expect("priv terminal input");

    // Privileged subscribed client receives TerminalOutput containing the marker.
    let mut output = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !output.contains(marker) {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(
            !rem.is_zero(),
            "timed out waiting for terminal output; got: {output:?}"
        );
        let env = timeout(rem, priv_sub.recv_event())
            .await
            .expect("timeout")
            .expect("recv")
            .expect("open");
        if let ServerEvent::TerminalOutput {
            session_id: sid,
            data,
            ..
        } = env.event
        {
            assert_eq!(sid, session_id);
            output.push_str(&data);
        }
    }

    // Close terminal and verify privileged client receives TerminalExited.
    priv_sub
        .send_command(ClientCommand::CloseTerminal {
            session_id: session_id.clone(),
        })
        .await
        .expect("close terminal");
    let exit_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let rem = exit_deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(!rem.is_zero(), "timed out waiting for TerminalExited");
        let env = timeout(rem, priv_sub.recv_event())
            .await
            .expect("timeout")
            .expect("recv")
            .expect("open");
        if matches!(
            env.event,
            ServerEvent::TerminalExited {
                session_id: ref sid,
                ..
            } if sid == &session_id
        ) {
            break;
        }
    }

    // Now send a normal session message; descendant_sub must receive the session
    // turn events with ZERO TerminalOutput or TerminalExited events before them.
    priv_sub
        .send_command(ClientCommand::SendMessage {
            session_id: session_id.clone(),
            content: "sync-barrier".to_string(),
        })
        .await
        .expect("send sync barrier");

    let descendant_events = collect_until_idle(&mut descendant_sub).await;
    assert!(
        descendant_events.iter().all(|e| !matches!(
            e.event,
            ServerEvent::TerminalStarted { .. }
                | ServerEvent::TerminalOutput { .. }
                | ServerEvent::TerminalExited { .. }
        )),
        "descendant must NEVER receive terminal events: {descendant_events:?}"
    );

    // Unsubscribed privileged client must also receive ZERO terminal events.
    priv_unsub
        .send_command(ClientCommand::ListSessions)
        .await
        .expect("list sessions on unsub");
    let unsub_resp = recv_without_activity(&mut priv_unsub).await;
    assert!(
        matches!(unsub_resp.event, ServerEvent::SessionList { .. }),
        "unsubscribed client received unexpected event before SessionList: {:?}",
        unsub_resp.event
    );

    // SQLite must contain zero terminal events.
    let persisted = engine.events_since(&session_id, 0).await.expect("events");
    assert!(
        persisted.iter().all(|e| !matches!(
            e.event,
            ServerEvent::TerminalStarted { .. }
                | ServerEvent::TerminalOutput { .. }
                | ServerEvent::TerminalExited { .. }
        )),
        "SQLite must not persist terminal events"
    );

    shutdown.cancel();
    timeout(Duration::from_secs(15), server_task)
        .await
        .expect("server end")
        .expect("server join")
        .expect("server result");
}

#[tokio::test]
async fn settings_reach_every_client_of_the_user_and_no_child_process() {
    let dir = TempDir::new().expect("tempdir");
    let paths = test_paths(&dir);
    paths.ensure_dirs().expect("ensure dirs");
    let store = EventStore::open(&paths.db_file).expect("open event store");
    let secrets = Arc::new(zeal_llm::InMemorySecretStore::new());
    let engine = CoreEngine::new(store, ZealConfig::default())
        .with_extensions(paths.config_dir.clone(), secrets);
    let server = DaemonServer::bind(paths.clone(), Arc::new(engine)).expect("bind server");
    let registry = server.child_registry();
    let shutdown = CancellationToken::new();
    let server_task = tokio::spawn(server.serve(shutdown.clone()));

    let mut tui = DaemonClient::connect(&paths, ClientKind::Tui)
        .await
        .expect("connect tui");
    let mut gui = DaemonClient::connect(&paths, ClientKind::Gui)
        .await
        .expect("connect gui");
    registry.register_child(std::process::id());
    let mut child = DaemonClient::connect(&paths, ClientKind::Test)
        .await
        .expect("connect child");

    tui.send_command(ClientCommand::CreateSession {
        account: None,
        workspace_root: dir.path().to_string_lossy().into_owned(),
        title: None,
        backend: None,
        model: None,
        autonomy_mode: None,
        acp_agent: None,
        reasoning_effort: None,
    })
    .await
    .expect("create session");
    let ServerEvent::SessionCreated { session_id, .. } = recv_with_timeout(&mut tui).await.event
    else {
        panic!("expected SessionCreated");
    };
    child
        .send_command(ClientCommand::SubscribeSession {
            session_id: session_id.clone(),
            last_seen_seq: 0,
        })
        .await
        .expect("subscribe");
    while !matches!(
        recv_with_timeout(&mut child).await.event,
        ServerEvent::ReplayComplete { .. }
    ) {}

    let raw_toml = "[appearance]\ntheme_mode = \"light\"\n";
    let update = || ClientCommand::UpdateSettings {
        raw_toml: SecretText::from(raw_toml),
        expected_sha256: None,
    };
    for command in [
        ClientCommand::GetSettings,
        ClientCommand::GetAuditLog {
            session_id: None,
            limit: 10,
        },
        update(),
    ] {
        child.send_command(command).await.expect("send");
        assert!(matches!(
            recv_with_timeout(&mut child).await.event,
            ServerEvent::CommandRejected { .. }
        ));
    }

    tui.send_command(update()).await.expect("update");
    for client in [&mut tui, &mut gui] {
        match recv_with_timeout(client).await.event {
            ServerEvent::SettingsReloaded { raw_toml: text, .. } => {
                assert_eq!(text.expose(), raw_toml);
            }
            other => panic!("expected SettingsReloaded, got {other:?}"),
        }
    }
    gui.send_command(ClientCommand::GetSettings)
        .await
        .expect("get settings");
    assert!(matches!(
        recv_with_timeout(&mut gui).await.event,
        ServerEvent::SettingsSnapshot { .. }
    ));

    // The daemon sends broadcast events in order, so what the child gets first from the
    // session shows that the change before it was held back.
    tui.send_command(ClientCommand::SendMessage {
        session_id,
        content: "after the change".to_string(),
    })
    .await
    .expect("send message");
    assert!(matches!(
        recv_with_timeout(&mut child).await.event,
        ServerEvent::UserMessage { .. }
    ));

    shutdown.cancel();
    server_task
        .await
        .expect("server join")
        .expect("server exit");
}

const HANG_GUARD: Duration = Duration::from_secs(30);
const STOPPING: &str = "Zeal is stopping.";

struct RunningDaemon {
    _dir: TempDir,
    paths: ZealPaths,
    engine: Arc<CoreEngine>,
    server: tokio::task::JoinHandle<Result<(), DaemonError>>,
    shutdown: CancellationToken,
}

fn start_daemon(config: ZealConfig) -> RunningDaemon {
    let dir = TempDir::new().expect("tempdir");
    let paths = test_paths(&dir);
    paths.ensure_dirs().expect("ensure dirs");
    let store = EventStore::open(&paths.db_file).expect("open event store");
    let engine = Arc::new(CoreEngine::new(store, config));
    let server = DaemonServer::bind(paths.clone(), Arc::clone(&engine)).expect("bind server");
    let shutdown = CancellationToken::new();
    let server = tokio::spawn(server.serve(shutdown.clone()));
    RunningDaemon {
        _dir: dir,
        paths,
        engine,
        server,
        shutdown,
    }
}

async fn ended(server: tokio::task::JoinHandle<Result<(), DaemonError>>) {
    timeout(HANG_GUARD, server)
        .await
        .expect("server end")
        .expect("server join")
        .expect("server result");
}

async fn connect(paths: &ZealPaths) -> DaemonClient {
    timeout(HANG_GUARD, DaemonClient::connect(paths, ClientKind::Test))
        .await
        .expect("connect in time")
        .expect("connect")
}

/// Reads events until `wanted` matches one.
async fn wait_for(client: &mut DaemonClient, wanted: impl Fn(&ServerEvent) -> bool) -> ServerEvent {
    timeout(HANG_GUARD, async {
        loop {
            let envelope = client.recv_event().await.expect("event").expect("open");
            if wanted(&envelope.event) {
                return envelope.event;
            }
        }
    })
    .await
    .expect("event in time")
}

async fn create_and_subscribe(client: &mut DaemonClient, workspace: &std::path::Path) -> String {
    create_session(client, workspace, None).await
}

async fn create_session(
    client: &mut DaemonClient,
    workspace: &std::path::Path,
    acp_agent: Option<&str>,
) -> String {
    client
        .send_command(ClientCommand::CreateSession {
            account: None,
            workspace_root: workspace.to_string_lossy().into_owned(),
            title: None,
            backend: acp_agent.map(|_| BackendKind::Acp),
            model: None,
            autonomy_mode: None,
            acp_agent: acp_agent.map(String::from),
            reasoning_effort: None,
        })
        .await
        .expect("create");
    let ServerEvent::SessionCreated { session_id, .. } =
        wait_for(client, |e| matches!(e, ServerEvent::SessionCreated { .. })).await
    else {
        unreachable!()
    };
    client
        .send_command(ClientCommand::SubscribeSession {
            session_id: session_id.clone(),
            last_seen_seq: 0,
        })
        .await
        .expect("subscribe");
    wait_for(client, |e| matches!(e, ServerEvent::ReplayComplete { .. })).await;
    session_id
}

/// Not a test of its own: an agent process that never answers. It tells the test that it
/// runs, and its connection closes when it is gone. When `waiting-grandchild=<addr>` is
/// supplied, it spawns a grandchild process that holds a second connection.
#[test]
fn waiting_child() {
    let Some(address) =
        std::env::args().find_map(|a| a.strip_prefix("waiting-child=").map(String::from))
    else {
        return;
    };
    let _grandchild = std::env::args()
        .find_map(|a| a.strip_prefix("waiting-grandchild=").map(String::from))
        .map(|grandchild_addr| {
            let exe = std::env::current_exe().expect("test executable");
            std::process::Command::new(exe)
                .args([
                    "--exact",
                    "waiting_child",
                    "--nocapture",
                    &format!("waiting-child={grandchild_addr}"),
                ])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .expect("spawn grandchild")
        });
    let mut stream = std::net::TcpStream::connect(address).expect("connect to the test");
    stream
        .set_read_timeout(Some(Duration::from_secs(300)))
        .expect("read timeout");
    let mut byte = [0u8; 1];
    let _ = std::io::Read::read(&mut stream, &mut byte);
}

/// A daemon with a turn that never ends, because its agent does not answer.
async fn start_busy_daemon() -> (RunningDaemon, DaemonClient, tokio::net::TcpStream) {
    let (daemon, client, _session_id, child, _grandchild) =
        start_busy_daemon_with_tree(false).await;
    (daemon, client, child)
}

async fn start_busy_daemon_with_tree(
    with_grandchild: bool,
) -> (
    RunningDaemon,
    DaemonClient,
    String,
    tokio::net::TcpStream,
    Option<tokio::net::TcpStream>,
) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listen");
    let address = listener.local_addr().expect("address");
    let gc_listener = if with_grandchild {
        Some(
            tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("listen grandchild"),
        )
    } else {
        None
    };
    let exe = std::env::current_exe().expect("test executable");
    let mut args = vec![
        "--exact".to_string(),
        "waiting_child".to_string(),
        "--nocapture".to_string(),
        format!("waiting-child={address}"),
    ];
    if let Some(ref l) = gc_listener {
        let gc_addr = l.local_addr().expect("grandchild address");
        args.push(format!("waiting-grandchild={gc_addr}"));
    }
    let mut config = ZealConfig::default();
    config.acp.agents.insert(
        "waiter".to_string(),
        zeal_core::config::AcpAgentEntry {
            command: exe.to_string_lossy().into_owned(),
            args,
            env: Default::default(),
        },
    );
    let daemon = start_daemon(config);
    let mut client = connect(&daemon.paths).await;
    let session_id = create_session(&mut client, &daemon.paths.state_dir, Some("waiter")).await;
    client
        .send_command(ClientCommand::SendMessage {
            session_id: session_id.clone(),
            content: "wait".to_string(),
        })
        .await
        .expect("send");
    let (child, _) = timeout(HANG_GUARD, listener.accept())
        .await
        .expect("child in time")
        .expect("child connects");
    let grandchild = match gc_listener {
        Some(l) => {
            let (gc, _) = timeout(HANG_GUARD, l.accept())
                .await
                .expect("grandchild in time")
                .expect("grandchild connects");
            Some(gc)
        }
        None => None,
    };
    (daemon, client, session_id, child, grandchild)
}

async fn start_terminal_grandchild(
    client: &mut DaemonClient,
    session_id: &str,
) -> tokio::net::TcpStream {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listen terminal grandchild");
    let addr = listener.local_addr().expect("addr");
    client
        .send_command(ClientCommand::StartTerminal {
            session_id: session_id.to_string(),
            cols: 80,
            rows: 24,
        })
        .await
        .expect("start terminal");
    wait_for(client, |e| matches!(e, ServerEvent::TerminalStarted { .. })).await;
    let exe = std::env::current_exe().expect("test executable");
    let cmd = format!(
        "\"{}\" --exact waiting_child --nocapture waiting-child={addr}\r\n",
        exe.display()
    );
    client
        .send_command(ClientCommand::RunTerminalInput {
            session_id: session_id.to_string(),
            data: cmd.into(),
        })
        .await
        .expect("run terminal input");
    let (conn, _) = timeout(HANG_GUARD, listener.accept())
        .await
        .expect("terminal grandchild in time")
        .expect("terminal grandchild connects");
    conn
}

async fn gone(mut child: tokio::net::TcpStream) {
    let mut byte = [0u8; 1];
    let read = timeout(
        HANG_GUARD,
        tokio::io::AsyncReadExt::read(&mut child, &mut byte),
    )
    .await
    .expect("the child process is still running");
    assert!(matches!(read, Ok(0) | Err(_)), "{read:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_ends_the_daemon_and_tells_clients() {
    let daemon = start_daemon(ZealConfig::default());
    let mut other = connect(&daemon.paths).await;
    // The daemon has taken the connection over once it has answered.
    other
        .send_command(ClientCommand::ListSessions)
        .await
        .expect("list");
    wait_for(&mut other, |e| matches!(e, ServerEvent::SessionList { .. })).await;

    let outcome = DaemonClient::stop_daemon(&daemon.paths, false, HANG_GUARD)
        .await
        .expect("stop");
    assert_eq!(outcome, StopOutcome::Stopped);
    wait_for(&mut other, |e| {
        matches!(e, ServerEvent::DaemonStopping { .. })
    })
    .await;
    ended(daemon.server).await;

    // Windows may still be completing cancelled pipe I/O after the server task exits.
    let engine = new_test_engine(&daemon.paths);
    let next = timeout(Duration::from_secs(2), async {
        loop {
            match DaemonServer::bind(daemon.paths.clone(), Arc::clone(&engine)) {
                Err(DaemonError::PipeAlreadyBound(_)) if cfg!(windows) => {
                    tokio::task::yield_now().await;
                }
                result => break result.expect("bind the same endpoint"),
            }
        }
    })
    .await
    .expect("release the endpoint with the old client still open");
    drop(next);
    assert_eq!(
        DaemonClient::stop_daemon(&daemon.paths, false, HANG_GUARD)
            .await
            .expect("nothing to stop"),
        StopOutcome::NotRunning
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_busy_daemon_refuses_without_force() {
    let (daemon, mut client, child) = start_busy_daemon().await;

    let outcome = DaemonClient::stop_daemon(&daemon.paths, false, HANG_GUARD)
        .await
        .expect("refusal");
    let StopOutcome::Busy(text) = outcome else {
        panic!("expected Busy, got {outcome:?}");
    };
    assert!(
        text.contains("1 running turn, 0 running tasks and 0 open terminals"),
        "{text}"
    );
    // Still working.
    client
        .send_command(ClientCommand::ListSessions)
        .await
        .expect("list");
    wait_for(&mut client, |e| {
        matches!(e, ServerEvent::SessionList { .. })
    })
    .await;

    let outcome = DaemonClient::stop_daemon(&daemon.paths, true, HANG_GUARD)
        .await
        .expect("forced stop");
    assert_eq!(outcome, StopOutcome::Stopped);
    gone(child).await;
    ended(daemon.server).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_that_does_not_read_cannot_keep_the_daemon_alive() {
    let daemon = start_daemon(ZealConfig::default());
    let mut stuck = connect(&daemon.paths).await;
    let session_id = create_and_subscribe(&mut stuck, &daemon.paths.state_dir).await;
    // Far more output than the pipe and the client's queue hold, and nobody reads it.
    for _ in 0..40 {
        stuck
            .send_command(ClientCommand::SendMessage {
                session_id: session_id.clone(),
                content: "x".repeat(64 * 1024),
            })
            .await
            .expect("send");
    }

    let outcome = DaemonClient::stop_daemon(&daemon.paths, true, HANG_GUARD)
        .await
        .expect("stop");
    assert_eq!(outcome, StopOutcome::Stopped);
    ended(daemon.server).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_needs_the_control_token() {
    let daemon = start_daemon(ZealConfig::default());

    // Without the token there is no connection, and so no command.
    let mut stream = ipc::connect_raw(&daemon.paths.ipc_endpoint)
        .await
        .expect("raw connect");
    write_frame(
        &mut stream,
        &Hello {
            protocol_version: PROTOCOL_VERSION,
            client_kind: ClientKind::Test,
            control_token: "0".repeat(64),
        },
    )
    .await
    .expect("hello");
    let response: Option<HelloResponse> = timeout(HANG_GUARD, read_frame(&mut stream))
        .await
        .expect("in time")
        .expect("read");
    assert!(matches!(response, Some(HelloResponse::Rejected { .. })));

    // A child of a process that the daemon started has the token and is still refused.
    daemon.shutdown.cancel();
    ended(daemon.server).await;

    let dir = TempDir::new().expect("tempdir");
    let paths = test_paths(&dir);
    let engine = new_test_engine(&paths);
    let server = DaemonServer::bind(paths.clone(), engine).expect("bind");
    server.child_registry().register_child(std::process::id());
    let shutdown = CancellationToken::new();
    let server = tokio::spawn(server.serve(shutdown.clone()));
    for force in [false, true] {
        let error = DaemonClient::stop_daemon(&paths, force, HANG_GUARD)
            .await
            .expect_err("refused");
        assert!(matches!(error, DaemonError::Rejected(_)), "{error}");
    }
    connect(&paths).await;
    shutdown.cancel();
    ended(server).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn commands_after_shutdown_are_refused() {
    let daemon = start_daemon(ZealConfig::default());
    let mut other = connect(&daemon.paths).await;
    other
        .send_command(ClientCommand::ListSessions)
        .await
        .expect("list");
    wait_for(&mut other, |e| matches!(e, ServerEvent::SessionList { .. })).await;
    let asking = connect(&daemon.paths).await;
    asking
        .send_command(ClientCommand::ShutdownDaemon { force: false })
        .await
        .expect("shutdown");

    wait_for(&mut other, |e| {
        matches!(e, ServerEvent::DaemonStopping { .. })
    })
    .await;
    other
        .send_command(ClientCommand::ListSessions)
        .await
        .expect("list");
    let refused = wait_for(&mut other, |e| {
        matches!(
            e,
            ServerEvent::CommandRejected { .. } | ServerEvent::SessionList { .. }
        )
    })
    .await;
    assert_eq!(
        refused,
        ServerEvent::CommandRejected {
            reason: STOPPING.to_string()
        }
    );
    ended(daemon.server).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ctrl_c_path_shuts_the_engine_down() {
    let daemon = start_daemon(ZealConfig::default());
    let mut client = connect(&daemon.paths).await;
    let session_id = create_and_subscribe(&mut client, &daemon.paths.state_dir).await;
    client
        .send_command(ClientCommand::StartTerminal {
            session_id,
            cols: 80,
            rows: 24,
        })
        .await
        .expect("start terminal");
    wait_for(&mut client, |e| {
        matches!(e, ServerEvent::TerminalStarted { .. })
    })
    .await;
    assert_eq!(daemon.engine.activity().await.terminals, 1);

    // What `run_daemon` does on Ctrl+C.
    daemon.shutdown.cancel();
    wait_for(&mut client, |e| {
        matches!(e, ServerEvent::DaemonStopping { .. })
    })
    .await;
    ended(daemon.server).await;
    assert_eq!(daemon.engine.activity().await.terminals, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_turn_and_daemon_shutdown_kill_agent_and_terminal_grandchildren() {
    // 1. CancelTurn kills both the external agent and its grandchild.
    let (daemon, client, session_id, child, grandchild) = start_busy_daemon_with_tree(true).await;
    let grandchild = grandchild.expect("grandchild");
    client
        .send_command(ClientCommand::CancelTurn {
            session_id: session_id.clone(),
        })
        .await
        .expect("cancel turn");
    gone(child).await;
    gone(grandchild).await;
    let _ = DaemonClient::stop_daemon(&daemon.paths, true, HANG_GUARD)
        .await
        .expect("stop");
    ended(daemon.server).await;

    // 2. ShutdownDaemon { force: true } kills external agent + grandchild and terminal grandchild.
    let (daemon, mut client, session_id, agent_child, agent_gc) =
        start_busy_daemon_with_tree(true).await;
    let agent_gc = agent_gc.expect("agent grandchild");
    let term_gc = start_terminal_grandchild(&mut client, &session_id).await;
    let outcome = DaemonClient::stop_daemon(&daemon.paths, true, HANG_GUARD)
        .await
        .expect("forced stop");
    assert_eq!(outcome, StopOutcome::Stopped);
    gone(agent_child).await;
    gone(agent_gc).await;
    gone(term_gc).await;
    ended(daemon.server).await;

    // 3. shutdown.cancel() (Ctrl+C path) kills external agent + grandchild and terminal grandchild.
    let (daemon, mut client, session_id, agent_child, agent_gc) =
        start_busy_daemon_with_tree(true).await;
    let agent_gc = agent_gc.expect("agent grandchild");
    let term_gc = start_terminal_grandchild(&mut client, &session_id).await;
    daemon.shutdown.cancel();
    gone(agent_child).await;
    gone(agent_gc).await;
    gone(term_gc).await;
    ended(daemon.server).await;
}

#[tokio::test]
async fn in_process_shutdown_is_rejected() {
    let dir = TempDir::new().expect("tempdir");
    let engine = new_test_engine(&test_paths(&dir));
    let outcome = engine
        .handle_command(ClientCommand::ShutdownDaemon { force: true }, true)
        .await
        .expect("handled");
    assert!(
        matches!(&outcome, zeal_core::CommandOutcome::Rejected { reason }
            if reason == "There is no daemon to stop."),
        "{outcome:?}"
    );
}

#[tokio::test]
async fn a_newer_daemon_gives_a_clear_message() {
    const UPDATED: &str = "Zeal was updated. Close this window and open it again.";

    // A window of another version meets this daemon.
    let daemon = start_daemon(ZealConfig::default());
    let token = std::fs::read_to_string(&daemon.paths.control_token_file).expect("token");
    for protocol_version in [PROTOCOL_VERSION - 1, PROTOCOL_VERSION + 1] {
        let mut stream = ipc::connect_raw(&daemon.paths.ipc_endpoint)
            .await
            .expect("raw connect");
        write_frame(
            &mut stream,
            &Hello {
                protocol_version,
                client_kind: ClientKind::Test,
                control_token: token.clone(),
            },
        )
        .await
        .expect("hello");
        let response: Option<HelloResponse> = timeout(HANG_GUARD, read_frame(&mut stream))
            .await
            .expect("in time")
            .expect("read");
        let Some(HelloResponse::Rejected { reason }) = response else {
            panic!("expected a rejection, got {response:?}");
        };
        assert!(reason.contains(UPDATED), "{reason}");
    }
    daemon.shutdown.cancel();
    ended(daemon.server).await;

    // This window meets a daemon of another version, which words it its own way.
    let dir = TempDir::new().expect("tempdir");
    let paths = test_paths(&dir);
    paths.ensure_dirs().expect("ensure dirs");
    std::fs::write(&paths.control_token_file, "token").expect("token");
    let mut listener = ipc::IpcListener::bind(&paths.ipc_endpoint).expect("bind");
    let theirs = PROTOCOL_VERSION + 1;
    let fake = tokio::spawn(async move {
        let mut stream = listener.accept().await.expect("accept");
        let _: Option<Hello> = read_frame(&mut stream).await.expect("hello");
        write_frame(
            &mut stream,
            &HelloResponse::Rejected {
                reason: format!(
                    "unsupported protocol version {PROTOCOL_VERSION} (expected {theirs})"
                ),
            },
        )
        .await
        .expect("reject");
    });
    let error = timeout(HANG_GUARD, DaemonClient::connect(&paths, ClientKind::Gui))
        .await
        .expect("in time")
        .err()
        .expect("rejected");
    assert_eq!(error.to_string(), UPDATED);
    fake.await.expect("fake daemon");
}

/// An engine with a browser. Nothing here opens a page, so no program is started.
fn browser_engine(paths: &ZealPaths) -> Arc<CoreEngine> {
    paths.ensure_dirs().expect("ensure dirs");
    let store = EventStore::open(&paths.db_file).expect("open event store");
    Arc::new(
        CoreEngine::new(store, ZealConfig::default()).with_browser(paths.state_dir.join("unused")),
    )
}

#[tokio::test]
async fn browser_events_need_the_control_token_and_a_subscription() {
    let dir = TempDir::new().expect("tempdir");
    let paths = test_paths(&dir);
    let engine = browser_engine(&paths);
    let server = DaemonServer::bind(paths.clone(), Arc::clone(&engine)).expect("bind server");
    let registry = server.child_registry();
    let shutdown = CancellationToken::new();
    let server_task = tokio::spawn(server.serve(shutdown.clone()));

    // Two privileged clients connect before this process counts as a descendant.
    let mut subscribed = DaemonClient::connect(&paths, ClientKind::Gui)
        .await
        .expect("connect");
    let mut other = DaemonClient::connect(&paths, ClientKind::Gui)
        .await
        .expect("connect");
    registry.register_child(std::process::id());
    let mut child = DaemonClient::connect(&paths, ClientKind::Test)
        .await
        .expect("connect");

    subscribed
        .send_command(ClientCommand::CreateSession {
            account: None,
            workspace_root: dir.path().to_string_lossy().into_owned(),
            title: None,
            backend: None,
            model: None,
            autonomy_mode: None,
            acp_agent: None,
            reasoning_effort: None,
        })
        .await
        .expect("create session");
    let session_id = match recv_with_timeout(&mut subscribed).await.event {
        ServerEvent::SessionCreated { session_id, .. } => session_id,
        other => panic!("expected SessionCreated, got {other:?}"),
    };
    for client in [&mut subscribed, &mut child] {
        client
            .send_command(ClientCommand::SubscribeSession {
                session_id: session_id.clone(),
                last_seen_seq: 0,
            })
            .await
            .expect("subscribe");
        while !matches!(
            recv_with_timeout(client).await.event,
            ServerEvent::ReplayComplete { .. }
        ) {}
    }

    for take in [true, false] {
        subscribed
            .send_command(ClientCommand::BrowserTakeover {
                session_id: session_id.clone(),
                take,
            })
            .await
            .expect("take over");
        let envelope = recv_with_timeout(&mut subscribed).await;
        assert_eq!(envelope.seq, 0);
        assert!(
            matches!(
                envelope.event,
                ServerEvent::BrowserStatus { taken_over, .. } if taken_over == take
            ),
            "{envelope:?}"
        );
    }

    for client in [&mut other, &mut child] {
        client
            .send_command(ClientCommand::ListSessions)
            .await
            .expect("list");
        let next = recv_with_timeout(client).await.event;
        assert!(matches!(next, ServerEvent::SessionList { .. }), "{next:?}");
    }

    shutdown.cancel();
    server_task
        .await
        .expect("server join")
        .expect("server exit");
}

#[tokio::test]
async fn browser_commands_are_refused_for_child_processes() {
    let dir = TempDir::new().expect("tempdir");
    let paths = test_paths(&dir);
    let engine = browser_engine(&paths);
    let server = DaemonServer::bind(paths.clone(), Arc::clone(&engine)).expect("bind server");
    server.child_registry().register_child(std::process::id());
    let shutdown = CancellationToken::new();
    let server_task = tokio::spawn(server.serve(shutdown.clone()));
    let mut client = DaemonClient::connect(&paths, ClientKind::Test)
        .await
        .expect("connect");

    let session_id = || "any".to_string();
    for command in [
        ClientCommand::BrowserNavigate {
            session_id: session_id(),
            url: SecretText::from("http://localhost/"),
        },
        ClientCommand::OpenBrowserTab {
            session_id: session_id(),
        },
        ClientCommand::SearchBrowser {
            session_id: session_id(),
            query: SecretText::from("words"),
        },
        ClientCommand::BrowserUserInput {
            session_id: session_id(),
            input: zeal_protocol::BrowserInput::Reload,
        },
        ClientCommand::BrowserTakeover {
            session_id: session_id(),
            take: true,
        },
        ClientCommand::WatchBrowser {
            session_id: session_id(),
            watch: true,
        },
        ClientCommand::ResizeBrowser {
            session_id: session_id(),
            width: 800,
            height: 600,
            scale_percent: 150,
        },
        ClientCommand::CloseBrowser {
            session_id: session_id(),
        },
        ClientCommand::ClearBrowserProfile {
            workspace_root: dir.path().to_string_lossy().into_owned(),
        },
        ClientCommand::GetBrowserInfo {
            workspace_root: None,
        },
        ClientCommand::GetBrowserHistory {
            workspace_root: dir.path().to_string_lossy().into_owned(),
            query: zeal_protocol::SecretText::from(""),
        },
        ClientCommand::DeleteBrowserHistoryEntry {
            workspace_root: dir.path().to_string_lossy().into_owned(),
            entry_id: 1,
        },
        ClientCommand::ClearBrowserHistory {
            workspace_root: dir.path().to_string_lossy().into_owned(),
        },
    ] {
        client.send_command(command.clone()).await.expect("send");
        let reply = recv_with_timeout(&mut client).await.event;
        assert!(
            matches!(&reply, ServerEvent::CommandRejected { reason } if reason.contains("privileged")),
            "{command:?}: {reply:?}"
        );
    }

    shutdown.cancel();
    server_task
        .await
        .expect("server join")
        .expect("server exit");
}

#[tokio::test]
async fn a_client_that_asks_for_the_settings_learns_of_a_stored_update() {
    let dir = TempDir::new().expect("tempdir");
    let paths = test_paths(&dir);
    paths.ensure_dirs().expect("ensure dirs");
    let checked_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("time")
        .as_secs();
    // The daemon and the engine share the version of the workspace.
    std::fs::write(
        paths.state_dir.join("update.json"),
        format!(
            r#"{{"checked_at":{checked_at},"current_version":"{}","latest_version":"9.9.9","message":"newer"}}"#,
            env!("CARGO_PKG_VERSION")
        ),
    )
    .expect("write");
    let store = EventStore::open(&paths.db_file).expect("open event store");
    let engine = CoreEngine::with_backends(
        store,
        ZealConfig::default(),
        paths.state_dir.clone(),
        zeal_core::BackendRegistry::echo_only(),
        BackendKind::Echo,
    )
    .with_extensions(
        paths.config_dir.clone(),
        Arc::new(zeal_llm::InMemorySecretStore::new()),
    )
    .with_updates(Arc::new(NoCheck));
    let server = DaemonServer::bind(paths.clone(), Arc::new(engine)).expect("bind server");
    let shutdown = CancellationToken::new();
    let server = tokio::spawn(server.serve(shutdown.clone()));

    let mut client = connect(&paths).await;
    client
        .send_command(ClientCommand::GetSettings)
        .await
        .expect("get settings");
    assert!(matches!(
        recv_with_timeout(&mut client).await.event,
        ServerEvent::SettingsSnapshot { .. }
    ));
    match recv_with_timeout(&mut client).await.event {
        ServerEvent::UpdateStatus { latest_version, .. } => {
            assert_eq!(latest_version.as_deref(), Some("9.9.9"));
        }
        other => panic!("expected UpdateStatus, got {other:?}"),
    }

    shutdown.cancel();
    ended(server).await;
}

/// Fails the test if a request is made.
struct NoCheck;

impl zeal_core::UpdateCheck for NoCheck {
    fn check<'a>(
        &'a self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = zeal_core::UpdateOutcome> + Send + 'a>>
    {
        panic!("no check may follow from the settings");
    }
}

#[tokio::test]
async fn review_is_requester_only() {
    use zeal_protocol::{PullKey, ReviewSection, ReviewTarget};

    let dir = TempDir::new().expect("tempdir");
    let paths = test_paths(&dir);
    let engine = new_test_engine(&paths);
    let server = DaemonServer::bind(paths.clone(), Arc::clone(&engine)).expect("bind server");
    let registry = server.child_registry();
    let shutdown = CancellationToken::new();
    let server_task = tokio::spawn(server.serve(shutdown.clone()));

    let target = ReviewTarget {
        session_id: "sess-review".to_string(),
        account_id: "acct-1".to_string(),
        pull: PullKey {
            owner: "Acme".to_string(),
            repo: "Zeal".to_string(),
            number: 7,
        },
    };

    // 1. Two privileged clients: private review replies go only to the requester.
    let mut requester = DaemonClient::connect(&paths, ClientKind::Gui)
        .await
        .expect("connect requester");
    let mut observer = DaemonClient::connect(&paths, ClientKind::Gui)
        .await
        .expect("connect observer");

    requester
        .send_command(ClientCommand::CreateSession {
            account: None,
            workspace_root: dir.path().to_string_lossy().into_owned(),
            title: Some("Review isolation".to_string()),
            backend: None,
            model: None,
            autonomy_mode: None,
            acp_agent: None,
            reasoning_effort: None,
        })
        .await
        .expect("create session");
    let created = recv_with_timeout(&mut requester).await;
    let session_id = match created.event {
        ServerEvent::SessionCreated { session_id, .. } => session_id,
        other => panic!("expected SessionCreated, got {other:?}"),
    };

    let req_target = ReviewTarget {
        session_id: session_id.clone(),
        ..target.clone()
    };
    requester
        .send_command(ClientCommand::GetPullReviewDetails {
            request_id: 11,
            generation: 1,
            target: req_target,
            section: ReviewSection::Checks,
            page: 1,
            per_page: 50,
        })
        .await
        .expect("send review request");

    let direct = recv_with_timeout(&mut requester).await;
    assert!(
        matches!(
            direct.event,
            ServerEvent::PullReviewDetails { request_id: 11, .. }
        ),
        "expected PullReviewDetails direct reply, got {:?}",
        direct.event
    );

    // Emit a global sentinel broadcast observed by both privileged clients.
    requester
        .send_command(ClientCommand::SetPullDiscovery {
            session_id: session_id.clone(),
            enabled: true,
        })
        .await
        .expect("send sentinel");

    let observer_first = recv_with_timeout(&mut observer).await;
    assert!(
        matches!(
            observer_first.event,
            ServerEvent::SessionPullsUpdated {
                session_id: ref sid,
                discovery_enabled: true,
                ..
            } if sid == &session_id
        ),
        "observer received unexpected event before sentinel: {:?}",
        observer_first.event
    );

    // 2. Unprivileged child-process client is denied privileged review commands.
    registry.register_child(std::process::id());
    let mut unprivileged = DaemonClient::connect(&paths, ClientKind::Test)
        .await
        .expect("connect unprivileged");
    for command in [
        ClientCommand::GetGitHubAccounts,
        ClientCommand::GetPullReviewDetails {
            request_id: 12,
            generation: 1,
            target,
            section: ReviewSection::Discussion,
            page: 1,
            per_page: 50,
        },
    ] {
        unprivileged
            .send_command(command.clone())
            .await
            .expect("send unprivileged command");
        let reply = recv_with_timeout(&mut unprivileged).await.event;
        assert!(
            matches!(&reply, ServerEvent::CommandRejected { reason } if reason.contains("privileged")),
            "{command:?}: {reply:?}"
        );
    }

    shutdown.cancel();
    server_task
        .await
        .expect("server join")
        .expect("server exit");
}
