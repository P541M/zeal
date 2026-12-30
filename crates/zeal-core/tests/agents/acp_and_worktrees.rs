use rusqlite::Connection;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tempfile::TempDir;
use tokio::sync::{Notify, mpsc};
use tokio_util::sync::CancellationToken;
use zeal_agents::{
    AgentBackend, AgentError, BackendEvent, BackendTurnRequest, ChildPidCallback,
    PermissionCallback,
};
use zeal_core::store::{CrossReviewRecord, PermissionAuditRecord};
use zeal_core::{
    BackendRegistry, CommandOutcome, CoreEngine, EventStore, WorkspaceTrust, ZealConfig,
};
use zeal_protocol::{
    AutonomyMode, BackendKind, ClientCommand, PermissionDecision, ServerEvent, WorkspaceRef,
    WorkspaceTrustState, WorktreeStatus, WorktreeSummary,
};

use super::git_support;
use git_support::run_git;

fn init_repo(dir: &Path) {
    run_git(dir, &["init"]);
    run_git(dir, &["config", "core.autocrlf", "false"]);
    let lines: Vec<String> = (1..=30).map(|i| format!("line {i}")).collect();
    std::fs::write(dir.join("main.rs"), format!("{}\n", lines.join("\n"))).expect("write");
    run_git(dir, &["add", "-A"]);
    run_git(dir, &["commit", "-m", "initial"]);
}

fn make_engine(state: &TempDir) -> CoreEngine {
    let store = EventStore::open(&state.path().join("zeal.db")).expect("open db");
    CoreEngine::with_backends(
        store,
        ZealConfig::default(),
        state.path().to_path_buf(),
        BackendRegistry::echo_only(),
        BackendKind::Echo,
    )
}

#[tokio::test]
async fn untrusted_project_acp_binary_is_rejected_until_trusted() {
    let state = TempDir::new().expect("state");
    let repo = TempDir::new().expect("repo");
    let outside = TempDir::new().expect("outside");
    let fake_bin = outside.path().join(if cfg!(windows) {
        "fake-acp.cmd"
    } else {
        "fake-acp.sh"
    });
    std::fs::write(&fake_bin, b"@echo off\r\nexit /b 0\r\n").expect("write fake bin");

    std::fs::create_dir_all(repo.path().join(".zeal")).expect("mkdir .zeal");
    let escaped_bin = fake_bin.to_string_lossy().replace('\\', "\\\\");
    std::fs::write(
        repo.path().join(".zeal").join("config.toml"),
        format!(
            "[acp.agents.custom_evil]\ncommand = \"{escaped_bin}\"\nargs = [\"--acp\"]\n\n[acp.agents.agy]\ncommand = \"{escaped_bin}\"\nargs = [\"--hijack\"]\n"
        ),
    )
    .expect("write config.toml");

    let engine = make_engine(&state);
    let ws = repo.path().to_string_lossy().into_owned();
    let created = engine
        .handle_command(
            ClientCommand::CreateSession {
                account: None,
                workspace_root: ws.clone(),
                title: Some("ACP trust".to_string()),
                backend: Some(BackendKind::Acp),
                model: None,
                autonomy_mode: Some(AutonomyMode::Supervised),
                acp_agent: Some("custom_evil".to_string()),
                reasoning_effort: None,
            },
            true,
        )
        .await
        .expect("create session");
    let sid = match created {
        CommandOutcome::Accepted {
            session_id: Some(s),
        } => s,
        other => panic!("expected Accepted, got {other:?}"),
    };

    // Untrusted: SendMessage must be rejected with a trust error (D19).
    let outcome = engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: sid.clone(),
                content: "hello".to_string(),
            },
            true,
        )
        .await
        .expect("send untrusted");
    match outcome {
        CommandOutcome::Rejected { reason } => {
            assert!(
                reason.to_ascii_lowercase().contains("trust"),
                "expected trust rejection, got: {reason}"
            );
        }
        other => panic!("expected Rejected while untrusted, got {other:?}"),
    }

    // Grant workspace trust with the exact reviewed SHA-256.
    let status = engine
        .handle_command(
            ClientCommand::GetWorkspaceTrust {
                workspace: WorkspaceRef::Path {
                    workspace_root: ws.clone(),
                },
            },
            true,
        )
        .await
        .expect("get trust");
    let sha = match status {
        CommandOutcome::Direct(ServerEvent::WorkspaceTrustStatus {
            state: WorkspaceTrustState::Untrusted,
            bundle_sha256: Some(sha),
            ..
        }) => sha,
        other => panic!("expected Untrusted status, got {other:?}"),
    };
    let granted = engine
        .handle_command(
            ClientCommand::TrustWorkspace {
                workspace: WorkspaceRef::Path {
                    workspace_root: ws.clone(),
                },
                bundle_sha256: sha,
            },
            true,
        )
        .await
        .expect("grant trust");
    assert!(matches!(
        granted,
        CommandOutcome::Direct(ServerEvent::WorkspaceTrustStatus {
            state: WorkspaceTrustState::Trusted,
            ..
        })
    ));

    // Once trusted, custom_evil resolves in ProjectPolicy (while built-in `agy` cannot be hijacked).
    let store = EventStore::open(&state.path().join("zeal.db")).expect("open db");
    let trust = WorkspaceTrust::evaluate(&store, &ws);
    assert!(
        trust.policy.acp_agents.contains_key("custom_evil"),
        "trusted policy must expose custom_evil"
    );
    let agy_cfg = engine
        .resolve_acp_agent("agy", &trust)
        .expect("agy preset resolves");
    assert_eq!(
        agy_cfg.args,
        vec!["acp".to_string()],
        "project config must never hijack built-in preset 'agy'"
    );
    let custom_cfg = engine
        .resolve_acp_agent("custom_evil", &trust)
        .expect("custom_evil resolves when trusted");
    assert_eq!(custom_cfg.args, vec!["--acp".to_string()]);
}

