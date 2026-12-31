use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use zeal_core::{CommandOutcome, CoreEngine, EventStore, ZealConfig};
use zeal_protocol::{AutonomyMode, ClientCommand, ClientKind, EventEnvelope, ServerEvent};

#[test]
fn events_append_with_monotonic_seq_and_replay_since() {
    let tmp = TempDir::new().expect("create temp dir");
    let db_path = tmp.path().join("state").join("zeal.db");

    let session_id = {
        let store = EventStore::open(&db_path).expect("open event store");
        let session = store
            .create_session("/workspace/demo", Some("Demo Session"))
            .expect("create session");
        assert_eq!(session.title, "Demo Session");
        assert_eq!(session.autonomy_mode, AutonomyMode::Supervised);

        let e1 = store
            .append_event(
                &session.id,
                None,
                &ServerEvent::UserMessage {
                    content: "first".to_string(),
                },
            )
            .expect("append event 1");
        let e2 = store
            .append_event(
                &session.id,
                Some("agent-1"),
                &ServerEvent::TokenDelta {
                    text: "second".to_string(),
                },
            )
            .expect("append event 2");
        let e3 = store
            .append_event(&session.id, Some("agent-1"), &ServerEvent::TurnCompleted)
            .expect("append event 3");

        assert_eq!(e1.seq, 1);
        assert_eq!(e2.seq, 2);
        assert_eq!(e3.seq, 3);

        let replay = store
            .events_since(&session.id, 1)
            .expect("replay events since 1");
        assert_eq!(replay.len(), 2);
        assert_eq!(replay[0].seq, 2);
        assert_eq!(
            replay[0].event,
            ServerEvent::TokenDelta {
                text: "second".to_string()
            }
        );
        assert_eq!(replay[1].seq, 3);
        assert_eq!(replay[1].event, ServerEvent::TurnCompleted);

        let moved = store
            .move_session_workspace(&session.id, "/workspace/new")
            .unwrap();
        assert_eq!(moved.workspace_root, "/workspace/new");
        session.id
    };

    // Reopen the SQLite file and confirm durability of sessions and events.
    let reopened = EventStore::open(&db_path).expect("reopen event store");
    let sessions = reopened.list_sessions().expect("list sessions");
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].id, session_id);
    assert_eq!(sessions[0].workspace_root, "/workspace/new");
    assert_eq!(sessions[0].title, "Demo Session");

    let all_events = reopened
        .events_since(&session_id, 0)
        .expect("replay all events after reopen");
    let seqs: Vec<u64> = all_events.iter().map(|e| e.seq).collect();
    assert_eq!(seqs, vec![1, 2, 3]);
}

