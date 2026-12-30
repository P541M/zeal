//! Phase 3 exit scenario:
//! Queue three tasks across three different backends in isolated worktrees under
//! `SandboxRunner`; one hits a rate limit and falls back automatically; each
//! result is cross-reviewed by a different provider than its author; only
//! selected hunks are merged with `ApplyWorktreeHunks`, and the workspace has
//! exactly those hunks.

use std::collections::HashSet;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use zeal_agents::{
    AgentBackend, AgentError, BackendEvent, BackendTurnRequest, ChildPidCallback,
    PermissionCallback,
};
use zeal_core::queue::NoopNotifier;
use zeal_core::{BackendRegistry, CommandOutcome, CoreEngine, EventStore, ZealConfig};
use zeal_protocol::{
    AutonomyMode, BackendKind, ClientCommand, SandboxMode, ServerEvent, TaskIsolation, TaskStatus,
    TaskSummary,
};
use zeal_sandbox::{SandboxPolicy, SandboxRunner};

fn base_file_content(label: &str) -> String {
    let mut lines = Vec::with_capacity(20);
    for i in 1..=20 {
        lines.push(format!("{label}-line-{i:02}"));
    }
    format!("{}\n", lines.join("\n"))
}

fn edited_two_hunks(label: &str) -> String {
    let mut lines = Vec::with_capacity(20);
    for i in 1..=20 {
        if i == 2 {
            lines.push(format!("{label}-line-02-hunk1-applied"));
        } else if i == 19 {
            lines.push(format!("{label}-line-19-hunk2-unselected"));
        } else {
            lines.push(format!("{label}-line-{i:02}"));
        }
    }
    format!("{}\n", lines.join("\n"))
}

fn expected_only_first_hunk(label: &str) -> String {
    let mut lines = Vec::with_capacity(20);
    for i in 1..=20 {
        if i == 2 {
            lines.push(format!("{label}-line-02-hunk1-applied"));
        } else {
            lines.push(format!("{label}-line-{i:02}"));
        }
    }
    format!("{}\n", lines.join("\n"))
}

/// Only ends a hung test. A busy machine needs much longer than usual for the Git
/// processes that the awaited work starts.
const HANG_GUARD: Duration = Duration::from_secs(90);

fn init_git_repo(dir: &Path) {
    let run = |args: &[&str]| {
        let status = Command::new("git")
            .args(args)
            .current_dir(dir)
            .status()
            .expect("git command");
        assert!(status.success(), "git {args:?} failed");
    };
    run(&["init", "-b", "main"]);
    // A watcher per repository, which some systems start by default, can block Git.
    run(&["config", "core.fsmonitor", "false"]);
    run(&["config", "user.email", "test@zeal.local"]);
    run(&["config", "user.name", "Zeal Test"]);
    for (name, label) in [
        ("file_a.txt", "alpha"),
        ("file_b.txt", "beta"),
        ("file_c.txt", "gamma"),
    ] {
        std::fs::write(dir.join(name), base_file_content(label)).expect("write base file");
    }
    run(&["add", "."]);
    run(&["commit", "-m", "initial"]);
}

#[derive(Debug, Clone)]
struct RecordedRun {
    backend: BackendKind,
    is_review: bool,
    workspace_root: PathBuf,
    sandbox_policy: Option<SandboxPolicy>,
}

struct ScenarioBackend {
    kind: BackendKind,
    rate_limit_first_author: bool,
    author_calls: AtomicUsize,
    runs: Arc<Mutex<Vec<RecordedRun>>>,
}

impl ScenarioBackend {
    fn new(
        kind: BackendKind,
        rate_limit_first_author: bool,
        runs: Arc<Mutex<Vec<RecordedRun>>>,
    ) -> Self {
        Self {
            kind,
            rate_limit_first_author,
            author_calls: AtomicUsize::new(0),
            runs,
        }
    }
}

