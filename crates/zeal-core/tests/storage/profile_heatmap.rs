use rusqlite::{Connection, params};
use tempfile::TempDir;
use zeal_core::memory::NewMemory;
use zeal_core::profile::{
    DayBoundary, DaySchedule, RawLedgerPoint, compute_buckets_from_boundaries,
    compute_profile_stats, compute_profile_stats_with_schedule, compute_streak,
};
use zeal_core::store::{AgentRecord, TaskRecord};
use zeal_core::usage::{LedgerEntry, TurnUsage};
use zeal_core::{EventStore, PermissionAuditRecord, WorktreeRecord, workspace_key};
use zeal_protocol::{
    ActivityKind, AutonomyMode, BackendKind, MemoryProvenance, MemoryScope, PermissionDecision,
    ServerEvent, TaskIsolation, TaskStatus, WorktreeStatus,
};

fn open_test_store() -> (TempDir, std::path::PathBuf, EventStore, String) {
    let dir = TempDir::new().expect("temp dir");
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).expect("create ws");
    let db_path = dir.path().join("zeal.db");
    let store = EventStore::open(&db_path).expect("open store");
    let ws_str = ws.to_string_lossy().into_owned();
    (dir, db_path, store, ws_str)
}

#[allow(clippy::too_many_arguments)]
fn insert_ledger_row_at(
    db_path: &std::path::Path,
    id: &str,
    session_id: &str,
    workspace_id: &str,
    backend: &str,
    provider: Option<&str>,
    model: Option<&str>,
    input_tokens: Option<i64>,
    cached_tokens: Option<i64>,
    output_tokens: Option<i64>,
    cost_micros: Option<i64>,
    turn_count: i64,
    created_at: i64,
) {
    let conn = Connection::open(db_path).expect("raw open");
    conn.execute(
        "INSERT INTO usage_ledger (
            id, session_id, workspace_id, agent_backend, provider, model,
            input_tokens, cached_tokens, output_tokens, cost_micros,
            turn_count, incomplete, created_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 0, ?12)",
        params![
            id,
            session_id,
            workspace_id,
            backend,
            provider,
            model,
            input_tokens,
            cached_tokens,
            output_tokens,
            cost_micros,
            turn_count,
            created_at,
        ],
    )
    .expect("insert ledger row");
}

