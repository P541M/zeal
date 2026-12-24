use rusqlite::Connection;
use tempfile::TempDir;
use zeal_core::EventStore;
use zeal_core::memory::{MAX_MEMORIES_PER_SCOPE, MAX_MEMORY_CHARS, NewMemory, normalize_memory};
use zeal_protocol::{MemoryProvenance, MemoryScope};

fn open_store() -> (TempDir, EventStore, std::path::PathBuf) {
    let dir = TempDir::new().expect("temp dir");
    let db_path = dir.path().join("zeal.db");
    let store = EventStore::open(&db_path).expect("open store");
    (dir, store, db_path)
}

#[test]
fn workspace_memories_do_not_leave_their_workspace() {
    let (_dir, store, _db) = open_store();
    let ws_a = TempDir::new().expect("ws a");
    let ws_b = TempDir::new().expect("ws b");
    let a = ws_a.path().to_string_lossy().into_owned();
    let b = ws_b.path().to_string_lossy().into_owned();

    let saved_a = store
        .save_memory(&NewMemory {
            scope: MemoryScope::Workspace,
            workspace_root: &a,
            content: "workspace alpha uses cargo nextest",
            provenance: MemoryProvenance::ExternalTainted,
            approved_by_user: false,
            source_session_id: Some("sess-a"),
        })
        .expect("save workspace memory in A");

    let saved_global = store
        .save_memory(&NewMemory {
            scope: MemoryScope::Global,
            workspace_root: &a,
            content: "global preference: always keep commits small",
            provenance: MemoryProvenance::User,
            approved_by_user: true,
            source_session_id: None,
        })
        .expect("save global memory");

    // Workspace A sees both its own memory and the global memory.
    let list_a = store.find_memories(&a, None, 20).expect("list A");
    assert_eq!(list_a.len(), 2);
    assert!(list_a.iter().any(|m| m.id == saved_a.id));
    assert!(list_a.iter().any(|m| m.id == saved_global.id));

    // Workspace B sees only the global memory.
    let list_b = store.find_memories(&b, None, 20).expect("list B");
    assert_eq!(list_b.len(), 1);
    assert_eq!(list_b[0].id, saved_global.id);

    // Search from B does not find A's memory.
    let search_b = store
        .find_memories(&b, Some("nextest"), 20)
        .expect("search B");
    assert!(search_b.is_empty());

    // Search from B finds the global memory.
    let search_global_b = store
        .find_memories(&b, Some("commits"), 20)
        .expect("search global B");
    assert_eq!(search_global_b.len(), 1);
    assert_eq!(search_global_b[0].id, saved_global.id);

    // Workspace B cannot approve or delete A's memory.
    let prefix_a = &saved_a.id[..8];
    assert!(store.approve_memory(&b, prefix_a).is_err());
    assert!(store.delete_memory(&b, prefix_a).is_err());

    // A's memory is still intact and untouched.
    let still_a = store
        .find_memories(&a, Some("nextest"), 20)
        .expect("search A");
    assert_eq!(still_a.len(), 1);
    assert!(!still_a[0].approved);
}

#[cfg(windows)]
#[test]
fn spellings_of_one_path_share_memories() {
    let (_dir, store, _db) = open_store();
    let ws = TempDir::new().expect("ws");
    let canonical = ws.path().to_string_lossy().into_owned();

    // Alternate Windows spelling: lowercase drive/path, forward slashes, trailing slash.
    let alt = format!("{}/", canonical.replace('\\', "/").to_ascii_lowercase());
    assert_ne!(canonical, alt);

    let saved = store
        .save_memory(&NewMemory {
            scope: MemoryScope::Workspace,
            workspace_root: &canonical,
            content: "windows path spelling test fact",
            provenance: MemoryProvenance::User,
            approved_by_user: true,
            source_session_id: None,
        })
        .expect("save with canonical spelling");

    let found = store
        .find_memories(&alt, Some("spelling"), 10)
        .expect("find with alternate spelling");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].id, saved.id);
}