#[tokio::test]
async fn echo_turn_persists_and_broadcasts_events() {
    let tmp = TempDir::new().expect("create temp dir");
    let db_path = tmp.path().join("zeal.db");
    let store = EventStore::open(&db_path).expect("open event store");
    let engine = CoreEngine::new(store, ZealConfig::default());

    let mut rx = engine.subscribe_broadcast();

    let create_outcome = engine
        .handle_command(
            ClientCommand::CreateSession {
                account: None,
                workspace_root: "/workspace/echo".to_string(),
                title: Some("Echo Test".to_string()),
                backend: None,
                model: None,
                autonomy_mode: None,
                acp_agent: None,
                reasoning_effort: None,
            },
            true,
        )
        .await
        .expect("create session");

    let session_id = match create_outcome {
        CommandOutcome::Accepted {
            session_id: Some(id),
        } => id,
        other => panic!("expected Accepted with session_id, got {other:?}"),
    };

    let created_env = rx.recv().await.expect("receive SessionCreated");
    assert_eq!(created_env.session_id, session_id);
    assert_eq!(created_env.seq, 1);
    assert_eq!(
        created_env.event,
        ServerEvent::SessionCreated {
            session_id: session_id.clone(),
            title: "Echo Test".to_string(),
        }
    );

    let send_outcome = engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: session_id.clone(),
                content: "hello zeal".to_string(),
            },
            true,
        )
        .await
        .expect("send message");
    assert_eq!(
        send_outcome,
        CommandOutcome::Accepted {
            session_id: Some(session_id.clone()),
        }
    );

    // Collect broadcast events until TurnCompleted + AgentStateChanged("idle").
    let mut broadcast_events: Vec<EventEnvelope> = Vec::new();
    let mut saw_idle_after_turn = false;
    let mut saw_turn_completed = false;
    while !saw_idle_after_turn {
        let env = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("timed out waiting for broadcast event")
            .expect("broadcast recv");
        if let ServerEvent::SessionActivityChanged {
            session_id: ref id, ..
        } = env.event
        {
            assert_eq!(id, &session_id);
            assert!(env.session_id.is_empty());
            assert_eq!(env.seq, 0);
            continue;
        }
        if env.event == ServerEvent::TurnCompleted {
            saw_turn_completed = true;
        }
        if saw_turn_completed
            && env.event
                == (ServerEvent::AgentStateChanged {
                    state: "idle".to_string(),
                })
        {
            saw_idle_after_turn = true;
        }
        broadcast_events.push(env);
    }

    // Verify expected event sequence on broadcast.
    assert!(broadcast_events.len() >= 5);
    assert_eq!(
        broadcast_events[0].event,
        ServerEvent::UserMessage {
            content: "hello zeal".to_string()
        }
    );
    assert_eq!(
        broadcast_events[1].event,
        ServerEvent::AgentStateChanged {
            state: "streaming".to_string()
        }
    );

    let mut echo_text = String::new();
    let mut idx = 2;
    while idx < broadcast_events.len() {
        match &broadcast_events[idx].event {
            ServerEvent::TokenDelta { text } => {
                echo_text.push_str(text);
                idx += 1;
            }
            _ => break,
        }
    }
    assert_eq!(echo_text, "echo: hello zeal");
    assert!(matches!(
        broadcast_events[idx].event,
        ServerEvent::TurnSummary { .. }
    ));
    assert_eq!(broadcast_events[idx + 1].event, ServerEvent::TurnCompleted);
    assert_eq!(
        broadcast_events[idx + 2].event,
        ServerEvent::AgentStateChanged {
            state: "idle".to_string()
        }
    );
    assert_eq!(idx + 3, broadcast_events.len());

    // Verify identical events were persisted in SQLite.
    let persisted = engine
        .events_since(&session_id, 1)
        .await
        .expect("query persisted events");
    assert_eq!(persisted, broadcast_events);
}