#[test]
fn heatmap_aggregates_90_days_computes_streak_and_handles_nullable_acp_turns() {
    let (_dir, db_path, store, ws) = open_test_store();
    let session = store
        .create_session_with_options(
            &ws,
            Some("heatmap"),
            BackendKind::Claude,
            Some("claude-sonnet-4"),
            AutonomyMode::Supervised,
        )
        .expect("create session");

    // Fixed UTC day anchor: 2026-12-25 12:00:00 UTC
    let today_noon: i64 = 1_798_200_000;
    let day_secs: i64 = 86_400;

    // 4 consecutive days: today-3, today-2, today-1, today
    // Day today-3: Claude with tokens + cost
    insert_ledger_row_at(
        &db_path,
        "u1",
        &session.id,
        &session.workspace_id,
        "claude",
        Some("anthropic"),
        Some("claude-sonnet-4"),
        Some(1_000),
        Some(200),
        Some(500),
        Some(15_000),
        1,
        today_noon - 3 * day_secs,
    );
    // Day today-2: Generic ACP with NULL tokens and turn_count = 3
    insert_ledger_row_at(
        &db_path,
        "u2",
        &session.id,
        &session.workspace_id,
        "acp",
        None,
        None,
        None,
        None,
        None,
        None,
        3,
        today_noon - 2 * day_secs,
    );
    // Day today-1: Native with tokens + cost
    insert_ledger_row_at(
        &db_path,
        "u3",
        &session.id,
        &session.workspace_id,
        "native",
        Some("openai"),
        Some("gpt-5"),
        Some(5_000),
        Some(1_000),
        Some(2_000),
        Some(40_000),
        2,
        today_noon - day_secs,
    );
    // Day today: Claude with tokens + cost
    insert_ledger_row_at(
        &db_path,
        "u4",
        &session.id,
        &session.workspace_id,
        "claude",
        Some("anthropic"),
        Some("claude-opus-4"),
        Some(10_000),
        Some(0),
        Some(4_000),
        Some(90_000),
        1,
        today_noon,
    );
    // Old row from 120 days ago (excluded from 90d, included in All = 0)
    insert_ledger_row_at(
        &db_path,
        "u-old",
        &session.id,
        &session.workspace_id,
        "codex",
        Some("openai"),
        Some("codex-1"),
        Some(20_000),
        Some(0),
        Some(5_000),
        Some(50_000),
        4,
        today_noon - 120 * day_secs,
    );

    // Record activity events
    store
        .record_activity_at(
            &session.id,
            ActivityKind::SkillCall,
            "code-review",
            BackendKind::Native,
            today_noon,
        )
        .expect("record skill 1");
    store
        .record_activity_at(
            &session.id,
            ActivityKind::SkillCall,
            "code-review",
            BackendKind::Claude,
            today_noon - day_secs,
        )
        .expect("record skill 2");
    store
        .record_activity_at(
            &session.id,
            ActivityKind::SubagentCall,
            "codex",
            BackendKind::Codex,
            today_noon,
        )
        .expect("record subagent");
    store
        .record_activity_at(
            &session.id,
            ActivityKind::McpCall,
            "github",
            BackendKind::Native,
            today_noon,
        )
        .expect("record mcp 1");
    store
        .record_activity_at(
            &session.id,
            ActivityKind::McpCall,
            "github",
            BackendKind::Native,
            today_noon,
        )
        .expect("record mcp 2");
    store
        .record_activity_at(
            &session.id,
            ActivityKind::McpCall,
            "linear",
            BackendKind::Claude,
            today_noon,
        )
        .expect("record mcp 3");

    let stats = compute_profile_stats_with_schedule(
        &store,
        90,
        today_noon,
        &DaySchedule::FixedOffsetSecs(0),
    )
    .expect("compute 90d stats");

    assert_eq!(stats.days, 90);
    assert_eq!(stats.daily_heatmap.len(), 90);
    assert_eq!(stats.streak_days, 4);
    assert_eq!(stats.total_tokens, 1_500 + 7_000 + 14_000);
    assert_eq!(stats.total_turns, 1 + 3 + 2 + 1);
    assert_eq!(stats.total_cost_micros, Some(15_000 + 40_000 + 90_000));

    // ACP-only day (index 87 in 0..90) must register non-zero intensity and turn_count == 3.
    let acp_bucket = &stats.daily_heatmap[87];
    assert_eq!(acp_bucket.total_tokens, 0);
    assert_eq!(acp_bucket.turn_count, 3);
    assert!(
        acp_bucket.intensity > 0,
        "ACP-only day must have non-zero intensity"
    );
    assert_eq!(acp_bucket.top_backend.as_deref(), Some("acp"));

    // By-backend & by-model breakdowns
    assert_eq!(stats.by_backend.len(), 3);
    assert!(stats.by_model.len() >= 3);
    assert!(
        stats
            .by_model
            .iter()
            .any(|r| r.model.as_deref() == Some("claude-opus-4"))
    );
    assert!(
        stats
            .by_model
            .iter()
            .any(|r| r.model.as_deref() == Some("gpt-5"))
    );

    // Activity counters & top targets
    assert_eq!(stats.skill_calls, 2);
    assert_eq!(stats.subagent_calls, 1);
    assert_eq!(stats.mcp_calls, 3);
    assert_eq!(stats.top_skills[0].name, "code-review");
    assert_eq!(stats.top_skills[0].count, 2);
    assert_eq!(stats.top_mcp[0].name, "github");
    assert_eq!(stats.top_mcp[0].count, 2);

    // All-time range (days == 0) includes the 120-day-old row too.
    let all_stats = compute_profile_stats_with_schedule(
        &store,
        0,
        today_noon,
        &DaySchedule::FixedOffsetSecs(0),
    )
    .expect("compute all-time stats");
    assert_eq!(all_stats.days, 0);
    assert_eq!(all_stats.total_tokens, 1_500 + 7_000 + 14_000 + 25_000);
    assert_eq!(all_stats.total_turns, 1 + 3 + 2 + 1 + 4);
    assert_eq!(
        all_stats.total_cost_micros,
        Some(15_000 + 40_000 + 90_000 + 50_000)
    );

    // Streak counts until yesterday when today has no activity yet.
    let tomorrow_noon = today_noon + day_secs;
    let next_day_stats = compute_profile_stats_with_schedule(
        &store,
        90,
        tomorrow_noon,
        &DaySchedule::FixedOffsetSecs(0),
    )
    .expect("compute stats on quiet today");
    assert_eq!(
        next_day_stats.streak_days, 4,
        "streak must still count 4 consecutive days ending yesterday"
    );

    // Two days later with no activity breaks the streak to 0.
    let two_days_later = today_noon + 2 * day_secs;
    let broken_stats = compute_profile_stats_with_schedule(
        &store,
        90,
        two_days_later,
        &DaySchedule::FixedOffsetSecs(0),
    )
    .expect("compute broken streak");
    assert_eq!(broken_stats.streak_days, 0);

    // Smoke test default local wrapper as well.
    let _ = compute_profile_stats(&store, 7, today_noon).expect("local wrapper");
}