impl AgentBackend for ScenarioBackend {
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
        let kind = self.kind;
        let is_review = req.prompt.contains("strict READ-ONLY code review");
        let should_rate_limit = !is_review
            && self.rate_limit_first_author
            && self.author_calls.fetch_add(1, Ordering::SeqCst) == 0;
        let runs = Arc::clone(&self.runs);

        Box::pin(async move {
            runs.lock().expect("runs lock").push(RecordedRun {
                backend: kind,
                is_review,
                workspace_root: req.workspace_root.clone(),
                sandbox_policy: req.sandbox_policy.clone(),
            });

            if is_review {
                let _ = event_tx
                    .send(BackendEvent::TokenDelta("[]".to_string()))
                    .await;
                let _ = event_tx.send(BackendEvent::TurnCompleted).await;
                return Ok(());
            }

            if should_rate_limit {
                let _ = event_tx
                    .send(BackendEvent::RateLimitHit {
                        reset_at_unix: None,
                        message: "simulated 429 rate limit".to_string(),
                    })
                    .await;
                return Err(AgentError::Protocol("simulated 429 rate limit".to_string()));
            }

            let (file, label) = if req.prompt.contains("TASK_ALPHA") {
                ("file_a.txt", "alpha")
            } else if req.prompt.contains("TASK_BETA") {
                ("file_b.txt", "beta")
            } else if req.prompt.contains("TASK_GAMMA") {
                ("file_c.txt", "gamma")
            } else {
                panic!("unexpected prompt: {}", req.prompt);
            };
            let policy = req.sandbox_policy.as_ref().expect("sandbox policy");
            edit_in_sandbox(&req.workspace_root, file, &edited_two_hunks(label), policy).await;

            let _ = event_tx
                .send(BackendEvent::TokenDelta(format!("updated {file}")))
                .await;
            let _ = event_tx.send(BackendEvent::TurnCompleted).await;
            Ok(())
        })
    }
}