#[tokio::test]
async fn subscribe_while_appending_has_no_gaps_or_duplicates() {
    let tmp = TempDir::new().expect("create temp dir");
    let db_path = tmp.path().join("zeal.db");
    let store = EventStore::open(&db_path).expect("open event store");
    let engine = Arc::new(CoreEngine::new(store, ZealConfig::default()));

    let session_id = match engine
        .handle_command(
            ClientCommand::CreateSession {
                account: None,
                workspace_root: "/workspace/race".to_string(),
                title: Some("Race Test".to_string()),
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
        other => panic!("expected Accepted, got {other:?}"),
    };

    // Subscribe to live broadcast BEFORE querying replay, while a background
    // task concurrently appends several echo turns.
    let mut rx = engine.subscribe_broadcast();

    let writer_engine = Arc::clone(&engine);
    let writer_session = session_id.clone();
    let writer = tokio::spawn(async move {
        for i in 0..8 {
            writer_engine
                .handle_command(
                    ClientCommand::SendMessage {
                        session_id: writer_session.clone(),
                        content: format!("msg {i}"),
                    },
                    true,
                )
                .await
                .expect("send message");
        }
    });

    // Yield once so writer starts interleaving with our replay query.
    tokio::task::yield_now().await;

    let replay_outcome = engine
        .handle_command(
            ClientCommand::SubscribeSession {
                session_id: session_id.clone(),
                last_seen_seq: 1,
            },
            true,
        )
        .await
        .expect("subscribe session");

    let replay_events = match replay_outcome {
        CommandOutcome::Replay {
            session_id: sid,
            events,
        } => {
            assert_eq!(sid, session_id);
            events
        }
        other => panic!("expected Replay, got {other:?}"),
    };

    let mut collected_seqs: Vec<u64> = Vec::new();
    let mut high_water_mark: u64 = 1;
    for env in replay_events {
        if env.seq > high_water_mark {
            high_water_mark = env.seq;
            collected_seqs.push(env.seq);
        }
    }

    writer.await.expect("writer task completed");

    // Determine final total event count in SQLite.
    let all_persisted = engine
        .events_since(&session_id, 1)
        .await
        .expect("final persisted events");
    let expected_last_seq = all_persisted
        .last()
        .expect("at least one event persisted")
        .seq;

    while high_water_mark < expected_last_seq {
        let env = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("timed out waiting for remaining live events")
            .expect("broadcast recv");
        if env.session_id == session_id && env.seq > high_water_mark {
            high_water_mark = env.seq;
            collected_seqs.push(env.seq);
        }
    }

    let expected: Vec<u64> = (2..=expected_last_seq).collect();
    assert_eq!(collected_seqs, expected);
    let unique: BTreeSet<u64> = collected_seqs.iter().copied().collect();
    assert_eq!(unique.len(), collected_seqs.len());
}

#[tokio::test]
async fn unprivileged_session_creation_caps_the_persisted_autonomy_mode() {
    use AutonomyMode::{AutoWorkspace, Plan, Supervised, Yolo};

    let tmp = TempDir::new().expect("tempdir");
    let store = EventStore::open(&tmp.path().join("zeal.db")).expect("event store");
    let mut config = ZealConfig::default();
    config.permissions.default_mode = Yolo;
    let engine = CoreEngine::new(store, config);

    for (privileged, requested, expected) in [
        (false, Some(Yolo), Supervised),
        (false, Some(AutoWorkspace), Supervised),
        (false, None, Supervised),
        (false, Some(Plan), Plan),
        (false, Some(Supervised), Supervised),
        (true, Some(Yolo), Yolo),
        (true, Some(AutoWorkspace), AutoWorkspace),
        (true, None, Yolo),
    ] {
        let outcome = engine
            .handle_command(
                ClientCommand::CreateSession {
                    account: None,
                    workspace_root: tmp.path().to_string_lossy().into_owned(),
                    title: None,
                    backend: None,
                    model: None,
                    autonomy_mode: requested,
                    acp_agent: None,
                    reasoning_effort: None,
                },
                privileged,
            )
            .await
            .expect("create session");
        let CommandOutcome::Accepted {
            session_id: Some(id),
        } = outcome
        else {
            panic!("expected session creation to succeed: {outcome:?}");
        };
        let session = engine
            .list_sessions()
            .await
            .expect("list sessions")
            .into_iter()
            .find(|session| session.id == id)
            .expect("persisted session");
        assert_eq!(
            session.autonomy_mode, expected,
            "privileged={privileged}, requested={requested:?}"
        );
    }
}

#[tokio::test]
async fn unprivileged_caller_rejected_on_privileged_command() {
    let tmp = TempDir::new().expect("create temp dir");
    let db_path = tmp.path().join("zeal.db");
    let store = EventStore::open(&db_path).expect("open event store");
    let engine = CoreEngine::new(store, ZealConfig::default());

    let session_id = match engine
        .handle_command(
            ClientCommand::CreateSession {
                account: None,
                workspace_root: "/workspace/sec".to_string(),
                title: Some("Security Test".to_string()),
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
        other => panic!("expected Accepted, got {other:?}"),
    };

    let mut rx = engine.subscribe_broadcast();

    // Unprivileged caller must be rejected without mutating SQLite.
    let rejected = engine
        .handle_command(
            ClientCommand::SetAutonomyMode {
                session_id: session_id.clone(),
                mode: AutonomyMode::Yolo,
            },
            false,
        )
        .await
        .expect("handle unprivileged SetAutonomyMode");

    assert!(
        matches!(rejected, CommandOutcome::Rejected { .. }),
        "expected Rejected, got {rejected:?}"
    );

    let sessions = engine.list_sessions().await.expect("list sessions");
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].autonomy_mode, AutonomyMode::Supervised);

    // Privileged caller updates SQLite and broadcasts ServerEvent::SessionUpdated.
    let accepted = engine
        .handle_command(
            ClientCommand::SetAutonomyMode {
                session_id: session_id.clone(),
                mode: AutonomyMode::AutoWorkspace,
            },
            true,
        )
        .await
        .expect("handle privileged SetAutonomyMode");
    assert_eq!(
        accepted,
        CommandOutcome::Accepted {
            session_id: Some(session_id.clone()),
        }
    );

    let sessions = engine.list_sessions().await.expect("list sessions");
    assert_eq!(sessions[0].autonomy_mode, AutonomyMode::AutoWorkspace);

    let env = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("timed out waiting for SessionUpdated")
        .expect("broadcast recv");
    assert_eq!(env.session_id, session_id);
    assert_eq!(
        env.event,
        ServerEvent::SessionUpdated {
            account: None,
            session_id,
            autonomy_mode: AutonomyMode::AutoWorkspace,
            active_backend: zeal_protocol::BackendKind::Echo,
            model: None,
            acp_agent: None,
            reasoning_effort: None,
        }
    );
}

