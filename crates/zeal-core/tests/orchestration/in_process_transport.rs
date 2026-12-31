use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use zeal_core::{CommandOutcome, CoreEngine, EventStore, InProcessClient, ZealConfig};
use zeal_protocol::{ClientCommand, EventEnvelope, ServerEvent};

async fn recv_next(client: &mut InProcessClient) -> EventEnvelope {
    loop {
        let env = tokio::time::timeout(Duration::from_secs(5), client.recv_event())
            .await
            .expect("timed out waiting for event")
            .expect("recv_event failed")
            .expect("transport closed unexpectedly");
        if !matches!(env.event, ServerEvent::SessionActivityChanged { .. }) {
            return env;
        }
        assert!(env.session_id.is_empty());
        assert_eq!(env.seq, 0);
    }
}

#[tokio::test]
async fn in_process_client_runs_echo_session() {
    let tmp = TempDir::new().expect("create temp dir");
    let db_path = tmp.path().join("zeal.db");
    let store = EventStore::open(&db_path).expect("open event store");
    let engine = Arc::new(CoreEngine::new(store, ZealConfig::default()));

    let mut client = InProcessClient::connect(Arc::clone(&engine))
        .await
        .expect("connect in-process client");

    client
        .send_command(ClientCommand::CreateSession {
            account: None,
            workspace_root: "/workspace/echo".to_string(),
            title: Some("Echo Session".to_string()),
            backend: None,
            model: None,
            autonomy_mode: None,
            acp_agent: None,
            reasoning_effort: None,
        })
        .await
        .expect("send CreateSession");

    let created = recv_next(&mut client).await;
    assert_eq!(created.seq, 1);
    let session_id = match created.event {
        ServerEvent::SessionCreated { session_id, title } => {
            assert_eq!(title, "Echo Session");
            assert_eq!(created.session_id, session_id);
            session_id
        }
        other => panic!("expected SessionCreated, got {other:?}"),
    };

    client
        .send_command(ClientCommand::SubscribeSession {
            session_id: session_id.clone(),
            last_seen_seq: 0,
        })
        .await
        .expect("send SubscribeSession");

    client
        .send_command(ClientCommand::SendMessage {
            session_id: session_id.clone(),
            content: "ping".to_string(),
        })
        .await
        .expect("send SendMessage");

    let mut events = Vec::new();
    loop {
        let env = recv_next(&mut client).await;
        if matches!(env.event, ServerEvent::ReplayComplete { .. }) {
            continue;
        }
        assert_eq!(env.session_id, session_id);
        let is_idle = matches!(
            &env.event,
            ServerEvent::AgentStateChanged { state } if state == "idle"
        );
        events.push(env);
        if is_idle {
            break;
        }
    }

    // Strict monotonic seq starting immediately after SessionCreated (seq 1), with no duplicates.
    for (expected_seq, env) in (2_u64..).zip(events.iter()) {
        assert_eq!(
            env.seq, expected_seq,
            "expected strict monotonic seq without duplicates"
        );
    }

    assert_eq!(
        events[0].event,
        ServerEvent::UserMessage {
            content: "ping".to_string()
        }
    );
    assert_eq!(
        events[1].event,
        ServerEvent::AgentStateChanged {
            state: "streaming".to_string()
        }
    );

    let mut reconstructed = String::new();
    let mut idx = 2;
    while let Some(env) = events.get(idx) {
        if let ServerEvent::TokenDelta { text } = &env.event {
            reconstructed.push_str(text);
            idx += 1;
        } else {
            break;
        }
    }
    assert_eq!(reconstructed, "echo: ping");
    assert!(matches!(events[idx].event, ServerEvent::TurnSummary { .. }));
    assert_eq!(events[idx + 1].event, ServerEvent::TurnCompleted);
    assert_eq!(
        events[idx + 2].event,
        ServerEvent::AgentStateChanged {
            state: "idle".to_string()
        }
    );
    assert_eq!(events.len(), idx + 3);
}