#[test]
fn dst_day_boundaries_bucket_23h_and_25h_days_deterministically() {
    // Simulate a 23-hour spring-forward day (2026-03-08) followed by a normal 24-hour day,
    // and a 25-hour fall-back day (2026-11-01).
    let day1_start: i64 = 1_772_946_000; // 2026-03-08 00:00 EST (-05:00)
    let day2_start: i64 = day1_start + 23 * 3600; // 23-hour day (spring forward)
    let day3_start: i64 = day2_start + 24 * 3600;
    let boundaries = vec![
        DayBoundary {
            day: "2026-03-08".to_string(),
            start_unix: day1_start,
            end_unix: day2_start,
        },
        DayBoundary {
            day: "2026-03-09".to_string(),
            start_unix: day2_start,
            end_unix: day3_start,
        },
    ];

    let rows = vec![
        // 1 second before midnight on the 23-hour day -> belongs to 2026-03-08
        RawLedgerPoint {
            created_at: day2_start - 1,
            backend: "claude".to_string(),
            session_id: "s1".to_string(),
            total_tokens: 1_000,
            turn_count: 1,
        },
        // Exact midnight -> belongs to 2026-03-09
        RawLedgerPoint {
            created_at: day2_start,
            backend: "codex".to_string(),
            session_id: "s2".to_string(),
            total_tokens: 2_000,
            turn_count: 1,
        },
    ];

    let buckets = compute_buckets_from_boundaries(&rows, &boundaries);
    assert_eq!(buckets.len(), 2);
    assert_eq!(buckets[0].day, "2026-03-08");
    assert_eq!(buckets[0].total_tokens, 1_000);
    assert_eq!(buckets[0].top_backend.as_deref(), Some("claude"));
    assert_eq!(buckets[1].day, "2026-03-09");
    assert_eq!(buckets[1].total_tokens, 2_000);
    assert_eq!(buckets[1].top_backend.as_deref(), Some("codex"));

    // Verify pure streak helper across month boundary (2026-03-01 <- 2026-02-28 <- 2026-02-27).
    let active: std::collections::BTreeSet<String> = [
        "2026-02-27".to_string(),
        "2026-02-28".to_string(),
        "2026-03-01".to_string(),
    ]
    .into_iter()
    .collect();
    assert_eq!(compute_streak(&active, "2026-03-01"), 3);
    assert_eq!(compute_streak(&active, "2026-03-02"), 3);
    assert_eq!(compute_streak(&active, "2026-03-03"), 0);
}

#[test]
fn skills_state_persists_enable_disable_toggles_per_workspace() {
    let dir = TempDir::new().expect("dir");
    let db_path = dir.path().join("zeal.db");
    let ws_a = dir.path().join("repo-a");
    let ws_b = dir.path().join("repo-b");
    std::fs::create_dir_all(&ws_a).expect("ws_a");
    std::fs::create_dir_all(&ws_b).expect("ws_b");
    let key_a = workspace_key(&ws_a).expect("key_a");
    let key_b = workspace_key(&ws_b).expect("key_b");

    {
        let store = EventStore::open(&db_path).expect("open 1");
        assert!(
            store
                .is_skill_enabled("global:lint", None)
                .expect("default")
        );
        store
            .set_skill_enabled(
                "global:lint",
                "global",
                None,
                "/cfg/skills/lint/SKILL.md",
                false,
            )
            .expect("disable global");
        assert!(
            !store
                .is_skill_enabled("global:lint", None)
                .expect("disabled")
        );

        // Disable project skill ONLY for workspace A; workspace B remains enabled.
        store
            .set_skill_enabled(
                "project:deploy",
                "project",
                Some(&key_a),
                "/repo-a/.zeal/skills/deploy/SKILL.md",
                false,
            )
            .expect("disable project in A");
        assert!(
            !store
                .is_skill_enabled("project:deploy", Some(&key_a))
                .expect("A disabled")
        );
        assert!(
            store
                .is_skill_enabled("project:deploy", Some(&key_b))
                .expect("B still enabled")
        );
    }

    // Reopen and verify persistence, then re-enable.
    let store = EventStore::open(&db_path).expect("open 2");
    assert!(
        !store
            .is_skill_enabled("global:lint", None)
            .expect("still disabled")
    );
    assert!(
        !store
            .is_skill_enabled("project:deploy", Some(&key_a))
            .expect("A still disabled")
    );
    assert!(
        store
            .is_skill_enabled("project:deploy", Some(&key_b))
            .expect("B still enabled")
    );

    store
        .set_skill_enabled(
            "global:lint",
            "global",
            None,
            "/cfg/skills/lint/SKILL.md",
            true,
        )
        .expect("re-enable");
    assert!(
        store
            .is_skill_enabled("global:lint", None)
            .expect("re-enabled")
    );
}

