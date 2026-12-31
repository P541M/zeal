use rusqlite::Connection;
use tempfile::TempDir;
use zeal_core::{CheckpointRecord, EventStore, NewCheckpoint};
use zeal_protocol::{AutonomyMode, BackendKind, CheckpointKind, ServerEvent};

fn user(content: &str) -> ServerEvent {
    ServerEvent::UserMessage {
        content: content.to_string(),
    }
}

fn token(text: &str) -> ServerEvent {
    ServerEvent::TokenDelta {
        text: text.to_string(),
    }
}

fn restored() -> ServerEvent {
    ServerEvent::CheckpointRestored {
        checkpoint_id: "target".to_string(),
        safety_checkpoint_id: "safety".to_string(),
        restored_files: 0,
        deleted_files: 0,
        skipped: Vec::new(),
    }
}

fn checkpoint(store: &EventStore, sid: &str, kind: CheckpointKind, turn: u64) -> CheckpointRecord {
    store
        .insert_checkpoint(&NewCheckpoint {
            session_id: sid,
            turn_seq: turn,
            kind,
            shadow_repo_path: "shadow",
            shadow_commit_oid: "commit",
            tree_oid: "tree",
            skipped_files: 0,
            skipped_paths: &[],
            protected_globs: &[],
            summary: "checkpoint",
        })
        .expect("insert checkpoint")
        .0
}

/// Returns the live user messages and assistant text, in order.
fn conversation(store: &EventStore, sid: &str) -> Vec<String> {
    store
        .events_since(sid, 0)
        .expect("events")
        .into_iter()
        .filter_map(|env| match env.event {
            ServerEvent::UserMessage { content } => Some(format!("u:{content}")),
            ServerEvent::TokenDelta { text } => Some(format!("a:{text}")),
            _ => None,
        })
        .collect()
}

fn open_store(dir: &TempDir) -> (EventStore, String) {
    let store = EventStore::open(&dir.path().join("zeal.db")).expect("open");
    let sid = store.create_session("/ws", None).expect("session").id;
    (store, sid)
}

#[test]
fn phase_1_database_is_migrated_in_place() {
    let dir = TempDir::new().expect("tempdir");
    let db = dir.path().join("zeal.db");
    Connection::open(&db)
        .expect("open raw")
        .execute_batch(
            r#"CREATE TABLE workspaces (id TEXT PRIMARY KEY, root_path TEXT NOT NULL UNIQUE,
                shadow_repo_path TEXT, trusted INTEGER NOT NULL DEFAULT 0,
                trusted_config_sha256 TEXT, trusted_at INTEGER, created_at INTEGER NOT NULL);
             CREATE TABLE sessions (id TEXT PRIMARY KEY, workspace_id TEXT NOT NULL,
                title TEXT NOT NULL, autonomy_mode TEXT NOT NULL, active_backend TEXT,
                model TEXT, external_session_id TEXT, pinned_context_json TEXT,
                created_at INTEGER NOT NULL);
             CREATE TABLE events (session_id TEXT NOT NULL, seq INTEGER NOT NULL, agent_id TEXT,
                event_type TEXT NOT NULL, payload_json TEXT NOT NULL,
                superseded_by_checkpoint_id TEXT, created_at INTEGER NOT NULL,
                PRIMARY KEY (session_id, seq));
             INSERT INTO workspaces (id, root_path, created_at) VALUES ('w', '/ws', 1);
             INSERT INTO sessions VALUES
                ('s', 'w', 'old', 'supervised', 'claude', NULL, 'ext', NULL, 1);
             INSERT INTO events VALUES ('s', 1, NULL, 'user_message',
                '{"type":"user_message","content":"hi"}', NULL, 1);"#,
        )
        .expect("seed phase 1 database");

    drop(EventStore::open(&db).expect("first open migrates"));
    let store = EventStore::open(&db).expect("second open is a no-op");
    let session = store.get_session("s").expect("session survives");
    assert_eq!(session.external_session_id.as_deref(), Some("ext"));
    assert!(!session.rewind_seed_pending);
    assert_eq!(conversation(&store, "s"), ["u:hi"]);
    checkpoint(&store, "s", CheckpointKind::Turn, 1);
    assert_eq!(store.list_checkpoints("s").expect("list").len(), 1);
}

#[test]
fn newer_schema_is_refused() {
    let dir = TempDir::new().expect("tempdir");
    let db = dir.path().join("zeal.db");
    Connection::open(&db)
        .expect("open raw")
        .pragma_update(None, "user_version", 99)
        .expect("set version");
    let err = EventStore::open(&db).err().expect("must refuse");
    assert!(err.to_string().contains("newer"), "{err}");
}

