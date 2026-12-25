use rusqlite::Connection;
use std::process::Command;
use std::sync::Arc;
use tempfile::TempDir;
use zeal_core::{BackendRegistry, CommandOutcome, CoreEngine, EventStore, ZealConfig};
use zeal_protocol::{BackendKind, ClientCommand, MentionSuggestionKind, ServerEvent};

fn echo_engine(state_dir: &TempDir) -> (Arc<CoreEngine>, Arc<EventStore>) {
    let store = Arc::new(EventStore::open(&state_dir.path().join("zeal.db")).expect("open store"));
    let engine = Arc::new(CoreEngine::with_shared_store(
        Arc::clone(&store),
        ZealConfig::default(),
        state_dir.path().to_path_buf(),
        BackendRegistry::echo_only(),
        BackendKind::Echo,
    ));
    (engine, store)
}

#[tokio::test]
async fn search_sessions_finds_title_and_message_text_and_sanitizes_fts_syntax() {
    let state_dir = TempDir::new().expect("state dir");
    let ws_dir = TempDir::new().expect("ws dir");
    let ws_str = ws_dir.path().to_string_lossy().into_owned();
    let (engine, store) = echo_engine(&state_dir);

    let s1 = store
        .create_session(&ws_str, Some("Composer layout refactor"))
        .expect("create s1");
    store
        .append_event(
            &s1.id,
            None,
            &ServerEvent::UserMessage {
                content: "Please add fuzzy mention autocomplete".to_string(),
            },
        )
        .expect("append user 1");
    store
        .append_event(
            &s1.id,
            None,
            &ServerEvent::TokenDelta {
                text: "Added popover with key ".to_string(),
            },
        )
        .expect("append delta 1");
    store
        .append_event(
            &s1.id,
            None,
            &ServerEvent::TokenDelta {
                text: "sk-ant-api03-SECRETTOKEN1234567890abcdefghij".to_string(),
            },
        )
        .expect("append delta 2");
    store
        .append_event(&s1.id, None, &ServerEvent::TurnCompleted)
        .expect("append turn completed 1");

    let s2 = store
        .create_session(&ws_str, Some("Database migration notes"))
        .expect("create s2");
    store
        .append_event(
            &s2.id,
            None,
            &ServerEvent::UserMessage {
                content: "Backfill zebra telemetry index".to_string(),
            },
        )
        .expect("append user 2");

    // Title search via CoreEngine.
    let title_res = engine
        .handle_command(
            ClientCommand::SearchSessions {
                query: "Composer".to_string(),
                limit: 10,
            },
            true,
        )
        .await
        .expect("search title");
    let CommandOutcome::Direct(ServerEvent::SessionSearchResults { matches, .. }) = title_res
    else {
        panic!("expected SessionSearchResults, got {title_res:?}");
    };
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].session_id, s1.id);
    assert_eq!(matches[0].title, "Composer layout refactor");

    // Message body search.
    let body_matches = store.search_sessions("zebra", 10).expect("search body");
    assert_eq!(body_matches.len(), 1);
    assert_eq!(body_matches[0].session_id, s2.id);
    assert!(
        body_matches[0]
            .snippet
            .to_ascii_lowercase()
            .contains("zebra"),
        "expected snippet to include matched term, got {:?}",
        body_matches[0].snippet
    );

    // Assistant streamed text is indexed at TurnCompleted, with secrets redacted.
    let assistant_matches = store
        .search_sessions("popover", 10)
        .expect("search assistant");
    assert_eq!(assistant_matches.len(), 1);
    assert_eq!(assistant_matches[0].session_id, s1.id);
    assert!(
        !assistant_matches[0]
            .snippet
            .contains("SECRETTOKEN1234567890"),
        "snippet leaked raw secret: {:?}",
        assistant_matches[0].snippet
    );
    let secret_matches = store
        .search_sessions("SECRETTOKEN1234567890", 10)
        .expect("search secret");
    assert!(
        secret_matches.is_empty(),
        "raw secret must not be indexed in session_messages_fts: {secret_matches:?}"
    );

    // FTS5 syntax characters must never throw a SQLite syntax error.
    for tricky in [
        "foo:bar -baz* \"unclosed",
        "OR AND NOT () * \"\" :",
        "***",
        "\"\"",
    ] {
        let res = store.search_sessions(tricky, 10);
        assert!(
            res.is_ok(),
            "search_sessions failed on syntax query {tricky:?}: {res:?}"
        );
    }

    // Empty query returns latest sessions.
    let all = store.search_sessions("   ", 10).expect("empty query");
    assert_eq!(all.len(), 2);
}