#[test]
fn v6_database_migrates_to_v7_and_keeps_all_data() {
    let dir = TempDir::new().expect("dir");
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).expect("ws");
    let db_path = dir.path().join("zeal.db");
    let ws_str = ws.to_string_lossy().into_owned();

    let session_id = {
        let store = EventStore::open(&db_path).expect("open");
        let session = store
            .create_session_with_options(
                &ws_str,
                Some("phase-4b-session"),
                BackendKind::Native,
                Some("claude-sonnet-4"),
                AutonomyMode::Supervised,
            )
            .expect("session");
        store
            .append_event(
                &session.id,
                None,
                &ServerEvent::UserMessage {
                    content: "preserve me across v6->v7".to_string(),
                },
            )
            .expect("event");
        let mut usage = TurnUsage::default();
        usage.add(Some(100), Some(10), Some(50), Some(500));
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
            .expect("usage");
        fill_other_tables(&store, &ws_str, &session.id);
        session.id
    };

    // Simulate a schema v6 database by dropping v7 tables and setting user_version = 6.
    {
        let conn = Connection::open(&db_path).expect("raw open");
        conn.execute_batch(
            "DROP TABLE IF EXISTS activity_events;
             DROP TABLE IF EXISTS skills_state;
             PRAGMA user_version = 6;",
        )
        .expect("downgrade to v6");
    }
    let before = dump_tables(&db_path);
    for table in [
        "tasks",
        "agents",
        "worktrees",
        "memories",
        "permission_audit",
    ] {
        assert!(!before[table].is_empty(), "{table} has no row to keep");
    }

    // Reopen through EventStore: migrates v6 -> v7 cleanly without losing data.
    let store = EventStore::open(&db_path).expect("migrate v6 -> v7");
    for (table, rows) in &before {
        assert_eq!(&dump_tables(&db_path)[table], rows, "{table} changed");
    }
    let session = store.get_session(&session_id).expect("session kept");
    assert_eq!(session.title, "phase-4b-session");
    assert_eq!(store.events_since(&session_id, 0).expect("events").len(), 1);
    assert_eq!(
        store
            .usage_totals(Some(&session_id), 0)
            .expect("usage")
            .len(),
        1
    );

    let conn = Connection::open(&db_path).expect("verify raw");
    let ver: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .expect("user_version");
    assert_eq!(ver, 18);

    for table in ["activity_events", "skills_state"] {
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

fn seed_session(store: &EventStore, ws: &str) -> zeal_core::SessionRecord {
    store
        .create_session_with_options(
            ws,
            Some("profile"),
            BackendKind::Claude,
            None,
            AutonomyMode::Supervised,
        )
        .expect("create session")
}

fn insert_tokens_at(
    db_path: &std::path::Path,
    id: &str,
    session: &zeal_core::SessionRecord,
    backend: &str,
    tokens: i64,
    created_at: i64,
) {
    insert_ledger_row_at(
        db_path,
        id,
        &session.id,
        &session.workspace_id,
        backend,
        None,
        None,
        Some(tokens),
        None,
        None,
        None,
        1,
        created_at,
    );
}

#[test]
fn range_totals_cover_exactly_the_days_of_the_heatmap() {
    let (_dir, db_path, store, ws) = open_test_store();
    let session = seed_session(&store, &ws);
    // UTC-5, so that the first local midnight differs from the UTC one.
    let offset: i64 = -5 * 3600;
    let now: i64 = 1_798_200_000;
    let today = (now + offset).div_euclid(86_400);
    let first_midnight = (today - 6) * 86_400 - offset;
    insert_tokens_at(&db_path, "in", &session, "claude", 10, first_midnight);
    insert_tokens_at(
        &db_path,
        "out",
        &session,
        "codex",
        1_000,
        first_midnight - 1,
    );
    for (at, name) in [(first_midnight, "in"), (first_midnight - 1, "out")] {
        store
            .record_activity_at(
                &session.id,
                ActivityKind::McpCall,
                name,
                BackendKind::Claude,
                at,
            )
            .expect("record");
    }

    let schedule = DaySchedule::FixedOffsetSecs(offset);
    let stats =
        compute_profile_stats_with_schedule(&store, 7, now, &schedule).expect("7 day stats");
    assert_eq!(stats.daily_heatmap.len(), 7);
    assert_eq!(stats.days, 7);
    assert_eq!(stats.daily_heatmap[0].total_tokens, 10);
    assert_eq!(stats.total_tokens, 10);
    let limited =
        compute_profile_stats_with_schedule(&store, 5_000, now, &schedule).expect("a year");
    assert_eq!((limited.days, limited.daily_heatmap.len()), (366, 366));
    assert_eq!(stats.by_backend.len(), 1);
    assert_eq!(stats.by_model.len(), 1);
    assert_eq!(stats.mcp_calls, 1);
    assert_eq!(stats.top_mcp.len(), 1);
}

#[test]
fn local_days_match_the_totals_and_the_local_date_of_the_system() {
    let (_dir, db_path, store, ws) = open_test_store();
    let session = seed_session(&store, &ws);
    let now: i64 = 1_798_200_000;
    // One row every hour for ten days, more than the seven days asked for.
    for hour in 0..240 {
        let id = format!("h{hour}");
        insert_tokens_at(&db_path, &id, &session, "claude", 1, now - hour * 3600);
    }

    let stats = compute_profile_stats(&store, 7, now).expect("local stats");
    let shown: u64 = stats.daily_heatmap.iter().map(|b| b.total_tokens).sum();
    assert_eq!(stats.total_tokens, shown);

    let conn = Connection::open(&db_path).expect("raw open");
    for bucket in &stats.daily_heatmap {
        let expected: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM usage_ledger
                 WHERE date(created_at, 'unixepoch', 'localtime') = ?1",
                params![bucket.day],
                |r| r.get(0),
            )
            .expect("count of the day");
        assert_eq!(bucket.total_tokens, expected as u64, "{}", bucket.day);
    }
}