#[test]
fn agent_cannot_store_global_without_approval() {
    let (_dir, store, db_path) = open_store();
    let ws = TempDir::new().expect("ws");
    let root = ws.path().to_string_lossy().into_owned();

    let err = store
        .save_memory(&NewMemory {
            scope: MemoryScope::Global,
            workspace_root: &root,
            content: "unapproved global memory",
            provenance: MemoryProvenance::VerifiedTurn,
            approved_by_user: false,
            source_session_id: Some("sess-1"),
        })
        .expect_err("global without approval must fail");
    assert!(!err.to_string().is_empty());

    let conn = Connection::open(&db_path).expect("raw open");
    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM memories", [], |r| r.get(0))
        .expect("count");
    assert_eq!(count, 0);
}

#[test]
fn stored_text_is_normalised_and_redacted() {
    let (_dir, store, _db) = open_store();
    let ws = TempDir::new().expect("ws");
    let root = ws.path().to_string_lossy().into_owned();

    let raw = "  use key\nsk-ant-api03-secretvalue1234567890 \x1b[31mred\x1b[0m\r\n";
    let expected = normalize_memory(raw).expect("normalize");
    assert!(!expected.contains('\n'));
    assert!(!expected.contains('\r'));
    assert!(!expected.contains('\x1b'));
    assert!(!expected.contains("sk-ant-api03-secretvalue1234567890"));
    assert!(expected.contains("[REDACTED]"));

    let saved = store
        .save_memory(&NewMemory {
            scope: MemoryScope::Workspace,
            workspace_root: &root,
            content: raw,
            provenance: MemoryProvenance::User,
            approved_by_user: true,
            source_session_id: None,
        })
        .expect("save normalized");
    assert_eq!(saved.content, expected);

    // Empty / control-only input is rejected.
    assert!(normalize_memory("   \n\t\x1b ").is_err());

    // Exactly MAX_MEMORY_CHARS succeeds; MAX_MEMORY_CHARS + 1 fails.
    let at_limit = "x".repeat(MAX_MEMORY_CHARS);
    assert_eq!(
        normalize_memory(&at_limit)
            .expect("at limit")
            .chars()
            .count(),
        MAX_MEMORY_CHARS
    );
    let too_long = "x".repeat(MAX_MEMORY_CHARS + 1);
    assert!(normalize_memory(&too_long).is_err());
    assert!(
        store
            .save_memory(&NewMemory {
                scope: MemoryScope::Workspace,
                workspace_root: &root,
                content: &too_long,
                provenance: MemoryProvenance::User,
                approved_by_user: true,
                source_session_id: None,
            })
            .is_err()
    );
}

#[test]
fn tainted_memory_is_injected_only_after_approval() {
    let (_dir, store, _db) = open_store();
    let ws = TempDir::new().expect("ws");
    let root = ws.path().to_string_lossy().into_owned();

    let saved = store
        .save_memory(&NewMemory {
            scope: MemoryScope::Workspace,
            workspace_root: &root,
            content: "build requires RUSTFLAGS=-Ctarget-cpu=native",
            provenance: MemoryProvenance::ExternalTainted,
            approved_by_user: false,
            source_session_id: Some("sess-tainted"),
        })
        .expect("save tainted");
    assert!(!saved.approved);
    assert_eq!(saved.provenance, MemoryProvenance::ExternalTainted);

    // Visible in find_memories, absent from memories_for_prompt.
    let found = store
        .find_memories(&root, Some("RUSTFLAGS"), 10)
        .expect("find");
    assert_eq!(found.len(), 1);
    assert!(!found[0].approved);

    let prompt_before = store
        .memories_for_prompt(&root, "RUSTFLAGS build", 2000)
        .expect("prompt before approval");
    assert!(prompt_before.is_empty());

    // Approve by ID prefix.
    let approved = store
        .approve_memory(&root, &saved.id[..8])
        .expect("approve");
    assert!(approved.approved);
    assert_eq!(approved.provenance, MemoryProvenance::ExternalTainted);

    // Now present in both find_memories and memories_for_prompt, provenance unchanged.
    let found_after = store
        .find_memories(&root, Some("RUSTFLAGS"), 10)
        .expect("find after");
    assert_eq!(found_after.len(), 1);
    assert!(found_after[0].approved);
    assert_eq!(found_after[0].provenance, MemoryProvenance::ExternalTainted);

    let prompt_after = store
        .memories_for_prompt(&root, "RUSTFLAGS build", 2000)
        .expect("prompt after approval");
    assert_eq!(prompt_after.len(), 1);
    assert_eq!(prompt_after[0].id, saved.id);
    assert!(prompt_after[0].approved);
    assert_eq!(
        prompt_after[0].provenance,
        MemoryProvenance::ExternalTainted
    );
}