#[tokio::test]
async fn resolve_mention_query_matches_files_symbols_git_and_excludes_secrets() {
    let ws = TempDir::new().expect("ws");
    std::fs::create_dir_all(ws.path().join("src")).expect("mkdir src");
    std::fs::create_dir_all(ws.path().join(".git")).expect("mkdir .git");
    std::fs::create_dir_all(ws.path().join(".zeal")).expect("mkdir .zeal");
    std::fs::create_dir_all(ws.path().join("certs")).expect("mkdir certs");

    std::fs::write(
        ws.path().join("src/composer.rs"),
        "pub fn render_composer() -> &'static str { \"ok\" }\n",
    )
    .expect("write composer.rs");
    std::fs::write(ws.path().join(".env"), "API_KEY=secret\n").expect("write .env");
    std::fs::write(ws.path().join(".env.local"), "TOKEN=secret\n").expect("write .env.local");
    std::fs::write(ws.path().join(".git/config"), "[core]\n").expect("write .git/config");
    std::fs::write(ws.path().join(".zeal/config.toml"), "").expect("write .zeal/config.toml");
    std::fs::write(ws.path().join("certs/server.pem"), "PEM").expect("write server.pem");
    std::fs::write(ws.path().join("certs/private.key"), "KEY").expect("write private.key");

    let state_dir = TempDir::new().expect("state dir");
    let (engine, store) = echo_engine(&state_dir);
    let session = store
        .create_session(&ws.path().to_string_lossy(), Some("mentions test"))
        .expect("create session");

    async fn resolve(
        engine: &CoreEngine,
        session_id: &str,
        query: &str,
        limit: u32,
    ) -> Vec<zeal_protocol::MentionSuggestion> {
        let out = engine
            .handle_command(
                ClientCommand::ResolveMentionQuery {
                    session_id: session_id.to_string(),
                    query: query.to_string(),
                    limit,
                },
                true,
            )
            .await
            .expect("resolve mentions");
        let CommandOutcome::Direct(ServerEvent::MentionSuggestions { items, .. }) = out else {
            panic!("expected MentionSuggestions, got {out:?}");
        };
        items
    }

    // File match.
    let comp = resolve(&engine, &session.id, "comp", 20).await;
    assert!(
        comp.iter()
            .any(|m| m.kind == MentionSuggestionKind::File && m.label == "src/composer.rs"),
        "expected src/composer.rs in {comp:?}"
    );

    // Symbol match.
    let syms = resolve(&engine, &session.id, "render_composer", 20).await;
    assert!(
        syms.iter().any(|m| {
            m.kind == MentionSuggestionKind::Symbol && m.insert_text == "@symbol:render_composer"
        }),
        "expected @symbol:render_composer in {syms:?}"
    );

    // Built-in Git mentions.
    let git_items = resolve(&engine, &session.id, "git-", 20).await;
    let inserts: Vec<&str> = git_items.iter().map(|m| m.insert_text.as_str()).collect();
    for expected in ["@git-diff", "@git-staged", "@git-branch"] {
        assert!(
            inserts.contains(&expected),
            "expected {expected} in {inserts:?}"
        );
    }

    // Protected paths must never leak.
    for query in [".env", ".git", ".zeal", "pem", "key"] {
        let items = resolve(&engine, &session.id, query, 50).await;
        for item in &items {
            if matches!(
                item.kind,
                MentionSuggestionKind::File | MentionSuggestionKind::Folder
            ) {
                let lower = item.label.to_ascii_lowercase();
                assert!(
                    !lower.contains(".env")
                        && !lower.contains(".git")
                        && !lower.contains(".zeal")
                        && !lower.ends_with(".pem")
                        && !lower.ends_with(".key"),
                    "protected path leaked for query {query:?}: {item:?}"
                );
            }
        }
    }
}