#[test]
fn turn_rewind_supersedes_queued_message_but_keeps_earlier_turn() {
    let dir = TempDir::new().expect("tempdir");
    let (store, sid) = open_store(&dir);
    store.append_event(&sid, None, &user("first")).expect("u1");
    checkpoint(&store, &sid, CheckpointKind::Turn, 1);
    // The second message is queued while the first turn is still streaming.
    let second = store.append_event(&sid, None, &user("second")).expect("u2");
    store.append_event(&sid, None, &token("one")).expect("a1");
    let target = checkpoint(&store, &sid, CheckpointKind::Turn, second.seq);
    store.append_event(&sid, None, &token("two")).expect("a2");

    let safety = checkpoint(&store, &sid, CheckpointKind::Safety, 0);
    store
        .rewind_session(&target, &safety, &restored())
        .expect("rewind");

    assert_eq!(conversation(&store, &sid), ["u:first", "a:one"]);
    let all = store.events_including_superseded(&sid).expect("audit view");
    assert!(all.iter().any(|env| env.event == token("two")));
}

#[test]
fn pre_shell_rewind_keeps_the_turn_up_to_the_command() {
    let dir = TempDir::new().expect("tempdir");
    let (store, sid) = open_store(&dir);
    let msg = store.append_event(&sid, None, &user("go")).expect("u");
    store.append_event(&sid, None, &token("before")).expect("a");
    let target = checkpoint(&store, &sid, CheckpointKind::PreShell, msg.seq);
    store.append_event(&sid, None, &token("after")).expect("a");
    let updated = ServerEvent::SessionUpdated {
        account: None,
        session_id: sid.clone(),
        autonomy_mode: AutonomyMode::AutoWorkspace,
        active_backend: BackendKind::Codex,
        model: None,
        acp_agent: None,
        reasoning_effort: None,
    };
    store.append_event(&sid, None, &updated).expect("updated");
    let safety = checkpoint(&store, &sid, CheckpointKind::Safety, 0);
    store
        .rewind_session(&target, &safety, &restored())
        .expect("rewind");
    assert_eq!(conversation(&store, &sid), ["u:go", "a:before"]);
    // Clients learn the current mode from this event, and a rewind keeps the mode.
    let live = store.events_since(&sid, 0).expect("events");
    assert!(live.iter().any(|env| env.event == updated));
}

#[test]
fn restoring_the_safety_checkpoint_undoes_the_rewind() {
    let dir = TempDir::new().expect("tempdir");
    let (store, sid) = open_store(&dir);
    let msg = store.append_event(&sid, None, &user("go")).expect("u");
    let target = checkpoint(&store, &sid, CheckpointKind::Turn, msg.seq);
    store.append_event(&sid, None, &token("done")).expect("a");
    store
        .update_external_session_id(&sid, Some("ext-1"))
        .expect("external id");

    let safety = checkpoint(&store, &sid, CheckpointKind::Safety, 0);
    store
        .rewind_session(&target, &safety, &restored())
        .expect("rewind");
    let session = store.get_session(&sid).expect("session");
    assert_eq!(session.external_session_id, None);
    assert!(session.rewind_seed_pending);
    let live = store.list_checkpoints(&sid).expect("list");
    assert_eq!(
        live.iter().map(|c| c.kind).collect::<Vec<_>>(),
        [CheckpointKind::Safety]
    );

    store.append_event(&sid, None, &user("other")).expect("u");
    let second_safety = checkpoint(&store, &sid, CheckpointKind::Safety, 0);
    store
        .rewind_session(&safety, &second_safety, &restored())
        .expect("undo");
    assert_eq!(conversation(&store, &sid), ["u:go", "a:done"]);
    let session = store.get_session(&sid).expect("session");
    assert_eq!(session.external_session_id.as_deref(), Some("ext-1"));
    assert!(!session.rewind_seed_pending);
}