#[test]
fn saving_again_updates_and_never_weakens() {
    let (_dir, store, _db) = open_store();
    let ws = TempDir::new().expect("ws");
    let root = ws.path().to_string_lossy().into_owned();

    let first = store
        .save_memory(&NewMemory {
            scope: MemoryScope::Workspace,
            workspace_root: &root,
            content: "migrations live in store.rs",
            provenance: MemoryProvenance::User,
            approved_by_user: true,
            source_session_id: Some("sess-user"),
        })
        .expect("save user");

    let second = store
        .save_memory(&NewMemory {
            scope: MemoryScope::Workspace,
            workspace_root: &root,
            content: "  migrations live in store.rs\n",
            provenance: MemoryProvenance::ExternalTainted,
            approved_by_user: false,
            source_session_id: Some("sess-agent"),
        })
        .expect("save tainted agent");

    assert_eq!(second.id, first.id);
    assert_eq!(second.provenance, MemoryProvenance::User);
    assert!(second.approved);

    let all = store.find_memories(&root, None, 20).expect("list");
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].provenance, MemoryProvenance::User);
    assert!(all[0].approved);

    // Conversely, saving as user upgrades a previously tainted entry.
    let tainted = store
        .save_memory(&NewMemory {
            scope: MemoryScope::Workspace,
            workspace_root: &root,
            content: "release builds need LTO",
            provenance: MemoryProvenance::ExternalTainted,
            approved_by_user: false,
            source_session_id: Some("sess-1"),
        })
        .expect("save tainted");
    assert!(!tainted.approved);

    let upgraded = store
        .save_memory(&NewMemory {
            scope: MemoryScope::Workspace,
            workspace_root: &root,
            content: "release builds need LTO",
            provenance: MemoryProvenance::User,
            approved_by_user: true,
            source_session_id: None,
        })
        .expect("upgrade to user");
    assert_eq!(upgraded.id, tainted.id);
    assert_eq!(upgraded.provenance, MemoryProvenance::User);
    assert!(upgraded.approved);
}

#[test]
fn search_accepts_any_user_text() {
    let (_dir, store, _db) = open_store();
    let ws = TempDir::new().expect("ws");
    let root = ws.path().to_string_lossy().into_owned();

    store
        .save_memory(&NewMemory {
            scope: MemoryScope::Workspace,
            workspace_root: &root,
            content: "ordinary fact about SQLite FTS5",
            provenance: MemoryProvenance::User,
            approved_by_user: true,
            source_session_id: None,
        })
        .expect("save");

    for raw_query in ["\"", "*", "NEAR(", "a AND", "col:x", "", "   ", "((()))"] {
        let res = store.find_memories(&root, Some(raw_query), 10);
        assert!(res.is_ok(), "query {raw_query:?} failed: {res:?}");
    }
}

#[test]
fn index_follows_updates_and_deletes() {
    let (_dir, store, db_path) = open_store();
    let ws = TempDir::new().expect("ws");
    let root = ws.path().to_string_lossy().into_owned();

    let kept = store
        .save_memory(&NewMemory {
            scope: MemoryScope::Workspace,
            workspace_root: &root,
            content: "zebra stripes are unique",
            provenance: MemoryProvenance::VerifiedTurn,
            approved_by_user: false,
            source_session_id: None,
        })
        .expect("save kept");

    let doomed = store
        .save_memory(&NewMemory {
            scope: MemoryScope::Workspace,
            workspace_root: &root,
            content: "flamingo feathers are pink",
            provenance: MemoryProvenance::VerifiedTurn,
            approved_by_user: false,
            source_session_id: None,
        })
        .expect("save doomed");

    // Update the kept row.
    store
        .save_memory(&NewMemory {
            scope: MemoryScope::Workspace,
            workspace_root: &root,
            content: "zebra stripes are unique",
            provenance: MemoryProvenance::User,
            approved_by_user: true,
            source_session_id: None,
        })
        .expect("update kept");

    // Delete the doomed row.
    let deleted = store
        .delete_memory(&root, &doomed.id[..8])
        .expect("delete doomed");
    assert_eq!(deleted.id, doomed.id);

    // Deleted text is no longer found; kept text still is.
    assert!(
        store
            .find_memories(&root, Some("flamingo"), 10)
            .expect("search deleted")
            .is_empty()
    );
    let found_kept = store
        .find_memories(&root, Some("zebra"), 10)
        .expect("search kept");
    assert_eq!(found_kept.len(), 1);
    assert_eq!(found_kept[0].id, kept.id);

    // FTS5 integrity-check succeeds before and after VACUUM.
    let conn = Connection::open(&db_path).expect("raw open");
    conn.execute(
        "INSERT INTO memories_fts(memories_fts) VALUES('integrity-check')",
        [],
    )
    .expect("fts integrity check before vacuum");
    conn.execute_batch("VACUUM;").expect("vacuum");
    conn.execute(
        "INSERT INTO memories_fts(memories_fts) VALUES('integrity-check')",
        [],
    )
    .expect("fts integrity check after vacuum");

    let found_after_vacuum = store
        .find_memories(&root, Some("zebra"), 10)
        .expect("search after vacuum");
    assert_eq!(found_after_vacuum.len(), 1);
    assert_eq!(found_after_vacuum[0].id, kept.id);
}

