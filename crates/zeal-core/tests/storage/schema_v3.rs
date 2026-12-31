use rusqlite::{Connection, params};
use tempfile::TempDir;
use zeal_core::{EventStore, NewCheckpoint, workspace_key};
use zeal_protocol::{AutonomyMode, BackendKind, CheckpointKind, ServerEvent};

#[test]
fn v2_database_keeps_its_rows() {
    let dir = TempDir::new().expect("dir");
    let ws = TempDir::new().expect("ws");
    let db_path = dir.path().join("zeal.db");
    let ws_str = ws.path().to_string_lossy().into_owned();
    let key = workspace_key(ws.path()).expect("workspace key");

    let (session_id, cp_id) = {
        let store = EventStore::open(&db_path).expect("open v3");
        let session = store
            .create_session_with_options(
                &ws_str,
                Some("keep me"),
                BackendKind::Native,
                Some("claude-sonnet-4-20250514"),
                AutonomyMode::Supervised,
            )
            .expect("create session");
        store
            .append_event(
                &session.id,
                None,
                &ServerEvent::UserMessage {
                    content: "hello".to_string(),
                },
            )
            .expect("append event");
        let (cp, _env) = store
            .insert_checkpoint(&NewCheckpoint {
                session_id: &session.id,
                turn_seq: 1,
                kind: CheckpointKind::Turn,
                shadow_repo_path: "shadow",
                shadow_commit_oid: "commit-1",
                tree_oid: "tree-1",
                skipped_files: 0,
                skipped_paths: &[],
                protected_globs: &[],
                summary: "turn 1",
            })
            .expect("record checkpoint");
        store
            .set_workspace_trust(&key, &ws_str, Some("deadbeef"))
            .expect("set trust");
        (session.id, cp.id)
    };

    // Simulate a v2 database by dropping the v3 tables/triggers and downgrading user_version.
    {
        let conn = Connection::open(&db_path).expect("raw open");
        conn.execute_batch(
            "DROP TRIGGER IF EXISTS memories_ai;
             DROP TRIGGER IF EXISTS memories_ad;
             DROP TRIGGER IF EXISTS memories_au;
             DROP TABLE IF EXISTS memories_fts;
             DROP TABLE IF EXISTS memories;
             DROP TABLE IF EXISTS usage_ledger;
             DROP TABLE IF EXISTS handoffs;
             ALTER TABLE sessions DROP COLUMN handoff_seed_md;
             PRAGMA user_version = 2;",
        )
        .expect("downgrade to v2");
    }

    // Reopen through EventStore: migrates v2 -> v4 without losing any rows.
    let store = EventStore::open(&db_path).expect("migrate v2 -> v4");
    let session = store.get_session(&session_id).expect("session preserved");
    assert_eq!(session.title, "keep me");

    let events = store.events_since(&session_id, 0).expect("events");
    assert_eq!(events.len(), 2); // UserMessage + CheckpointCreated

    let checkpoints = store.list_checkpoints(&session_id).expect("checkpoints");
    assert_eq!(checkpoints.len(), 1);
    assert_eq!(checkpoints[0].id, cp_id);

    assert_eq!(
        store.trusted_bundle(&key).expect("trusted bundle"),
        Some("deadbeef".to_string())
    );

    let conn = Connection::open(&db_path).expect("verify raw");
    let ver: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .expect("user_version");
    assert_eq!(ver, 18);

    for table in [
        "memories",
        "memories_fts",
        "usage_ledger",
        "handoffs",
        "agents",
        "tasks",
        "cross_reviews",
        "session_messages_fts",
        "activity_events",
        "skills_state",
    ] {
        let exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?1",
                params![table],
                |r| r.get(0),
            )
            .expect("check table");
        assert_eq!(exists, 1, "expected table {table} to exist");
    }
}

#[test]
fn reopening_changes_nothing() {
    let dir = TempDir::new().expect("dir");
    let ws = TempDir::new().expect("ws");
    let db_path = dir.path().join("zeal.db");
    let ws_str = ws.path().to_string_lossy().into_owned();

    let sid = {
        let store = EventStore::open(&db_path).expect("open 1");
        let s = store.create_session(&ws_str, Some("s1")).expect("create");
        store
            .append_event(
                &s.id,
                None,
                &ServerEvent::UserMessage {
                    content: "ping".to_string(),
                },
            )
            .expect("append");
        s.id
    };

    let store = EventStore::open(&db_path).expect("open 2");
    assert_eq!(store.get_session(&sid).expect("get").title, "s1");
    assert_eq!(store.events_since(&sid, 0).expect("events").len(), 1);

    let conn = Connection::open(&db_path).expect("raw");
    let ver: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .expect("version");
    assert_eq!(ver, 18);
}

#[test]
fn scope_and_workspace_key_must_agree() {
    let dir = TempDir::new().expect("dir");
    let db_path = dir.path().join("zeal.db");
    let _store = EventStore::open(&db_path).expect("open");

    let conn = Connection::open(&db_path).expect("raw");
    let global_with_key = conn.execute(
        "INSERT INTO memories (id, scope, workspace_key, content, provenance, created_at, updated_at)
         VALUES ('m1', 'global', 'C:\\repo', 'fact', 'user', 1, 1)",
        [],
    );
    assert!(
        global_with_key.is_err(),
        "global row with workspace_key must be refused"
    );

    let workspace_without_key = conn.execute(
        "INSERT INTO memories (id, scope, workspace_key, content, provenance, created_at, updated_at)
         VALUES ('m2', 'workspace', NULL, 'fact', 'user', 1, 1)",
        [],
    );
    assert!(
        workspace_without_key.is_err(),
        "workspace row without workspace_key must be refused"
    );

    // Valid global row (NULL workspace_key) succeeds.
    conn.execute(
        "INSERT INTO memories (id, scope, workspace_key, content, provenance, created_at, updated_at)
         VALUES ('m3', 'global', NULL, 'global fact', 'user', 1, 1)",
        [],
    )
    .expect("valid global row");
}

#[test]
fn repository_consent_counts_with_the_choice_of_the_chat() {
    use zeal_protocol::PullDiscoveryPolicy::{Off, On, PerChat};
    let dir = TempDir::new().expect("tempdir");
    let store = EventStore::open(&dir.path().join("zeal.db")).expect("store");
    let session = |name: &str| {
        store
            .create_session("/repo", Some(name))
            .expect("session")
            .id
    };
    let (none, on, off) = (session("none"), session("on"), session("off"));
    store.set_session_pull_discovery(&on, true).expect("on");
    store.set_session_pull_discovery(&off, false).expect("off");
    let origin = ("Acme".to_string(), "Zeal".to_string());
    // Stored under another spelling of the same repository.
    for (policy, expected) in [
        (PerChat, [false, true, false]),
        (On, [true, true, false]),
        (Off, [false, false, false]),
    ] {
        store
            .set_repo_pull_discovery("acme", "ZEAL", policy)
            .expect("choice");
        let effective = [&none, &on, &off].map(|id| {
            store
                .effective_pull_discovery(id, Some(&origin))
                .expect("effective")
        });
        assert_eq!(effective, expected, "{policy:?}");
        // Without a repository only the chat counts, as after a change of the remote.
        let other = ("Acme".to_string(), "Other".to_string());
        for repo in [None, Some(&other)] {
            assert!(
                !store
                    .effective_pull_discovery(&none, repo)
                    .expect("effective")
            );
        }
    }
}
