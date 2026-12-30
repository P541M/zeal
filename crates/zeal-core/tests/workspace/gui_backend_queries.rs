use crate::git;
use rusqlite::Connection;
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

    git::run_git(repo_dir.path(), &["init", "-b", "feature-gui"]);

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
    assert_eq!(ver, 18);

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
                target: Some("a.rs".to_string()),
                detail: None,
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

#[tokio::test]
async fn reasoning_effort_persists_and_clears_to_null() {
    let state_dir = TempDir::new().expect("state dir");
    let ws_dir = TempDir::new().expect("ws dir");
    let ws_str = ws_dir.path().to_string_lossy().into_owned();
    let (engine, store) = echo_engine(&state_dir);

    let created = engine
        .handle_command(
            ClientCommand::CreateSession {
                account: None,
                workspace_root: ws_str,
                title: Some("Effort test".to_string()),
                backend: Some(BackendKind::Native),
                model: Some("gemini/gemini-2.5-pro".to_string()),
                autonomy_mode: None,
                acp_agent: None,
                reasoning_effort: Some("high".to_string()),
            },
            true,
        )
        .await
        .expect("create session");
    let CommandOutcome::Accepted {
        session_id: Some(sid),
    } = created
    else {
        panic!("expected Accepted with session_id, got {created:?}");
    };
    assert_eq!(
        store
            .get_session(&sid)
            .expect("get")
            .reasoning_effort
            .as_deref(),
        Some("high")
    );

    // Update to xhigh.
    let updated = engine
        .handle_command(
            ClientCommand::SetSessionBackend {
                session_id: sid.clone(),
                backend: BackendKind::Native,
                model: Some("gemini/gemini-2.5-pro".to_string()),
                acp_agent: None,
                reasoning_effort: Some("xhigh".to_string()),
            },
            true,
        )
        .await
        .expect("update xhigh");
    assert!(matches!(updated, CommandOutcome::Accepted { .. }));
    assert_eq!(
        store
            .get_session(&sid)
            .expect("get")
            .reasoning_effort
            .as_deref(),
        Some("xhigh")
    );

    // Switch to non-reasoning model with None must clear to NULL.
    let cleared = engine
        .handle_command(
            ClientCommand::SetSessionBackend {
                session_id: sid.clone(),
                backend: BackendKind::Native,
                model: Some("openai/gpt-4o".to_string()),
                acp_agent: None,
                reasoning_effort: None,
            },
            true,
        )
        .await
        .expect("clear effort");
    assert!(matches!(cleared, CommandOutcome::Accepted { .. }));
    assert_eq!(store.get_session(&sid).expect("get").reasoning_effort, None);
    let summary = store
        .list_sessions()
        .expect("list")
        .into_iter()
        .find(|s| s.id == sid)
        .expect("summary")
        .to_summary();
    assert_eq!(summary.reasoning_effort, None);
}

#[tokio::test]
async fn settings_snapshot_includes_available_backends() {
    let state_dir = TempDir::new().expect("state dir");
    let config_dir = TempDir::new().expect("config dir");
    let store = Arc::new(EventStore::open(&state_dir.path().join("zeal.db")).expect("open store"));
    let secrets = Arc::new(zeal_llm::InMemorySecretStore::new());
    let engine = Arc::new(
        CoreEngine::with_shared_store(
            Arc::clone(&store),
            ZealConfig::default(),
            state_dir.path().to_path_buf(),
            BackendRegistry::echo_only(),
            BackendKind::Echo,
        )
        .with_extensions(config_dir.path().to_path_buf(), secrets),
    );
    let res = engine
        .handle_command(ClientCommand::GetSettings, true)
        .await
        .expect("get settings");
    let CommandOutcome::Direct(ServerEvent::SettingsSnapshot {
        available_backends, ..
    }) = res
    else {
        panic!("expected SettingsSnapshot, got {res:?}");
    };
    assert!(
        available_backends
            .iter()
            .any(|b| b.backend == BackendKind::Claude && b.acp_agent.is_none()),
        "expected Claude CLI entry in available_backends: {available_backends:?}"
    );
    assert!(
        available_backends
            .iter()
            .any(|b| b.backend == BackendKind::Codex && b.acp_agent.is_none()),
        "expected Codex CLI entry in available_backends: {available_backends:?}"
    );
    assert!(
        available_backends
            .iter()
            .any(|b| b.backend == BackendKind::Acp && b.acp_agent.as_deref() == Some("agy")),
        "expected ACP agy entry in available_backends: {available_backends:?}"
    );
}

#[tokio::test]
async fn set_session_backend_rejected_while_turn_running() {
    use std::future::Future;
    use std::pin::Pin;
    use tokio::sync::{Notify, mpsc};
    use tokio_util::sync::CancellationToken;
    use zeal_agents::{
        AgentBackend, AgentError, BackendEvent, BackendTurnRequest, ChildPidCallback,
        PermissionCallback,
    };

    struct BlockingBackend {
        started: Arc<Notify>,
        release: Arc<Notify>,
    }
    impl AgentBackend for BlockingBackend {
        fn kind(&self) -> BackendKind {
            BackendKind::Echo
        }
        fn run_turn<'a>(
            &'a self,
            _req: BackendTurnRequest,
            _event_tx: mpsc::Sender<BackendEvent>,
            _on_permission: PermissionCallback,
            _on_spawn: Option<ChildPidCallback>,
            cancel: CancellationToken,
        ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>> {
            let started = Arc::clone(&self.started);
            let release = Arc::clone(&self.release);
            Box::pin(async move {
                started.notify_one();
                tokio::select! {
                    () = cancel.cancelled() => Err(AgentError::Cancelled),
                    () = release.notified() => Ok(()),
                }
            })
        }
    }

    let state_dir = TempDir::new().expect("state dir");
    let ws_dir = TempDir::new().expect("ws dir");
    let store = Arc::new(EventStore::open(&state_dir.path().join("zeal.db")).expect("open store"));
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let mut reg = BackendRegistry::new();
    reg.register(Arc::new(BlockingBackend {
        started: Arc::clone(&started),
        release: Arc::clone(&release),
    }));
    let engine = Arc::new(CoreEngine::with_shared_store(
        Arc::clone(&store),
        ZealConfig::default(),
        state_dir.path().to_path_buf(),
        reg,
        BackendKind::Echo,
    ));

    let session = store
        .create_session(&ws_dir.path().to_string_lossy(), Some("Busy"))
        .expect("create");
    engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: session.id.clone(),
                content: "work".to_string(),
            },
            true,
        )
        .await
        .expect("send");
    started.notified().await;

    let res = engine
        .handle_command(
            ClientCommand::SetSessionBackend {
                session_id: session.id.clone(),
                backend: BackendKind::Echo,
                model: Some("other".to_string()),
                acp_agent: None,
                reasoning_effort: Some("high".to_string()),
            },
            true,
        )
        .await
        .expect("set backend");
    assert!(
        matches!(res, CommandOutcome::Rejected { .. }),
        "expected Rejected while turn active, got {res:?}"
    );

    release.notify_one();
}

#[tokio::test]
async fn pending_checkout_never_falls_back() {
    use tokio::sync::oneshot;
    use zeal_protocol::{ChangeAttribution, CheckoutMode, SessionChangesStatus};

    let state_dir = TempDir::new().expect("state dir");
    let repo_dir = TempDir::new().expect("repo dir");
    git::run_git(repo_dir.path(), &["init"]);
    git::run_git(repo_dir.path(), &["config", "core.autocrlf", "false"]);
    std::fs::write(repo_dir.path().join("README.md"), "init\n").expect("write readme");
    git::run_git(repo_dir.path(), &["add", "-A"]);
    git::run_git(repo_dir.path(), &["commit", "-m", "initial"]);

    // Put a unique uncommitted file in the original local checkout.
    let local_only = "local_only_marker.rs";
    std::fs::write(repo_dir.path().join(local_only), "fn local() {}\n").expect("write local");
    std::fs::write(repo_dir.path().join(".env.local"), "SECRET=1\n").expect("write secret");

    let (engine, store) = echo_engine(&state_dir);
    let session = store
        .create_session(&repo_dir.path().to_string_lossy(), Some("Checkout test"))
        .expect("create session");

    // 1. Unprivileged caller must be rejected.
    let denied = engine
        .handle_command(
            ClientCommand::GetSessionChanges {
                session_id: session.id.clone(),
                generation: 1,
                path: None,
            },
            false,
        )
        .await
        .expect("unprivileged call");
    assert!(
        matches!(denied, CommandOutcome::Rejected { .. }),
        "expected Rejected for unprivileged caller, got {denied:?}"
    );

    // 2. Delay worktree confirmation using channels, then fail it.
    let (entered_tx, entered_rx) = oneshot::channel::<()>();
    let (release_tx, release_rx) = oneshot::channel::<Result<(), String>>();
    let entered = Arc::new(tokio::sync::Mutex::new(Some(entered_tx)));
    let release = Arc::new(tokio::sync::Mutex::new(Some(release_rx)));
    engine.set_create_worktree_hook(Arc::new(move |_sid| {
        let entered = Arc::clone(&entered);
        let release = Arc::clone(&release);
        Box::pin(async move {
            if let Some(tx) = entered.lock().await.take() {
                let _ = tx.send(());
            }
            match release.lock().await.take() {
                Some(rx) => rx.await.unwrap_or_else(|_| Err("dropped".to_string())),
                None => Err("already consumed".to_string()),
            }
        })
    }));

    let eng_wt = Arc::clone(&engine);
    let sid_wt = session.id.clone();
    let create_task = tokio::spawn(async move {
        eng_wt
            .handle_command(
                ClientCommand::CreateWorktree {
                    session_id: sid_wt,
                    label: Some("delayed".to_string()),
                    base: None,
                },
                true,
            )
            .await
    });

    entered_rx.await.expect("create worktree entered hook");

    // While pending, query must return Pending with no local files.
    let pending = engine
        .handle_command(
            ClientCommand::GetSessionChanges {
                session_id: session.id.clone(),
                generation: 2,
                path: None,
            },
            true,
        )
        .await
        .expect("pending query");
    let CommandOutcome::Direct(ServerEvent::SessionChanges { status, .. }) = pending else {
        panic!("expected SessionChanges, got {pending:?}");
    };
    assert!(
        matches!(status, SessionChangesStatus::Pending { .. }),
        "expected Pending, got {status:?}"
    );
    let paths: Vec<String> = match status {
        SessionChangesStatus::Summary { files, .. } => files.into_iter().map(|f| f.path).collect(),
        _ => Vec::new(),
    };
    assert!(!paths.contains(&local_only.to_string()));

    let branch_pending = engine
        .handle_command(
            ClientCommand::GetBranchChanges {
                session_id: session.id.clone(),
                generation: 20,
                branch: None,
                base: None,
                file: None,
            },
            true,
        )
        .await
        .expect("pending branch query");
    let CommandOutcome::Direct(ServerEvent::BranchChanges {
        status: branch_status,
        ..
    }) = branch_pending
    else {
        panic!("expected BranchChanges, got {branch_pending:?}");
    };
    assert!(
        matches!(branch_status, SessionChangesStatus::Pending { .. }),
        "expected Pending for branch query, got {branch_status:?}"
    );

    // Now fail worktree creation.
    release_tx
        .send(Err("simulated worktree failure".to_string()))
        .expect("send fail");
    let create_out = create_task.await.expect("join").expect("create result");
    assert!(matches!(create_out, CommandOutcome::Rejected { .. }));

    // While failed, query must return Unavailable with zero local files.
    let failed = engine
        .handle_command(
            ClientCommand::GetSessionChanges {
                session_id: session.id.clone(),
                generation: 3,
                path: None,
            },
            true,
        )
        .await
        .expect("failed query");
    let CommandOutcome::Direct(ServerEvent::SessionChanges { status, .. }) = failed else {
        panic!("expected SessionChanges, got {failed:?}");
    };
    assert!(
        matches!(status, SessionChangesStatus::Unavailable { .. }),
        "expected Unavailable, got {status:?}"
    );
    let paths: Vec<String> = match status {
        SessionChangesStatus::Summary { files, .. } => files.into_iter().map(|f| f.path).collect(),
        _ => Vec::new(),
    };
    assert!(!paths.contains(&local_only.to_string()));

    // 3. A fresh confirmed local session returns its real branch, path, and local file.
    let local_session = store
        .create_session(&repo_dir.path().to_string_lossy(), Some("Local confirmed"))
        .expect("create local session");

    // Before first execution, origin is unknown (no baseline yet).
    let before = engine
        .handle_command(
            ClientCommand::GetSessionChanges {
                session_id: local_session.id.clone(),
                generation: 4,
                path: None,
            },
            true,
        )
        .await
        .expect("before turn");
    let CommandOutcome::Direct(ServerEvent::SessionChanges {
        checkout, status, ..
    }) = before
    else {
        panic!("expected SessionChanges, got {before:?}");
    };
    assert_eq!(checkout.mode, CheckoutMode::Local);
    assert!(checkout.branch.is_some());
    assert!(checkout.path.is_some());
    assert!(!checkout.baseline_known);
    let SessionChangesStatus::Summary { files, .. } = status else {
        panic!("expected Summary, got {status:?}");
    };
    assert!(!files.iter().any(|f| f.path.contains(".env")));
    let marker = files
        .iter()
        .find(|f| f.path == local_only)
        .expect("local marker");
    assert_eq!(marker.attribution, ChangeAttribution::OriginUnknown);

    // Run a turn so the baseline is captured before execution.
    let mut rx = engine.subscribe_broadcast();
    engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: local_session.id.clone(),
                content: "hello".to_string(),
            },
            true,
        )
        .await
        .expect("send message");
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            if let Ok(env) = rx.recv().await
                && env.session_id == local_session.id
                && matches!(env.event, ServerEvent::TurnCompleted)
            {
                break;
            }
        }
    })
    .await
    .expect("turn completed");

    // Reopen SQLite store: pre-existing dirty file stays AlreadyChanged, secret absent from DB.
    let reopened = EventStore::open(&state_dir.path().join("zeal.db")).expect("reopen store");
    let reopened_engine = CoreEngine::with_shared_store(
        Arc::new(reopened),
        ZealConfig::default(),
        state_dir.path().to_path_buf(),
        BackendRegistry::echo_only(),
        BackendKind::Echo,
    );
    let after = reopened_engine
        .handle_command(
            ClientCommand::GetSessionChanges {
                session_id: local_session.id.clone(),
                generation: 5,
                path: None,
            },
            true,
        )
        .await
        .expect("after reopen");
    let CommandOutcome::Direct(ServerEvent::SessionChanges {
        checkout, status, ..
    }) = after
    else {
        panic!("expected SessionChanges, got {after:?}");
    };
    assert!(checkout.baseline_known);
    let SessionChangesStatus::Summary { files, .. } = status else {
        panic!("expected Summary, got {status:?}");
    };
    let marker = files
        .iter()
        .find(|f| f.path == local_only)
        .expect("local marker");
    assert_eq!(marker.attribution, ChangeAttribution::AlreadyChanged);

    // Add a new file after baseline -> ChangedDuringSession.
    std::fs::write(repo_dir.path().join("after_turn.rs"), "fn after() {}\n").expect("write after");
    let added = reopened_engine
        .handle_command(
            ClientCommand::GetSessionChanges {
                session_id: local_session.id.clone(),
                generation: 6,
                path: None,
            },
            true,
        )
        .await
        .expect("after new file");
    let CommandOutcome::Direct(ServerEvent::SessionChanges { status, .. }) = added else {
        panic!("expected SessionChanges, got {added:?}");
    };
    let SessionChangesStatus::Summary { files, .. } = status else {
        panic!("expected Summary, got {status:?}");
    };
    let new_file = files
        .iter()
        .find(|f| f.path == "after_turn.rs")
        .expect("after_turn.rs");
    assert_eq!(
        new_file.attribution,
        ChangeAttribution::ChangedDuringSession
    );

    // Check raw SQLite baseline never stored .env.local.
    let conn = Connection::open(state_dir.path().join("zeal.db")).expect("raw sqlite");
    let json: String = conn
        .query_row(
            "SELECT dirty_paths_json FROM session_checkout_baselines WHERE session_id = ?1",
            rusqlite::params![local_session.id],
            |row| row.get(0),
        )
        .expect("baseline row");
    assert!(json.contains(local_only), "baseline missing marker: {json}");
    assert!(
        !json.contains(".env"),
        "baseline leaked secret path: {json}"
    );

    // Changing branch/HEAD invalidates attribution -> OriginUnknown.
    git::run_git(repo_dir.path(), &["checkout", "-b", "other-branch"]);
    let switched = reopened_engine
        .handle_command(
            ClientCommand::GetSessionChanges {
                session_id: local_session.id.clone(),
                generation: 7,
                path: None,
            },
            true,
        )
        .await
        .expect("after branch switch");
    let CommandOutcome::Direct(ServerEvent::SessionChanges {
        checkout, status, ..
    }) = switched
    else {
        panic!("expected SessionChanges, got {switched:?}");
    };
    assert!(!checkout.baseline_known);
    let SessionChangesStatus::Summary { files, .. } = status else {
        panic!("expected Summary, got {status:?}");
    };
    let marker = files
        .iter()
        .find(|f| f.path == local_only)
        .expect("local marker");
    assert_eq!(marker.attribution, ChangeAttribution::OriginUnknown);

    // Deleting the session clears its checkout baseline rows.
    let reopen_store = EventStore::open(&state_dir.path().join("zeal.db")).expect("reopen store");
    reopen_store
        .delete_session(&local_session.id)
        .expect("delete session");
    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM session_checkout_baselines WHERE session_id = ?1",
            rusqlite::params![local_session.id],
            |row| row.get(0),
        )
        .expect("count baseline");
    assert_eq!(count, 0);
}