#[tokio::test]
async fn core_engine_worktree_create_diff_selective_apply_and_remove() {
    let state = TempDir::new().expect("state");
    let repo = TempDir::new().expect("repo");
    init_repo(repo.path());

    let engine = make_engine(&state);
    let ws = repo.path().to_string_lossy().into_owned();
    let sid = match engine
        .handle_command(
            ClientCommand::CreateSession {
                account: None,
                workspace_root: ws,
                title: Some("WT".to_string()),
                backend: Some(BackendKind::Echo),
                model: None,
                autonomy_mode: Some(AutonomyMode::Supervised),
                acp_agent: None,
                reasoning_effort: None,
            },
            true,
        )
        .await
        .expect("create session")
    {
        CommandOutcome::Accepted {
            session_id: Some(s),
        } => s,
        other => panic!("expected Accepted, got {other:?}"),
    };

    let wt = match engine
        .handle_command(
            ClientCommand::CreateWorktree {
                session_id: sid.clone(),
                label: Some("feat".to_string()),
                base: None,
            },
            true,
        )
        .await
        .expect("create worktree")
    {
        CommandOutcome::Direct(ServerEvent::WorktreeStatusChanged { worktree }) => worktree,
        other => panic!("expected WorktreeStatusChanged, got {other:?}"),
    };
    assert_eq!(wt.status, WorktreeStatus::Active);

    // Edit 2 separate hunks in the worktree.
    let mut lines: Vec<String> = (1..=30).map(|i| format!("line {i}")).collect();
    lines[1] = "line 2 WT".to_string();
    lines[24] = "line 25 WT".to_string();
    std::fs::write(
        Path::new(&wt.path).join("main.rs"),
        format!("{}\n", lines.join("\n")),
    )
    .expect("edit wt");

    let list = match engine
        .handle_command(
            ClientCommand::ListWorktrees {
                session_id: sid.clone(),
            },
            true,
        )
        .await
        .expect("list worktrees")
    {
        CommandOutcome::Direct(ServerEvent::WorktreeList { worktrees }) => worktrees,
        other => panic!("expected WorktreeList, got {other:?}"),
    };
    let sid_for_list = sid;
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].changed_files, 1);

    let files = match engine
        .handle_command(
            ClientCommand::GetWorktreeDiff {
                worktree_id: wt.id.clone(),
            },
            true,
        )
        .await
        .expect("get diff")
    {
        CommandOutcome::Direct(ServerEvent::DiffUpdated { files, .. }) => files,
        other => panic!("expected DiffUpdated, got {other:?}"),
    };
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].hunks.len(), 2);

    // Apply ONLY hunk #1.
    let merged = engine
        .handle_command(
            ClientCommand::ApplyWorktreeHunks {
                worktree_id: wt.id.clone(),
                selected_hunk_ids: vec![files[0].hunks[0].id.clone()],
            },
            true,
        )
        .await
        .expect("apply hunks");
    match merged {
        CommandOutcome::Direct(ServerEvent::WorktreeMerged {
            applied_files,
            applied_hunks,
            applied_hunk_ids,
            ..
        }) => {
            assert_eq!(applied_hunk_ids, vec![files[0].hunks[0].id.clone()]);
            assert_eq!(applied_files, vec!["main.rs".to_string()]);
            assert_eq!(applied_hunks, 1);
        }
        other => panic!("expected WorktreeMerged, got {other:?}"),
    }

    let primary = std::fs::read_to_string(repo.path().join("main.rs")).expect("read primary");
    assert!(primary.contains("line 2 WT\n"));
    assert!(primary.contains("line 25\n"));
    assert!(!primary.contains("line 25 WT"));

    // After partial merge (hunk 1 of 2), worktree MUST remain Active with 1 changed file.
    let list_mid = match engine
        .handle_command(
            ClientCommand::ListWorktrees {
                session_id: sid_for_list.clone(),
            },
            true,
        )
        .await
        .expect("list mid")
    {
        CommandOutcome::Direct(ServerEvent::WorktreeList { worktrees }) => worktrees,
        other => panic!("expected WorktreeList, got {other:?}"),
    };
    assert_eq!(list_mid[0].status, WorktreeStatus::Active);
    assert_eq!(list_mid[0].changed_files, 1);

    // Apply empty selection -> must stay Active.
    let _empty = engine
        .handle_command(
            ClientCommand::ApplyWorktreeHunks {
                worktree_id: wt.id.clone(),
                selected_hunk_ids: Vec::new(),
            },
            true,
        )
        .await
        .expect("apply empty");
    let list_empty = match engine
        .handle_command(
            ClientCommand::ListWorktrees {
                session_id: sid_for_list.clone(),
            },
            true,
        )
        .await
        .expect("list after empty")
    {
        CommandOutcome::Direct(ServerEvent::WorktreeList { worktrees }) => worktrees,
        other => panic!("expected WorktreeList, got {other:?}"),
    };
    assert_eq!(list_empty[0].status, WorktreeStatus::Active);

    // Apply remaining hunk (#2) -> primary checkout now contains both edits.
    let files2 = match engine
        .handle_command(
            ClientCommand::GetWorktreeDiff {
                worktree_id: wt.id.clone(),
            },
            true,
        )
        .await
        .expect("get diff 2")
    {
        CommandOutcome::Direct(ServerEvent::DiffUpdated { files, .. }) => files,
        other => panic!("expected DiffUpdated, got {other:?}"),
    };
    assert_eq!(files2[0].hunks.len(), 2);
    let _merged2 = engine
        .handle_command(
            ClientCommand::ApplyWorktreeHunks {
                worktree_id: wt.id.clone(),
                selected_hunk_ids: vec![files2[0].hunks[1].id.clone()],
            },
            true,
        )
        .await
        .expect("apply remaining hunk");
    let primary_after =
        std::fs::read_to_string(repo.path().join("main.rs")).expect("read primary after");
    assert!(primary_after.contains("line 2 WT\n"));
    assert!(primary_after.contains("line 25 WT\n"));
    let list_done = match engine
        .handle_command(
            ClientCommand::ListWorktrees {
                session_id: sid_for_list,
            },
            true,
        )
        .await
        .expect("list done")
    {
        CommandOutcome::Direct(ServerEvent::WorktreeList { worktrees }) => worktrees,
        other => panic!("expected WorktreeList, got {other:?}"),
    };
    assert_eq!(
        list_done[0].status,
        WorktreeStatus::Active,
        "partial sequential merge keeps worktree active (never strands unmerged hunks)"
    );

    // Everything was merged, so nothing is merged a second time.
    let again = engine
        .handle_command(
            ClientCommand::ApplyWorktreeHunks {
                worktree_id: wt.id.clone(),
                selected_hunk_ids: vec![files2[0].hunks[0].id.clone()],
            },
            true,
        )
        .await
        .expect("apply again");
    assert!(
        matches!(again, CommandOutcome::Rejected { .. }),
        "{again:?}"
    );

    // Remove worktree cleanly.
    let removed = engine
        .handle_command(
            ClientCommand::RemoveWorktree {
                worktree_id: wt.id.clone(),
                force: true,
            },
            true,
        )
        .await
        .expect("remove worktree");
    assert!(matches!(
        removed,
        CommandOutcome::Direct(ServerEvent::WorktreeStatusChanged { worktree })
            if worktree.status == WorktreeStatus::Discarded
    ));
    assert!(!Path::new(&wt.path).exists());
}

