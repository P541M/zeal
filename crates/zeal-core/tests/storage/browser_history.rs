//! The opt-in history of the managed browser, per workspace.

use tempfile::TempDir;
use zeal_core::EventStore;

const DAY: i64 = 86_400;
const NOW: i64 = 1_000 * DAY;

fn titles(store: &EventStore, workspace: &str, query: &str) -> Vec<String> {
    store
        .browser_history(workspace, query, 30, NOW)
        .expect("history")
        .into_iter()
        .map(|entry| entry.title.expose().to_string())
        .collect()
}

#[test]
fn history_is_per_workspace_searchable_expires_and_survives_a_restart() {
    let dir = TempDir::new().expect("tempdir");
    let db = dir.path().join("zeal.db");
    let store = EventStore::open(&db).expect("db");
    let visit = |workspace: &str, url: &str, title: &str, at: i64| {
        store
            .record_browser_visit(workspace, url, title, 30, at)
            .expect("record");
    };
    visit("a", "https://old.test/x", "Expired", NOW - 31 * DAY);
    visit(
        "a",
        "https://docs.test/reset/abc123?token=s#f",
        "Docs",
        NOW - 2,
    );
    // Chromium uses the address as the title of a page without one.
    visit(
        "a",
        "http://localhost:3000/p?q=1",
        "localhost:3000/p?q=1",
        NOW - 1,
    );
    visit("b", "https://other.test/", "Other", NOW);
    visit("a", "about:blank", "Blank", NOW);

    assert_eq!(titles(&store, "a", ""), ["", "Docs"]);
    assert_eq!(titles(&store, "a", "DOC"), ["Docs"]);
    assert_eq!(titles(&store, "a", "localhost"), [""]);
    assert_eq!(titles(&store, "a", "https"), Vec::<String>::new());
    assert_eq!(titles(&store, "b", ""), ["Other"]);
    let all = store.browser_history("a", "", 30, NOW).expect("history");
    let origins: Vec<&str> = all.iter().map(|entry| entry.origin.expose()).collect();
    assert_eq!(origins, ["http://localhost:3000", "https://docs.test"]);

    drop(store);
    let store = EventStore::open(&db).expect("reopen");
    assert_eq!(titles(&store, "a", ""), ["", "Docs"]);

    // An id of another workspace deletes nothing.
    let docs = all[1].id;
    assert!(!store.delete_browser_visit("b", docs).expect("delete"));
    assert!(store.delete_browser_visit("a", docs).expect("delete"));
    assert_eq!(titles(&store, "a", ""), [""]);
    store.clear_browser_history("a").expect("clear");
    assert!(titles(&store, "a", "").is_empty());
    assert_eq!(titles(&store, "b", ""), ["Other"]);
}

#[test]
fn a_title_that_repeats_the_address_or_file_name_is_dropped() {
    let dir = TempDir::new().expect("tempdir");
    let store = EventStore::open(&dir.path().join("zeal.db")).expect("db");
    for (url, title, kept) in [
        (
            "https://xn--mnchen-3ya.de/reset/abc",
            "münchen.de/reset/abc",
            "",
        ),
        (
            "https://a.test/files/my%20id-abc.png?k=1",
            "my id-abc.png (800×600)",
            "",
        ),
        ("https://a.test/docs/", "Docs (2)", "Docs (2)"),
        ("https://a.test/", "a.test - Home", "a.test - Home"),
    ] {
        store
            .record_browser_visit("a", url, title, 30, NOW)
            .expect("record");
        assert_eq!(titles(&store, "a", "")[0], kept, "{title}");
    }
}

#[test]
fn a_deletion_that_fails_is_an_error_and_keeps_the_history() {
    let dir = TempDir::new().expect("tempdir");
    let db = dir.path().join("zeal.db");
    let store = EventStore::open(&db).expect("db");
    store
        .record_browser_visit("a", "https://a.test/", "A", 30, NOW)
        .expect("record");
    rusqlite::Connection::open(&db)
        .and_then(|conn| {
            conn.execute_batch(
                "CREATE TRIGGER keep BEFORE DELETE ON browser_history
                 BEGIN SELECT RAISE(ABORT, 'no'); END;",
            )
        })
        .expect("trigger");
    assert!(store.clear_browser_history("a").is_err());
    assert_eq!(titles(&store, "a", ""), ["A"]);
}
