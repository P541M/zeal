use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;
use zeal_agents::{
    AgentBackend, AgentError, BackendEvent, BackendTurnRequest, ChildPidCallback,
    PermissionCallback,
};
use zeal_core::{BackendRegistry, CommandOutcome, CoreEngine, EventStore, ZealConfig};
use zeal_protocol::{
    AutonomyMode, BackendKind, ClientCommand, EventEnvelope, ServerEvent, TaskIsolation, TaskStatus,
};

/// Starts one MCP call, one skill call, one bridge call, and one shell command per turn.
struct ToolCallingBackend;

impl AgentBackend for ToolCallingBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Claude
    }

    fn run_turn<'a>(
        &'a self,
        _req: BackendTurnRequest,
        event_tx: mpsc::Sender<BackendEvent>,
        _on_permission: PermissionCallback,
        _on_spawn: Option<ChildPidCallback>,
        _cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>> {
        Box::pin(async move {
            let calls = [
                ("mcp__github__list_issues", "{}"),
                ("Skill", "review"),
                ("mcp__zeal__zeal_repo_map", "{}"),
                ("Bash", "ls"),
            ];
            for (index, (tool_name, input_summary)) in calls.into_iter().enumerate() {
                let started = BackendEvent::ToolCallStarted {
                    call_id: format!("c{index}"),
                    tool_name: tool_name.to_string(),
                    input_summary: input_summary.to_string(),
                    target: None,
                    detail: None,
                };
                event_tx.send(started).await.expect("send event");
            }
            let _ = event_tx.send(BackendEvent::TurnCompleted).await;
            Ok(())
        })
    }
}

async fn wait_for(
    rx: &mut broadcast::Receiver<EventEnvelope>,
    done: impl Fn(&ServerEvent) -> bool,
) {
    tokio::time::timeout(Duration::from_secs(30), async {
        while !done(&rx.recv().await.expect("event").event) {}
    })
    .await
    .expect("expected event in time");
}

#[tokio::test]
async fn turns_tasks_and_subagents_count_each_call_once() {
    let tmp = TempDir::new().expect("tempdir");
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).expect("ws");
    let workspace_root = ws.to_string_lossy().into_owned();
    let mut backends = BackendRegistry::new();
    backends.register(Arc::new(ToolCallingBackend));
    let store = Arc::new(EventStore::open(&tmp.path().join("zeal.db")).expect("db"));
    let engine = CoreEngine::with_shared_store(
        Arc::clone(&store),
        ZealConfig::default(),
        tmp.path().join("state"),
        backends,
        BackendKind::Claude,
    );
    let session = store
        .create_session_with_options(
            &workspace_root,
            None,
            BackendKind::Claude,
            None,
            AutonomyMode::Supervised,
        )
        .expect("session");
    let mut rx = engine.subscribe_broadcast();

    let run = |command| engine.handle_command(command, true);
    let prompt = ClientCommand::SendPrompt {
        session_id: session.id.clone(),
        content: "go".to_string(),
    };
    run(prompt).await.expect("prompt");
    wait_for(&mut rx, |ev| matches!(ev, ServerEvent::TurnCompleted)).await;

    let task = ClientCommand::EnqueueTask {
        workspace_root: workspace_root.clone(),
        prompt: "go".to_string(),
        backend: Some(BackendKind::Claude),
        model: None,
        acp_agent: None,
        isolation: TaskIsolation::Local,
        autonomy_mode: AutonomyMode::Supervised,
        verification_gate: None,
    };
    run(task).await.expect("enqueue");
    wait_for(&mut rx, |ev| match ev {
        ServerEvent::TaskQueueUpdated { tasks } => {
            tasks.iter().any(|t| t.status == TaskStatus::Done)
        }
        _ => false,
    })
    .await;

    let child = ClientCommand::SpawnAgent {
        session_id: session.id.clone(),
        prompt: "go".to_string(),
        backend: BackendKind::Claude,
        model: None,
        acp_agent: None,
        read_only: true,
    };
    run(child).await.expect("spawn");
    wait_for(&mut rx, |ev| match ev {
        ServerEvent::SubagentUpdated { agent } => {
            agent.status == zeal_protocol::SubagentStatus::Completed
        }
        _ => false,
    })
    .await;

    let outcome = run(ClientCommand::GetProfileStats { days: 7 })
        .await
        .expect("stats");
    let CommandOutcome::Direct(ServerEvent::ProfileStatsReport { stats }) = outcome else {
        panic!("unexpected outcome: {outcome:?}");
    };
    // One call of each kind in the turn, the task, and the subagent.
    assert_eq!(stats.mcp_calls, 3);
    assert_eq!(stats.top_mcp.len(), 1);
    assert_eq!(stats.top_mcp[0].name, "github");
    assert_eq!(stats.skill_calls, 3);
    assert_eq!(stats.top_skills[0].name, "review");
    assert_eq!(stats.subagent_calls, 2);
    engine.shutdown().await;
}