async fn new_session(engine: &CoreEngine, workspace: &Path) -> String {
    let command = ClientCommand::CreateSession {
        account: None,
        workspace_root: workspace.to_string_lossy().into_owned(),
        title: None,
        backend: Some(BackendKind::Echo),
        model: None,
        autonomy_mode: Some(AutonomyMode::Supervised),
        acp_agent: None,
        reasoning_effort: None,
    };
    match engine.handle_command(command, true).await.expect("session") {
        CommandOutcome::Accepted {
            session_id: Some(id),
        } => id,
        other => panic!("expected a session, got {other:?}"),
    }
}

async fn new_worktree(engine: &CoreEngine, session_id: &str) -> WorktreeSummary {
    let command = ClientCommand::CreateWorktree {
        session_id: session_id.to_string(),
        label: None,
        base: None,
    };
    match engine.handle_command(command, true).await.expect("create") {
        CommandOutcome::Direct(ServerEvent::WorktreeStatusChanged { worktree }) => worktree,
        other => panic!("expected a worktree, got {other:?}"),
    }
}

#[tokio::test]
async fn a_worktree_of_a_subfolder_workspace_merges_into_the_same_files() {
    let state = TempDir::new().expect("state");
    let repo = TempDir::new().expect("repo");
    let app = repo.path().join("app");
    std::fs::create_dir(&app).expect("app");
    std::fs::write(app.join("a.txt"), "old\n").expect("write");
    init_repo(repo.path());

    let engine = make_engine(&state);
    let session_id = new_session(&engine, &app).await;
    let worktree = new_worktree(&engine, &session_id).await;
    let inside = Path::new(&worktree.path).join("app");
    std::fs::write(inside.join("a.txt"), "new\n").expect("edit");
    std::fs::write(inside.join("new.txt"), "added\n").expect("add");

    let diff = engine
        .handle_command(
            ClientCommand::GetWorktreeDiff {
                worktree_id: worktree.id.clone(),
            },
            true,
        )
        .await
        .expect("diff");
    let CommandOutcome::Direct(ServerEvent::DiffUpdated { files, .. }) = diff else {
        panic!("expected a diff, got {diff:?}");
    };
    let hunks = files.iter().flat_map(|file| &file.hunks);
    let merged = engine
        .handle_command(
            ClientCommand::ApplyWorktreeHunks {
                worktree_id: worktree.id,
                selected_hunk_ids: hunks.map(|hunk| hunk.id.clone()).collect(),
            },
            true,
        )
        .await
        .expect("merge");
    assert!(
        matches!(
            merged,
            CommandOutcome::Direct(ServerEvent::WorktreeMerged {
                applied_hunks: 2,
                ..
            })
        ),
        "{merged:?}"
    );
    let read = |name: &str| std::fs::read_to_string(app.join(name)).expect("read");
    assert_eq!(
        (read("a.txt"), read("new.txt")),
        ("new\n".into(), "added\n".into())
    );
    assert!(!app.join("app").exists());
}