#[tokio::test]
async fn get_workspace_info_returns_hostname_and_git_branch() {
    let state_dir = TempDir::new().expect("state dir");
    let plain_dir = TempDir::new().expect("plain dir");
    let repo_dir = TempDir::new().expect("repo dir");
    let (engine, _store) = echo_engine(&state_dir);

    let init = Command::new("git")
        .args(["init", "-b", "feature-gui"])
        .current_dir(repo_dir.path())
        .output()
        .expect("git init");
    assert!(
        init.status.success(),
        "git init failed: {}",
        String::from_utf8_lossy(&init.stderr)
    );

    let repo_res = engine
        .handle_command(
            ClientCommand::GetWorkspaceInfo {
                workspace_root: repo_dir.path().to_string_lossy().into_owned(),
            },
            true,
        )
        .await
        .expect("repo workspace info");
    let CommandOutcome::Direct(ServerEvent::WorkspaceInfo {
        hostname,
        git_branch,
        is_git_repo,
        ..
    }) = repo_res
    else {
        panic!("expected WorkspaceInfo, got {repo_res:?}");
    };
    assert!(!hostname.trim().is_empty());
    assert!(is_git_repo);
    assert_eq!(git_branch.as_deref(), Some("feature-gui"));

    let plain_res = engine
        .handle_command(
            ClientCommand::GetWorkspaceInfo {
                workspace_root: plain_dir.path().to_string_lossy().into_owned(),
            },
            true,
        )
        .await
        .expect("plain workspace info");
    let CommandOutcome::Direct(ServerEvent::WorkspaceInfo {
        hostname: plain_host,
        git_branch: plain_branch,
        is_git_repo: plain_is_git,
        ..
    }) = plain_res
    else {
        panic!("expected WorkspaceInfo, got {plain_res:?}");
    };
    assert!(!plain_host.trim().is_empty());
    assert!(!plain_is_git);
    assert_eq!(plain_branch, None);
}

#[test]
fn migration_from_v5_backfills_session_messages_fts() {
    let dir = TempDir::new().expect("dir");
    let ws = TempDir::new().expect("ws");
    let db_path = dir.path().join("zeal.db");
    let ws_str = ws.path().to_string_lossy().into_owned();

    let sid = {
        let store = EventStore::open(&db_path).expect("open 1");
        let s = store
            .create_session(&ws_str, Some("Legacy backfill session"))
            .expect("create");
        store
            .append_event(
                &s.id,
                None,
                &ServerEvent::UserMessage {
                    content: "Historical prompt about orbital mechanics".to_string(),
                },
            )
            .expect("append user");
        store
            .append_event(
                &s.id,
                None,
                &ServerEvent::TokenDelta {
                    text: "Assistant reply mentions perihelion".to_string(),
                },
            )
            .expect("append delta");
        store
            .append_event(&s.id, None, &ServerEvent::TurnCompleted)
            .expect("append complete");
        s.id
    };

    // Simulate a v5 database by dropping session_messages_fts and downgrading user_version.
    {
        let conn = Connection::open(&db_path).expect("raw open");
        conn.execute_batch(
            "DROP TABLE IF EXISTS session_messages_fts;
             PRAGMA user_version = 5;",
        )
        .expect("downgrade to v5");
    }

    let store = EventStore::open(&db_path).expect("migrate v5 -> v6");
    let conn = Connection::open(&db_path).expect("verify version");
    let ver: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .expect("version");
    assert_eq!(ver, 7);

    assert_eq!(
        store.search_sessions("orbital", 10).expect("search user")[0].session_id,
        sid
    );
    assert_eq!(
        store
            .search_sessions("perihelion", 10)
            .expect("search assistant")[0]
            .session_id,
        sid
    );
    assert_eq!(
        store.search_sessions("Legacy", 10).expect("search title")[0].session_id,
        sid
    );
}

#[tokio::test]
async fn resolve_mention_query_keeps_pinned_protected_globs_when_untrusted() {
    let state_dir = TempDir::new().expect("state dir");
    let ws = TempDir::new().expect("ws dir");
    std::fs::create_dir_all(ws.path().join("secrets")).expect("mkdir secrets");
    std::fs::create_dir_all(ws.path().join("src")).expect("mkdir src");
    std::fs::create_dir_all(ws.path().join(".zeal")).expect("mkdir .zeal");
    std::fs::write(ws.path().join("secrets/internal.txt"), "top secret\n").expect("write secret");
    std::fs::write(ws.path().join("src/app.rs"), "pub fn run() {}\n").expect("write app.rs");
    std::fs::write(
        ws.path().join(".zeal/config.toml"),
        "[permissions]\nprotected_globs = [\"secrets/**\"]\n",
    )
    .expect("write untrusted config");

    let (engine, store) = echo_engine(&state_dir);
    let ws_str = ws.path().to_string_lossy().into_owned();
    let session = store
        .create_session(&ws_str, Some("Pinned globs check"))
        .expect("create session");

    // Record a checkpoint pinning `secrets/**` as a previously active protected glob.
    store
        .insert_checkpoint(&zeal_core::NewCheckpoint {
            session_id: &session.id,
            turn_seq: 1,
            kind: zeal_protocol::CheckpointKind::Turn,
            shadow_repo_path: "",
            shadow_commit_oid: "0000000",
            tree_oid: "0000000",
            skipped_files: 0,
            skipped_paths: &[],
            protected_globs: &["secrets/**".to_string()],
            summary: "pin secrets glob",
        })
        .expect("insert checkpoint");

    let out = engine
        .handle_command(
            ClientCommand::ResolveMentionQuery {
                session_id: session.id.clone(),
                query: "internal".to_string(),
                limit: 20,
            },
            true,
        )
        .await
        .expect("resolve mention");
    let CommandOutcome::Direct(ServerEvent::MentionSuggestions { items, .. }) = out else {
        panic!("expected MentionSuggestions, got {out:?}");
    };
    assert!(
        items
            .iter()
            .all(|i| !i.label.to_ascii_lowercase().contains("internal.txt")),
        "pinned protected glob leaked file suggestion: {items:?}"
    );
}