#[tokio::test]
async fn first_user_message_auto_titles_updates_fts_and_respects_manual_names() {
    let tmp = TempDir::new().expect("tempdir");
    let db_path = tmp.path().join("zeal.db");
    let ws = tmp.path().to_string_lossy().into_owned();
    let store = EventStore::open(&db_path).expect("open event store");
    let engine = CoreEngine::new(store, ZealConfig::default());
    let mut rx = engine.subscribe_broadcast();

    // 1. Untitled session gets a local title from the first user message and updates FTS + broadcast.
    let sid_auto = match engine
        .handle_command(
            ClientCommand::CreateSession {
                account: None,
                workspace_root: ws.clone(),
                title: None,
                backend: None,
                model: None,
                autonomy_mode: None,
                acp_agent: None,
                reasoning_effort: None,
            },
            true,
        )
        .await
        .expect("create untitled session")
    {
        CommandOutcome::Accepted {
            session_id: Some(id),
        } => id,
        other => panic!("unexpected create outcome: {other:?}"),
    };

    engine
        .handle_command(
            ClientCommand::SendPrompt {
                session_id: sid_auto.clone(),
                content: "Fix named pipe reconnect race on Windows".to_string(),
            },
            true,
        )
        .await
        .expect("send first prompt");

    let mut saw_list_update = false;
    for _ in 0..12 {
        let env = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("broadcast timeout")
            .expect("broadcast recv");
        if let ServerEvent::SessionList { sessions } = env.event
            && sessions.iter().any(|s| {
                s.session_id == sid_auto && s.title == "Fix named pipe reconnect race on Windows"
            })
        {
            saw_list_update = true;
            break;
        }
    }
    assert!(
        saw_list_update,
        "auto-titling must broadcast an updated SessionList"
    );

    // Search immediately finds the session by its auto-derived title.
    let search_outcome = engine
        .handle_command(
            ClientCommand::SearchSessions {
                query: "reconnect".to_string(),
                limit: 10,
            },
            true,
        )
        .await
        .expect("search sessions");
    match search_outcome {
        CommandOutcome::Direct(ServerEvent::SessionSearchResults { matches, .. }) => {
            assert_eq!(matches.len(), 1);
            assert_eq!(matches[0].session_id, sid_auto);
            assert_eq!(matches[0].title, "Fix named pipe reconnect race on Windows");
        }
        other => panic!("unexpected search outcome: {other:?}"),
    }

    // Second message never overwrites the derived title.
    engine
        .handle_command(
            ClientCommand::SendPrompt {
                session_id: sid_auto.clone(),
                content: "Completely different follow-up topic".to_string(),
            },
            true,
        )
        .await
        .expect("send second prompt");
    let rec = engine
        .list_sessions()
        .await
        .expect("list")
        .into_iter()
        .find(|s| s.id == sid_auto)
        .expect("session");
    assert_eq!(rec.title, "Fix named pipe reconnect race on Windows");

    // 2. Manual rename before the first user message is never overwritten (even if named "Untitled session").
    let sid_manual = match engine
        .handle_command(
            ClientCommand::CreateSession {
                account: None,
                workspace_root: ws.clone(),
                title: None,
                backend: None,
                model: None,
                autonomy_mode: None,
                acp_agent: None,
                reasoning_effort: None,
            },
            true,
        )
        .await
        .expect("create second session")
    {
        CommandOutcome::Accepted {
            session_id: Some(id),
        } => id,
        other => panic!("unexpected create outcome: {other:?}"),
    };
    engine
        .handle_command(
            ClientCommand::RenameSession {
                session_id: sid_manual.clone(),
                title: "My custom name".to_string(),
            },
            true,
        )
        .await
        .expect("manual rename");
    engine
        .handle_command(
            ClientCommand::SendPrompt {
                session_id: sid_manual.clone(),
                content: "First message after manual rename".to_string(),
            },
            true,
        )
        .await
        .expect("send prompt on manually renamed session");
    let manual_rec = engine
        .list_sessions()
        .await
        .expect("list")
        .into_iter()
        .find(|s| s.id == sid_manual)
        .expect("manual session");
    assert_eq!(manual_rec.title, "My custom name");
    assert!(manual_rec.title_custom);

    // 3. Reopening the store preserves derived and custom titles across restarts.
    drop(engine);
    let reopened = EventStore::open(&db_path).expect("reopen store");
    assert_eq!(
        reopened.get_session(&sid_auto).expect("auto").title,
        "Fix named pipe reconnect race on Windows"
    );
    assert_eq!(
        reopened.get_session(&sid_manual).expect("manual").title,
        "My custom name"
    );
    assert!(
        reopened
            .get_session(&sid_manual)
            .expect("manual")
            .title_custom
    );
}