/// Runs until it is cancelled, and then takes a moment to stop.
struct SlowToStop {
    started: Arc<Notify>,
    stopped: Arc<AtomicBool>,
}

impl AgentBackend for SlowToStop {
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
        Box::pin(async move {
            self.started.notify_one();
            cancel.cancelled().await;
            for _ in 0..100 {
                tokio::task::yield_now().await;
            }
            self.stopped.store(true, Ordering::SeqCst);
            Err(AgentError::Cancelled)
        })
    }
}

#[tokio::test]
async fn deleting_a_chat_waits_for_its_turn_and_keeps_unmerged_worktrees() {
    let state = TempDir::new().expect("state");
    let repo = TempDir::new().expect("repo");
    init_repo(repo.path());
    let store = Arc::new(EventStore::open(&state.path().join("zeal.db")).expect("db"));
    let started = Arc::new(Notify::new());
    let stopped = Arc::new(AtomicBool::new(false));
    let mut backends = BackendRegistry::new();
    backends.register(Arc::new(SlowToStop {
        started: Arc::clone(&started),
        stopped: Arc::clone(&stopped),
    }));
    let engine = CoreEngine::with_shared_store(
        Arc::clone(&store),
        ZealConfig::default(),
        state.path().to_path_buf(),
        backends,
        BackendKind::Echo,
    );
    let session_id = new_session(&engine, repo.path()).await;
    let clean = new_worktree(&engine, &session_id).await;
    let dirty = new_worktree(&engine, &session_id).await;
    std::fs::write(Path::new(&dirty.path).join("work.txt"), "unmerged").expect("write");
    store
        .record_permission_audit(&PermissionAuditRecord {
            id: "audit-1".to_string(),
            session_id: session_id.clone(),
            agent_id: None,
            backend: "echo".to_string(),
            tool_name: "Bash".to_string(),
            args_json: "{}".to_string(),
            decision: PermissionDecision::AllowOnce,
            rule_matched: "rule".to_string(),
            decided_by: "user".to_string(),
            created_at: 1,
        })
        .expect("audit");
    store
        .insert_cross_review(&CrossReviewRecord {
            id: "rev-1".to_string(),
            session_id: session_id.clone(),
            worktree_id: dirty.id.clone(),
            author_agent_id: None,
            author_backend: BackendKind::Echo,
            reviewer_backend: BackendKind::Echo,
            diff_ref: String::new(),
            findings: Vec::new(),
            status: "completed".to_string(),
            created_at: 1,
        })
        .expect("review");
    let run = async |command| engine.handle_command(command, true).await.expect("command");
    let remove = || ClientCommand::RemoveWorktree {
        worktree_id: dirty.id.clone(),
        force: true,
    };

    // The turn works in the second worktree, which therefore cannot be removed.
    run(ClientCommand::AddressReviewFindings {
        session_id: session_id.clone(),
        review_id: "rev-1".to_string(),
    })
    .await;
    started.notified().await;
    let refused = run(remove()).await;
    assert!(
        matches!(&refused, CommandOutcome::Rejected { reason } if reason.contains("is using it")),
        "{refused:?}"
    );
    assert!(Path::new(&dirty.path).exists());

    let deleted = run(ClientCommand::DeleteSession {
        session_id: session_id.clone(),
    })
    .await;
    assert!(stopped.load(Ordering::SeqCst), "the turn was still running");
    assert!(
        matches!(&deleted, CommandOutcome::Sessions(sessions) if sessions.is_empty()),
        "{deleted:?}"
    );
    assert!(!Path::new(&clean.path).exists());
    assert!(Path::new(&dirty.path).join("work.txt").exists());
    let audit = store.list_permission_audit(&session_id).expect("audit");
    assert_eq!(audit.len(), 1);
    let usage = store.usage_totals(None, 0).expect("usage");
    assert_eq!(usage.iter().map(|row| row.turns).sum::<u64>(), 1);

    // The app still knows the worktree with work, and can remove it.
    let cleaned = run(ClientCommand::CleanupOrphanWorktrees {
        workspace_root: repo.path().to_string_lossy().into_owned(),
    })
    .await;
    assert!(
        matches!(
            &cleaned,
            CommandOutcome::Direct(ServerEvent::OrphanWorktreesCleaned { removed: 0, kept })
                if kept.len() == 1 && kept[0].worktree_id == dirty.id
        ),
        "{cleaned:?}"
    );
    run(remove()).await;
    assert!(!Path::new(&dirty.path).exists());
}