/// Edits `file` in a child process inside the sandbox, as an external agent would.
async fn edit_in_sandbox(root: &Path, file: &str, content: &str, policy: &SandboxPolicy) {
    SandboxRunner::create_private_temp_dir(&policy.temp_dir).expect("temp dir");
    let source = policy.temp_dir.join("edited.txt");
    std::fs::write(&source, content).expect("write source");
    let mut cmd = if cfg!(windows) {
        let mut cmd = tokio::process::Command::new("cmd");
        // The child finds its input through the redirected variable.
        cmd.args(["/C", "copy", "/Y", "%TEMP%\\edited.txt", file]);
        cmd
    } else {
        let mut cmd = tokio::process::Command::new("sh");
        cmd.args(["-c", "cp \"$TMPDIR/edited.txt\" \"$0\"", file]);
        cmd
    };
    cmd.current_dir(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = SandboxRunner::spawn(&mut cmd, policy).expect("spawn in sandbox");
    let status = tokio::time::timeout(HANG_GUARD, child.wait())
        .await
        .expect("edit timed out")
        .expect("wait for edit");
    assert!(status.success(), "edit failed: {status}");
}

async fn wait_for_tasks(
    engine: &CoreEngine,
    predicate: impl Fn(&[TaskSummary]) -> bool,
) -> Vec<TaskSummary> {
    let deadline = tokio::time::Instant::now() + HANG_GUARD;
    loop {
        let tasks = engine.list_tasks().await.expect("list tasks");
        if predicate(&tasks) {
            return tasks;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for tasks; last state: {tasks:?}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn phase_3_exit_scenario_queue_fallback_cross_review_and_selected_hunk_merge() {
    let tmp = TempDir::new().expect("tempdir");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).expect("create repo");
    init_git_repo(&repo);

    let mut cfg = ZealConfig::default();
    // Even if user configured Off, queued tasks and reviewers must NEVER run with mode Off (D20).
    cfg.sandbox.mode = SandboxMode::Off;
    cfg.routing.fallback_order = vec![BackendKind::Claude, BackendKind::Codex, BackendKind::Native];
    cfg.queue.max_concurrent = 3;
    cfg.queue.max_per_backend = 2;
    cfg.review.require_pre_merge_review = true;

    let runs: Arc<Mutex<Vec<RecordedRun>>> = Arc::new(Mutex::new(Vec::new()));
    let mut reg = BackendRegistry::new();
    reg.register(Arc::new(ScenarioBackend::new(
        BackendKind::Claude,
        true,
        Arc::clone(&runs),
    )));
    reg.register(Arc::new(ScenarioBackend::new(
        BackendKind::Codex,
        false,
        Arc::clone(&runs),
    )));
    reg.register(Arc::new(ScenarioBackend::new(
        BackendKind::Native,
        false,
        Arc::clone(&runs),
    )));

    let store = Arc::new(EventStore::open(&tmp.path().join("zeal.db")).expect("db"));
    let engine = Arc::new(
        CoreEngine::with_shared_store(
            Arc::clone(&store),
            cfg,
            tmp.path().join("state"),
            reg,
            BackendKind::Claude,
        )
        .with_notifier(Arc::new(NoopNotifier)),
    );

    let repo_str = repo.to_string_lossy().into_owned();
    // 1. Queue three tasks targeting three different backends in isolated worktrees:
    //    - TASK_ALPHA uses auto (`None`), starting on Claude (first in fallback_order),
    //      which hits a simulated rate limit and falls back automatically to Codex.
    //    - TASK_BETA runs on Codex.
    //    - TASK_GAMMA runs on Native.
    for (prompt, backend) in [
        ("TASK_ALPHA: update file_a.txt", None),
        ("TASK_BETA: update file_b.txt", Some(BackendKind::Codex)),
        ("TASK_GAMMA: update file_c.txt", Some(BackendKind::Native)),
    ] {
        engine
            .handle_command(
                ClientCommand::EnqueueTask {
                    workspace_root: repo_str.clone(),
                    prompt: prompt.to_string(),
                    backend,
                    model: None,
                    acp_agent: None,
                    isolation: TaskIsolation::Worktree,
                    autonomy_mode: AutonomyMode::AutoWorkspace,
                    verification_gate: None,
                },
                true,
            )
            .await
            .expect("enqueue task");
    }

    let tasks = wait_for_tasks(&engine, |ts| {
        ts.len() == 3 && ts.iter().all(|t| t.status == TaskStatus::Done)
    })
    .await;

    // Every task ran in its own distinct worktree and left the primary checkout untouched.
    let worktree_ids: HashSet<String> = tasks
        .iter()
        .map(|t| t.worktree_id.clone().expect("task worktree_id"))
        .collect();
    assert_eq!(worktree_ids.len(), 3, "expected 3 distinct worktrees");
    for (file, label) in [
        ("file_a.txt", "alpha"),
        ("file_b.txt", "beta"),
        ("file_c.txt", "gamma"),
    ] {
        assert_eq!(
            std::fs::read_to_string(repo.join(file)).expect("read primary"),
            base_file_content(label),
            "primary checkout must remain untouched before merge"
        );
    }

    // Verify automatic rate-limit fallback handoff on TASK_ALPHA.
    let alpha_task = tasks
        .iter()
        .find(|t| t.prompt.contains("TASK_ALPHA"))
        .expect("alpha task");
    let alpha_sid = alpha_task.session_id.as_deref().expect("alpha session_id");
    let handoffs = store.list_handoffs(alpha_sid).expect("list handoffs");
    assert_eq!(handoffs.len(), 1, "expected 1 rate-limit fallback handoff");
    assert_eq!(handoffs[0].from_backend, BackendKind::Claude);
    assert_eq!(handoffs[0].to_backend, BackendKind::Codex);

    // 2. Cross-review each task's worktree with a different provider than its author,
    //    then merge ONLY the first hunk of each file via ApplyWorktreeHunks.
    for task in &tasks {
        let sid = task.session_id.clone().expect("session_id");
        let wt_id = task.worktree_id.clone().expect("worktree_id");

        let review_outcome = engine
            .handle_command(
                ClientCommand::RequestCrossReview {
                    session_id: sid,
                    worktree_id: wt_id.clone(),
                    reviewer_backend: None,
                    reviewer_model: None,
                },
                true,
            )
            .await
            .expect("request cross review");
        let CommandOutcome::Direct(ServerEvent::CrossReviewCompleted { review }) = review_outcome
        else {
            panic!("expected CrossReviewCompleted, got {review_outcome:?}");
        };
        assert_ne!(
            review.reviewer_backend, review.author_backend,
            "reviewer must be a different provider than author for task {}",
            task.prompt
        );
        if task.prompt.contains("TASK_ALPHA") {
            // The agent that took over wrote the change, not the one that was asked first.
            assert_eq!(review.author_backend, BackendKind::Codex);
        }

        let diff_outcome = engine
            .handle_command(
                ClientCommand::GetWorktreeDiff {
                    worktree_id: wt_id.clone(),
                },
                true,
            )
            .await
            .expect("get worktree diff");
        let CommandOutcome::Direct(ServerEvent::DiffUpdated { files, .. }) = diff_outcome else {
            panic!("expected DiffUpdated, got {diff_outcome:?}");
        };
        assert_eq!(files.len(), 1, "each task edits exactly 1 file");
        assert_eq!(
            files[0].hunks.len(),
            2,
            "each edited file should have 2 separated hunks"
        );
        let first_hunk_id = files[0].hunks[0].id.clone();

        let apply_outcome = engine
            .handle_command(
                ClientCommand::ApplyWorktreeHunks {
                    worktree_id: wt_id,
                    selected_hunk_ids: vec![first_hunk_id],
                },
                true,
            )
            .await
            .expect("apply selected hunk");
        assert!(
            matches!(apply_outcome, CommandOutcome::Direct(_)),
            "expected ApplyWorktreeHunks to succeed after cross-review, got {apply_outcome:?}"
        );
    }

    // 3. Primary workspace must contain ONLY the selected first hunk in all three files.
    for (file, label) in [
        ("file_a.txt", "alpha"),
        ("file_b.txt", "beta"),
        ("file_c.txt", "gamma"),
    ] {
        assert_eq!(
            std::fs::read_to_string(repo.join(file)).expect("read merged file"),
            expected_only_first_hunk(label),
            "workspace {file} must contain only the selected hunk"
        );
    }

    // 4. Every backend run (4 author/fallback attempts + 3 reviews = 7) must have a
    //    non-Off SandboxPolicy that hides the directories of other sessions, with
    //    backend-specific always_writable_roots.
    let recorded = runs.lock().expect("runs lock").clone();
    assert_eq!(
        recorded.len(),
        7,
        "expected 4 author/fallback runs + 3 review runs, got {recorded:?}"
    );
    let home = dirs::home_dir().expect("home");
    for run in &recorded {
        let policy = run
            .sandbox_policy
            .as_ref()
            .expect("every backend run must carry a SandboxPolicy");
        assert_ne!(
            policy.mode,
            SandboxMode::Off,
            "backend {:?} (review={}) ran with SandboxMode::Off",
            run.backend,
            run.is_review
        );
        let temp_root = tmp.path().join("zeal-sandbox-tmp");
        assert_eq!(policy.temp_dir.parent(), Some(temp_root.as_path()));
        assert!(policy.denied_read_paths.contains(&temp_root));
        assert_eq!(policy.workspace_root, run.workspace_root);
        match run.backend {
            BackendKind::Claude => {
                assert!(policy.always_writable_roots.contains(&home.join(".claude")));
                assert!(!policy.always_writable_roots.contains(&home.join(".codex")));
            }
            BackendKind::Codex => {
                assert!(policy.always_writable_roots.contains(&home.join(".codex")));
                assert!(!policy.always_writable_roots.contains(&home.join(".claude")));
            }
            BackendKind::Native => {
                assert!(policy.always_writable_roots.is_empty());
            }
            _ => {}
        }
    }

    engine.shutdown().await;
}
