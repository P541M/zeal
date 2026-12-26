#[path = "../../zeal-mcp/tests/support/fake_mcp.rs"]
mod fake_mcp;

use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zeal_core::{CoreEngine, EventStore, ZealConfig, ZealPaths};
use zeal_daemon::{DaemonClient, DaemonError, DaemonServer, ipc};
use zeal_protocol::{
    AutonomyMode, ClientCommand, ClientKind, EventEnvelope, Hello, HelloResponse, PROTOCOL_VERSION,
    SecretText, ServerEvent, WorkspaceRef, WorkspaceTrustState, read_frame, write_frame,
};

fn test_paths(dir: &TempDir) -> ZealPaths {
    let id = Uuid::new_v4();
    #[cfg(windows)]
    let endpoint = format!(r"\\.\pipe\zeal-test-{id}");
    #[cfg(not(windows))]
    let endpoint = dir
        .path()
        .join(format!("daemon-{id}.sock"))
        .to_string_lossy()
        .into_owned();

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

async fn collect_until_idle(client: &mut DaemonClient) -> Vec<EventEnvelope> {
    let mut events = Vec::new();
    loop {
        let env = recv_with_timeout(client).await;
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
        ClientCommand::SendSideChatMessage {
            session_id: session_id.clone(),
            content: "question".to_string(),
            fresh: false,
        },
        ClientCommand::PromoteSideChatToMain {
            session_id: session_id.clone(),
            question_seq: None,
        },
        ClientCommand::RestartMcpServer {
            session_id,
            server: "docs".to_string(),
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
    let unsub_resp = recv_with_timeout(&mut priv_unsub).await;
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