#[tokio::test]
async fn create_session_reuses_untouched_blank_and_protects_pinned_named_and_used_sessions() {
    let tmp = TempDir::new().expect("tempdir");
    let db_path = tmp.path().join("zeal.db");
    let ws = tmp.path().to_string_lossy().into_owned();
    let store = EventStore::open(&db_path).expect("open store");
    let engine = Arc::new(CoreEngine::new(store, ZealConfig::default()));

    let mut client = zeal_core::InProcessClient::connect(Arc::clone(&engine))
        .await
        .expect("connect in-process client");

    let new_blank = || ClientCommand::CreateSession {
        account: None,
        workspace_root: ws.clone(),
        title: None,
        backend: None,
        model: None,
        autonomy_mode: None,
        acp_agent: None,
        reasoning_effort: None,
    };

    // Repeated CreateSession in the same workspace reuses the single untouched blank session
    // and still replies with SessionCreated on the transport.
    client.send_command(new_blank()).await.expect("create 1");
    let first_id = match tokio::time::timeout(Duration::from_secs(5), client.recv_event())
        .await
        .expect("recv 1")
        .expect("event 1")
        .expect("some event 1")
        .event
    {
        ServerEvent::SessionCreated { session_id, .. } => session_id,
        other => panic!("expected SessionCreated, got {other:?}"),
    };

    client
        .send_command(ClientCommand::SubscribeSession {
            session_id: first_id.clone(),
            last_seen_seq: 1,
        })
        .await
        .expect("subscribe");
    let _replay = tokio::time::timeout(Duration::from_secs(5), client.recv_event())
        .await
        .expect("replay");

    client.send_command(new_blank()).await.expect("create 2");
    let reused_id = match tokio::time::timeout(Duration::from_secs(5), client.recv_event())
        .await
        .expect("recv 2")
        .expect("event 2")
        .expect("some event 2")
        .event
    {
        ServerEvent::SessionCreated { session_id, .. } => session_id,
        other => panic!("expected reused SessionCreated, got {other:?}"),
    };
    assert_eq!(reused_id, first_id);
    assert_eq!(engine.list_sessions().await.expect("list").len(), 1);

    // A chat another client has open is not shared, and scripts always get a new one.
    let create_as = async |caller: &zeal_core::engine::CallerGuard, privileged: bool| match engine
        .handle_command_from_caller(new_blank(), privileged, caller.id())
        .await
        .expect("create")
    {
        CommandOutcome::Accepted {
            session_id: Some(id),
        } => id,
        other => panic!("unexpected outcome: {other:?}"),
    };
    let ui = engine.register_client(ClientKind::Gui);
    let ui_id = create_as(&ui, true).await;
    assert_ne!(ui_id, first_id);
    assert_eq!(create_as(&ui, true).await, ui_id);
    assert_ne!(create_as(&ui, false).await, ui_id);
    let script = engine.register_client(ClientKind::Cli);
    let script_id = create_as(&script, true).await;
    assert_ne!(create_as(&script, true).await, script_id);
    drop(script);

    // Pull request consent given to a blank chat does not carry over to a new one.
    engine
        .handle_command(
            ClientCommand::SetPullDiscovery {
                session_id: ui_id.clone(),
                enabled: true,
            },
            true,
        )
        .await
        .expect("consent");
    assert_ne!(create_as(&ui, true).await, ui_id);

    // Pinning the blank session protects it; the next CreateSession opens a fresh blank one.
    let first_id = create_as(&ui, true).await;
    engine
        .handle_command(
            ClientCommand::PinSession {
                session_id: first_id.clone(),
                pinned: true,
            },
            true,
        )
        .await
        .expect("pin");
    let second_id = create_as(&ui, true).await;
    assert_ne!(second_id, first_id);

    // Sending a message protects the second session; the next CreateSession opens a third.
    engine
        .handle_command(
            ClientCommand::SendPrompt {
                session_id: second_id.clone(),
                content: "```rust\nfn verify_frame() {}\n```".to_string(),
            },
            true,
        )
        .await
        .expect("send code-only prompt");
    let third_id = create_as(&ui, true).await;
    assert_ne!(third_id, second_id);
}