#[tokio::test]
async fn mentions_normalize_backslashes_and_handle_empty_symbol_prefix() {
    let state_dir = TempDir::new().expect("state dir");
    let ws = TempDir::new().expect("ws dir");
    std::fs::create_dir_all(ws.path().join("src")).expect("mkdir src");
    std::fs::write(ws.path().join("src/composer.rs"), "pub fn build() {}\n")
        .expect("write composer.rs");

    let (engine, store) = echo_engine(&state_dir);
    let session = store
        .create_session(&ws.path().to_string_lossy(), Some("Slash/symbol test"))
        .expect("create session");

    let bs = engine
        .handle_command(
            ClientCommand::ResolveMentionQuery {
                session_id: session.id.clone(),
                query: "src\\comp".to_string(),
                limit: 20,
            },
            true,
        )
        .await
        .expect("backslash query");
    let CommandOutcome::Direct(ServerEvent::MentionSuggestions { items, .. }) = bs else {
        panic!("expected MentionSuggestions, got {bs:?}");
    };
    assert!(
        items.iter().any(|i| i.label == "src/composer.rs"),
        "expected backslash query to match src/composer.rs: {items:?}"
    );

    let sym = engine
        .handle_command(
            ClientCommand::ResolveMentionQuery {
                session_id: session.id,
                query: "symbol:".to_string(),
                limit: 20,
            },
            true,
        )
        .await
        .expect("empty symbol query");
    let CommandOutcome::Direct(ServerEvent::MentionSuggestions { items, .. }) = sym else {
        panic!("expected MentionSuggestions, got {sym:?}");
    };
    assert!(
        items
            .iter()
            .any(|i| i.kind == MentionSuggestionKind::Builtin && i.insert_text == "@symbol:"),
        "expected Builtin @symbol: hint in {items:?}"
    );
}

#[test]
fn search_sessions_redacts_titles_and_separates_tool_split_tokens() {
    let dir = TempDir::new().expect("dir");
    let ws = TempDir::new().expect("ws");
    let store = EventStore::open(&dir.path().join("zeal.db")).expect("open store");
    let s = store
        .create_session(
            &ws.path().to_string_lossy(),
            Some("Debug sk-ant-api03-TITLESECRET1234567890abcdef"),
        )
        .expect("create session");

    store
        .append_event(
            &s.id,
            None,
            &ServerEvent::UserMessage {
                content: "check split words".to_string(),
            },
        )
        .expect("user");
    store
        .append_event(
            &s.id,
            None,
            &ServerEvent::TokenDelta {
                text: "alpha".to_string(),
            },
        )
        .expect("d1");
    store
        .append_event(
            &s.id,
            None,
            &ServerEvent::ToolCallStarted {
                call_id: "c1".to_string(),
                tool_name: "read_file".to_string(),
                input_summary: "a.rs".to_string(),
            },
        )
        .expect("tool");
    store
        .append_event(
            &s.id,
            None,
            &ServerEvent::TokenDelta {
                text: "omega".to_string(),
            },
        )
        .expect("d2");
    store
        .append_event(&s.id, None, &ServerEvent::TurnCompleted)
        .expect("done");

    let empty_q = store.search_sessions("", 10).expect("empty query");
    assert!(
        !empty_q[0].title.contains("TITLESECRET1234567890"),
        "title leaked secret on empty query: {:?}",
        empty_q[0].title
    );
    let fts_q = store.search_sessions("Debug", 10).expect("fts query");
    assert!(
        !fts_q[0].title.contains("TITLESECRET1234567890"),
        "title leaked secret on FTS query: {:?}",
        fts_q[0].title
    );

    // Words separated by a tool call must remain independently searchable.
    assert_eq!(store.search_sessions("omega", 10).expect("omega").len(), 1);
    assert_eq!(store.search_sessions("alpha", 10).expect("alpha").len(), 1);
}