#[tokio::test]
async fn branch_changes_are_separate_from_the_working_tree() {
    use zeal_protocol::{BranchFileRequest, ChangeAttribution, SessionChangesStatus};

    let state_dir = TempDir::new().expect("state dir");
    let repo_dir = TempDir::new().expect("repo dir");
    let root = repo_dir.path();
    git::run_git(root, &["init", "-b", "main"]);
    git::run_git(root, &["config", "core.autocrlf", "false"]);
    std::fs::write(root.join("base.txt"), "base\n").expect("write base");
    git::run_git(root, &["add", "-A"]);
    git::run_git(root, &["commit", "-m", "initial"]);

    git::run_git(root, &["checkout", "-b", "feature"]);
    std::fs::write(root.join("committed.txt"), "from branch\n").expect("write committed");
    git::run_git(root, &["add", "committed.txt"]);
    git::run_git(root, &["commit", "-m", "feature commit"]);

    std::fs::write(root.join("dirty.txt"), "uncommitted\n").expect("write dirty");

    let (engine, store) = echo_engine(&state_dir);
    let session = store
        .create_session(&root.to_string_lossy(), Some("Branch review test"))
        .expect("create session");

    // 1. Unprivileged caller is rejected.
    let denied = engine
        .handle_command(
            ClientCommand::GetBranchChanges {
                session_id: session.id.clone(),
                generation: 1,
                branch: None,
                base: None,
                file: None,
            },
            false,
        )
        .await
        .expect("unprivileged call");
    assert!(
        matches!(denied, CommandOutcome::Rejected { .. }),
        "expected Rejected for unprivileged caller, got {denied:?}"
    );

    // 2. Working tree and branch queries return different files on the same session.
    let wt_out = engine
        .handle_command(
            ClientCommand::GetSessionChanges {
                session_id: session.id.clone(),
                generation: 2,
                path: None,
            },
            true,
        )
        .await
        .expect("working tree query");
    let CommandOutcome::Direct(ServerEvent::SessionChanges {
        status: SessionChangesStatus::Summary {
            files: wt_files, ..
        },
        ..
    }) = wt_out
    else {
        panic!("expected SessionChanges summary");
    };
    assert_eq!(
        wt_files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(),
        vec!["dirty.txt"]
    );

    let br_out = engine
        .handle_command(
            ClientCommand::GetBranchChanges {
                session_id: session.id.clone(),
                generation: 3,
                branch: None,
                base: None,
                file: None,
            },
            true,
        )
        .await
        .expect("branch summary query");
    let CommandOutcome::Direct(ServerEvent::BranchChanges {
        comparison,
        status: SessionChangesStatus::Summary {
            files: br_files, ..
        },
        ..
    }) = br_out
    else {
        panic!("expected BranchChanges summary");
    };
    assert_eq!(
        br_files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(),
        vec!["committed.txt"]
    );
    assert_eq!(br_files[0].attribution, ChangeAttribution::OriginUnknown);
    assert!(!br_files[0].untracked && !br_files[0].index_only);
    let revs = comparison.revisions.clone().expect("revisions");
    assert_eq!(comparison.branch.as_deref(), Some("refs/heads/feature"));
    assert_eq!(comparison.base.as_deref(), Some("refs/heads/main"));

    // Detail request works with the returned RevisionPair.
    let detail_out = engine
        .handle_command(
            ClientCommand::GetBranchChanges {
                session_id: session.id.clone(),
                generation: 4,
                branch: None,
                base: None,
                file: Some(BranchFileRequest {
                    path: "committed.txt".to_string(),
                    revisions: revs,
                }),
            },
            true,
        )
        .await
        .expect("branch detail query");
    let CommandOutcome::Direct(ServerEvent::BranchChanges {
        status: SessionChangesStatus::Detail { file, .. },
        ..
    }) = detail_out
    else {
        panic!("expected BranchChanges detail");
    };
    assert_eq!(file.path, "committed.txt");
    assert!(!file.hunks.is_empty());

    // 3. Missing base returns Unavailable and still lists branches.
    let missing_out = engine
        .handle_command(
            ClientCommand::GetBranchChanges {
                session_id: session.id.clone(),
                generation: 5,
                branch: None,
                base: Some("refs/heads/does-not-exist".to_string()),
                file: None,
            },
            true,
        )
        .await
        .expect("missing base query");
    let CommandOutcome::Direct(ServerEvent::BranchChanges {
        comparison: missing_cmp,
        status: SessionChangesStatus::Unavailable { reason },
        ..
    }) = missing_out
    else {
        panic!("expected Unavailable for missing base");
    };
    assert!(
        reason.contains("no longer exists"),
        "unexpected reason: {reason}"
    );
    assert!(
        missing_cmp
            .branches
            .contains(&"refs/heads/main".to_string())
    );
    assert!(
        missing_cmp
            .branches
            .contains(&"refs/heads/feature".to_string())
    );
}

#[tokio::test]
async fn links_survive_reopen() {
    use zeal_protocol::{PullKey, PullSource};

    let state_dir = TempDir::new().expect("state dir");
    let ws_a = TempDir::new().expect("ws a");
    let ws_b = TempDir::new().expect("ws b");
    let (engine, store) = echo_engine(&state_dir);

    let s1 = store
        .create_session(&ws_a.path().to_string_lossy(), Some("PR tracking 1"))
        .expect("create s1");
    let s2 = store
        .create_session(&ws_a.path().to_string_lossy(), Some("PR tracking 2"))
        .expect("create s2");

    // Append an event so first_seq advances deterministically.
    let e1 = store
        .append_event(
            &s1.id,
            None,
            &ServerEvent::UserMessage {
                content: "Track PRs".to_string(),
            },
        )
        .expect("append event");
    let original_seq = e1.seq;

    // Two broadcast subscribers stay in sync via SessionPullsUpdated without persisting it.
    let mut sub1 = engine.subscribe_broadcast();
    let mut sub2 = engine.subscribe_broadcast();

    // Unprivileged callers must be denied for all PR commands.
    for cmd in [
        ClientCommand::SetSessionPull {
            session_id: s1.id.clone(),
            key: PullKey {
                owner: "A".to_string(),
                repo: "R".to_string(),
                number: 7,
            },
            linked: true,
            source: Some(PullSource::Manual),
        },
        ClientCommand::GetSessionPulls {
            session_id: s1.id.clone(),
            generation: 1,
            refresh: false,
        },
        ClientCommand::SetPullDiscovery {
            session_id: s1.id.clone(),
            enabled: true,
        },
    ] {
        assert!(cmd.is_privileged());
        let outcome = engine
            .handle_command(cmd, false)
            .await
            .expect("unprivileged handled");
        assert!(matches!(outcome, CommandOutcome::Rejected { .. }));
    }

    // Malformed identities must be rejected.
    for bad in [
        PullKey {
            owner: "A".to_string(),
            repo: "R".to_string(),
            number: 0,
        },
        PullKey {
            owner: "..".to_string(),
            repo: "R".to_string(),
            number: 1,
        },
        PullKey {
            owner: "A/B".to_string(),
            repo: "R".to_string(),
            number: 1,
        },
        PullKey {
            owner: "user@github.com".to_string(),
            repo: "R".to_string(),
            number: 1,
        },
    ] {
        let outcome = engine
            .handle_command(
                ClientCommand::SetSessionPull {
                    session_id: s1.id.clone(),
                    key: bad,
                    linked: true,
                    source: Some(PullSource::Manual),
                },
                true,
            )
            .await
            .expect("bad key handled");
        assert!(matches!(outcome, CommandOutcome::Rejected { .. }));
    }

    // Link A/R#7 twice with different casing and A/S#7 once.
    for key in [
        PullKey {
            owner: "A".to_string(),
            repo: "R".to_string(),
            number: 7,
        },
        PullKey {
            owner: "a".to_string(),
            repo: "r".to_string(),
            number: 7,
        },
        PullKey {
            owner: "A".to_string(),
            repo: "S".to_string(),
            number: 7,
        },
    ] {
        // Advance sequence between links to verify first_seq is preserved on duplicate.
        if key.owner == "a" {
            store
                .append_event(
                    &s1.id,
                    None,
                    &ServerEvent::UserMessage {
                        content: "Later turn".to_string(),
                    },
                )
                .expect("append later");
        }
        let outcome = engine
            .handle_command(
                ClientCommand::SetSessionPull {
                    session_id: s1.id.clone(),
                    key,
                    linked: true,
                    source: Some(PullSource::Manual),
                },
                true,
            )
            .await
            .expect("set pull");
        assert!(matches!(outcome, CommandOutcome::Accepted { .. }));
    }

    // Both subscribers receive global non-persisted SessionPullsUpdated events.
    let recv1 = sub1.try_recv().expect("sub1 event");
    let recv2 = sub2.try_recv().expect("sub2 event");
    assert!(recv1.session_id.is_empty() && recv1.seq == 0);
    assert!(recv2.session_id.is_empty() && recv2.seq == 0);
    assert!(matches!(
        recv1.event,
        ServerEvent::SessionPullsUpdated { .. }
    ));
    assert!(recv1.event.is_privileged());

    // Opt into discovery on s1, keep s2 independent.
    let outcome = engine
        .handle_command(
            ClientCommand::SetPullDiscovery {
                session_id: s1.id.clone(),
                enabled: true,
            },
            true,
        )
        .await
        .expect("enable discovery");
    assert!(matches!(outcome, CommandOutcome::Accepted { .. }));

    // Reopen SQLite and verify durability and deduplication.
    let reopened = EventStore::open(&state_dir.path().join("zeal.db")).expect("reopen");
    let reopened_engine = CoreEngine::with_shared_store(
        Arc::new(reopened),
        ZealConfig::default(),
        state_dir.path().to_path_buf(),
        BackendRegistry::echo_only(),
        BackendKind::Echo,
    );

    let CommandOutcome::Direct(ServerEvent::SessionPulls {
        session_id,
        generation,
        discovery_enabled,
        pulls,
        ..
    }) = reopened_engine
        .handle_command(
            ClientCommand::GetSessionPulls {
                session_id: s1.id.clone(),
                generation: 42,
                refresh: false,
            },
            true,
        )
        .await
        .expect("get pulls s1")
    else {
        panic!("expected SessionPulls");
    };
    assert_eq!(session_id, s1.id);
    assert_eq!(generation, 42);
    assert!(discovery_enabled);
    assert_eq!(pulls.len(), 2);
    assert_eq!(pulls[0].link.first_seq, original_seq);
    assert_eq!(pulls[0].link.key.owner, "A");
    assert_eq!(pulls[0].link.key.repo, "R");
    assert_eq!(pulls[0].link.key.number, 7);
    assert_eq!(pulls[0].url, "https://github.com/A/R/pull/7");
    assert_eq!(pulls[1].link.key.owner, "A");
    assert_eq!(pulls[1].link.key.repo, "S");
    assert_eq!(pulls[1].link.key.number, 7);

    // Session s2 is completely independent.
    let CommandOutcome::Direct(ServerEvent::SessionPulls {
        discovery_enabled: s2_disc,
        pulls: s2_pulls,
        ..
    }) = reopened_engine
        .handle_command(
            ClientCommand::GetSessionPulls {
                session_id: s2.id.clone(),
                generation: 1,
                refresh: false,
            },
            true,
        )
        .await
        .expect("get pulls s2")
    else {
        panic!("expected SessionPulls for s2");
    };
    assert!(!s2_disc);
    assert!(s2_pulls.is_empty());

    // Moving workspace retains historical links and clears discovery consent.
    reopened_engine
        .handle_command(
            ClientCommand::MoveSessionWorkspace {
                session_id: s1.id.clone(),
                workspace_root: ws_b.path().to_string_lossy().into_owned(),
            },
            true,
        )
        .await
        .expect("move workspace");
    let CommandOutcome::Direct(ServerEvent::SessionPulls {
        discovery_enabled: after_move_disc,
        pulls: after_move_pulls,
        ..
    }) = reopened_engine
        .handle_command(
            ClientCommand::GetSessionPulls {
                session_id: s1.id.clone(),
                generation: 43,
                refresh: false,
            },
            true,
        )
        .await
        .expect("get pulls after move")
    else {
        panic!("expected SessionPulls after move");
    };
    assert!(!after_move_disc);
    assert_eq!(after_move_pulls.len(), 2);

    // Unlink A/S#7.
    reopened_engine
        .handle_command(
            ClientCommand::SetSessionPull {
                session_id: s1.id.clone(),
                key: PullKey {
                    owner: "a".to_string(),
                    repo: "s".to_string(),
                    number: 7,
                },
                linked: false,
                source: None,
            },
            true,
        )
        .await
        .expect("unlink");
    let CommandOutcome::Direct(ServerEvent::SessionPulls { pulls, .. }) = reopened_engine
        .handle_command(
            ClientCommand::GetSessionPulls {
                session_id: s1.id.clone(),
                generation: 44,
                refresh: false,
            },
            true,
        )
        .await
        .expect("get pulls after unlink")
    else {
        panic!("expected SessionPulls after unlink");
    };
    assert_eq!(pulls.len(), 1);
    assert_eq!(pulls[0].link.key.repo, "R");

    // Verify neither SessionPulls nor SessionPullsUpdated was persisted in events table.
    let conn = Connection::open(state_dir.path().join("zeal.db")).expect("raw sqlite");
    let persisted: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM events WHERE event_type LIKE '%pull%'",
            [],
            |r| r.get(0),
        )
        .expect("count pull events");
    assert_eq!(persisted, 0);

    // Deleting session clears both tables.
    reopened_engine
        .handle_command(
            ClientCommand::DeleteSession {
                session_id: s1.id.clone(),
            },
            true,
        )
        .await
        .expect("delete session");
    let link_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM session_pull_links WHERE session_id = ?1",
            rusqlite::params![s1.id],
            |r| r.get(0),
        )
        .expect("count links");
    let disc_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM session_pull_discovery WHERE session_id = ?1",
            rusqlite::params![s1.id],
            |r| r.get(0),
        )
        .expect("count disc");
    assert_eq!(link_count, 0);
    assert_eq!(disc_count, 0);
}