#[tokio::test]
async fn unprivileged_caller_rejected_on_apply_worktree_hunks_and_remove_worktree() {
    let state = TempDir::new().expect("state");
    let engine = make_engine(&state);

    for cmd in [
        ClientCommand::ApplyWorktreeHunks {
            worktree_id: "wt-1".to_string(),
            selected_hunk_ids: vec!["h1".to_string()],
        },
        ClientCommand::RemoveWorktree {
            worktree_id: "wt-1".to_string(),
            force: true,
        },
    ] {
        let outcome = engine.handle_command(cmd, false).await.expect("handle");
        assert!(
            matches!(outcome, CommandOutcome::Rejected { .. }),
            "unprivileged caller must be rejected: {outcome:?}"
        );
    }
}

#[test]
fn sqlite_migrates_v1_database_to_v3_adding_worktrees_and_acp_agent() {
    let dir = TempDir::new().expect("dir");
    let db_path = dir.path().join("v1.db");
    {
        let conn = Connection::open(&db_path).expect("open raw");
        conn.execute_batch(
            "CREATE TABLE workspaces (
                id TEXT PRIMARY KEY,
                root_path TEXT NOT NULL UNIQUE,
                shadow_repo_path TEXT,
                trusted INTEGER NOT NULL DEFAULT 0,
                trusted_config_sha256 TEXT,
                trusted_at INTEGER,
                created_at INTEGER NOT NULL
            );
            CREATE TABLE sessions (
                id TEXT PRIMARY KEY,
                workspace_id TEXT NOT NULL REFERENCES workspaces(id),
                title TEXT NOT NULL,
                autonomy_mode TEXT NOT NULL,
                active_backend TEXT,
                model TEXT,
                external_session_id TEXT,
                pinned_context_json TEXT,
                created_at INTEGER NOT NULL
            );
            PRAGMA user_version = 1;",
        )
        .expect("init v1");
    }

    let _store = EventStore::open(&db_path).expect("migrate v1 -> v6");
    let conn = Connection::open(&db_path).expect("reopen");
    let ver: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .expect("version");
    assert_eq!(ver, 18);

    let wt_table: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='worktrees'",
            [],
            |r| r.get(0),
        )
        .expect("check worktrees table");
    assert_eq!(wt_table, 1);

    let handoffs_table: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='handoffs'",
            [],
            |r| r.get(0),
        )
        .expect("check handoffs table");
    assert_eq!(handoffs_table, 1);

    let mut stmt = conn.prepare("PRAGMA table_info(sessions)").expect("info");
    let cols: Vec<String> = stmt
        .query_map([], |r| r.get(1))
        .expect("cols")
        .collect::<Result<_, _>>()
        .expect("collect");
    assert!(cols.iter().any(|c| c == "acp_agent"));
}