#[test]
fn prompt_memories_respect_the_budget_and_prefer_matches() {
    let (_dir, store, _db) = open_store();
    let ws = TempDir::new().expect("ws");
    let root = ws.path().to_string_lossy().into_owned();

    // Save an older matching memory first, then several newer unrelated ones.
    let matching = store
        .save_memory(&NewMemory {
            scope: MemoryScope::Workspace,
            workspace_root: &root,
            content: "postgres connection pool max is 16",
            provenance: MemoryProvenance::User,
            approved_by_user: true,
            source_session_id: None,
        })
        .expect("save matching");

    for i in 0..5 {
        store
            .save_memory(&NewMemory {
                scope: MemoryScope::Workspace,
                workspace_root: &root,
                content: &format!("unrelated filler memory number {i} with extra padding text"),
                provenance: MemoryProvenance::VerifiedTurn,
                approved_by_user: false,
                source_session_id: None,
            })
            .expect("save filler");
    }

    // Budget fits the matching memory plus at most one filler memory.
    let budget = matching.content.chars().count() + 65;
    let selected = store
        .memories_for_prompt(&root, "tune postgres pool size", budget)
        .expect("memories for prompt");

    assert!(!selected.is_empty());
    assert_eq!(
        selected[0].id, matching.id,
        "matching memory should come first"
    );
    let total_chars: usize = selected.iter().map(|m| m.content.chars().count()).sum();
    assert!(
        total_chars <= budget,
        "total chars {total_chars} exceeded budget {budget}"
    );
    // No duplicates.
    let unique_ids: std::collections::HashSet<&str> =
        selected.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(unique_ids.len(), selected.len());
}

#[test]
fn ambiguous_or_short_prefix_is_refused() {
    let (_dir, store, db_path) = open_store();
    let ws = TempDir::new().expect("ws");
    let root = ws.path().to_string_lossy().into_owned();

    let saved = store
        .save_memory(&NewMemory {
            scope: MemoryScope::Workspace,
            workspace_root: &root,
            content: "short prefix test",
            provenance: MemoryProvenance::ExternalTainted,
            approved_by_user: false,
            source_session_id: None,
        })
        .expect("save");

    // Prefix shorter than 4 chars is refused.
    assert!(store.approve_memory(&root, &saved.id[..3]).is_err());
    assert!(store.delete_memory(&root, &saved.id[..3]).is_err());
    assert!(store.delete_memory(&root, "").is_err());

    // Insert two rows sharing a 6-char ID prefix via raw SQL to test ambiguity deterministically.
    let conn = Connection::open(&db_path).expect("raw open");
    conn.execute(
        "INSERT INTO memories (id, scope, workspace_key, content, provenance, approved_at, source_session_id, created_at, updated_at)
         VALUES ('deadbe01-0000-0000-0000-000000000001', 'global', NULL, 'ambig one', 'external_tainted', NULL, NULL, 100, 100),
                ('deadbe02-0000-0000-0000-000000000002', 'global', NULL, 'ambig two', 'external_tainted', NULL, NULL, 100, 100)",
        [],
    )
    .expect("insert colliding prefixes");

    assert!(store.approve_memory(&root, "deadbe").is_err());
    assert!(store.delete_memory(&root, "deadbe").is_err());

    // Specific 8-char prefix succeeds.
    let approved = store
        .approve_memory(&root, "deadbe01")
        .expect("unique prefix approves");
    assert_eq!(approved.id, "deadbe01-0000-0000-0000-000000000001");
    assert!(approved.approved);
}