#[test]
fn side_chat_during_a_rewind_goes_with_its_question() {
    let dir = TempDir::new().expect("tempdir");
    let (store, sid) = open_store(&dir);
    let add = |event: ServerEvent| store.append_event(&sid, None, &event).expect("event").seq;
    let question = |content: &str| ServerEvent::SideChatQuestion {
        content: content.to_string(),
        fresh: false,
        thread_id: None,
        quote: None,
        target: None,
    };
    let answer = |question_seq: u64, content: &str| ServerEvent::SideChatAnswer {
        question_seq,
        content: content.to_string(),
        error: None,
    };
    let kept = add(question("kept"));
    let msg = add(user("go"));
    let target = checkpoint(&store, &sid, CheckpointKind::Turn, msg);
    let rewound = add(question("rewound"));
    let safety = checkpoint(&store, &sid, CheckpointKind::Safety, 0);
    // Side chat goes on while the files are restored.
    add(answer(rewound, "rewound answer"));
    add(answer(kept, "kept answer"));
    add(ServerEvent::SideChatPromoted { question_seq: kept });
    let late = add(question("asked about rewound text"));
    add(answer(late, "late answer"));
    store
        .rewind_session(&target, &safety, &restored())
        .expect("rewind");

    let side = || -> Vec<ServerEvent> {
        let events = store.events_since(&sid, 0).expect("events").into_iter();
        events
            .map(|env| env.event)
            .filter(|event| {
                matches!(
                    event,
                    ServerEvent::SideChatQuestion { .. }
                        | ServerEvent::SideChatAnswer { .. }
                        | ServerEvent::SideChatPromoted { .. }
                )
            })
            .collect()
    };
    assert_eq!(
        side(),
        [
            question("kept"),
            answer(kept, "kept answer"),
            ServerEvent::SideChatPromoted { question_seq: kept },
        ]
    );

    let second_safety = checkpoint(&store, &sid, CheckpointKind::Safety, 0);
    store
        .rewind_session(&safety, &second_safety, &restored())
        .expect("undo");
    let undone = side();
    assert!(undone.contains(&question("rewound")), "{undone:?}");
    assert!(
        undone.contains(&answer(rewound, "rewound answer")),
        "{undone:?}"
    );
}

#[test]
fn new_external_session_clears_the_pending_seed() {
    let dir = TempDir::new().expect("tempdir");
    let (store, sid) = open_store(&dir);
    let msg = store.append_event(&sid, None, &user("go")).expect("u");
    let target = checkpoint(&store, &sid, CheckpointKind::Turn, msg.seq);
    let safety = checkpoint(&store, &sid, CheckpointKind::Safety, 0);
    store
        .rewind_session(&target, &safety, &restored())
        .expect("rewind");
    store
        .update_external_session_id(&sid, Some("fresh"))
        .expect("external id");
    assert!(
        !store
            .get_session(&sid)
            .expect("session")
            .rewind_seed_pending
    );
}

#[test]
fn trust_is_looked_up_by_canonical_key() {
    let dir = TempDir::new().expect("tempdir");
    let store = EventStore::open(&dir.path().join("zeal.db")).expect("open");
    store.create_session("C:\\repo", None).expect("session");
    store
        .set_workspace_trust("K1", "C:\\repo", Some("hash"))
        .expect("trust an existing row");
    assert_eq!(
        store.trusted_bundle("K1").expect("get").as_deref(),
        Some("hash")
    );
    assert_eq!(store.trusted_bundle("K2").expect("get"), None);

    // Revoking through another spelling of the path clears every row of the key.
    store
        .set_workspace_trust("K1", "c:\\REPO", None)
        .expect("revoke");
    assert_eq!(store.trusted_bundle("K1").expect("get"), None);
}