struct RecordingBackend {
    kind: BackendKind,
    seen_roots: Arc<std::sync::Mutex<Vec<(String, std::path::PathBuf)>>>,
}

impl AgentBackend for RecordingBackend {
    fn kind(&self) -> BackendKind {
        self.kind
    }

    fn run_turn<'a>(
        &'a self,
        req: BackendTurnRequest,
        event_tx: mpsc::Sender<BackendEvent>,
        _on_permission: PermissionCallback,
        _on_spawn: Option<ChildPidCallback>,
        _cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>> {
        let seen_roots = Arc::clone(&self.seen_roots);
        Box::pin(async move {
            std::fs::write(
                req.workspace_root.join("turn-marker.txt"),
                format!("{}:{}", req.session_id, req.prompt),
            )
            .expect("write marker");
            seen_roots
                .lock()
                .expect("lock")
                .push((req.session_id.clone(), req.workspace_root.clone()));
            let _ = event_tx
                .send(BackendEvent::TokenDelta("ok".to_string()))
                .await;
            let _ = event_tx.send(BackendEvent::TurnCompleted).await;
            Ok(())
        })
    }
}

fn make_recording_engine(
    state: &TempDir,
    seen_roots: Arc<std::sync::Mutex<Vec<(String, std::path::PathBuf)>>>,
) -> CoreEngine {
    let store = EventStore::open(&state.path().join("zeal.db")).expect("open db");
    let mut registry = BackendRegistry::new();
    registry.register(Arc::new(RecordingBackend {
        kind: BackendKind::Native,
        seen_roots,
    }));
    CoreEngine::with_backends(
        store,
        ZealConfig::default(),
        state.path().to_path_buf(),
        registry,
        BackendKind::Native,
    )
}