#[test]
fn full_scope_is_refused() {
    let (_dir, store, _db) = open_store();
    let ws = TempDir::new().expect("ws");
    let root = ws.path().to_string_lossy().into_owned();

    for i in 0..MAX_MEMORIES_PER_SCOPE {
        store
            .save_memory(&NewMemory {
                scope: MemoryScope::Workspace,
                workspace_root: &root,
                content: &format!("workspace memory entry #{i}"),
                provenance: MemoryProvenance::User,
                approved_by_user: true,
                source_session_id: None,
            })
            .expect("save up to limit");
    }

    // Saving a new distinct entry in the full scope is refused.
    assert!(
        store
            .save_memory(&NewMemory {
                scope: MemoryScope::Workspace,
                workspace_root: &root,
                content: "one memory too many",
                provenance: MemoryProvenance::User,
                approved_by_user: true,
                source_session_id: None,
            })
            .is_err()
    );

    // Updating an existing entry in the full scope still works.
    let updated = store
        .save_memory(&NewMemory {
            scope: MemoryScope::Workspace,
            workspace_root: &root,
            content: "workspace memory entry #0",
            provenance: MemoryProvenance::User,
            approved_by_user: true,
            source_session_id: None,
        })
        .expect("updating existing entry in full scope succeeds");
    assert_eq!(updated.content, "workspace memory entry #0");

    // Global scope has its own independent limit and still accepts entries.
    store
        .save_memory(&NewMemory {
            scope: MemoryScope::Global,
            workspace_root: &root,
            content: "global memory still allowed",
            provenance: MemoryProvenance::User,
            approved_by_user: true,
            source_session_id: None,
        })
        .expect("global scope is independent");
}

#[test]
fn missing_workspace_root_never_falls_back_to_global() {
    let (_dir, store, _db) = open_store();
    let missing = TempDir::new().expect("temp");
    let nonexistent = missing.path().join("does-not-exist-dir");
    let nonexistent_str = nonexistent.to_string_lossy().into_owned();

    assert!(
        store
            .save_memory(&NewMemory {
                scope: MemoryScope::Workspace,
                workspace_root: &nonexistent_str,
                content: "should fail",
                provenance: MemoryProvenance::User,
                approved_by_user: true,
                source_session_id: None,
            })
            .is_err()
    );
    assert!(store.find_memories(&nonexistent_str, None, 10).is_err());
    assert!(
        store
            .memories_for_prompt(&nonexistent_str, "anything", 2000)
            .is_err()
    );
    assert!(store.approve_memory(&nonexistent_str, "1234").is_err());
    assert!(store.delete_memory(&nonexistent_str, "1234").is_err());
}

#[test]
fn text_that_cannot_be_seen_is_removed() {
    // Bidi override, zero-width space, and tag characters that spell "hi".
    let raw = "use\u{202e} make\u{200b}\u{e0068}\u{e0069} test";
    assert_eq!(normalize_memory(raw).expect("normalize"), "use make test");
    assert!(normalize_memory("\u{200b}\u{feff}").is_err());
    // A key that an invisible character split is still recognised.
    let split = normalize_memory("sk-ant-api03-\u{200b}secretvalue1234567890").expect("normalize");
    assert_eq!(split, "[REDACTED]");
}

#[test]
fn normalize_memory_is_idempotent_under_redact_secrets() {
    let hex_plus_sk = format!("Build tip: {}sk-ant-api03-1234567890", "a".repeat(64));
    let inputs = [
        "Build tip: Bearer secret1234567890 Bearer moretext12345",
        "Use Bearer tok_abcdef123456 Bearer second_tok_987654 for auth",
        hex_plus_sk.as_str(),
        "sk-ant-api03-abcdefghijklmnopqrstuvwxyz1234567890 and Bearer xyz1234567890",
        "plain workspace build tip without secrets",
    ];
    for raw in inputs {
        let normalized = normalize_memory(raw).expect("normalize should succeed");
        let redacted_again = zeal_core::permissions::redact_secrets(&normalized);
        assert_eq!(
            redacted_again, normalized,
            "redact_secrets(normalize_memory({raw:?})) changed output"
        );
    }
}
