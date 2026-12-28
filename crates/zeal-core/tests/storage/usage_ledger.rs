use rusqlite::{Connection, params};
use tempfile::TempDir;
use zeal_core::usage::{LedgerEntry, TurnUsage};
use zeal_core::{CoreError, EventStore};
use zeal_protocol::{AutonomyMode, BackendKind};

fn open_test_store() -> (TempDir, std::path::PathBuf, EventStore, String) {
    let dir = TempDir::new().expect("temp dir");
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).expect("create ws");
    let db_path = dir.path().join("zeal.db");
    let store = EventStore::open(&db_path).expect("open store");
    let ws_str = ws.to_string_lossy().into_owned();
    (dir, db_path, store, ws_str)
}

#[test]
fn unreported_fields_are_null_in_the_database() {
    let (_dir, db_path, store, ws) = open_test_store();
    let session = store
        .create_session_with_options(
            &ws,
            Some("s1"),
            BackendKind::Echo,
            None,
            AutonomyMode::Supervised,
        )
        .expect("create session");

    let usage = TurnUsage::default();
    assert!(usage.has_gaps());

    store
        .record_usage(&LedgerEntry {
            session_id: &session.id,
            backend: BackendKind::Echo,
            provider: None,
            model: None,
            usage: &usage,
            turn_count: 1,
            incomplete: usage.has_gaps(),
        })
        .expect("record usage");

    let conn = Connection::open(&db_path).expect("raw open");
    let types: (String, String, String, String) = conn
        .query_row(
            "SELECT typeof(input_tokens), typeof(cached_tokens), typeof(output_tokens), typeof(cost_micros)
             FROM usage_ledger WHERE session_id = ?1",
            params![&session.id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .expect("query types");
    assert_eq!(
        types,
        (
            "null".to_string(),
            "null".to_string(),
            "null".to_string(),
            "null".to_string()
        )
    );

    let totals = store.usage_totals(Some(&session.id), 0).expect("totals");
    assert_eq!(totals.len(), 1);
    let row = &totals[0];
    assert_eq!(row.backend, BackendKind::Echo);
    assert_eq!(row.provider, None);
    assert_eq!(row.model, None);
    assert_eq!(row.turns, 1);
    assert_eq!(row.incomplete_turns, 1);
    assert_eq!(row.input_tokens, None);
    assert_eq!(row.cached_tokens, None);
    assert_eq!(row.output_tokens, None);
    assert_eq!(row.cost_micros, None);
}

#[test]
fn reported_zero_stays_zero() {
    let (_dir, _db_path, store, ws) = open_test_store();
    let session = store
        .create_session_with_options(
            &ws,
            Some("zero"),
            BackendKind::Native,
            Some("claude-sonnet-4"),
            AutonomyMode::Supervised,
        )
        .expect("create session");

    let mut usage = TurnUsage::default();
    usage.add(Some(0), Some(0), Some(0), Some(0));
    assert!(!usage.has_gaps());
    assert_eq!(usage.input_tokens, Some(0));
    assert_eq!(usage.cached_tokens, Some(0));
    assert_eq!(usage.output_tokens, Some(0));
    assert_eq!(usage.cost_micros, Some(0));

    store
        .record_usage(&LedgerEntry {
            session_id: &session.id,
            backend: BackendKind::Native,
            provider: Some("anthropic"),
            model: Some("claude-sonnet-4"),
            usage: &usage,
            turn_count: 1,
            incomplete: usage.has_gaps(),
        })
        .expect("record usage");

    let totals = store.usage_totals(Some(&session.id), 0).expect("totals");
    assert_eq!(totals.len(), 1);
    let row = &totals[0];
    assert_eq!(row.turns, 1);
    assert_eq!(row.incomplete_turns, 0);
    assert_eq!(row.input_tokens, Some(0));
    assert_eq!(row.cached_tokens, Some(0));
    assert_eq!(row.output_tokens, Some(0));
    assert_eq!(row.cost_micros, Some(0));
}

#[test]
fn reports_of_one_turn_are_added() {
    let mut usage = TurnUsage::default();
    usage.add(Some(100), None, Some(25), Some(400));
    usage.add(Some(250), Some(80), Some(75), None);
    usage.add(Some(50), Some(20), Some(10), Some(150));

    assert!(!usage.has_gaps());
    assert_eq!(usage.input_tokens, Some(400));
    assert_eq!(usage.cached_tokens, Some(100));
    assert_eq!(usage.output_tokens, Some(110));
    assert_eq!(usage.cost_micros, Some(550));

    // Saturating addition must not overflow.
    let mut sat = TurnUsage::default();
    sat.add(Some(u64::MAX - 5), None, Some(1), None);
    sat.add(Some(10), None, Some(1), None);
    assert_eq!(sat.input_tokens, Some(u64::MAX));
}

#[test]
fn a_report_without_output_marks_a_gap() {
    let mut usage = TurnUsage::default();
    usage.add(Some(120), Some(20), Some(30), Some(100));
    assert!(!usage.has_gaps());

    usage.add(Some(80), None, None, None);
    assert!(usage.has_gaps());
    assert_eq!(usage.input_tokens, Some(200));
    assert_eq!(usage.cached_tokens, Some(20));
    assert_eq!(usage.output_tokens, Some(30));
    assert_eq!(usage.cost_micros, Some(100));

    let mut missing_input = TurnUsage::default();
    missing_input.add(None, None, Some(40), None);
    assert!(missing_input.has_gaps());
}

#[test]
fn totals_skip_unknown_turns_but_count_them() {
    let (_dir, _db_path, store, ws) = open_test_store();
    let session = store
        .create_session_with_options(
            &ws,
            Some("mixed"),
            BackendKind::Native,
            Some("claude-sonnet-4"),
            AutonomyMode::Supervised,
        )
        .expect("create session");

    let mut known = TurnUsage::default();
    known.add(Some(500), Some(100), Some(200), Some(1250));
    store
        .record_usage(&LedgerEntry {
            session_id: &session.id,
            backend: BackendKind::Native,
            provider: Some("anthropic"),
            model: Some("claude-sonnet-4"),
            usage: &known,
            turn_count: 1,
            incomplete: false,
        })
        .expect("record known");

    let unknown = TurnUsage::default();
    store
        .record_usage(&LedgerEntry {
            session_id: &session.id,
            backend: BackendKind::Native,
            provider: Some("anthropic"),
            model: Some("claude-sonnet-4"),
            usage: &unknown,
            turn_count: 1,
            incomplete: true,
        })
        .expect("record unknown");

    let totals = store.usage_totals(Some(&session.id), 0).expect("totals");
    assert_eq!(totals.len(), 1);
    let row = &totals[0];
    assert_eq!(row.turns, 2);
    assert_eq!(row.incomplete_turns, 1);
    assert_eq!(row.input_tokens, Some(500));
    assert_eq!(row.cached_tokens, Some(100));
    assert_eq!(row.output_tokens, Some(200));
    assert_eq!(row.cost_micros, Some(1250));
}

#[test]
fn totals_group_by_backend_and_model_and_filter_by_session_and_time() {
    let (_dir, db_path, store, ws) = open_test_store();
    let s1 = store
        .create_session_with_options(
            &ws,
            Some("s1"),
            BackendKind::Native,
            Some("gpt-4o"),
            AutonomyMode::Supervised,
        )
        .expect("s1");
    let s2 = store
        .create_session_with_options(
            &ws,
            Some("s2"),
            BackendKind::Claude,
            Some("claude-sonnet-4"),
            AutonomyMode::Supervised,
        )
        .expect("s2");

    let mut u_small = TurnUsage::default();
    u_small.add(Some(100), None, Some(20), Some(50));
    let mut u_big = TurnUsage::default();
    u_big.add(Some(1000), Some(400), Some(300), Some(900));
    let mut u_old = TurnUsage::default();
    u_old.add(Some(9999), None, Some(999), Some(9999));

    // s1: gpt-4o (recent, small)
    store
        .record_usage(&LedgerEntry {
            session_id: &s1.id,
            backend: BackendKind::Native,
            provider: Some("openai"),
            model: Some("gpt-4o"),
            usage: &u_small,
            turn_count: 1,
            incomplete: false,
        })
        .expect("rec 1");

    // s1: gpt-4o (old, should be excluded by since_unix)
    store
        .record_usage(&LedgerEntry {
            session_id: &s1.id,
            backend: BackendKind::Native,
            provider: Some("openai"),
            model: Some("gpt-4o"),
            usage: &u_old,
            turn_count: 1,
            incomplete: false,
        })
        .expect("rec 2");

    // s2: claude (recent, big)
    store
        .record_usage(&LedgerEntry {
            session_id: &s2.id,
            backend: BackendKind::Claude,
            provider: None,
            model: Some("claude-sonnet-4"),
            usage: &u_big,
            turn_count: 1,
            incomplete: false,
        })
        .expect("rec 3");

    // Set deterministic timestamps via raw connection: old = 100, recent = 2000.
    {
        let conn = Connection::open(&db_path).expect("raw open");
        conn.execute("UPDATE usage_ledger SET created_at = 2000", [])
            .expect("set recent");
        conn.execute(
            "UPDATE usage_ledger SET created_at = 100 WHERE input_tokens = 9999",
            [],
        )
        .expect("set old");
    }

    // All sessions since 1000: ordered by most input first (claude 1000, then native/gpt-4o 100).
    let all_recent = store.usage_totals(None, 1000).expect("all recent");
    assert_eq!(all_recent.len(), 2);
    assert_eq!(all_recent[0].backend, BackendKind::Claude);
    assert_eq!(all_recent[0].model.as_deref(), Some("claude-sonnet-4"));
    assert_eq!(all_recent[0].input_tokens, Some(1000));
    assert_eq!(all_recent[1].backend, BackendKind::Native);
    assert_eq!(all_recent[1].provider.as_deref(), Some("openai"));
    assert_eq!(all_recent[1].model.as_deref(), Some("gpt-4o"));
    assert_eq!(all_recent[1].input_tokens, Some(100));

    // Filter by s1 since 1000: only the recent gpt-4o row.
    let s1_recent = store.usage_totals(Some(&s1.id), 1000).expect("s1 recent");
    assert_eq!(s1_recent.len(), 1);
    assert_eq!(s1_recent[0].turns, 1);
    assert_eq!(s1_recent[0].input_tokens, Some(100));

    // Filter by s1 since 0: includes both old and recent rows.
    let s1_all = store.usage_totals(Some(&s1.id), 0).expect("s1 all");
    assert_eq!(s1_all.len(), 1);
    assert_eq!(s1_all[0].turns, 2);
    assert_eq!(s1_all[0].input_tokens, Some(10_099));
}

#[test]
fn compaction_rows_add_tokens_but_no_turn() {
    let (_dir, _db_path, store, ws) = open_test_store();
    let session = store
        .create_session_with_options(
            &ws,
            Some("compact"),
            BackendKind::Native,
            Some("claude-sonnet-4"),
            AutonomyMode::Supervised,
        )
        .expect("create session");

    let mut turn_usage = TurnUsage::default();
    turn_usage.add(Some(300), Some(50), Some(100), Some(600));
    store
        .record_usage(&LedgerEntry {
            session_id: &session.id,
            backend: BackendKind::Native,
            provider: Some("anthropic"),
            model: Some("claude-sonnet-4"),
            usage: &turn_usage,
            turn_count: 1,
            incomplete: false,
        })
        .expect("record turn");

    let mut compact_usage = TurnUsage::default();
    compact_usage.add(Some(200), None, Some(40), Some(300));
    store
        .record_usage(&LedgerEntry {
            session_id: &session.id,
            backend: BackendKind::Native,
            provider: Some("anthropic"),
            model: Some("claude-sonnet-4"),
            usage: &compact_usage,
            turn_count: 0,
            incomplete: true,
        })
        .expect("record compaction");

    let totals = store.usage_totals(Some(&session.id), 0).expect("totals");
    assert_eq!(totals.len(), 1);
    let row = &totals[0];
    assert_eq!(row.turns, 1);
    assert_eq!(row.incomplete_turns, 0);
    assert_eq!(row.input_tokens, Some(500));
    assert_eq!(row.cached_tokens, Some(50));
    assert_eq!(row.output_tokens, Some(140));
    assert_eq!(row.cost_micros, Some(900));
    assert!(row.has_gaps, "the totals lack a part of the compaction");
}

#[test]
fn unknown_session_is_refused() {
    let (_dir, _db_path, store, _ws) = open_test_store();
    let usage = TurnUsage::default();
    let err = store
        .record_usage(&LedgerEntry {
            session_id: "does-not-exist",
            backend: BackendKind::Native,
            provider: Some("anthropic"),
            model: Some("claude-sonnet-4"),
            usage: &usage,
            turn_count: 1,
            incomplete: true,
        })
        .expect_err("unknown session must fail");

    assert!(
        matches!(err, CoreError::SessionNotFound(ref sid) if sid == "does-not-exist"),
        "expected SessionNotFound, got: {err:?}"
    );
}

#[test]
fn values_above_i64_max_are_clamped_in_sqlite() {
    let (_dir, _db_path, store, ws) = open_test_store();
    let session = store
        .create_session_with_options(
            &ws,
            Some("clamp"),
            BackendKind::Native,
            Some("claude-sonnet-4"),
            AutonomyMode::Supervised,
        )
        .expect("create session");

    let mut usage = TurnUsage::default();
    usage.add(
        Some(u64::MAX),
        Some(u64::MAX),
        Some(u64::MAX),
        Some(u64::MAX),
    );
    store
        .record_usage(&LedgerEntry {
            session_id: &session.id,
            backend: BackendKind::Native,
            provider: Some("anthropic"),
            model: Some("claude-sonnet-4"),
            usage: &usage,
            turn_count: 1,
            incomplete: false,
        })
        .expect("record clamped");

    let totals = store.usage_totals(Some(&session.id), 0).expect("totals");
    assert_eq!(totals.len(), 1);
    let expected = Some(i64::MAX as u64);
    assert_eq!(totals[0].input_tokens, expected);
    assert_eq!(totals[0].cached_tokens, expected);
    assert_eq!(totals[0].output_tokens, expected);
    assert_eq!(totals[0].cost_micros, expected);
}