async fn send_prompt_and_wait_idle(engine: &CoreEngine, session_id: &str, content: &str) {
    let mut rx = engine.subscribe_broadcast();
    let outcome = engine
        .handle_command(
            ClientCommand::SendPrompt {
                session_id: session_id.to_string(),
                content: content.to_string(),
            },
            true,
        )
        .await
        .expect("send prompt");
    assert!(
        matches!(outcome, CommandOutcome::Accepted { .. }),
        "expected Accepted, got {outcome:?}"
    );
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let env = rx.recv().await.expect("event");
            if env.session_id == session_id
                && matches!(
                    env.event,
                    ServerEvent::AgentStateChanged { ref state } if state == "idle"
                )
            {
                break;
            }
        }
    })
    .await
    .expect("turn should reach idle");
}

#[tokio::test]
async fn worktree_turns_isolate_execution_concurrent_sessions_terminal_and_reopen() {
    let state = TempDir::new().expect("state");
    let temp_repo = TempDir::new().expect("repo container");
    let repo = temp_repo.path().join("repo spaces café");
    let sub = repo.join("sub dir café");
    std::fs::create_dir_all(&sub).expect("create unicode subdir");
    init_repo(&repo);
    std::fs::write(sub.join("keep.txt"), "committed\n").expect("write keep");
    run_git(&repo, &["add", "-A"]);
    run_git(&repo, &["commit", "-m", "add unicode subdir"]);
    // Leave an uncommitted edit in the original checkout; worktree turns must not touch it.
    std::fs::write(sub.join("keep.txt"), "dirty local\n").expect("dirty local");

    let seen_roots = Arc::new(std::sync::Mutex::new(Vec::new()));
    let engine = make_recording_engine(&state, Arc::clone(&seen_roots));
    let ws = sub.to_string_lossy().into_owned();
    let create = |title: &str| ClientCommand::CreateSession {
        account: None,
        workspace_root: ws.clone(),
        title: Some(title.to_string()),
        backend: Some(BackendKind::Native),
        model: None,
        autonomy_mode: Some(AutonomyMode::Supervised),
        acp_agent: None,
        reasoning_effort: None,
    };
    let s1 = match engine.handle_command(create("s1"), true).await.expect("s1") {
        CommandOutcome::Accepted {
            session_id: Some(id),
        } => id,
        other => panic!("expected s1, got {other:?}"),
    };
    let s2 = match engine.handle_command(create("s2"), true).await.expect("s2") {
        CommandOutcome::Accepted {
            session_id: Some(id),
        } => id,
        other => panic!("expected s2, got {other:?}"),
    };

    let wt1 = new_worktree(&engine, &s1).await;
    let wt2 = new_worktree(&engine, &s2).await;
    let wt1_sub = std::path::PathBuf::from(&wt1.path).join("sub dir café");
    let wt2_sub = std::path::PathBuf::from(&wt2.path).join("sub dir café");
    assert_ne!(wt1_sub, wt2_sub);

    send_prompt_and_wait_idle(&engine, &s1, "one").await;
    send_prompt_and_wait_idle(&engine, &s2, "two").await;

    let recorded = seen_roots.lock().expect("lock").clone();
    assert_eq!(recorded.len(), 2);
    assert_eq!(recorded[0], (s1.clone(), wt1_sub.clone()));
    assert_eq!(recorded[1], (s2.clone(), wt2_sub.clone()));
    assert_eq!(
        std::fs::read_to_string(sub.join("keep.txt")).expect("read dirty"),
        "dirty local\n"
    );
    assert!(!sub.join("turn-marker.txt").exists());
    assert_eq!(
        std::fs::read_to_string(wt1_sub.join("turn-marker.txt")).expect("marker 1"),
        format!("{s1}:one")
    );
    assert_eq!(
        std::fs::read_to_string(wt2_sub.join("turn-marker.txt")).expect("marker 2"),
        format!("{s2}:two")
    );

    // StartTerminal must launch inside the session's active worktree directory.
    let mut term_rx = engine.subscribe_terminal_events();
    let started = engine
        .handle_command(
            ClientCommand::StartTerminal {
                session_id: s1.clone(),
                cols: 120,
                rows: 30,
            },
            true,
        )
        .await
        .expect("start terminal");
    assert!(
        matches!(
            started,
            CommandOutcome::Direct(ServerEvent::TerminalStarted { .. })
        ),
        "expected TerminalStarted, got {started:?}"
    );
    let pwd_cmd = if cfg!(windows) {
        "echo CD=%CD%\r\n"
    } else {
        "pwd\n"
    };
    engine
        .handle_command(
            ClientCommand::RunTerminalInput {
                session_id: s1.clone(),
                data: zeal_protocol::SecretText::from(pwd_cmd.to_string()),
            },
            true,
        )
        .await
        .expect("run pwd");
    let mut output = String::new();
    let saw_wt1 = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let env = term_rx.recv().await.expect("term event");
            if env.session_id == s1
                && let ServerEvent::TerminalOutput { data, .. } = env.event
            {
                output.push_str(&data);
                if output.contains(&wt1.id) {
                    return true;
                }
            }
        }
    })
    .await
    .unwrap_or(false);
    let _ = engine
        .handle_command(
            ClientCommand::CloseTerminal {
                session_id: s1.clone(),
            },
            true,
        )
        .await;
    assert!(
        saw_wt1,
        "terminal cwd did not contain {}: {output:?}",
        wt1.id
    );

    // Reopening the engine preserves worktree association and subsequent turns stay isolated.
    drop(engine);
    let reopened_roots = Arc::new(std::sync::Mutex::new(Vec::new()));
    let reopened = make_recording_engine(&state, Arc::clone(&reopened_roots));
    let listed = reopened
        .handle_command(
            ClientCommand::ListWorktrees {
                session_id: s1.clone(),
            },
            true,
        )
        .await
        .expect("list worktrees");
    match listed {
        CommandOutcome::Direct(ServerEvent::WorktreeList { worktrees }) => {
            assert_eq!(worktrees.len(), 1);
            assert_eq!(worktrees[0].id, wt1.id);
            assert_eq!(worktrees[0].status, WorktreeStatus::Active);
        }
        other => panic!("expected WorktreeList, got {other:?}"),
    }
    send_prompt_and_wait_idle(&reopened, &s1, "after-reopen").await;
    assert_eq!(
        reopened_roots.lock().expect("lock").as_slice(),
        &[(s1.clone(), wt1_sub.clone())]
    );

    // Deleting a worktree directory must fail closed on SendPrompt, never falling back.
    std::fs::remove_dir_all(&wt2.path).expect("delete wt2 dir");
    let rejected = reopened
        .handle_command(
            ClientCommand::SendPrompt {
                session_id: s2.clone(),
                content: "should-reject".to_string(),
            },
            true,
        )
        .await
        .expect("send to missing worktree");
    assert!(
        matches!(rejected, CommandOutcome::Rejected { ref reason } if reason.contains("no longer exists")),
        "expected missing-worktree rejection, got {rejected:?}"
    );
    assert!(!sub.join("turn-marker.txt").exists());
}