#[test]
fn repeated_rewind_and_undo_chain_is_exact() {
    let dir = TempDir::new().expect("tempdir");
    let (store, sid) = open_store(&dir);

    let m1 = store
        .append_event(&sid, None, &user("original"))
        .expect("u1");
    let cp1 = checkpoint(&store, &sid, CheckpointKind::Turn, m1.seq);
    store
        .append_event(&sid, None, &token("orig-reply"))
        .expect("a1");

    // 1. Rewind to cp1.
    let s1 = checkpoint(&store, &sid, CheckpointKind::Safety, 0);
    store
        .rewind_session(&cp1, &s1, &restored())
        .expect("rewind 1");
    assert_eq!(conversation(&store, &sid), Vec::<String>::new());
    assert_eq!(
        store
            .list_checkpoints(&sid)
            .expect("list")
            .iter()
            .map(|c| c.id.as_str())
            .collect::<Vec<_>>(),
        [s1.id.as_str()]
    );

    // 2. Send "replacement".
    let m2 = store
        .append_event(&sid, None, &user("replacement"))
        .expect("u2");
    let cp2 = checkpoint(&store, &sid, CheckpointKind::Turn, m2.seq);
    store
        .append_event(&sid, None, &token("rep-reply"))
        .expect("a2");
    assert_eq!(conversation(&store, &sid), ["u:replacement", "a:rep-reply"]);

    // 3. Undo (restore s1) -> back to original.
    let s1_loaded = store
        .list_checkpoints(&sid)
        .expect("list")
        .into_iter()
        .find(|c| c.id == s1.id)
        .expect("s1 live");
    let s2 = checkpoint(&store, &sid, CheckpointKind::Safety, 0);
    store
        .rewind_session(&s1_loaded, &s2, &restored())
        .expect("undo 1");
    assert_eq!(conversation(&store, &sid), ["u:original", "a:orig-reply"]);
    assert_eq!(
        store
            .list_checkpoints(&sid)
            .expect("list")
            .iter()
            .map(|c| c.id.as_str())
            .collect::<Vec<_>>(),
        [s2.id.as_str(), cp1.id.as_str()]
    );

    // 4. Undo the undo (restore s2) -> back to replacement.
    let s2_loaded = store
        .list_checkpoints(&sid)
        .expect("list")
        .into_iter()
        .find(|c| c.id == s2.id)
        .expect("s2 live");
    let s3 = checkpoint(&store, &sid, CheckpointKind::Safety, 0);
    store
        .rewind_session(&s2_loaded, &s3, &restored())
        .expect("undo 2");
    assert_eq!(conversation(&store, &sid), ["u:replacement", "a:rep-reply"]);
    assert_eq!(
        store
            .list_checkpoints(&sid)
            .expect("list")
            .iter()
            .map(|c| c.id.as_str())
            .collect::<Vec<_>>(),
        [s3.id.as_str(), cp2.id.as_str(), s1.id.as_str()]
    );

    // 5. Undo once more (restore s3) -> back to original again.
    let s3_loaded = store
        .list_checkpoints(&sid)
        .expect("list")
        .into_iter()
        .find(|c| c.id == s3.id)
        .expect("s3 live");
    let s4 = checkpoint(&store, &sid, CheckpointKind::Safety, 0);
    store
        .rewind_session(&s3_loaded, &s4, &restored())
        .expect("undo 3");
    assert_eq!(conversation(&store, &sid), ["u:original", "a:orig-reply"]);
    assert_eq!(
        store
            .list_checkpoints(&sid)
            .expect("list")
            .iter()
            .map(|c| c.id.as_str())
            .collect::<Vec<_>>(),
        [s4.id.as_str(), s2.id.as_str(), cp1.id.as_str()]
    );
}

#[test]
fn undo_after_switching_backend_clears_external_session_id_and_sets_seed() {
    let dir = TempDir::new().expect("tempdir");
    let store = EventStore::open(&dir.path().join("zeal.db")).expect("open");
    let sid = store
        .create_session_with_options("/ws", None, BackendKind::Claude, None, AutonomyMode::Yolo)
        .expect("session")
        .id;

    let msg = store.append_event(&sid, None, &user("go")).expect("u");
    let cp = checkpoint(&store, &sid, CheckpointKind::Turn, msg.seq);
    store.append_event(&sid, None, &token("done")).expect("a");
    store
        .update_external_session_id(&sid, Some("claude-ext-1"))
        .expect("ext");

    let safety = checkpoint(&store, &sid, CheckpointKind::Safety, 0);
    store
        .rewind_session(&cp, &safety, &restored())
        .expect("rewind");

    // Switch backend from Claude to Codex, then undo.
    store
        .update_session_backend(&sid, BackendKind::Codex, None)
        .expect("switch backend");
    let safety_loaded = store
        .list_checkpoints(&sid)
        .expect("list")
        .into_iter()
        .find(|c| c.id == safety.id)
        .expect("safety");
    let safety2 = checkpoint(&store, &sid, CheckpointKind::Safety, 0);
    store
        .rewind_session(&safety_loaded, &safety2, &restored())
        .expect("undo");

    let session = store.get_session(&sid).expect("session");
    assert_eq!(session.active_backend, BackendKind::Codex);
    assert_eq!(
        session.external_session_id, None,
        "Claude external session ID must not be resumed under Codex"
    );
    assert!(session.rewind_seed_pending);
}

#[test]
fn a_fully_rewound_chat_has_no_user_message() {
    let dir = TempDir::new().expect("tempdir");
    let (store, sid) = open_store(&dir);
    let first = store.append_event(&sid, None, &user("first")).expect("u");
    let target = checkpoint(&store, &sid, CheckpointKind::Turn, first.seq);
    assert!(store.has_user_message(&sid).expect("events"));
    let safety = checkpoint(&store, &sid, CheckpointKind::Safety, 0);
    store
        .rewind_session(&target, &safety, &restored())
        .expect("rewind");
    assert!(!store.has_user_message(&sid).expect("events"));
}