#[tokio::test]
async fn in_process_client_replays_missed_events_without_duplicates() {
    let tmp = TempDir::new().expect("create temp dir");
    let db_path = tmp.path().join("zeal.db");
    let store = EventStore::open(&db_path).expect("open event store");
    let engine = Arc::new(CoreEngine::new(store, ZealConfig::default()));

    // Create session and run first turn directly on CoreEngine before connecting client.
    let session_id = match engine
        .handle_command(
            ClientCommand::CreateSession {
                account: None,
                workspace_root: "/workspace/replay".to_string(),
                title: Some("Replay".to_string()),
                backend: None,
                model: None,
                autonomy_mode: None,
                acp_agent: None,
                reasoning_effort: None,
            },
            true,
        )
        .await
        .expect("create session")
    {
        CommandOutcome::Accepted {
            session_id: Some(id),
        } => id,
        other => panic!("expected Accepted with session_id, got {other:?}"),
    };

    engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: session_id.clone(),
                content: "first".to_string(),
            },
            true,
        )
        .await
        .expect("send first message");

    let mut client = InProcessClient::connect(Arc::clone(&engine))
        .await
        .expect("connect in-process client");

    client
        .send_command(ClientCommand::SubscribeSession {
            session_id: session_id.clone(),
            last_seen_seq: 1,
        })
        .await
        .expect("send SubscribeSession");

    client
        .send_command(ClientCommand::SendMessage {
            session_id: session_id.clone(),
            content: "second".to_string(),
        })
        .await
        .expect("send second SendMessage");

    let mut received = Vec::new();
    let mut idle_count = 0;
    while idle_count < 2 {
        let env = recv_next(&mut client).await;
        if matches!(env.event, ServerEvent::ReplayComplete { .. }) {
            continue;
        }
        assert_eq!(env.session_id, session_id);
        if matches!(&env.event, ServerEvent::AgentStateChanged { state } if state == "idle") {
            idle_count += 1;
        }
        received.push(env);
    }

    let persisted = engine
        .events_since(&session_id, 1)
        .await
        .expect("query persisted events");
    assert_eq!(received, persisted);

    let seqs: Vec<u64> = received.iter().map(|e| e.seq).collect();
    let expected_seqs: Vec<u64> = (2..=(persisted.len() as u64 + 1)).collect();
    assert_eq!(seqs, expected_seqs);
}

#[tokio::test]
async fn in_process_client_reports_rejected_command_on_unknown_session() {
    let tmp = TempDir::new().expect("create temp dir");
    let db_path = tmp.path().join("zeal.db");
    let store = EventStore::open(&db_path).expect("open event store");
    let engine = Arc::new(CoreEngine::new(store, ZealConfig::default()));

    let mut client = InProcessClient::connect(Arc::clone(&engine))
        .await
        .expect("connect in-process client");

    client
        .send_command(ClientCommand::SendMessage {
            session_id: "missing-session".to_string(),
            content: "hello".to_string(),
        })
        .await
        .expect("send SendMessage");

    let env = recv_next(&mut client).await;
    assert_eq!(env.seq, 0);
    assert!(env.session_id.is_empty());
    assert!(matches!(env.event, ServerEvent::CommandRejected { .. }));
}

#[tokio::test]
async fn resync_replays_from_the_start_without_duplicating_live_events() {
    let tmp = TempDir::new().expect("create temp dir");
    let store = EventStore::open(&tmp.path().join("zeal.db")).expect("open event store");
    let engine = Arc::new(CoreEngine::new(store, ZealConfig::default()));
    let mut client = InProcessClient::connect(Arc::clone(&engine))
        .await
        .expect("connect");

    client
        .send_command(ClientCommand::CreateSession {
            account: None,
            workspace_root: tmp.path().to_string_lossy().into_owned(),
            title: None,
            backend: None,
            model: None,
            autonomy_mode: None,
            acp_agent: None,
            reasoning_effort: None,
        })
        .await
        .expect("create");
    let session_id = recv_next(&mut client).await.session_id;

    for prompt in ["one", "two"] {
        client
            .send_command(ClientCommand::ResyncSession {
                session_id: session_id.clone(),
            })
            .await
            .expect("resync");
        let mut expected_seq = 1;
        let last_seq = loop {
            let env = recv_next(&mut client).await;
            if let ServerEvent::ReplayComplete { last_seq, .. } = env.event {
                break last_seq;
            }
            assert_eq!(env.seq, expected_seq, "replay must restart at seq 1");
            expected_seq += 1;
        };
        assert_eq!(last_seq + 1, expected_seq);

        client
            .send_command(ClientCommand::SendMessage {
                session_id: session_id.clone(),
                content: prompt.to_string(),
            })
            .await
            .expect("send");
        loop {
            let env = recv_next(&mut client).await;
            if matches!(env.event, ServerEvent::SessionList { .. }) {
                continue;
            }
            assert_eq!(env.seq, expected_seq, "live events continue after replay");
            expected_seq += 1;
            if matches!(&env.event, ServerEvent::AgentStateChanged { state } if state == "idle") {
                break;
            }
        }
    }
}