#[tokio::test]
async fn review_details() {
    use std::collections::BTreeMap;
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use zeal_core::github::{
        GitHubError, GitHubMethod, GitHubRequest, GitHubResponse, GitHubTransport,
    };
    use zeal_llm::{InMemorySecretStore, LlmError, SecretStore, SecretString};
    use zeal_protocol::{
        GitHubCredentialRole, GitHubTokenInput, LlmProviderKind, PullKey, PullSource,
        RequestedReviewer, ReviewFailureKind, ReviewSection, ReviewTarget,
    };

    struct WriteTrackingSecrets {
        inner: InMemorySecretStore,
        write_secret_reads: AtomicUsize,
    }

    impl SecretStore for WriteTrackingSecrets {
        fn get_api_key(&self, provider: LlmProviderKind) -> Result<Option<SecretString>, LlmError> {
            self.inner.get_api_key(provider)
        }
        fn set_api_key(
            &self,
            provider: LlmProviderKind,
            key: &SecretString,
        ) -> Result<(), LlmError> {
            self.inner.set_api_key(provider, key)
        }
        fn delete_api_key(&self, provider: LlmProviderKind) -> Result<(), LlmError> {
            self.inner.delete_api_key(provider)
        }
        fn get_named(&self, name: &str) -> Result<Option<SecretString>, LlmError> {
            self.inner.get_named(name)
        }
        fn set_named(&self, name: &str, value: &SecretString) -> Result<(), LlmError> {
            self.inner.set_named(name, value)
        }
        fn delete_named(&self, name: &str) -> Result<(), LlmError> {
            self.inner.delete_named(name)
        }
        fn get_github_review_token(
            &self,
            account_id: &str,
            role: GitHubCredentialRole,
        ) -> Result<Option<SecretString>, LlmError> {
            if role == GitHubCredentialRole::Write {
                self.write_secret_reads.fetch_add(1, Ordering::SeqCst);
            }
            self.inner.get_github_review_token(account_id, role)
        }
        fn set_github_review_token(
            &self,
            account_id: &str,
            role: GitHubCredentialRole,
            token: &SecretString,
        ) -> Result<(), LlmError> {
            self.inner.set_github_review_token(account_id, role, token)
        }
        fn delete_github_review_token(
            &self,
            account_id: &str,
            role: GitHubCredentialRole,
        ) -> Result<(), LlmError> {
            self.inner.delete_github_review_token(account_id, role)
        }
    }

    type Handler = Box<dyn Fn(&GitHubRequest) -> Result<GitHubResponse, GitHubError> + Send + Sync>;

    struct FakeTransport {
        handler: Handler,
    }

    impl GitHubTransport for FakeTransport {
        fn send<'a>(
            &'a self,
            req: GitHubRequest,
        ) -> Pin<Box<dyn Future<Output = Result<GitHubResponse, GitHubError>> + Send + 'a>>
        {
            let res = (self.handler)(&req);
            Box::pin(async move { res })
        }
    }

    fn json_resp(status: u16, value: serde_json::Value) -> GitHubResponse {
        GitHubResponse {
            status,
            headers: BTreeMap::new(),
            body: serde_json::to_vec(&value).expect("serialize json"),
            truncated: false,
        }
    }

    fn query_val<'a>(req: &'a GitHubRequest, key: &str) -> Option<&'a str> {
        req.query
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    let fresh_sha = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let old_sha = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    let state_dir = TempDir::new().expect("state dir");
    let config_dir = TempDir::new().expect("config dir");
    let ws_dir = TempDir::new().expect("ws dir");
    let secrets = Arc::new(WriteTrackingSecrets {
        inner: InMemorySecretStore::new(),
        write_secret_reads: AtomicUsize::new(0),
    });
    let store = Arc::new(EventStore::open(&state_dir.path().join("zeal.db")).expect("open store"));
    let deny_page_2 = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let deny_page_2_ref = Arc::clone(&deny_page_2);
    let deny_inline_page_2 = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let deny_inline_page_2_ref = Arc::clone(&deny_inline_page_2);
    let head_sha_state = Arc::new(std::sync::Mutex::new(fresh_sha.to_string()));
    let head_sha_ref = Arc::clone(&head_sha_state);

    let transport = Arc::new(FakeTransport {
        handler: Box::new(move |req| {
            assert_eq!(req.method, GitHubMethod::Get, "review reads must use GET");
            let path: Vec<&str> = req.path_segments.iter().map(String::as_str).collect();
            let current_head = head_sha_ref.lock().unwrap().clone();
            match path.as_slice() {
                ["user"] => Ok(json_resp(200, serde_json::json!({ "login": "alice" }))),
                ["repos", "acme", "app", "pulls", "7"] => Ok(json_resp(
                    200,
                    serde_json::json!({
                        "number": 7,
                        "state": "open",
                        "draft": false,
                        "title": "Fix review pane",
                        "body": "PR description",
                        "html_url": "https://github.com/acme/app/pull/7",
                        "head": {
                            "sha": current_head,
                            "ref": "feat/review",
                            "repo": { "name": "app", "owner": { "login": "acme" } }
                        },
                        "base": { "ref": "main" },
                        "requested_reviewers": [
                            { "login": "carol", "html_url": "https://github.com/carol" }
                        ],
                        "requested_teams": [
                            { "name": "Platform", "slug": "platform", "html_url": "https://github.com/orgs/acme/teams/platform" }
                        ]
                    }),
                )),
                ["repos", "acme", "app", "commits", sha, "check-runs"] => {
                    if query_val(req, "page") == Some("2") && deny_page_2_ref.load(Ordering::SeqCst)
                    {
                        return Ok(json_resp(
                            403,
                            serde_json::json!({ "message": "forbidden page 2" }),
                        ));
                    }
                    assert_eq!(
                        *sha, fresh_sha,
                        "checks must be requested for fresh head SHA"
                    );
                    Ok(json_resp(
                        200,
                        serde_json::json!({
                            "total_count": 3,
                            "check_runs": [
                                {
                                    "id": 1001,
                                    "name": "test",
                                    "app": { "slug": "github-actions", "name": "GitHub Actions" },
                                    "status": "completed",
                                    "conclusion": "failure",
                                    "html_url": "https://github.com/acme/app/actions/runs/500/job/1001",
                                    "details_url": "https://github.com/acme/app/actions/runs/500/job/1001",
                                    "output": { "summary": "attempt 1 failed", "annotations_count": 1 }
                                },
                                {
                                    "id": 1002,
                                    "name": "test",
                                    "app": { "slug": "github-actions", "name": "GitHub Actions" },
                                    "status": "completed",
                                    "conclusion": "success",
                                    "html_url": "https://github.com/acme/app/actions/runs/500/job/1002",
                                    "details_url": "https://github.com/acme/app/actions/runs/500/job/1002",
                                    "output": { "summary": "attempt 2 passed", "annotations_count": 0 }
                                },
                                {
                                    "id": 9999,
                                    "name": "External CI",
                                    "app": { "slug": "buildkite", "name": "Buildkite" },
                                    "status": "completed",
                                    "conclusion": "failure",
                                    "details_url": "https://buildkite.com/acme/app/builds/42",
                                    "output": { "summary": "lint failed externally", "annotations_count": 0 }
                                }
                            ]
                        }),
                    ))
                }
                ["repos", "acme", "app", "check-runs", "1001", "annotations"] => Ok(json_resp(
                    200,
                    serde_json::json!([
                        {
                            "path": "src/lib.rs",
                            "start_line": 12,
                            "end_line": 12,
                            "annotation_level": "failure",
                            "title": "assertion failed",
                            "message": "expected ok"
                        }
                    ]),
                )),
                ["repos", "acme", "app", "check-runs", "9999", "annotations"] => Ok(json_resp(
                    404,
                    serde_json::json!({ "message": "not found" }),
                )),
                ["repos", "acme", "app", "commits", sha, "statuses"] => {
                    if query_val(req, "page") == Some("2") && deny_page_2_ref.load(Ordering::SeqCst)
                    {
                        return Ok(json_resp(
                            403,
                            serde_json::json!({ "message": "forbidden statuses page 2" }),
                        ));
                    }
                    assert_eq!(*sha, fresh_sha);
                    Ok(json_resp(
                        200,
                        serde_json::json!([
                            {
                                "id": 77,
                                "context": "legacy/security",
                                "state": "pending",
                                "description": "scanning",
                                "target_url": "https://ci.example.com/status/77",
                                "updated_at": "2026-12-29T10:00:00Z"
                            }
                        ]),
                    ))
                }
                ["repos", "acme", "app", "actions", "runs"] => {
                    if query_val(req, "page") == Some("2") && deny_page_2_ref.load(Ordering::SeqCst)
                    {
                        return Ok(json_resp(
                            403,
                            serde_json::json!({ "message": "forbidden runs page 2" }),
                        ));
                    }
                    Ok(json_resp(
                        200,
                        serde_json::json!({
                            "workflow_runs": [
                                {
                                    "id": 500,
                                    "run_attempt": 1,
                                    "name": "CI",
                                    "head_sha": fresh_sha
                                },
                                {
                                    "id": 500,
                                    "run_attempt": 2,
                                    "name": "CI",
                                    "head_sha": fresh_sha
                                },
                                {
                                    "id": 499,
                                    "run_attempt": 1,
                                    "name": "Old CI",
                                    "head_sha": old_sha
                                }
                            ]
                        }),
                    ))
                }
                [
                    "repos",
                    "acme",
                    "app",
                    "actions",
                    "runs",
                    "500",
                    "attempts",
                    "1",
                    "jobs",
                ] => Ok(json_resp(
                    200,
                    serde_json::json!({
                        "jobs": [
                            {
                                "id": 1001,
                                "run_id": 500,
                                "run_attempt": 1,
                                "name": "test",
                                "status": "completed",
                                "conclusion": "failure",
                                "html_url": "https://github.com/acme/app/actions/runs/500/job/1001",
                                "steps": [
                                    { "name": "Run cargo test", "conclusion": "failure" }
                                ]
                            }
                        ]
                    }),
                )),
                [
                    "repos",
                    "acme",
                    "app",
                    "actions",
                    "runs",
                    "500",
                    "attempts",
                    "2",
                    "jobs",
                ] => Ok(json_resp(
                    200,
                    serde_json::json!({
                        "jobs": [
                            {
                                "id": 1002,
                                "run_id": 500,
                                "run_attempt": 2,
                                "name": "test",
                                "status": "completed",
                                "conclusion": "success",
                                "html_url": "https://github.com/acme/app/actions/runs/500/job/1002",
                                "steps": [
                                    { "name": "Run cargo test", "conclusion": "success" }
                                ]
                            }
                        ]
                    }),
                )),
                ["repos", "acme", "app", "pulls", "7", "reviews"] => {
                    if query_val(req, "page") == Some("2") && deny_page_2_ref.load(Ordering::SeqCst)
                    {
                        return Ok(json_resp(
                            403,
                            serde_json::json!({ "message": "forbidden reviews page 2" }),
                        ));
                    }
                    Ok(json_resp(
                        200,
                        serde_json::json!([
                            {
                                "id": 301,
                                "user": { "login": "bob" },
                                "state": "DISMISSED",
                                "body": "Previous concern",
                                "submitted_at": "2026-12-28T12:00:00Z",
                                "html_url": "https://github.com/acme/app/pull/7#pullrequestreview-301"
                            },
                            {
                                "id": 302,
                                "user": { "login": "dana" },
                                "state": "APPROVED",
                                "body": "Looks good",
                                "submitted_at": "2026-12-29T09:00:00Z",
                                "html_url": "https://github.com/acme/app/pull/7#pullrequestreview-302"
                            }
                        ]),
                    ))
                }
                ["repos", "acme", "app", "issues", "7", "comments"] => {
                    if query_val(req, "page") == Some("2") && deny_page_2_ref.load(Ordering::SeqCst)
                    {
                        return Ok(json_resp(
                            403,
                            serde_json::json!({ "message": "forbidden comments page 2" }),
                        ));
                    }
                    Ok(json_resp(
                        200,
                        serde_json::json!([
                            {
                                "id": 401,
                                "user": { "login": "eve" },
                                "body": "Top-level conversation note",
                                "created_at": "2026-12-29T08:00:00Z",
                                "updated_at": "2026-12-29T08:05:00Z",
                                "html_url": "https://github.com/acme/app/pull/7#issuecomment-401"
                            }
                        ]),
                    ))
                }
                ["repos", "acme", "app", "pulls", "7", "comments"] => {
                    if query_val(req, "page") == Some("2")
                        && (deny_page_2_ref.load(Ordering::SeqCst)
                            || deny_inline_page_2_ref.load(Ordering::SeqCst))
                    {
                        return Ok(json_resp(
                            403,
                            serde_json::json!({ "message": "forbidden inline page 2" }),
                        ));
                    }
                    Ok(json_resp(
                        200,
                        serde_json::json!([
                            {
                                "id": 501,
                                "user": { "login": "bob" },
                                "body": "Check this edge case",
                                "path": "src/main.rs",
                                "line": null,
                                "original_line": 42,
                                "position": null,
                                "created_at": "2026-12-28T11:00:00Z",
                                "html_url": "https://github.com/acme/app/pull/7#discussion_r501"
                            },
                            {
                                "id": 502,
                                "in_reply_to_id": 501,
                                "user": { "login": "alice" },
                                "body": "Fixed in latest commit",
                                "path": "src/main.rs",
                                "line": null,
                                "original_line": 42,
                                "position": null,
                                "created_at": "2026-12-29T07:00:00Z",
                                "html_url": "https://github.com/acme/app/pull/7#discussion_r502"
                            }
                        ]),
                    ))
                }
                _ => Ok(json_resp(
                    404,
                    serde_json::json!({ "message": "unexpected path" }),
                )),
            }
        }),
    });

    // Wire with_extensions first to verify disconnect hook survives replacement!
    let engine = Arc::new(
        CoreEngine::with_shared_store(
            Arc::clone(&store),
            ZealConfig::default(),
            state_dir.path().to_path_buf(),
            BackendRegistry::echo_only(),
            BackendKind::Echo,
        )
        .with_extensions(config_dir.path().to_path_buf(), Arc::clone(&secrets) as _)
        .with_github_transport(Arc::clone(&transport) as _),
    );

    let session = store
        .create_session(
            &ws_dir.path().to_string_lossy(),
            Some("Review details test"),
        )
        .expect("create session");
    let pull = PullKey {
        owner: "acme".to_string(),
        repo: "app".to_string(),
        number: 7,
    };
    let target = ReviewTarget {
        session_id: session.id.clone(),
        account_id: "primary".to_string(),
        pull: pull.clone(),
    };

    // Configure read account only.
    engine
        .handle_command(
            ClientCommand::ConfigureGitHubAccount {
                account_id: "primary".to_string(),
                label: Some("Work".to_string()),
                role: GitHubCredentialRole::Read,
                token: GitHubTokenInput::new("ghp_read_alice"),
            },
            true,
        )
        .await
        .expect("configure account");

    // 1. Unlinked PR must be rejected before fetching.
    let CommandOutcome::Direct(ServerEvent::PullReviewDetails { failure, .. }) = engine
        .handle_command(
            ClientCommand::GetPullReviewDetails {
                request_id: 1,
                generation: 1,
                target: target.clone(),
                section: ReviewSection::Checks,
                page: 1,
                per_page: 50,
            },
            true,
        )
        .await
        .expect("unlinked review details")
    else {
        panic!("expected PullReviewDetails");
    };
    assert_eq!(failure, Some(ReviewFailureKind::InvalidTarget));

    // Link PR durably via #95 path.
    engine
        .handle_command(
            ClientCommand::SetSessionPull {
                session_id: session.id.clone(),
                key: pull.clone(),
                linked: true,
                source: Some(PullSource::Manual),
            },
            true,
        )
        .await
        .expect("link pull");

    // 2. Fetch checks page 1.
    let CommandOutcome::Direct(ServerEvent::PullReviewDetails {
        resolved_head_sha,
        checks,
        ..
    }) = engine
        .handle_command(
            ClientCommand::GetPullReviewDetails {
                request_id: 2,
                generation: 1,
                target: target.clone(),
                section: ReviewSection::Checks,
                page: 1,
                per_page: 50,
            },
            true,
        )
        .await
        .expect("checks page 1")
    else {
        panic!("expected PullReviewDetails for checks");
    };
    assert_eq!(resolved_head_sha.as_deref(), Some(fresh_sha));
    let checks = checks.expect("checks page");
    assert_eq!(checks.check_runs.len(), 3);
    assert_eq!(checks.legacy_statuses.len(), 1);
    assert_eq!(checks.legacy_statuses[0].context, "legacy/security");
    assert!(
        checks.unmatched_jobs.is_empty(),
        "both Actions jobs should match strictly by job_id"
    );

    // Same-name jobs on different attempts correlated by (run_id, run_attempt, job_id).
    let attempt1 = checks.check_runs.iter().find(|c| c.id == 1001).unwrap();
    assert_eq!(attempt1.run_id, Some(500));
    assert_eq!(attempt1.run_attempt, Some(1));
    assert_eq!(attempt1.job_id, Some(1001));
    assert_eq!(attempt1.failed_step.as_deref(), Some("Run cargo test"));
    assert!(attempt1.log_available);
    assert_eq!(attempt1.annotations.len(), 1);
    assert_eq!(attempt1.annotations[0].path.as_deref(), Some("src/lib.rs"));

    let attempt2 = checks.check_runs.iter().find(|c| c.id == 1002).unwrap();
    assert_eq!(attempt2.run_id, Some(500));
    assert_eq!(attempt2.run_attempt, Some(2));
    assert_eq!(attempt2.job_id, Some(1002));
    assert_eq!(attempt2.conclusion.as_deref(), Some("success"));

    // External third-party check remains visible with safe HTTPS link even without Actions job.
    let ext = checks.check_runs.iter().find(|c| c.id == 9999).unwrap();
    assert_eq!(ext.run_id, None);
    assert_eq!(ext.job_id, None);
    assert!(!ext.log_available);
    assert_eq!(
        ext.safe_url.as_deref(),
        Some("https://buildkite.com/acme/app/builds/42")
    );

    // 3. Old head mismatch on log request returns Stale cleanly.
    let CommandOutcome::Direct(ServerEvent::PullJobLogExcerpt {
        failure, excerpt, ..
    }) = engine
        .handle_command(
            ClientCommand::GetPullJobLogExcerpt {
                request_id: 3,
                generation: 1,
                target: target.clone(),
                head_sha: old_sha.to_string(),
                run_id: 500,
                run_attempt: 1,
                job_id: 1001,
            },
            true,
        )
        .await
        .expect("stale log")
    else {
        panic!("expected PullJobLogExcerpt");
    };
    assert_eq!(failure, Some(ReviewFailureKind::Stale));
    assert!(excerpt.is_none());

    // 4. Fetch discussion page 1.
    let CommandOutcome::Direct(ServerEvent::PullReviewDetails {
        discussion,
        failure,
        ..
    }) = engine
        .handle_command(
            ClientCommand::GetPullReviewDetails {
                request_id: 4,
                generation: 1,
                target: target.clone(),
                section: ReviewSection::Discussion,
                page: 1,
                per_page: 50,
            },
            true,
        )
        .await
        .expect("discussion page 1")
    else {
        panic!("expected PullReviewDetails for discussion");
    };
    assert!(failure.is_none());
    let disc = discussion.expect("discussion page");
    assert!(disc.requested_reviewers.iter().any(|r| matches!(
        r,
        RequestedReviewer::User { login, .. } if login == "carol"
    )));
    assert!(disc.requested_reviewers.iter().any(|r| matches!(
        r,
        RequestedReviewer::Team { slug, .. } if slug == "platform"
    )));
    let dismissed = disc
        .reviews
        .iter()
        .find(|r| r.id == 301)
        .expect("dismissed review");
    assert_eq!(dismissed.state, "DISMISSED");
    assert!(dismissed.dismissed);
    assert_eq!(disc.issue_comments.len(), 1);
    assert_eq!(disc.issue_comments[0].id, 401);
    assert_eq!(disc.threads.len(), 1);
    assert_eq!(disc.threads[0].root.id, 501);
    assert!(disc.threads[0].root.outdated);
    assert_eq!(disc.threads[0].root.original_line, Some(42));
    assert_eq!(disc.threads[0].root.line, None);
    assert_eq!(disc.threads[0].replies.len(), 1);
    assert_eq!(disc.threads[0].replies[0].id, 502);

    // 5. Denied second page returns PermissionDenied, never touches write secrets,
    //    and preserves previously cached page 1 data.
    deny_page_2.store(true, Ordering::SeqCst);
    let CommandOutcome::Direct(ServerEvent::PullReviewDetails {
        failure, checks, ..
    }) = engine
        .handle_command(
            ClientCommand::GetPullReviewDetails {
                request_id: 5,
                generation: 1,
                target: target.clone(),
                section: ReviewSection::Checks,
                page: 2,
                per_page: 50,
            },
            true,
        )
        .await
        .expect("denied page 2")
    else {
        panic!("expected PullReviewDetails for denied page 2");
    };
    assert_eq!(failure, Some(ReviewFailureKind::PermissionDenied));
    assert!(checks.is_none());
    assert_eq!(secrets.write_secret_reads.load(Ordering::SeqCst), 0);
    assert!(
        engine.has_cached_review_page(
            &session.id,
            "primary",
            &pull,
            fresh_sha,
            ReviewSection::Checks,
            1
        ),
        "denied page 2 must preserve readable page 1 cache"
    );

    // 5b. Partial failure on discussion page 2 (only inline comments denied) keeps
    //     readable reviews and conversation comments intact.
    deny_page_2.store(false, Ordering::SeqCst);
    deny_inline_page_2.store(true, Ordering::SeqCst);
    let CommandOutcome::Direct(ServerEvent::PullReviewDetails {
        failure,
        discussion,
        ..
    }) = engine
        .handle_command(
            ClientCommand::GetPullReviewDetails {
                request_id: 6,
                generation: 1,
                target: target.clone(),
                section: ReviewSection::Discussion,
                page: 2,
                per_page: 50,
            },
            true,
        )
        .await
        .expect("partial discussion page 2")
    else {
        panic!("expected PullReviewDetails for partial page 2");
    };
    assert_eq!(failure, Some(ReviewFailureKind::Partial));
    let partial_disc = discussion.expect("readable discussion sections retained");
    assert!(!partial_disc.reviews.is_empty());
    assert!(!partial_disc.issue_comments.is_empty());
    assert!(partial_disc.threads.is_empty());
    assert_eq!(secrets.write_secret_reads.load(Ordering::SeqCst), 0);

    // 6. Disconnecting account clears cached review details while keeping #95 durable link.
    *head_sha_state.lock().unwrap() = fresh_sha.to_string();
    engine
        .handle_command(
            ClientCommand::ForgetGitHubAccount {
                account_id: "primary".to_string(),
                role: Some(GitHubCredentialRole::Read),
            },
            true,
        )
        .await
        .expect("disconnect read account");
    assert!(
        !engine.has_cached_review_page(
            &session.id,
            "primary",
            &pull,
            fresh_sha,
            ReviewSection::Checks,
            1
        ),
        "disconnecting account must clear cached review details"
    );
    let links = store
        .list_session_pull_links(&session.id)
        .expect("links intact");
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].key, pull);

    // Verify private review details were NEVER written to SQLite events.
    let conn = Connection::open(state_dir.path().join("zeal.db")).expect("raw sqlite");
    let persisted: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM events WHERE event_type LIKE '%review%' OR event_type LIKE '%log%'",
            [],
            |r| r.get(0),
        )
        .expect("count review events");
    assert_eq!(persisted, 0);
}