#[test]
fn sessions_of_different_backends_on_one_day_are_all_counted() {
    let (_dir, db_path, store, ws) = open_test_store();
    let now: i64 = 1_798_200_000;
    let shared = seed_session(&store, &ws);
    let other = seed_session(&store, &ws);
    insert_tokens_at(&db_path, "a", &shared, "claude", 10, now);
    insert_tokens_at(&db_path, "b", &shared, "codex", 10, now - 60);
    insert_tokens_at(&db_path, "c", &other, "codex", 10, now - 7200);
    insert_tokens_at(&db_path, "d", &seed_session(&store, &ws), "native", 10, now);

    let stats =
        compute_profile_stats_with_schedule(&store, 1, now, &DaySchedule::FixedOffsetSecs(0))
            .expect("stats");
    assert_eq!(stats.daily_heatmap[0].session_count, 3);
}

#[test]
fn the_streak_does_not_depend_on_the_range_and_can_exceed_a_year() {
    let (_dir, db_path, store, ws) = open_test_store();
    let session = seed_session(&store, &ws);
    let now: i64 = 1_798_200_000;
    for day in 0..400 {
        let id = format!("d{day}");
        insert_tokens_at(&db_path, &id, &session, "claude", 1, now - day * 86_400);
    }
    // A gap of one day before an older day of use.
    insert_tokens_at(&db_path, "old", &session, "claude", 1, now - 401 * 86_400);

    for days in [0, 7, 30, 90] {
        let schedule = DaySchedule::FixedOffsetSecs(0);
        let stats =
            compute_profile_stats_with_schedule(&store, days, now, &schedule).expect("stats");
        assert_eq!(stats.streak_days, 400, "range {days}");
    }
}