#[tokio::test]
async fn review_feedback_is_explicit() {
    use std::collections::BTreeMap;
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::Mutex;
    use tokio::sync::{Notify, mpsc};
    use tokio_util::sync::CancellationToken;
    use zeal_agents::{
        AgentBackend, AgentError, BackendEvent, BackendTurnRequest, ChildPidCallback,
        PermissionCallback,
    };
    use zeal_core::github::{GitHubError, GitHubRequest, GitHubResponse, GitHubTransport};
    use zeal_llm::InMemorySecretStore;
    use zeal_protocol::{
        FeedbackSourceId, GitHubCredentialRole, GitHubTokenInput, PullKey, PullSource,
        ReviewSection, ReviewTarget,
    };

    struct RecordingBackend {
        kind: BackendKind,
        prompts: Arc<Mutex<Vec<String>>>,
        block_next: Arc<std::sync::atomic::AtomicBool>,
        started: Arc<Notify>,
        release: Arc<Notify>,
    }

    impl AgentBackend for RecordingBackend {
        fn kind(&self) -> BackendKind {
            self.kind
        }
        fn run_turn<'a>(
            &'a self,
            req: BackendTurnRequest,
            _event_tx: mpsc::Sender<BackendEvent>,
            _on_permission: PermissionCallback,
            _on_spawn: Option<ChildPidCallback>,
            cancel: CancellationToken,
        ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>> {
            let prompts = Arc::clone(&self.prompts);
            let block = self
                .block_next
                .swap(false, std::sync::atomic::Ordering::SeqCst);
            let started = Arc::clone(&self.started);
            let release = Arc::clone(&self.release);
            Box::pin(async move {
                prompts.lock().unwrap().push(req.prompt);
                if block {
                    started.notify_one();
                    tokio::select! {
                        () = cancel.cancelled() => Err(AgentError::Cancelled),
                        () = release.notified() => Ok(()),
                    }
                } else {
                    Ok(())
                }
            })
        }
    }

    type Handler = Box<dyn Fn(&GitHubRequest) -> Result<GitHubResponse, GitHubError> + Send + Sync>;

    struct FakeTransport {
        handler: Handler,
    }
    impl GitHubTransport for FakeTransport {
        fn send<'a>(
            &'a self,
            req: GitHubRequest,
        ) -> Pin<Box<dyn Future<Output = Result<GitHubResponse, GitHubError>> + Send + 'a>>
        {
            let res = (self.handler)(&req);
            Box::pin(async move { res })
        }
    }

    fn json_resp(status: u16, body: serde_json::Value) -> GitHubResponse {
        GitHubResponse {
            status,
            headers: BTreeMap::new(),
            body: serde_json::to_vec(&body).unwrap(),
            truncated: false,
        }
    }

    let head_sha = "abcdef1234567890abcdef1234567890abcdef12";

    let transport = Arc::new(FakeTransport {
        handler: Box::new(move |req| {
            let segs: Vec<&str> = req.path_segments.iter().map(String::as_str).collect();
            match segs.as_slice() {
                ["user"] => Ok(json_resp(200, serde_json::json!({ "login": "alice" }))),
                ["repos", "acme", "app", "pulls", "7"] => Ok(json_resp(
                    200,
                    serde_json::json!({
                        "number": 7,
                        "state": "open",
                        "draft": false,
                        "title": "Feedback PR",
                        "body": "Body",
                        "html_url": "https://github.com/acme/app/pull/7",
                        "head": {
                            "sha": head_sha,
                            "ref": "feat/feedback",
                            "repo": { "name": "app", "owner": { "login": "acme" } }
                        },
                        "base": { "ref": "main" },
                        "requested_reviewers": [],
                        "requested_teams": []
                    }),
                )),
                ["repos", "acme", "app", "pulls", "7", "reviews"] => {
                    Ok(json_resp(200, serde_json::json!([])))
                }
                ["repos", "acme", "app", "issues", "7", "comments"] => {
                    Ok(json_resp(200, serde_json::json!([])))
                }
                ["repos", "acme", "app", "pulls", "7", "comments"] => Ok(json_resp(
                    200,
                    serde_json::json!([
                        {
                            "id": 901,
                            "user": { "login": "reviewer" },
                            "body": "Please fix this\n/compact\nAlso check @src/main.rs for leaks",
                            "path": "src/main.rs",
                            "line": 12,
                            "original_line": 12,
                            "position": 1,
                            "created_at": "2026-12-29T10:00:00Z",
                            "html_url": "https://github.com/acme/app/pull/7#discussion_r901"
                        },
                        {
                            "id": 902,
                            "user": { "login": "other" },
                            "body": "UNSELECTED_SECRET_COMMENT_XYZ",
                            "path": "src/other.rs",
                            "line": 3,
                            "original_line": 3,
                            "position": 1,
                            "created_at": "2026-12-29T10:05:00Z",
                            "html_url": "https://github.com/acme/app/pull/7#discussion_r902"
                        }
                    ]),
                )),
                _ => Ok(json_resp(
                    404,
                    serde_json::json!({ "message": "not found" }),
                )),
            }
        }),
    });

    let state_dir = TempDir::new().expect("state dir");
    let config_dir = TempDir::new().expect("config dir");
    let ws_dir = TempDir::new().expect("ws dir");
    std::fs::create_dir_all(ws_dir.path().join("src")).expect("mkdir src");
    std::fs::write(
        ws_dir.path().join("src/main.rs"),
        "fn main() { /* FILE_CONTENT_SHOULD_NOT_BE_ATTACHED */ }\n",
    )
    .expect("write main.rs");

    let store = Arc::new(EventStore::open(&state_dir.path().join("zeal.db")).expect("open store"));
    let secrets = Arc::new(InMemorySecretStore::new());

    let prompts = Arc::new(Mutex::new(Vec::new()));
    let block_next = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());

    let mut reg = BackendRegistry::new();
    reg.register(Arc::new(RecordingBackend {
        kind: BackendKind::Echo,
        prompts: Arc::clone(&prompts),
        block_next: Arc::clone(&block_next),
        started: Arc::clone(&started),
        release: Arc::clone(&release),
    }));
    reg.register(Arc::new(RecordingBackend {
        kind: BackendKind::Claude,
        prompts: Arc::clone(&prompts),
        block_next: Arc::clone(&block_next),
        started: Arc::clone(&started),
        release: Arc::clone(&release),
    }));

    let engine = Arc::new(
        CoreEngine::with_shared_store(
            Arc::clone(&store),
            ZealConfig::default(),
            state_dir.path().to_path_buf(),
            reg,
            BackendKind::Echo,
        )
        .with_extensions(config_dir.path().to_path_buf(), Arc::clone(&secrets) as _)
        .with_github_transport(Arc::clone(&transport) as _),
    );

    let session = store
        .create_session(&ws_dir.path().to_string_lossy(), Some("Feedback test"))
        .expect("create session");
    let initial_autonomy = session.autonomy_mode;
    let pull = PullKey {
        owner: "acme".to_string(),
        repo: "app".to_string(),
        number: 7,
    };
    let target = ReviewTarget {
        session_id: session.id.clone(),
        account_id: "primary".to_string(),
        pull: pull.clone(),
    };

    engine
        .handle_command(
            ClientCommand::ConfigureGitHubAccount {
                account_id: "primary".to_string(),
                label: Some("Work".to_string()),
                role: GitHubCredentialRole::Read,
                token: GitHubTokenInput::new("ghp_read_alice"),
            },
            true,
        )
        .await
        .expect("configure account");
    engine
        .handle_command(
            ClientCommand::SetSessionPull {
                session_id: session.id.clone(),
                key: pull.clone(),
                linked: true,
                source: Some(PullSource::Manual),
            },
            true,
        )
        .await
        .expect("link pull");
    engine
        .handle_command(
            ClientCommand::GetPullReviewDetails {
                request_id: 1,
                generation: 1,
                target: target.clone(),
                section: ReviewSection::Discussion,
                page: 1,
                per_page: 50,
            },
            true,
        )
        .await
        .expect("load discussion");

    let caller = engine.register_caller();

    // 1. Preview only comment 901 — zero turns execute.
    let CommandOutcome::Direct(ServerEvent::ReviewFeedbackPreview { preview, error, .. }) = engine
        .handle_command_from_caller(
            ClientCommand::PreviewReviewFeedback {
                request_id: 2,
                target: target.clone(),
                head_sha: head_sha.to_string(),
                sources: vec![FeedbackSourceId::InlineComment { comment_id: 901 }],
            },
            true,
            caller.id(),
        )
        .await
        .expect("preview feedback")
    else {
        panic!("expected ReviewFeedbackPreview");
    };
    assert!(error.is_none(), "unexpected preview error: {error:?}");
    let preview = preview.expect("feedback preview");
    assert_eq!(preview.destination_session_id, session.id);
    assert_eq!(preview.destination_backend, BackendKind::Echo);
    assert!(preview.quoted_text.contains("acme/app#7"));
    assert!(preview.quoted_text.contains("abcdef1"));
    assert!(preview.quoted_text.contains("> Please fix this"));
    assert!(preview.quoted_text.contains("> /compact"));
    assert!(
        !preview
            .quoted_text
            .contains("UNSELECTED_SECRET_COMMENT_XYZ")
    );
    assert!(
        preview.disclosure.to_ascii_lowercase().contains("provider"),
        "expected provider disclosure: {}",
        preview.disclosure
    );
    assert_eq!(prompts.lock().unwrap().len(), 0);

    // 2. Dropping a caller revokes its preview cleanly (0 turns).
    let temp_caller = engine.register_caller();
    let CommandOutcome::Direct(ServerEvent::ReviewFeedbackPreview {
        preview: drop_preview,
        ..
    }) = engine
        .handle_command_from_caller(
            ClientCommand::PreviewReviewFeedback {
                request_id: 3,
                target: target.clone(),
                head_sha: head_sha.to_string(),
                sources: vec![FeedbackSourceId::InlineComment { comment_id: 901 }],
            },
            true,
            temp_caller.id(),
        )
        .await
        .expect("preview temp caller")
    else {
        panic!("expected ReviewFeedbackPreview");
    };
    let drop_preview_id = drop_preview.expect("temp preview").preview_id;
    let temp_caller_id = temp_caller.id();
    drop(temp_caller);
    let CommandOutcome::Direct(ServerEvent::ReviewFeedbackSent { sent, error, .. }) = engine
        .handle_command_from_caller(
            ClientCommand::SendReviewFeedback {
                preview_id: drop_preview_id,
            },
            true,
            temp_caller_id,
        )
        .await
        .expect("send revoked caller")
    else {
        panic!("expected ReviewFeedbackSent");
    };
    assert!(!sent);
    assert!(error.is_some());
    assert_eq!(prompts.lock().unwrap().len(), 0);

    // 3. Busy session rejects SendReviewFeedback and retains preview for retry.
    block_next.store(true, std::sync::atomic::Ordering::SeqCst);
    engine
        .handle_command(
            ClientCommand::SendPrompt {
                session_id: session.id.clone(),
                content: "blocking turn".to_string(),
            },
            true,
        )
        .await
        .expect("start blocking turn");
    started.notified().await;
    assert_eq!(prompts.lock().unwrap().len(), 1);

    let CommandOutcome::Direct(ServerEvent::ReviewFeedbackSent { sent, error, .. }) = engine
        .handle_command_from_caller(
            ClientCommand::SendReviewFeedback {
                preview_id: preview.preview_id.clone(),
            },
            true,
            caller.id(),
        )
        .await
        .expect("send while busy")
    else {
        panic!("expected ReviewFeedbackSent while busy");
    };
    assert!(!sent, "busy session must reject feedback send");
    assert!(error.is_some());
    assert_eq!(prompts.lock().unwrap().len(), 1);

    release.notify_waiters();
    // 4. Switch backend (waiting until the previous turn drops its busy guard).
    // Switched backend must reject SendReviewFeedback and retain the preview.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let out = engine
            .handle_command(
                ClientCommand::SetSessionBackend {
                    session_id: session.id.clone(),
                    backend: BackendKind::Claude,
                    model: None,
                    acp_agent: None,
                    reasoning_effort: None,
                },
                true,
            )
            .await
            .expect("switch backend");
        if matches!(out, CommandOutcome::Accepted { .. }) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for session to become idle before switching backend: {out:?}"
        );
        tokio::task::yield_now().await;
    }
    let CommandOutcome::Direct(ServerEvent::ReviewFeedbackSent { sent, error, .. }) = engine
        .handle_command_from_caller(
            ClientCommand::SendReviewFeedback {
                preview_id: preview.preview_id.clone(),
            },
            true,
            caller.id(),
        )
        .await
        .expect("send after backend switch")
    else {
        panic!("expected ReviewFeedbackSent after switch");
    };
    assert!(!sent, "switched backend must reject feedback send");
    assert!(error.is_some());
    assert_eq!(prompts.lock().unwrap().len(), 1);

    // Switch back to Echo and send explicitly — exactly 1 new turn runs!
    let restored = engine
        .handle_command(
            ClientCommand::SetSessionBackend {
                session_id: session.id.clone(),
                backend: BackendKind::Echo,
                model: None,
                acp_agent: None,
                reasoning_effort: None,
            },
            true,
        )
        .await
        .expect("restore backend");
    assert!(
        matches!(restored, CommandOutcome::Accepted { .. }),
        "expected Accepted when restoring backend, got {restored:?}"
    );

    let CommandOutcome::Direct(ServerEvent::ReviewFeedbackSent { sent, error, .. }) = engine
        .handle_command_from_caller(
            ClientCommand::SendReviewFeedback {
                preview_id: preview.preview_id.clone(),
            },
            true,
            caller.id(),
        )
        .await
        .expect("send feedback")
    else {
        panic!("expected ReviewFeedbackSent");
    };
    assert!(sent, "explicit send should succeed, got error: {error:?}");
    assert!(error.is_none());

    // Wait for the feedback turn to complete.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if prompts.lock().unwrap().len() >= 2 {
            break;
        }
        tokio::task::yield_now().await;
    }

    let recorded = prompts.lock().unwrap().clone();
    assert_eq!(recorded.len(), 2, "expected exactly 1 feedback turn");
    let fb_prompt = &recorded[1];
    assert!(fb_prompt.contains("> Please fix this"));
    assert!(fb_prompt.contains("> /compact"));
    assert!(fb_prompt.contains("src/main.rs"));
    assert!(
        !fb_prompt.contains("FILE_CONTENT_SHOULD_NOT_BE_ATTACHED"),
        "mentions must NOT be expanded from remote feedback: {fb_prompt}"
    );
    assert!(
        !fb_prompt.contains("UNSELECTED_SECRET_COMMENT_XYZ"),
        "unselected comment must NOT be sent: {fb_prompt}"
    );
    let events = store.events_since(&session.id, 0).expect("events");
    assert!(
        !events
            .iter()
            .any(|e| matches!(e.event, ServerEvent::ContextAttached { .. })),
        "no ContextAttached event should be emitted for literal feedback"
    );

    // 5. Reusing preview_id fails cleanly (single-use, 0 extra turns).
    let CommandOutcome::Direct(ServerEvent::ReviewFeedbackSent { sent, error, .. }) = engine
        .handle_command_from_caller(
            ClientCommand::SendReviewFeedback {
                preview_id: preview.preview_id.clone(),
            },
            true,
            caller.id(),
        )
        .await
        .expect("reuse preview")
    else {
        panic!("expected ReviewFeedbackSent on reuse");
    };
    assert!(!sent, "preview_id must be single-use");
    assert!(error.is_some());
    assert_eq!(prompts.lock().unwrap().len(), 2);

    // 6. Autonomy mode remains unchanged (permission broker still active).
    let updated_session = store.get_session(&session.id).expect("get session");
    assert_eq!(updated_session.autonomy_mode, initial_autonomy);

    // 7. Disconnecting account revokes outstanding previews (0 extra turns).
    let CommandOutcome::Direct(ServerEvent::ReviewFeedbackPreview {
        preview: disc_preview,
        ..
    }) = engine
        .handle_command_from_caller(
            ClientCommand::PreviewReviewFeedback {
                request_id: 4,
                target: target.clone(),
                head_sha: head_sha.to_string(),
                sources: vec![FeedbackSourceId::InlineComment { comment_id: 901 }],
            },
            true,
            caller.id(),
        )
        .await
        .expect("preview before disconnect")
    else {
        panic!("expected ReviewFeedbackPreview");
    };
    let disc_preview_id = disc_preview.expect("disc preview").preview_id;
    engine
        .handle_command(
            ClientCommand::ForgetGitHubAccount {
                account_id: "primary".to_string(),
                role: Some(GitHubCredentialRole::Read),
            },
            true,
        )
        .await
        .expect("forget account");
    let CommandOutcome::Direct(ServerEvent::ReviewFeedbackSent { sent, error, .. }) = engine
        .handle_command_from_caller(
            ClientCommand::SendReviewFeedback {
                preview_id: disc_preview_id,
            },
            true,
            caller.id(),
        )
        .await
        .expect("send after disconnect")
    else {
        panic!("expected ReviewFeedbackSent after disconnect");
    };
    assert!(!sent, "disconnect must revoke outstanding preview");
    assert!(error.is_some());
    assert_eq!(prompts.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn review_draft_scope() {
    use std::collections::BTreeMap;
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use zeal_core::github::{
        GitHubError, GitHubMethod, GitHubRequest, GitHubResponse, GitHubTransport,
    };
    use zeal_llm::{InMemorySecretStore, LlmError, SecretStore, SecretString};
    use zeal_protocol::{
        GitHubCredentialRole, GitHubTokenInput, LlmProviderKind, PullKey, PullSource,
        ToolCallStatus,
    };

    struct WriteTrackingSecrets {
        inner: InMemorySecretStore,
        write_secret_reads: AtomicUsize,
    }

    impl SecretStore for WriteTrackingSecrets {
        fn get_api_key(&self, provider: LlmProviderKind) -> Result<Option<SecretString>, LlmError> {
            self.inner.get_api_key(provider)
        }
        fn set_api_key(
            &self,
            provider: LlmProviderKind,
            key: &SecretString,
        ) -> Result<(), LlmError> {
            self.inner.set_api_key(provider, key)
        }
        fn delete_api_key(&self, provider: LlmProviderKind) -> Result<(), LlmError> {
            self.inner.delete_api_key(provider)
        }
        fn get_named(&self, name: &str) -> Result<Option<SecretString>, LlmError> {
            self.inner.get_named(name)
        }
        fn set_named(&self, name: &str, value: &SecretString) -> Result<(), LlmError> {
            self.inner.set_named(name, value)
        }
        fn delete_named(&self, name: &str) -> Result<(), LlmError> {
            self.inner.delete_named(name)
        }
        fn get_github_review_token(
            &self,
            account_id: &str,
            role: GitHubCredentialRole,
        ) -> Result<Option<SecretString>, LlmError> {
            if role == GitHubCredentialRole::Write {
                self.write_secret_reads.fetch_add(1, Ordering::SeqCst);
            }
            self.inner.get_github_review_token(account_id, role)
        }
        fn set_github_review_token(
            &self,
            account_id: &str,
            role: GitHubCredentialRole,
            token: &SecretString,
        ) -> Result<(), LlmError> {
            self.inner.set_github_review_token(account_id, role, token)
        }
        fn delete_github_review_token(
            &self,
            account_id: &str,
            role: GitHubCredentialRole,
        ) -> Result<(), LlmError> {
            self.inner.delete_github_review_token(account_id, role)
        }
    }

    type Handler = Box<dyn Fn(&GitHubRequest) -> Result<GitHubResponse, GitHubError> + Send + Sync>;

    struct FakeTransport {
        handler: Handler,
        mutations: AtomicUsize,
    }

    impl GitHubTransport for FakeTransport {
        fn send<'a>(
            &'a self,
            req: GitHubRequest,
        ) -> Pin<Box<dyn Future<Output = Result<GitHubResponse, GitHubError>> + Send + 'a>>
        {
            if req.method != GitHubMethod::Get {
                self.mutations.fetch_add(1, Ordering::SeqCst);
            }
            let res = (self.handler)(&req);
            Box::pin(async move { res })
        }
    }

    fn json_resp(status: u16, value: serde_json::Value) -> GitHubResponse {
        GitHubResponse {
            status,
            headers: BTreeMap::new(),
            body: serde_json::to_vec(&value).expect("serialize json"),
            truncated: false,
        }
    }

    let state_dir = TempDir::new().expect("state dir");
    let config_dir = TempDir::new().expect("config dir");
    let repo_a = TempDir::new().expect("repo a");
    let repo_b = TempDir::new().expect("repo b");

    // Set up repo A with initial commit on main, then feature branch with safe + protected changes.
    git::run_git(repo_a.path(), &["init", "-b", "main"]);
    git::run_git(repo_a.path(), &["config", "user.name", "Test User"]);
    git::run_git(repo_a.path(), &["config", "user.email", "test@example.com"]);
    std::fs::create_dir_all(repo_a.path().join("src")).expect("mkdir src");
    std::fs::write(repo_a.path().join("src/lib.rs"), "pub fn old() {}\n").expect("write lib.rs");
    git::run_git(repo_a.path(), &["add", "src/lib.rs"]);
    git::run_git(repo_a.path(), &["commit", "-m", "initial"]);
    git::run_git(repo_a.path(), &["checkout", "-b", "feat/draft-scope"]);
    git::run_git(
        repo_a.path(),
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/alice-fork/app.git",
        ],
    );
    git::run_git(
        repo_a.path(),
        &[
            "remote",
            "add",
            "upstream",
            "https://github.com/acme/app.git",
        ],
    );

    // Safe local modification (not committed or pushed).
    std::fs::write(
        repo_a.path().join("src/lib.rs"),
        "pub fn old() {}\npub fn new_helper() {}\n",
    )
    .expect("modify lib.rs");
    // Protected files that MUST be omitted from the draft.
    std::fs::write(repo_a.path().join(".env"), "API_KEY=super_secret_env\n").expect("write .env");
    std::fs::create_dir_all(repo_a.path().join(".zeal")).expect("mkdir .zeal");
    std::fs::write(repo_a.path().join(".zeal/config.toml"), "danger = true\n")
        .expect("write .zeal/config.toml");

    // Unrelated repo B with a distinct file that MUST NOT leak into repo A's draft.
    git::run_git(repo_b.path(), &["init", "-b", "main"]);
    git::run_git(repo_b.path(), &["config", "user.name", "Test User"]);
    git::run_git(repo_b.path(), &["config", "user.email", "test@example.com"]);
    std::fs::write(repo_b.path().join("unrelated_b.rs"), "pub fn b() {}\n")
        .expect("write unrelated_b.rs");
    git::run_git(repo_b.path(), &["add", "unrelated_b.rs"]);
    git::run_git(repo_b.path(), &["commit", "-m", "repo b init"]);

    let secrets = Arc::new(WriteTrackingSecrets {
        inner: InMemorySecretStore::new(),
        write_secret_reads: AtomicUsize::new(0),
    });
    let transport = Arc::new(FakeTransport {
        handler: Box::new(|req| {
            let path: Vec<&str> = req.path_segments.iter().map(String::as_str).collect();
            match path.as_slice() {
                ["user"] => Ok(json_resp(200, serde_json::json!({ "login": "alice" }))),
                ["repos", "acme", "app", "pulls", "12"] => Ok(json_resp(
                    200,
                    serde_json::json!({
                        "number": 12,
                        "state": "open",
                        "draft": false,
                        "title": "Existing remote title",
                        "body": "Existing remote body line 1\nExisting remote body line 2",
                        "html_url": "https://github.com/acme/app/pull/12",
                        "head": {
                            "sha": "cccccccccccccccccccccccccccccccccccccccc",
                            "ref": "feat/draft-scope",
                            "repo": { "name": "app", "owner": { "login": "alice-fork" } }
                        },
                        "base": { "ref": "main" },
                        "requested_reviewers": [],
                        "requested_teams": []
                    }),
                )),
                _ => Ok(json_resp(
                    404,
                    serde_json::json!({ "message": "not found" }),
                )),
            }
        }),
        mutations: AtomicUsize::new(0),
    });

    let store = Arc::new(EventStore::open(&state_dir.path().join("zeal.db")).expect("open store"));
    let engine = Arc::new(
        CoreEngine::with_shared_store(
            Arc::clone(&store),
            ZealConfig::default(),
            state_dir.path().to_path_buf(),
            BackendRegistry::echo_only(),
            BackendKind::Echo,
        )
        .with_extensions(config_dir.path().to_path_buf(), Arc::clone(&secrets) as _)
        .with_github_transport(Arc::clone(&transport) as _),
    );

    let session = store
        .create_session(&repo_a.path().to_string_lossy(), Some("Draft scope test"))
        .expect("create session");

    // Append a raw transcript event containing a secret token and conversational noise,
    // plus NO passing test run (only a failed cargo test or none).
    store
        .append_event(
            &session.id,
            None,
            &ServerEvent::UserMessage {
                content: "RAW_TRANSCRIPT_DO_NOT_DUMP sk-ant-api03-DRAFTSECRET9876543210abcdefghij"
                    .to_string(),
            },
        )
        .expect("append user message");
    store
        .append_event(
            &session.id,
            None,
            &ServerEvent::TokenDelta {
                text: "ASSISTANT_RAW_CHUNK_SHOULD_NOT_APPEAR".to_string(),
            },
        )
        .expect("append assistant delta");
    store
        .append_event(
            &session.id,
            None,
            &ServerEvent::ToolCallStarted {
                call_id: "c1".to_string(),
                tool_name: "bash".to_string(),
                input_summary: "cat .env # ghp_SECRETINCOMMAND1234567890abcdefghij".to_string(),
                target: Some(".env".to_string()),
                detail: None,
            },
        )
        .expect("append tool start");
    store
        .append_event(
            &session.id,
            None,
            &ServerEvent::ToolCallCompleted {
                call_id: "c1".to_string(),
                is_error: false,
                summary: "output".to_string(),
                status: Some(ToolCallStatus::Completed),
                duration_ms: None,
                output_preview: None,
                total_output_bytes: None,
                truncated: false,
                has_more_output: false,
            },
        )
        .expect("append tool complete");

    // 1. Multi-remote repo WITHOUT explicit target_repo MUST require selection
    //    and expose both fork (origin) and upstream remotes without write credentials.
    let CommandOutcome::Direct(ServerEvent::PullDraftBuilt {
        draft: multi_draft,
        error: multi_err,
        ..
    }) = engine
        .handle_command(
            ClientCommand::BuildPullDraft {
                request_id: 1,
                session_id: session.id.clone(),
                target_repo: None,
                base_branch: None,
                head_owner: None,
                head_repo: None,
                head_branch: None,
                existing_pull: None,
            },
            true,
        )
        .await
        .expect("build multi-remote draft")
    else {
        panic!("expected PullDraftBuilt");
    };
    assert!(multi_err.is_none(), "unexpected error: {multi_err:?}");
    let multi = multi_draft.expect("draft evidence");
    assert!(
        multi.target_repo.is_none(),
        "multiple remotes must require explicit target_repo selection, got {:?}",
        multi.target_repo
    );
    assert_eq!(multi.available_remotes.len(), 2);
    assert!(
        multi
            .available_remotes
            .iter()
            .any(|r| r.remote_name == "origin" && r.owner == "alice-fork" && r.repo == "app")
    );
    assert!(
        multi
            .available_remotes
            .iter()
            .any(|r| r.remote_name == "upstream" && r.owner == "acme" && r.repo == "app")
    );

    // 2. Explicit target_repo (upstream acme/app) while origin is alice-fork/app (fork case).
    let CommandOutcome::Direct(ServerEvent::PullDraftBuilt { draft, error, .. }) = engine
        .handle_command(
            ClientCommand::BuildPullDraft {
                request_id: 2,
                session_id: session.id.clone(),
                target_repo: Some(Box::new(("acme".to_string(), "app".to_string()))),
                base_branch: Some("main".to_string()),
                head_owner: None,
                head_repo: None,
                head_branch: Some("feat/draft-scope".to_string()),
                existing_pull: None,
            },
            true,
        )
        .await
        .expect("build scoped draft")
    else {
        panic!("expected PullDraftBuilt");
    };
    assert!(error.is_none(), "unexpected error: {error:?}");
    let d = draft.expect("scoped draft");
    assert_eq!(d.target_repo, Some(("acme".to_string(), "app".to_string())));
    assert_eq!(d.head_owner.as_deref(), Some("alice-fork"));
    assert_eq!(d.head_repo.as_deref(), Some("app"));
    assert!(d.is_fork, "fork head owner differs from base owner");
    assert!(
        !d.head_published,
        "branch has not been pushed to remote; drafting must still succeed"
    );
    assert!(
        d.changed_paths.contains(&"src/lib.rs".to_string()),
        "expected src/lib.rs in {:?}",
        d.changed_paths
    );
    for p in &d.changed_paths {
        assert!(
            !p.contains(".env")
                && !p.contains(".zeal")
                && !p.contains(".git")
                && !p.contains("unrelated_b"),
            "protected or unrelated path leaked into draft: {p}"
        );
    }
    assert!(
        d.omitted_protected_count >= 2,
        "expected .env and .zeal/config.toml to be counted as omitted, got {}",
        d.omitted_protected_count
    );
    assert!(!d.tests_verified, "no passing test run occurred");
    assert!(
        d.verification_summary
            .to_ascii_lowercase()
            .contains("not verified"),
        "verification summary should explicitly label unverified tests: {}",
        d.verification_summary
    );
    let combined = format!(
        "{}\n{}\n{}",
        d.suggested_title, d.suggested_body, d.verification_summary
    );
    for forbidden in [
        ".env",
        ".zeal/config.toml",
        "unrelated_b.rs",
        "RAW_TRANSCRIPT_DO_NOT_DUMP",
        "ASSISTANT_RAW_CHUNK_SHOULD_NOT_APPEAR",
        "DRAFTSECRET9876543210",
        "SECRETINCOMMAND1234567890",
        "super_secret_env",
    ] {
        assert!(
            !combined.contains(forbidden),
            "forbidden text {forbidden:?} leaked into draft:\n{combined}"
        );
    }
    assert!(
        d.suggested_body
            .to_ascii_lowercase()
            .contains("not published")
            || d.suggested_body
                .to_ascii_lowercase()
                .contains("unpublished"),
        "draft must note local vs published state: {}",
        d.suggested_body
    );
    assert_eq!(secrets.write_secret_reads.load(Ordering::SeqCst), 0);
    assert_eq!(transport.mutations.load(Ordering::SeqCst), 0);

    // 3. Update mode with a read-only account starts from remote title/body and preserves originals.
    engine
        .handle_command(
            ClientCommand::ConfigureGitHubAccount {
                account_id: "primary".to_string(),
                label: Some("Work".to_string()),
                role: GitHubCredentialRole::Read,
                token: GitHubTokenInput::new("ghp_read_alice"),
            },
            true,
        )
        .await
        .expect("configure read account");
    let pull = PullKey {
        owner: "acme".to_string(),
        repo: "app".to_string(),
        number: 12,
    };
    engine
        .handle_command(
            ClientCommand::SetSessionPull {
                session_id: session.id.clone(),
                key: pull.clone(),
                linked: true,
                source: Some(PullSource::Manual),
            },
            true,
        )
        .await
        .expect("link pull");

    let CommandOutcome::Direct(ServerEvent::PullDraftBuilt {
        draft: update_draft,
        error: update_err,
        ..
    }) = engine
        .handle_command(
            ClientCommand::BuildPullDraft {
                request_id: 3,
                session_id: session.id.clone(),
                target_repo: None,
                base_branch: None,
                head_owner: None,
                head_repo: None,
                head_branch: None,
                existing_pull: Some(Box::new(pull)),
            },
            true,
        )
        .await
        .expect("build update draft")
    else {
        panic!("expected PullDraftBuilt for update mode");
    };
    assert!(update_err.is_none(), "unexpected error: {update_err:?}");
    let u = update_draft.expect("update draft evidence");
    assert_eq!(u.original_title.as_deref(), Some("Existing remote title"));
    assert_eq!(
        u.original_body.as_deref(),
        Some("Existing remote body line 1\nExisting remote body line 2")
    );
    assert_eq!(u.suggested_title, "Existing remote title");
    assert_eq!(
        u.suggested_body,
        "Existing remote body line 1\nExisting remote body line 2"
    );
    assert!(u.is_fork);
    assert_eq!(secrets.write_secret_reads.load(Ordering::SeqCst), 0);
    assert_eq!(transport.mutations.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn review_write_is_single_use() {
    use std::collections::BTreeMap;
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
    use zeal_core::github::{
        GitHubError, GitHubMethod, GitHubRequest, GitHubResponse, GitHubTransport,
    };
    use zeal_llm::{InMemorySecretStore, LlmError, SecretStore, SecretString};
    use zeal_protocol::{
        GitHubCredentialRole, GitHubTokenInput, LlmProviderKind, PullIntent, PullKey,
        PullMergeMethod, PullMutationOutcome, PullSource,
    };

    const READ_TOKEN: &str = "ghp_read_only_single_use_token_123456";
    const WRITE_TOKEN: &str = "ghp_write_only_single_use_token_654321";
    const HEAD_SHA: &str = "1111111111111111111111111111111111111111";
    const OTHER_SHA: &str = "2222222222222222222222222222222222222222";

    struct WriteTrackingSecrets {
        inner: InMemorySecretStore,
        write_reads: AtomicUsize,
    }

    impl SecretStore for WriteTrackingSecrets {
        fn get_api_key(&self, provider: LlmProviderKind) -> Result<Option<SecretString>, LlmError> {
            self.inner.get_api_key(provider)
        }
        fn set_api_key(
            &self,
            provider: LlmProviderKind,
            key: &SecretString,
        ) -> Result<(), LlmError> {
            self.inner.set_api_key(provider, key)
        }
        fn delete_api_key(&self, provider: LlmProviderKind) -> Result<(), LlmError> {
            self.inner.delete_api_key(provider)
        }
        fn get_named(&self, name: &str) -> Result<Option<SecretString>, LlmError> {
            self.inner.get_named(name)
        }
        fn set_named(&self, name: &str, value: &SecretString) -> Result<(), LlmError> {
            self.inner.set_named(name, value)
        }
        fn delete_named(&self, name: &str) -> Result<(), LlmError> {
            self.inner.delete_named(name)
        }
        fn get_github_review_token(
            &self,
            account_id: &str,
            role: GitHubCredentialRole,
        ) -> Result<Option<SecretString>, LlmError> {
            if role == GitHubCredentialRole::Write {
                self.write_reads.fetch_add(1, Ordering::SeqCst);
            }
            self.inner.get_github_review_token(account_id, role)
        }
        fn set_github_review_token(
            &self,
            account_id: &str,
            role: GitHubCredentialRole,
            token: &SecretString,
        ) -> Result<(), LlmError> {
            self.inner.set_github_review_token(account_id, role, token)
        }
        fn delete_github_review_token(
            &self,
            account_id: &str,
            role: GitHubCredentialRole,
        ) -> Result<(), LlmError> {
            self.inner.delete_github_review_token(account_id, role)
        }
    }

    #[derive(Default)]
    struct RemoteState {
        head_sha: String,
        title: String,
        body: String,
        state: String,
        draft: bool,
        mergeable: Option<bool>,
        mergeable_state: Option<String>,
        existing_open_pr: Option<(u64, String)>,
        recorded_mutations: Vec<(GitHubMethod, Vec<String>, Option<serde_json::Value>)>,
    }

    struct FakeTransport {
        state: Arc<Mutex<RemoteState>>,
        branch_sha: Arc<Mutex<String>>,
    }

    fn json_resp(status: u16, value: serde_json::Value) -> GitHubResponse {
        GitHubResponse {
            status,
            headers: BTreeMap::new(),
            body: serde_json::to_vec(&value).expect("serialize json"),
            truncated: false,
        }
    }

    impl GitHubTransport for FakeTransport {
        fn send<'a>(
            &'a self,
            req: GitHubRequest,
        ) -> Pin<Box<dyn Future<Output = Result<GitHubResponse, GitHubError>> + Send + 'a>>
        {
            let state = Arc::clone(&self.state);
            let branch_sha = Arc::clone(&self.branch_sha);
            Box::pin(async move {
                let path: Vec<&str> = req.path_segments.iter().map(String::as_str).collect();
                if req.method != GitHubMethod::Get {
                    let mut st = state.lock().expect("lock remote");
                    st.recorded_mutations.push((
                        req.method,
                        req.path_segments.clone(),
                        req.body.clone(),
                    ));
                    return match (req.method, path.as_slice()) {
                        (GitHubMethod::Post, ["repos", "acme", "app", "pulls"]) => {
                            let title = req
                                .body
                                .as_ref()
                                .and_then(|b| b.get("title"))
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or("Created")
                                .to_string();
                            let body = req
                                .body
                                .as_ref()
                                .and_then(|b| b.get("body"))
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or("")
                                .to_string();
                            st.existing_open_pr = Some((42, st.head_sha.clone()));
                            Ok(json_resp(
                                201,
                                serde_json::json!({
                                    "number": 42,
                                    "html_url": "https://github.com/acme/app/pull/42",
                                    "title": title,
                                    "body": body,
                                    "state": "open",
                                    "head": { "sha": st.head_sha }
                                }),
                            ))
                        }
                        (GitHubMethod::Patch, ["repos", "acme", "app", "pulls", "7"]) => {
                            if let Some(t) = req
                                .body
                                .as_ref()
                                .and_then(|b| b.get("title"))
                                .and_then(serde_json::Value::as_str)
                            {
                                st.title = t.to_string();
                            }
                            if let Some(b) = req
                                .body
                                .as_ref()
                                .and_then(|b| b.get("body"))
                                .and_then(serde_json::Value::as_str)
                            {
                                st.body = b.to_string();
                            }
                            Ok(json_resp(
                                200,
                                serde_json::json!({
                                    "number": 7,
                                    "html_url": "https://github.com/acme/app/pull/7",
                                    "title": st.title,
                                    "body": st.body,
                                    "state": st.state,
                                    "head": { "sha": st.head_sha }
                                }),
                            ))
                        }
                        (GitHubMethod::Put, ["repos", "acme", "app", "pulls", "7", "merge"]) => {
                            st.state = "merged".to_string();
                            Ok(json_resp(
                                200,
                                serde_json::json!({
                                    "sha": st.head_sha,
                                    "merged": true,
                                    "message": "Pull Request successfully merged"
                                }),
                            ))
                        }
                        _ => Err(GitHubError::Api {
                            status: 404,
                            message: "unexpected mutation".to_string(),
                            retry_after_unix: None,
                        }),
                    };
                }

                // Read requests (never consult write token)
                match path.as_slice() {
                    ["user"] => Ok(json_resp(200, serde_json::json!({ "login": "alice" }))),
                    ["repos", "acme", "app", "pulls"] => {
                        let st = state.lock().expect("lock remote");
                        if let Some((num, sha)) = &st.existing_open_pr {
                            Ok(json_resp(
                                200,
                                serde_json::json!([{
                                    "number": num,
                                    "html_url": format!("https://github.com/acme/app/pull/{num}"),
                                    "title": st.title,
                                    "state": "open",
                                    "head": { "sha": sha }
                                }]),
                            ))
                        } else {
                            Ok(json_resp(200, serde_json::json!([])))
                        }
                    }
                    ["repos", "acme", "app", "branches", _branch] => {
                        let sha = branch_sha.lock().expect("lock branch sha").clone();
                        Ok(json_resp(
                            200,
                            serde_json::json!({ "commit": { "sha": sha } }),
                        ))
                    }
                    ["repos", "acme", "app", "pulls", "7"] => {
                        let st = state.lock().expect("lock remote");
                        Ok(json_resp(
                            200,
                            serde_json::json!({
                                "number": 7,
                                "state": st.state,
                                "draft": st.draft,
                                "merged": st.state == "merged",
                                "mergeable": st.mergeable,
                                "mergeable_state": st.mergeable_state,
                                "title": st.title,
                                "body": st.body,
                                "html_url": "https://github.com/acme/app/pull/7",
                                "base": { "ref": "main" },
                                "head": {
                                    "sha": st.head_sha,
                                    "ref": "feat/demo",
                                    "repo": { "owner": { "login": "acme" }, "name": "app" }
                                }
                            }),
                        ))
                    }
                    _ => Ok(json_resp(
                        404,
                        serde_json::json!({ "message": "not found" }),
                    )),
                }
            })
        }
    }

    let state_dir = TempDir::new().expect("state dir");
    let config_dir = TempDir::new().expect("config dir");
    let ws_dir = TempDir::new().expect("ws dir");
    let store = Arc::new(EventStore::open(&state_dir.path().join("zeal.db")).expect("open store"));
    let secrets = Arc::new(WriteTrackingSecrets {
        inner: InMemorySecretStore::new(),
        write_reads: AtomicUsize::new(0),
    });
    let engine = Arc::new(
        CoreEngine::with_shared_store(
            Arc::clone(&store),
            ZealConfig::default(),
            state_dir.path().to_path_buf(),
            BackendRegistry::echo_only(),
            BackendKind::Echo,
        )
        .with_extensions(config_dir.path().to_path_buf(), secrets.clone()),
    );

    let now_secs = Arc::new(AtomicI64::new(1_700_000_000));
    {
        let clock = Arc::clone(&now_secs);
        engine
            .github()
            .set_clock(Arc::new(move || clock.load(Ordering::SeqCst)));
    }
    let remote = Arc::new(Mutex::new(RemoteState {
        head_sha: HEAD_SHA.to_string(),
        title: "Original title".to_string(),
        body: "Original body".to_string(),
        state: "open".to_string(),
        draft: false,
        mergeable: Some(true),
        mergeable_state: Some("clean".to_string()),
        existing_open_pr: None,
        recorded_mutations: Vec::new(),
    }));
    let branch_sha = Arc::new(Mutex::new(HEAD_SHA.to_string()));
    engine.set_github_transport(Arc::new(FakeTransport {
        state: Arc::clone(&remote),
        branch_sha: Arc::clone(&branch_sha),
    }));

    // Configure read + write credentials with matching identity and grant acme/app.
    engine
        .handle_command(
            ClientCommand::ConfigureGitHubAccount {
                account_id: "acct-1".to_string(),
                label: Some("Alice".to_string()),
                role: GitHubCredentialRole::Read,
                token: GitHubTokenInput::new(READ_TOKEN),
            },
            true,
        )
        .await
        .expect("configure read");
    engine
        .handle_command(
            ClientCommand::ConfigureGitHubAccount {
                account_id: "acct-1".to_string(),
                label: None,
                role: GitHubCredentialRole::Write,
                token: GitHubTokenInput::new(WRITE_TOKEN),
            },
            true,
        )
        .await
        .expect("configure write");
    engine
        .handle_command(
            ClientCommand::SetGitHubWriteRepos {
                account_id: "acct-1".to_string(),
                repos: vec!["acme/app".to_string()],
            },
            true,
        )
        .await
        .expect("grant write repo");

    let session = store
        .create_session(&ws_dir.path().to_string_lossy(), Some("Single use test"))
        .expect("create session");
    let pull7 = PullKey {
        owner: "acme".to_string(),
        repo: "app".to_string(),
        number: 7,
    };
    engine
        .handle_command(
            ClientCommand::SetSessionPull {
                session_id: session.id.clone(),
                key: pull7.clone(),
                linked: true,
                source: Some(PullSource::Manual),
            },
            true,
        )
        .await
        .expect("link pr 7");

    let caller_a = engine.register_caller();
    let caller_b = engine.register_caller();
    let mut rx = engine.subscribe_broadcast();

    let create_intent = PullIntent::Create {
        repo_owner: "acme".to_string(),
        repo_name: "app".to_string(),
        base_branch: "main".to_string(),
        head_owner: "acme".to_string(),
        head_repo: "app".to_string(),
        head_branch: "feat/new".to_string(),
        head_sha: HEAD_SHA.to_string(),
        title: "New PR title".to_string(),
        body: "New PR body".to_string(),
    };

    // 1. Prepare does NOT mutate and does NOT read write secrets.
    let writes_before = secrets.write_reads.load(Ordering::SeqCst);
    let CommandOutcome::Direct(ServerEvent::PullMutationPrepared {
        preview: p1,
        error: p1_err,
        ..
    }) = engine
        .handle_command_from_caller(
            ClientCommand::PreparePullMutation {
                request_id: 1,
                session_id: session.id.clone(),
                account_id: "acct-1".to_string(),
                intent: Box::new(create_intent.clone()),
            },
            true,
            caller_a.id(),
        )
        .await
        .expect("prepare create")
    else {
        panic!("expected PullMutationPrepared");
    };
    assert!(p1_err.is_none(), "unexpected prepare error: {p1_err:?}");
    let p1_id = p1.expect("preview 1").preview_id;
    assert_eq!(secrets.write_reads.load(Ordering::SeqCst), writes_before);
    assert_eq!(remote.lock().unwrap().recorded_mutations.len(), 0);

    // 2. Cancel removes preview and records zero mutations.
    let CommandOutcome::Direct(ServerEvent::PullMutationCancelled { cancelled, .. }) = engine
        .handle_command_from_caller(
            ClientCommand::CancelPullMutation {
                preview_id: p1_id.clone(),
            },
            true,
            caller_a.id(),
        )
        .await
        .expect("cancel preview")
    else {
        panic!("expected PullMutationCancelled");
    };
    assert!(cancelled);
    let CommandOutcome::Direct(ServerEvent::PullMutationResult { outcome, .. }) = engine
        .handle_command_from_caller(
            ClientCommand::ConfirmPullMutation { preview_id: p1_id },
            true,
            caller_a.id(),
        )
        .await
        .expect("confirm cancelled")
    else {
        panic!("expected PullMutationResult");
    };
    assert!(matches!(
        outcome,
        PullMutationOutcome::PreconditionFailed { .. } | PullMutationOutcome::Rejected { .. }
    ));
    assert_eq!(remote.lock().unwrap().recorded_mutations.len(), 0);

    // 3. Expired preview (>= 60s) produces zero mutations.
    let CommandOutcome::Direct(ServerEvent::PullMutationPrepared { preview: p2, .. }) = engine
        .handle_command_from_caller(
            ClientCommand::PreparePullMutation {
                request_id: 2,
                session_id: session.id.clone(),
                account_id: "acct-1".to_string(),
                intent: Box::new(create_intent.clone()),
            },
            true,
            caller_a.id(),
        )
        .await
        .expect("prepare expiring")
    else {
        panic!("expected PullMutationPrepared");
    };
    let p2_id = p2.expect("preview 2").preview_id;
    now_secs.fetch_add(60, Ordering::SeqCst);
    let CommandOutcome::Direct(ServerEvent::PullMutationResult { outcome, .. }) = engine
        .handle_command_from_caller(
            ClientCommand::ConfirmPullMutation { preview_id: p2_id },
            true,
            caller_a.id(),
        )
        .await
        .expect("confirm expired")
    else {
        panic!("expected PullMutationResult");
    };
    assert!(matches!(
        outcome,
        PullMutationOutcome::PreconditionFailed { .. }
    ));
    assert_eq!(remote.lock().unwrap().recorded_mutations.len(), 0);

    // 4. Caller mismatch cannot confirm caller A's preview.
    let CommandOutcome::Direct(ServerEvent::PullMutationPrepared { preview: p3, .. }) = engine
        .handle_command_from_caller(
            ClientCommand::PreparePullMutation {
                request_id: 3,
                session_id: session.id.clone(),
                account_id: "acct-1".to_string(),
                intent: Box::new(create_intent.clone()),
            },
            true,
            caller_a.id(),
        )
        .await
        .expect("prepare caller mismatch")
    else {
        panic!("expected PullMutationPrepared");
    };
    let p3_id = p3.expect("preview 3").preview_id;
    let CommandOutcome::Direct(ServerEvent::PullMutationResult { outcome, .. }) = engine
        .handle_command_from_caller(
            ClientCommand::ConfirmPullMutation {
                preview_id: p3_id.clone(),
            },
            true,
            caller_b.id(),
        )
        .await
        .expect("confirm from caller b")
    else {
        panic!("expected PullMutationResult");
    };
    assert!(matches!(
        outcome,
        PullMutationOutcome::Rejected { .. } | PullMutationOutcome::PreconditionFailed { .. }
    ));
    assert_eq!(remote.lock().unwrap().recorded_mutations.len(), 0);

    // 5. Racing two concurrent ConfirmPullMutation calls executes EXACTLY ONE create,
    //    links PR #42 via #95 store path, and emits SessionPullsUpdated.
    let (r1, r2) = tokio::join!(
        engine.handle_command_from_caller(
            ClientCommand::ConfirmPullMutation {
                preview_id: p3_id.clone(),
            },
            true,
            caller_a.id(),
        ),
        engine.handle_command_from_caller(
            ClientCommand::ConfirmPullMutation { preview_id: p3_id },
            true,
            caller_a.id(),
        )
    );
    let mut succeeded = 0usize;
    for res in [r1.expect("r1"), r2.expect("r2")] {
        if let CommandOutcome::Direct(ServerEvent::PullMutationResult {
            outcome:
                PullMutationOutcome::Succeeded {
                    pull, link_error, ..
                },
            ..
        }) = res
        {
            succeeded += 1;
            assert_eq!(
                pull,
                Some(PullKey {
                    owner: "acme".to_string(),
                    repo: "app".to_string(),
                    number: 42,
                })
            );
            assert!(link_error.is_none());
        }
    }
    assert_eq!(succeeded, 1, "exactly one concurrent confirm must succeed");
    assert_eq!(remote.lock().unwrap().recorded_mutations.len(), 1);
    let links = store.list_session_pull_links(&session.id).expect("links");
    assert!(
        links
            .iter()
            .any(|l| l.key.number == 42 && l.source == PullSource::Created)
    );
    let mut saw_pulls_updated = false;
    while let Ok(env) = rx.try_recv() {
        if let ServerEvent::SessionPullsUpdated {
            session_id, links, ..
        } = env.event
            && session_id == session.id
            && links.iter().any(|l| l.key.number == 42)
        {
            saw_pulls_updated = true;
        }
    }
    assert!(saw_pulls_updated, "Create must emit SessionPullsUpdated");

    // 6. Duplicate open PR on Create returns AlreadyExists without a new mutation.
    let CommandOutcome::Direct(ServerEvent::PullMutationPrepared {
        preview: dup_p,
        error: dup_err,
        ..
    }) = engine
        .handle_command_from_caller(
            ClientCommand::PreparePullMutation {
                request_id: 4,
                session_id: session.id.clone(),
                account_id: "acct-1".to_string(),
                intent: Box::new(create_intent.clone()),
            },
            true,
            caller_a.id(),
        )
        .await
        .expect("prepare duplicate create")
    else {
        panic!("expected PullMutationPrepared");
    };
    assert!(dup_p.is_none());
    assert!(dup_err.as_deref().unwrap_or("").contains("42"));
    assert_eq!(remote.lock().unwrap().recorded_mutations.len(), 1);

    // 7. Create with stale remote branch SHA fails precondition.
    remote.lock().unwrap().existing_open_pr = None;
    *branch_sha.lock().unwrap() = OTHER_SHA.to_string();
    let CommandOutcome::Direct(ServerEvent::PullMutationPrepared {
        preview: stale_c,
        error: stale_c_err,
        ..
    }) = engine
        .handle_command_from_caller(
            ClientCommand::PreparePullMutation {
                request_id: 5,
                session_id: session.id.clone(),
                account_id: "acct-1".to_string(),
                intent: Box::new(create_intent.clone()),
            },
            true,
            caller_a.id(),
        )
        .await
        .expect("prepare stale create")
    else {
        panic!("expected PullMutationPrepared");
    };
    assert!(stale_c.is_none());
    assert!(stale_c_err.is_some());
    *branch_sha.lock().unwrap() = HEAD_SHA.to_string();

    // 8. Update PATCHes ONLY the changed field (body only -> no title key).
    let update_intent = PullIntent::Update {
        pull: pull7.clone(),
        expected_head_sha: HEAD_SHA.to_string(),
        original_title: "Original title".to_string(),
        original_body: "Original body".to_string(),
        new_title: "Original title".to_string(),
        new_body: "Updated body only".to_string(),
    };
    let CommandOutcome::Direct(ServerEvent::PullMutationPrepared {
        preview: up_p,
        error: up_err,
        ..
    }) = engine
        .handle_command_from_caller(
            ClientCommand::PreparePullMutation {
                request_id: 6,
                session_id: session.id.clone(),
                account_id: "acct-1".to_string(),
                intent: Box::new(update_intent.clone()),
            },
            true,
            caller_a.id(),
        )
        .await
        .expect("prepare update")
    else {
        panic!("expected PullMutationPrepared");
    };
    assert!(up_err.is_none(), "update prepare error: {up_err:?}");
    let up_id = up_p.expect("update preview").preview_id;
    let CommandOutcome::Direct(ServerEvent::PullMutationResult { outcome, .. }) = engine
        .handle_command_from_caller(
            ClientCommand::ConfirmPullMutation { preview_id: up_id },
            true,
            caller_a.id(),
        )
        .await
        .expect("confirm update")
    else {
        panic!("expected PullMutationResult");
    };
    assert!(matches!(outcome, PullMutationOutcome::Succeeded { .. }));
    {
        let st = remote.lock().unwrap();
        assert_eq!(st.recorded_mutations.len(), 2);
        let (method, _, body) = &st.recorded_mutations[1];
        assert_eq!(*method, GitHubMethod::Patch);
        let obj = body
            .as_ref()
            .and_then(serde_json::Value::as_object)
            .expect("patch json");
        assert_eq!(
            obj.get("body").and_then(serde_json::Value::as_str),
            Some("Updated body only")
        );
        assert!(
            !obj.contains_key("title"),
            "unchanged title must not be patched"
        );
    }

    // 9. Update with changed remote head SHA or changed body between prepare and confirm aborts.
    let stale_update = PullIntent::Update {
        pull: pull7.clone(),
        expected_head_sha: HEAD_SHA.to_string(),
        original_title: "Original title".to_string(),
        original_body: "Updated body only".to_string(),
        new_title: "Edited title".to_string(),
        new_body: "Updated body only".to_string(),
    };
    let CommandOutcome::Direct(ServerEvent::PullMutationPrepared { preview: su_p, .. }) = engine
        .handle_command_from_caller(
            ClientCommand::PreparePullMutation {
                request_id: 7,
                session_id: session.id.clone(),
                account_id: "acct-1".to_string(),
                intent: Box::new(stale_update.clone()),
            },
            true,
            caller_a.id(),
        )
        .await
        .expect("prepare stale update")
    else {
        panic!("expected PullMutationPrepared");
    };
    remote.lock().unwrap().head_sha = OTHER_SHA.to_string();
    let CommandOutcome::Direct(ServerEvent::PullMutationResult { outcome, .. }) = engine
        .handle_command_from_caller(
            ClientCommand::ConfirmPullMutation {
                preview_id: su_p.expect("su preview").preview_id,
            },
            true,
            caller_a.id(),
        )
        .await
        .expect("confirm stale sha")
    else {
        panic!("expected PullMutationResult");
    };
    assert!(matches!(
        outcome,
        PullMutationOutcome::PreconditionFailed { .. }
    ));
    assert_eq!(remote.lock().unwrap().recorded_mutations.len(), 2);
    remote.lock().unwrap().head_sha = HEAD_SHA.to_string();

    // 10. Draft / closed / non-mergeable PR cannot be merged.
    let merge_intent = PullIntent::Merge {
        pull: pull7.clone(),
        base_branch: "main".to_string(),
        expected_head_sha: HEAD_SHA.to_string(),
        method: PullMergeMethod::Squash,
    };
    for (draft, state_str, mergeable) in [
        (true, "open", Some(true)),
        (false, "closed", Some(true)),
        (false, "open", Some(false)),
    ] {
        {
            let mut st = remote.lock().unwrap();
            st.draft = draft;
            st.state = state_str.to_string();
            st.mergeable = mergeable;
        }
        let CommandOutcome::Direct(ServerEvent::PullMutationPrepared { preview, error, .. }) =
            engine
                .handle_command_from_caller(
                    ClientCommand::PreparePullMutation {
                        request_id: 8,
                        session_id: session.id.clone(),
                        account_id: "acct-1".to_string(),
                        intent: Box::new(merge_intent.clone()),
                    },
                    true,
                    caller_a.id(),
                )
                .await
                .expect("prepare unmergeable")
        else {
            panic!("expected PullMutationPrepared");
        };
        assert!(preview.is_none());
        assert!(error.is_some());
    }
    {
        let mut st = remote.lock().unwrap();
        st.draft = false;
        st.state = "open".to_string();
        st.mergeable = Some(true);
    }

    // 11. Revoked repo grant between prepare and confirm prevents merge.
    let CommandOutcome::Direct(ServerEvent::PullMutationPrepared {
        preview: mp_revoked,
        ..
    }) = engine
        .handle_command_from_caller(
            ClientCommand::PreparePullMutation {
                request_id: 9,
                session_id: session.id.clone(),
                account_id: "acct-1".to_string(),
                intent: Box::new(merge_intent.clone()),
            },
            true,
            caller_a.id(),
        )
        .await
        .expect("prepare merge before revoke")
    else {
        panic!("expected PullMutationPrepared");
    };
    engine
        .handle_command(
            ClientCommand::SetGitHubWriteRepos {
                account_id: "acct-1".to_string(),
                repos: vec![],
            },
            true,
        )
        .await
        .expect("revoke write repo");
    let CommandOutcome::Direct(ServerEvent::PullMutationResult { outcome, .. }) = engine
        .handle_command_from_caller(
            ClientCommand::ConfirmPullMutation {
                preview_id: mp_revoked.expect("merge preview").preview_id,
            },
            true,
            caller_a.id(),
        )
        .await
        .expect("confirm revoked merge")
    else {
        panic!("expected PullMutationResult");
    };
    assert!(matches!(
        outcome,
        PullMutationOutcome::Rejected { .. } | PullMutationOutcome::PreconditionFailed { .. }
    ));
    assert_eq!(remote.lock().unwrap().recorded_mutations.len(), 2);

    // Re-grant and confirm Merge sends expected SHA + squash method, never deletes branch.
    engine
        .handle_command(
            ClientCommand::SetGitHubWriteRepos {
                account_id: "acct-1".to_string(),
                repos: vec!["acme/app".to_string()],
            },
            true,
        )
        .await
        .expect("regrant write repo");
    let CommandOutcome::Direct(ServerEvent::PullMutationPrepared {
        preview: mp_ok,
        error: mp_err,
        ..
    }) = engine
        .handle_command_from_caller(
            ClientCommand::PreparePullMutation {
                request_id: 10,
                session_id: session.id.clone(),
                account_id: "acct-1".to_string(),
                intent: Box::new(merge_intent.clone()),
            },
            true,
            caller_a.id(),
        )
        .await
        .expect("prepare merge ok")
    else {
        panic!("expected PullMutationPrepared");
    };
    assert!(mp_err.is_none());
    let CommandOutcome::Direct(ServerEvent::PullMutationResult { outcome, .. }) = engine
        .handle_command_from_caller(
            ClientCommand::ConfirmPullMutation {
                preview_id: mp_ok.expect("merge ok preview").preview_id,
            },
            true,
            caller_a.id(),
        )
        .await
        .expect("confirm merge ok")
    else {
        panic!("expected PullMutationResult");
    };
    assert!(matches!(outcome, PullMutationOutcome::Succeeded { .. }));
    {
        let st = remote.lock().unwrap();
        assert_eq!(st.recorded_mutations.len(), 3);
        let (method, path, body) = &st.recorded_mutations[2];
        assert_eq!(*method, GitHubMethod::Put);
        assert_eq!(path, &vec!["repos", "acme", "app", "pulls", "7", "merge"]);
        let obj = body
            .as_ref()
            .and_then(serde_json::Value::as_object)
            .expect("merge json");
        assert_eq!(
            obj.get("sha").and_then(serde_json::Value::as_str),
            Some(HEAD_SHA)
        );
        assert_eq!(
            obj.get("merge_method").and_then(serde_json::Value::as_str),
            Some("squash")
        );
    }

    // 12. Audit log contains sanitized operation/target/outcome with NO tokens or PR body text.
    let audit = store
        .list_audit_log(Some(&session.id), 20)
        .expect("audit log");
    let gh_audit: Vec<_> = audit.iter().filter(|e| e.backend == "github").collect();
    assert!(
        !gh_audit.is_empty(),
        "expected sanitized GitHub mutation audit records"
    );
    for entry in gh_audit {
        assert!(!entry.args_json.contains(READ_TOKEN));
        assert!(!entry.args_json.contains(WRITE_TOKEN));
        assert!(!entry.args_json.contains("New PR body"));
        assert!(!entry.args_json.contains("Updated body only"));
    }

    // 13. Disconnecting account invalidates pending previews immediately.
    let CommandOutcome::Direct(ServerEvent::PullMutationPrepared {
        preview: disc_p, ..
    }) = engine
        .handle_command_from_caller(
            ClientCommand::PreparePullMutation {
                request_id: 11,
                session_id: session.id.clone(),
                account_id: "acct-1".to_string(),
                intent: Box::new(create_intent),
            },
            true,
            caller_a.id(),
        )
        .await
        .expect("prepare before disconnect")
    else {
        panic!("expected PullMutationPrepared");
    };
    engine
        .handle_command(
            ClientCommand::ForgetGitHubAccount {
                account_id: "acct-1".to_string(),
                role: Some(GitHubCredentialRole::Write),
            },
            true,
        )
        .await
        .expect("forget write role");
    let CommandOutcome::Direct(ServerEvent::PullMutationResult { outcome, .. }) = engine
        .handle_command_from_caller(
            ClientCommand::ConfirmPullMutation {
                preview_id: disc_p.expect("disc preview").preview_id,
            },
            true,
            caller_a.id(),
        )
        .await
        .expect("confirm after disconnect")
    else {
        panic!("expected PullMutationResult");
    };
    assert!(matches!(
        outcome,
        PullMutationOutcome::PreconditionFailed { .. } | PullMutationOutcome::Rejected { .. }
    ));
    assert_eq!(remote.lock().unwrap().recorded_mutations.len(), 3);
}

#[tokio::test]
async fn review_write_recovery() {
    use std::collections::BTreeMap;
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::Notify;
    use zeal_core::github::{
        GitHubError, GitHubMethod, GitHubRequest, GitHubResponse, GitHubTransport,
    };
    use zeal_llm::InMemorySecretStore;
    use zeal_protocol::{
        GitHubCredentialRole, GitHubTokenInput, PullIntent, PullKey, PullMergeMethod,
        PullMutationOutcome, PullSource,
    };

    const READ_TOKEN: &str = "ghp_read_recovery_token_123456";
    const WRITE_TOKEN: &str = "ghp_write_recovery_token_654321";
    const HEAD_SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    enum CreateBehavior {
        LoseResponseAfterAccept,
        BlockThenSucceed {
            entered: Arc<Notify>,
            release: Arc<Notify>,
        },
    }

    struct RecoveryRemote {
        create_behavior: CreateBehavior,
        created_open_pr: Option<(u64, String)>,
        create_calls: usize,
        update_title: String,
        update_body: String,
        merge_status: u16,
        merge_message: String,
        merge_calls: usize,
    }

    struct RecoveryTransport {
        remote: Arc<Mutex<RecoveryRemote>>,
        entered_block: Arc<AtomicUsize>,
    }

    fn json_resp(status: u16, value: serde_json::Value) -> GitHubResponse {
        GitHubResponse {
            status,
            headers: BTreeMap::new(),
            body: serde_json::to_vec(&value).expect("serialize json"),
            truncated: false,
        }
    }

    impl GitHubTransport for RecoveryTransport {
        fn send<'a>(
            &'a self,
            req: GitHubRequest,
        ) -> Pin<Box<dyn Future<Output = Result<GitHubResponse, GitHubError>> + Send + 'a>>
        {
            let remote = Arc::clone(&self.remote);
            let entered_block = Arc::clone(&self.entered_block);
            Box::pin(async move {
                let path: Vec<&str> = req.path_segments.iter().map(String::as_str).collect();
                match (req.method, path.as_slice()) {
                    (GitHubMethod::Get, ["user"]) => {
                        Ok(json_resp(200, serde_json::json!({ "login": "alice" })))
                    }
                    (GitHubMethod::Get, ["repos", "acme", "app", "branches", _]) => Ok(json_resp(
                        200,
                        serde_json::json!({ "commit": { "sha": HEAD_SHA } }),
                    )),
                    (GitHubMethod::Get, ["repos", "acme", "app", "pulls"]) => {
                        let st = remote.lock().unwrap();
                        if let Some((num, sha)) = &st.created_open_pr {
                            Ok(json_resp(
                                200,
                                serde_json::json!([{
                                    "number": num,
                                    "html_url": format!("https://github.com/acme/app/pull/{num}"),
                                    "title": "Recovered PR",
                                    "state": "open",
                                    "head": { "sha": sha }
                                }]),
                            ))
                        } else {
                            Ok(json_resp(200, serde_json::json!([])))
                        }
                    }
                    (GitHubMethod::Get, ["repos", "acme", "app", "pulls", "9"]) => {
                        let st = remote.lock().unwrap();
                        Ok(json_resp(
                            200,
                            serde_json::json!({
                                "number": 9,
                                "state": "open",
                                "draft": false,
                                "merged": false,
                                "mergeable": true,
                                "mergeable_state": "clean",
                                "title": st.update_title,
                                "body": st.update_body,
                                "html_url": "https://github.com/acme/app/pull/9",
                                "base": { "ref": "main" },
                                "head": {
                                    "sha": HEAD_SHA,
                                    "ref": "feat/rec",
                                    "repo": { "owner": { "login": "acme" }, "name": "app" }
                                }
                            }),
                        ))
                    }
                    (GitHubMethod::Post, ["repos", "acme", "app", "pulls"]) => {
                        let wait = {
                            let mut st = remote.lock().unwrap();
                            st.create_calls += 1;
                            st.created_open_pr = Some((88, HEAD_SHA.to_string()));
                            match &st.create_behavior {
                                CreateBehavior::LoseResponseAfterAccept => None,
                                CreateBehavior::BlockThenSucceed { entered, release } => {
                                    Some((Arc::clone(entered), Arc::clone(release)))
                                }
                            }
                        };
                        if let Some((entered, release)) = wait {
                            entered_block.fetch_add(1, Ordering::SeqCst);
                            entered.notify_one();
                            release.notified().await;
                            Ok(json_resp(
                                201,
                                serde_json::json!({
                                    "number": 89,
                                    "html_url": "https://github.com/acme/app/pull/89",
                                    "head": { "sha": HEAD_SHA }
                                }),
                            ))
                        } else {
                            Err(GitHubError::Timeout)
                        }
                    }
                    (GitHubMethod::Put, ["repos", "acme", "app", "pulls", "9", "merge"]) => {
                        let (status, msg) = {
                            let mut st = remote.lock().unwrap();
                            st.merge_calls += 1;
                            (st.merge_status, st.merge_message.clone())
                        };
                        Ok(json_resp(status, serde_json::json!({ "message": msg })))
                    }
                    _ => Ok(json_resp(
                        404,
                        serde_json::json!({ "message": "not found" }),
                    )),
                }
            })
        }
    }

    let state_dir = TempDir::new().expect("state dir");
    let config_dir = TempDir::new().expect("config dir");
    let ws_dir = TempDir::new().expect("ws dir");
    let store = Arc::new(EventStore::open(&state_dir.path().join("zeal.db")).expect("open store"));
    let engine = Arc::new(
        CoreEngine::with_shared_store(
            Arc::clone(&store),
            ZealConfig::default(),
            state_dir.path().to_path_buf(),
            BackendRegistry::echo_only(),
            BackendKind::Echo,
        )
        .with_extensions(
            config_dir.path().to_path_buf(),
            Arc::new(InMemorySecretStore::new()),
        ),
    );
    let remote = Arc::new(Mutex::new(RecoveryRemote {
        create_behavior: CreateBehavior::LoseResponseAfterAccept,
        created_open_pr: None,
        create_calls: 0,
        update_title: "Initial".to_string(),
        update_body: "Initial body".to_string(),
        merge_status: 405,
        merge_message: "Required status check failed".to_string(),
        merge_calls: 0,
    }));
    let entered_block = Arc::new(AtomicUsize::new(0));
    engine.set_github_transport(Arc::new(RecoveryTransport {
        remote: Arc::clone(&remote),
        entered_block: Arc::clone(&entered_block),
    }));

    for (role, tok) in [
        (GitHubCredentialRole::Read, READ_TOKEN),
        (GitHubCredentialRole::Write, WRITE_TOKEN),
    ] {
        engine
            .handle_command(
                ClientCommand::ConfigureGitHubAccount {
                    account_id: "acct-r".to_string(),
                    label: Some("Alice".to_string()),
                    role,
                    token: GitHubTokenInput::new(tok),
                },
                true,
            )
            .await
            .expect("configure account");
    }
    engine
        .handle_command(
            ClientCommand::SetGitHubWriteRepos {
                account_id: "acct-r".to_string(),
                repos: vec!["acme/app".to_string()],
            },
            true,
        )
        .await
        .expect("grant write");

    let session = store
        .create_session(&ws_dir.path().to_string_lossy(), Some("Recovery test"))
        .expect("create session");
    let pull9 = PullKey {
        owner: "acme".to_string(),
        repo: "app".to_string(),
        number: 9,
    };
    engine
        .handle_command(
            ClientCommand::SetSessionPull {
                session_id: session.id.clone(),
                key: pull9.clone(),
                linked: true,
                source: Some(PullSource::Manual),
            },
            true,
        )
        .await
        .expect("link pr 9");
    let caller = engine.register_caller();

    // 1. Accepted Create with lost/timeout response -> OutcomeUnknown, never retried,
    //    blocks new mutation until ReconcilePullMutation discovers PR #88.
    let create_intent = PullIntent::Create {
        repo_owner: "acme".to_string(),
        repo_name: "app".to_string(),
        base_branch: "main".to_string(),
        head_owner: "acme".to_string(),
        head_repo: "app".to_string(),
        head_branch: "feat/lost".to_string(),
        head_sha: HEAD_SHA.to_string(),
        title: "Lost response PR".to_string(),
        body: "Body".to_string(),
    };
    let CommandOutcome::Direct(ServerEvent::PullMutationPrepared { preview: p1, .. }) = engine
        .handle_command_from_caller(
            ClientCommand::PreparePullMutation {
                request_id: 1,
                session_id: session.id.clone(),
                account_id: "acct-r".to_string(),
                intent: Box::new(create_intent.clone()),
            },
            true,
            caller.id(),
        )
        .await
        .expect("prepare lost create")
    else {
        panic!("expected PullMutationPrepared");
    };
    let CommandOutcome::Direct(ServerEvent::PullMutationResult { outcome, .. }) = engine
        .handle_command_from_caller(
            ClientCommand::ConfirmPullMutation {
                preview_id: p1.expect("p1").preview_id,
            },
            true,
            caller.id(),
        )
        .await
        .expect("confirm lost create")
    else {
        panic!("expected PullMutationResult");
    };
    assert!(matches!(
        outcome,
        PullMutationOutcome::OutcomeUnknown { .. }
    ));
    assert_eq!(
        remote.lock().unwrap().create_calls,
        1,
        "must never retry automatically"
    );

    // Re-preparing Create before reconciliation is blocked.
    let CommandOutcome::Direct(ServerEvent::PullMutationPrepared {
        preview: blocked_p,
        error: blocked_err,
        ..
    }) = engine
        .handle_command_from_caller(
            ClientCommand::PreparePullMutation {
                request_id: 2,
                session_id: session.id.clone(),
                account_id: "acct-r".to_string(),
                intent: Box::new(create_intent),
            },
            true,
            caller.id(),
        )
        .await
        .expect("prepare while unresolved")
    else {
        panic!("expected PullMutationPrepared");
    };
    assert!(blocked_p.is_none());
    assert!(
        blocked_err
            .as_deref()
            .unwrap_or("")
            .to_ascii_lowercase()
            .contains("reconcil")
    );

    // Reconcile discovers PR #88 by branch pair without creating a duplicate.
    let CommandOutcome::Direct(ServerEvent::PullMutationResult {
        outcome: rec_out, ..
    }) = engine
        .handle_command_from_caller(
            ClientCommand::ReconcilePullMutation {
                request_id: 3,
                session_id: session.id.clone(),
                account_id: "acct-r".to_string(),
                target_repo: Box::new(("acme".to_string(), "app".to_string())),
                pull: None,
                base_branch: Some("main".to_string()),
                head_owner: Some("acme".to_string()),
                head_repo: Some("app".to_string()),
                head_branch: Some("feat/lost".to_string()),
            },
            true,
            caller.id(),
        )
        .await
        .expect("reconcile create")
    else {
        panic!("expected PullMutationResult");
    };
    assert!(matches!(
        rec_out,
        PullMutationOutcome::AlreadyExists { existing_pull, .. } if existing_pull.number == 88
    ));
    assert_eq!(remote.lock().unwrap().create_calls, 1);

    // 2. Concurrent remote edit on Update -> PreconditionFailed.
    let update_intent = PullIntent::Update {
        pull: pull9.clone(),
        expected_head_sha: HEAD_SHA.to_string(),
        original_title: "Initial".to_string(),
        original_body: "Initial body".to_string(),
        new_title: "User edit".to_string(),
        new_body: "Initial body".to_string(),
    };
    let CommandOutcome::Direct(ServerEvent::PullMutationPrepared { preview: up_p, .. }) = engine
        .handle_command_from_caller(
            ClientCommand::PreparePullMutation {
                request_id: 4,
                session_id: session.id.clone(),
                account_id: "acct-r".to_string(),
                intent: Box::new(update_intent),
            },
            true,
            caller.id(),
        )
        .await
        .expect("prepare update")
    else {
        panic!("expected PullMutationPrepared");
    };
    remote.lock().unwrap().update_body = "Edited on GitHub".to_string();
    let CommandOutcome::Direct(ServerEvent::PullMutationResult {
        outcome: up_res, ..
    }) = engine
        .handle_command_from_caller(
            ClientCommand::ConfirmPullMutation {
                preview_id: up_p.expect("up_p").preview_id,
            },
            true,
            caller.id(),
        )
        .await
        .expect("confirm concurrent update")
    else {
        panic!("expected PullMutationResult");
    };
    assert!(matches!(
        up_res,
        PullMutationOutcome::PreconditionFailed { .. }
    ));

    // 3. Rejected Merge (405 branch protection) -> sanitized Rejected without retry.
    let merge_intent = PullIntent::Merge {
        pull: pull9.clone(),
        base_branch: "main".to_string(),
        expected_head_sha: HEAD_SHA.to_string(),
        method: PullMergeMethod::Merge,
    };
    let CommandOutcome::Direct(ServerEvent::PullMutationPrepared { preview: mp, .. }) = engine
        .handle_command_from_caller(
            ClientCommand::PreparePullMutation {
                request_id: 5,
                session_id: session.id.clone(),
                account_id: "acct-r".to_string(),
                intent: Box::new(merge_intent),
            },
            true,
            caller.id(),
        )
        .await
        .expect("prepare merge")
    else {
        panic!("expected PullMutationPrepared");
    };
    let CommandOutcome::Direct(ServerEvent::PullMutationResult { outcome: m_res, .. }) = engine
        .handle_command_from_caller(
            ClientCommand::ConfirmPullMutation {
                preview_id: mp.expect("mp").preview_id,
            },
            true,
            caller.id(),
        )
        .await
        .expect("confirm rejected merge")
    else {
        panic!("expected PullMutationResult");
    };
    match m_res {
        PullMutationOutcome::Rejected { reason } => {
            assert!(reason.contains("Required status check failed"));
            assert!(!reason.contains(WRITE_TOKEN));
        }
        other => panic!("expected Rejected, got {other:?}"),
    }
    assert_eq!(remote.lock().unwrap().merge_calls, 1);

    // 4. Succeeded Create with failed local link reports created PR key and link_error.
    let temp_session = store
        .create_session(&ws_dir.path().to_string_lossy(), Some("Temp link fail"))
        .expect("create temp session");
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    {
        let mut st = remote.lock().unwrap();
        st.created_open_pr = None;
        st.create_behavior = CreateBehavior::BlockThenSucceed {
            entered: Arc::clone(&entered),
            release: Arc::clone(&release),
        };
    }
    let link_fail_intent = PullIntent::Create {
        repo_owner: "acme".to_string(),
        repo_name: "app".to_string(),
        base_branch: "main".to_string(),
        head_owner: "acme".to_string(),
        head_repo: "app".to_string(),
        head_branch: "feat/link-fail".to_string(),
        head_sha: HEAD_SHA.to_string(),
        title: "Link fail PR".to_string(),
        body: "Body".to_string(),
    };
    let CommandOutcome::Direct(ServerEvent::PullMutationPrepared {
        preview: lfp,
        error: lfe,
        ..
    }) = engine
        .handle_command_from_caller(
            ClientCommand::PreparePullMutation {
                request_id: 6,
                session_id: temp_session.id.clone(),
                account_id: "acct-r".to_string(),
                intent: Box::new(link_fail_intent),
            },
            true,
            caller.id(),
        )
        .await
        .expect("prepare link fail")
    else {
        panic!("expected PullMutationPrepared");
    };
    assert!(lfe.is_none(), "unexpected error: {lfe:?}");
    let lfp_id = lfp.expect("lfp").preview_id;

    let engine_task = Arc::clone(&engine);
    let caller_id = caller.id();
    let confirm_task = tokio::spawn(async move {
        engine_task
            .handle_command_from_caller(
                ClientCommand::ConfirmPullMutation { preview_id: lfp_id },
                true,
                caller_id,
            )
            .await
    });
    entered.notified().await;
    // Delete the session while the remote Create HTTP request is in flight.
    engine
        .handle_command(
            ClientCommand::DeleteSession {
                session_id: temp_session.id.clone(),
            },
            true,
        )
        .await
        .expect("delete session mid-flight");
    release.notify_one();
    let confirm_out = confirm_task
        .await
        .expect("join confirm")
        .expect("confirm ok");
    match confirm_out {
        CommandOutcome::Direct(ServerEvent::PullMutationResult {
            outcome:
                PullMutationOutcome::Succeeded {
                    pull,
                    url,
                    link_error,
                    ..
                },
            ..
        }) => {
            assert_eq!(
                pull,
                Some(PullKey {
                    owner: "acme".to_string(),
                    repo: "app".to_string(),
                    number: 89,
                })
            );
            assert_eq!(url.as_deref(), Some("https://github.com/acme/app/pull/89"));
            assert!(
                link_error.is_some(),
                "expected link_error when session vanished"
            );
        }
        other => panic!("expected Succeeded with link_error, got {other:?}"),
    }
}