/// Every row of every table, as text.
fn dump_tables(
    db_path: &std::path::Path,
) -> std::collections::BTreeMap<String, Vec<Vec<rusqlite::types::Value>>> {
    let conn = Connection::open(db_path).expect("raw open");
    let mut names = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
        .expect("tables");
    let names: Vec<String> = names
        .query_map([], |r| r.get(0))
        .expect("tables")
        .map(|name| name.expect("name"))
        .collect();
    names
        .into_iter()
        .map(|name| {
            let mut stmt = conn
                .prepare(&format!("SELECT * FROM \"{name}\""))
                .expect("select");
            let columns = stmt.column_count();
            let rows = stmt
                .query_map([], |r| (0..columns).map(|i| r.get(i)).collect())
                .expect("rows")
                .map(|row| row.expect("row"))
                .collect();
            (name, rows)
        })
        .collect()
}

fn fill_other_tables(store: &EventStore, ws: &str, session_id: &str) {
    let worktree = WorktreeRecord {
        id: "wt-1".to_string(),
        session_id: session_id.to_string(),
        path: format!("{ws}/.zeal/worktrees/wt-1"),
        branch: "zeal/s/wt-1".to_string(),
        base_oid: "abc".to_string(),
        status: WorktreeStatus::Active,
        created_at: 1,
    };
    store.insert_worktree(&worktree).expect("worktree");
    store
        .insert_agent(&AgentRecord {
            account: None,
            id: "ag-1".to_string(),
            session_id: session_id.to_string(),
            parent_agent_id: None,
            backend: BackendKind::Codex,
            model: None,
            acp_agent: None,
            external_session_id: None,
            worktree_id: Some("wt-1".to_string()),
            worktree_path: Some(worktree.path),
            branch_name: Some(worktree.branch),
            autonomy_mode: AutonomyMode::Supervised,
            status: zeal_protocol::SubagentStatus::Completed,
            prompt: "demo task".to_string(),
            summary: None,
            error: None,
            diff_stat: None,
            plan: Vec::new(),
            recent_activity: Vec::new(),
            rate_limited_until: None,
            created_at: 1,
            finished_at: Some(2),
        })
        .expect("agent");
    store
        .insert_task(&TaskRecord {
            id: "task-1".to_string(),
            workspace_id: store.ensure_workspace(ws).expect("workspace"),
            workspace_root: ws.to_string(),
            prompt: "do it".to_string(),
            backend: None,
            model: None,
            acp_agent: None,
            isolation: TaskIsolation::Worktree,
            autonomy_mode: AutonomyMode::Supervised,
            verification_gate: None,
            status: TaskStatus::Done,
            session_id: Some(session_id.to_string()),
            worktree_id: Some("wt-1".to_string()),
            error: None,
            created_at: 1,
            finished_at: Some(2),
        })
        .expect("task");
    store
        .record_permission_audit(&PermissionAuditRecord {
            id: "audit-1".to_string(),
            session_id: session_id.to_string(),
            agent_id: None,
            backend: "codex".to_string(),
            tool_name: "Bash".to_string(),
            args_json: "{}".to_string(),
            decision: PermissionDecision::Deny,
            rule_matched: "rule".to_string(),
            decided_by: "user".to_string(),
            created_at: 1,
        })
        .expect("audit");
    store
        .save_memory(&NewMemory {
            scope: MemoryScope::Workspace,
            workspace_root: ws,
            content: "remember",
            provenance: MemoryProvenance::User,
            approved_by_user: true,
            source_session_id: Some(session_id),
        })
        .expect("memory");
    store
        .set_workspace_trust(&workspace_key(ws.as_ref()).expect("key"), ws, Some("hash"))
        .expect("trust");
}

#[test]
fn worktrees_are_found_for_every_spelling_of_the_workspace() {
    let (_dir, _db_path, store, ws) = open_test_store();
    let session = seed_session(&store, &ws);
    fill_other_tables(&store, &ws, &session.id);

    let other_spelling = format!("{ws}/../ws");
    for root in [&ws, &other_spelling] {
        let found = store.list_worktrees_for_workspace(root).expect("list");
        assert_eq!(found.len(), 1, "{root}");
    }
    let elsewhere = tempfile::TempDir::new().expect("dir");
    let elsewhere = elsewhere.path().to_string_lossy().into_owned();
    assert!(
        store
            .list_worktrees_for_workspace(&elsewhere)
            .expect("list")
            .is_empty()
    );
}