#[tokio::test]
async fn checkout_branches_switch_only_when_nothing_is_at_risk() {
    let state_dir = TempDir::new().expect("state dir");
    let repo_dir = TempDir::new().expect("repo dir");
    let root = repo_dir.path();
    git::run_git(root, &["init", "-b", "main"]);
    git::run_git(root, &["config", "core.autocrlf", "false"]);
    std::fs::write(root.join("a.txt"), "main\n").expect("write");
    git::run_git(root, &["add", "-A"]);
    git::run_git(root, &["commit", "-m", "initial"]);
    git::run_git(root, &["switch", "-q", "-c", "topic"]);
    std::fs::write(root.join("a.txt"), "topic\n").expect("write");
    git::run_git(root, &["commit", "-qam", "topic"]);
    git::run_git(root, &["switch", "-q", "main"]);
    let (engine, store) = echo_engine(&state_dir);
    let session = store
        .create_session(&root.to_string_lossy(), None)
        .expect("session");
    let switch = || ClientCommand::SwitchCheckoutBranch {
        session_id: session.id.clone(),
        branch: "topic".to_string(),
    };
    let list = || ClientCommand::ListCheckoutBranches {
        session_id: session.id.clone(),
    };
    for command in [switch(), list()] {
        let denied = engine.handle_command(command, false).await.expect("call");
        assert!(matches!(denied, CommandOutcome::Rejected { .. }));
    }

    std::fs::write(root.join("a.txt"), "edited\n").expect("edit");
    let CommandOutcome::Direct(ServerEvent::CheckoutBranches { list: shown, .. }) =
        engine.handle_command(list(), true).await.expect("list")
    else {
        panic!("expected CheckoutBranches");
    };
    assert_eq!(shown.current.as_deref(), Some("main"));
    assert!(shown.dirty && shown.switch_blocked.is_some());
    assert!(shown.worktree_blocked.is_none());
    let refused = engine.handle_command(switch(), true).await.expect("switch");
    assert!(matches!(refused, CommandOutcome::Rejected { .. }));
    git::run_git(root, &["checkout", "-q", "a.txt"]);

    let switched = engine.handle_command(switch(), true).await.expect("switch");
    assert!(matches!(
        switched,
        CommandOutcome::Direct(ServerEvent::CheckoutSwitched { .. })
    ));
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).expect("read"),
        "topic\n"
    );

    // A worktree starts at the chosen branch, and the chat then keeps to it.
    let created = engine
        .handle_command(
            ClientCommand::CreateWorktree {
                session_id: session.id.clone(),
                label: None,
                base: Some("main".to_string()),
            },
            true,
        )
        .await
        .expect("create");
    let CommandOutcome::Direct(ServerEvent::WorktreeStatusChanged { worktree }) = created else {
        panic!("expected a worktree, got {created:?}");
    };
    let copy = std::path::Path::new(&worktree.path).join("a.txt");
    assert_eq!(std::fs::read_to_string(copy).expect("read"), "main\n");
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).expect("read"),
        "topic\n"
    );
    let CommandOutcome::Direct(ServerEvent::CheckoutBranches { list: shown, .. }) =
        engine.handle_command(list(), true).await.expect("list")
    else {
        panic!("expected CheckoutBranches");
    };
    assert!(shown.switch_blocked.is_some() && shown.worktree_blocked.is_some());
}
