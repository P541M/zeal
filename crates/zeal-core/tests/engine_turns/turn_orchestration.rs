use serde_json::json;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use zeal_agents::{
    AgentBackend, AgentError, BackendEvent, BackendPermissionQuery, BackendPermissionReply,
    BackendTurnRequest, ChildPidCallback, PermissionCallback,
};
use zeal_core::{BackendRegistry, CommandOutcome, CoreEngine, EventStore, ZealConfig};
use zeal_protocol::{
    AutonomyMode, BackendKind, ClientCommand, PermissionDecision, PermissionScope, ServerEvent,
    TurnFailureKind,
};

struct ScriptedBackend {
    kind: BackendKind,
    seen_external_ids: Arc<Mutex<Vec<Option<String>>>>,
    last_perm_reply: Arc<Mutex<Option<BackendPermissionReply>>>,
    ask_permission: bool,
    emit_external_id: Option<String>,
}

impl AgentBackend for ScriptedBackend {
    fn kind(&self) -> BackendKind {
        self.kind
    }

    fn run_turn<'a>(
        &'a self,
        req: BackendTurnRequest,
        event_tx: mpsc::Sender<BackendEvent>,
        on_permission: PermissionCallback,
        _on_spawn: Option<ChildPidCallback>,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>> {
        let seen = Arc::clone(&self.seen_external_ids);
        let last_reply = Arc::clone(&self.last_perm_reply);
        let ask_permission = self.ask_permission;
        let emit_external_id = self.emit_external_id.clone();

        Box::pin(async move {
            seen.lock().expect("lock").push(req.external_session_id);

            if let Some(ext_id) = emit_external_id {
                let _ = event_tx.send(BackendEvent::ExternalSessionId(ext_id)).await;
            }

            if ask_permission {
                let reply = on_permission(BackendPermissionQuery {
                    request_id: "backend-req-1".to_string(),
                    tool_name: "Edit".to_string(),
                    input: json!({ "file_path": "src/lib.rs" }),
                })
                .await;
                *last_reply.lock().expect("lock") = Some(reply.clone());
                if cancel.is_cancelled() {
                    return Err(AgentError::Cancelled);
                }
                match reply {
                    BackendPermissionReply::Allow { .. } => {
                        let _ = event_tx
                            .send(BackendEvent::TokenDelta("edited".to_string()))
                            .await;
                    }
                    BackendPermissionReply::Deny { .. } => {
                        let _ = event_tx
                            .send(BackendEvent::TokenDelta("denied".to_string()))
                            .await;
                    }
                }
            } else {
                let _ = event_tx
                    .send(BackendEvent::TokenDelta(format!("ok: {}", req.prompt)))
                    .await;
            }

            let _ = event_tx.send(BackendEvent::TurnCompleted).await;
            Ok(())
        })
    }
}

#[tokio::test]
async fn supervised_tool_call_pauses_for_approval_without_deadlocking_other_commands() {
    let ws = TempDir::new().expect("ws tempdir");
    let state = TempDir::new().expect("state tempdir");
    let store = EventStore::open(&state.path().join("zeal.db")).expect("open store");
    let last_reply = Arc::new(Mutex::new(None));

    let mut registry = BackendRegistry::new();
    registry.register(Arc::new(ScriptedBackend {
        kind: BackendKind::Claude,
        seen_external_ids: Arc::new(Mutex::new(Vec::new())),
        last_perm_reply: Arc::clone(&last_reply),
        ask_permission: true,
        emit_external_id: None,
    }));

    let engine = CoreEngine::with_backends(
        store,
        ZealConfig::default(),
        state.path().to_path_buf(),
        registry,
        BackendKind::Claude,
    );
    let mut rx = engine.subscribe_broadcast();

    let session_id = match engine
        .handle_command(
            ClientCommand::CreateSession {
                account: None,
                workspace_root: ws.path().to_string_lossy().into_owned(),
                title: Some("Approval".to_string()),
                backend: Some(BackendKind::Claude),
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
            session_id: Some(id),
        } => id,
        other => panic!("expected Accepted, got {other:?}"),
    };

    engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: session_id.clone(),
                content: "edit lib.rs".to_string(),
            },
            true,
        )
        .await
        .expect("send message");

    // Wait for PermissionRequested.
    let request_id = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let env = rx.recv().await.expect("broadcast recv");
            if let ServerEvent::PermissionRequested { request_id, .. } = env.event {
                break request_id;
            }
        }
    })
    .await
    .expect("timed out waiting for PermissionRequested");

    // While pending, ListSessions and SubscribeSession must respond immediately (no deadlock).
    let list_outcome = tokio::time::timeout(
        Duration::from_secs(2),
        engine.handle_command(ClientCommand::ListSessions, true),
    )
    .await
    .expect("ListSessions deadlocked")
    .expect("ListSessions error");
    assert!(matches!(list_outcome, CommandOutcome::Sessions(ref s) if s.len() == 1));

    let sub_outcome = tokio::time::timeout(
        Duration::from_secs(2),
        engine.handle_command(
            ClientCommand::SubscribeSession {
                session_id: session_id.clone(),
                last_seen_seq: 0,
            },
            true,
        ),
    )
    .await
    .expect("SubscribeSession deadlocked")
    .expect("SubscribeSession error");
    assert!(matches!(sub_outcome, CommandOutcome::Replay { .. }));

    // Approve once and verify resolution, audit log, and TurnCompleted.
    engine
        .handle_command(
            ClientCommand::ApprovePermission {
                request_id: request_id.clone(),
                scope: PermissionScope::Once,
            },
            true,
        )
        .await
        .expect("approve permission");

    let mut saw_resolved = false;
    let mut saw_completed = false;
    tokio::time::timeout(Duration::from_secs(5), async {
        while !saw_completed {
            let env = rx.recv().await.expect("broadcast recv");
            match env.event {
                ServerEvent::PermissionResolved {
                    request_id: rid,
                    decision,
                    ..
                } if rid == request_id && decision == PermissionDecision::AllowOnce => {
                    saw_resolved = true;
                }
                ServerEvent::TurnCompleted => saw_completed = true,
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for completion");

    assert!(saw_resolved);
    assert!(matches!(
        *last_reply.lock().expect("lock"),
        Some(BackendPermissionReply::Allow { .. })
    ));

    let audit = engine
        .list_permission_audit(&session_id)
        .await
        .expect("list audit");
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0].decision, PermissionDecision::AllowOnce);
}

#[tokio::test]
async fn deny_permission_and_cancel_turn_unblock_pending_prompt() {
    let ws = TempDir::new().expect("ws tempdir");
    let state = TempDir::new().expect("state tempdir");
    let store = EventStore::open(&state.path().join("zeal.db")).expect("open store");
    let last_reply = Arc::new(Mutex::new(None));

    let mut registry = BackendRegistry::new();
    registry.register(Arc::new(ScriptedBackend {
        kind: BackendKind::Claude,
        seen_external_ids: Arc::new(Mutex::new(Vec::new())),
        last_perm_reply: Arc::clone(&last_reply),
        ask_permission: true,
        emit_external_id: None,
    }));

    let engine = CoreEngine::with_backends(
        store,
        ZealConfig::default(),
        state.path().to_path_buf(),
        registry,
        BackendKind::Claude,
    );
    let mut rx = engine.subscribe_broadcast();

    let session_id = match engine
        .handle_command(
            ClientCommand::CreateSession {
                account: None,
                workspace_root: ws.path().to_string_lossy().into_owned(),
                title: Some("DenyCancel".to_string()),
                backend: Some(BackendKind::Claude),
                model: None,
                autonomy_mode: Some(AutonomyMode::Supervised),
                acp_agent: None,
                reasoning_effort: None,
            },
            true,
        )
        .await
        .expect("create")
    {
        CommandOutcome::Accepted {
            session_id: Some(id),
        } => id,
        other => panic!("expected Accepted, got {other:?}"),
    };

    // 1. DenyPermission delivers Deny to backend.
    engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: session_id.clone(),
                content: "try 1".to_string(),
            },
            true,
        )
        .await
        .expect("send 1");

    let req1 = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let ServerEvent::PermissionRequested { request_id, .. } =
                rx.recv().await.expect("recv").event
            {
                break request_id;
            }
        }
    })
    .await
    .expect("req1");

    engine
        .handle_command(
            ClientCommand::DenyPermission {
                request_id: req1,
                reason: Some("nope".to_string()),
            },
            true,
        )
        .await
        .expect("deny");

    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if matches!(
                rx.recv().await.expect("recv").event,
                ServerEvent::AgentStateChanged { state } if state == "idle"
            ) {
                break;
            }
        }
    })
    .await
    .expect("idle after deny");
    assert!(matches!(
        *last_reply.lock().expect("lock"),
        Some(BackendPermissionReply::Deny { .. })
    ));

    // 2. CancelTurn unblocks a pending permission prompt and returns to idle.
    engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: session_id.clone(),
                content: "try 2".to_string(),
            },
            true,
        )
        .await
        .expect("send 2");

    let _req2 = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let ServerEvent::PermissionRequested { request_id, .. } =
                rx.recv().await.expect("recv").event
            {
                break request_id;
            }
        }
    })
    .await
    .expect("req2");

    engine
        .handle_command(
            ClientCommand::CancelTurn {
                session_id: session_id.clone(),
            },
            true,
        )
        .await
        .expect("cancel");

    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if matches!(
                rx.recv().await.expect("recv").event,
                ServerEvent::AgentStateChanged { state } if state == "idle"
            ) {
                break;
            }
        }
    })
    .await
    .expect("idle after cancel");
}

#[tokio::test]
async fn session_persists_external_session_id_and_resumes_on_second_turn() {
    let ws = TempDir::new().expect("ws tempdir");
    let state = TempDir::new().expect("state tempdir");
    let store = EventStore::open(&state.path().join("zeal.db")).expect("open store");
    let seen_ids = Arc::new(Mutex::new(Vec::new()));
    let seen_models = Arc::new(Mutex::new(Vec::new()));

    struct ModelRecordingBackend {
        kind: BackendKind,
        seen_external_ids: Arc<Mutex<Vec<Option<String>>>>,
        seen_models: Arc<Mutex<Vec<Option<String>>>>,
        emit_external_id: Option<String>,
    }
    impl AgentBackend for ModelRecordingBackend {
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
            let seen_ids = Arc::clone(&self.seen_external_ids);
            let seen_models = Arc::clone(&self.seen_models);
            let emit_id = self.emit_external_id.clone();
            Box::pin(async move {
                seen_ids.lock().expect("lock").push(req.external_session_id);
                seen_models.lock().expect("lock").push(req.model);
                if let Some(id) = emit_id {
                    let _ = event_tx.send(BackendEvent::ExternalSessionId(id)).await;
                }
                let _ = event_tx
                    .send(BackendEvent::TokenDelta(format!("ok: {}", req.prompt)))
                    .await;
                let _ = event_tx.send(BackendEvent::TurnCompleted).await;
                Ok(())
            })
        }
    }

    let mut registry = BackendRegistry::new();
    registry.register(Arc::new(ModelRecordingBackend {
        kind: BackendKind::Claude,
        seen_external_ids: Arc::clone(&seen_ids),
        seen_models: Arc::clone(&seen_models),
        emit_external_id: Some("claude-sess-42".to_string()),
    }));
    registry.register(Arc::new(ModelRecordingBackend {
        kind: BackendKind::Codex,
        seen_external_ids: Arc::new(Mutex::new(Vec::new())),
        seen_models: Arc::new(Mutex::new(Vec::new())),
        emit_external_id: None,
    }));
    registry.register(Arc::new(zeal_agents::EchoBackend::new()));

    let engine = CoreEngine::with_backends(
        store,
        ZealConfig::default(),
        state.path().to_path_buf(),
        registry,
        BackendKind::Claude,
    );
    let mut rx = engine.subscribe_broadcast();

    let session_id = match engine
        .handle_command(
            ClientCommand::CreateSession {
                account: None,
                workspace_root: ws.path().to_string_lossy().into_owned(),
                title: Some("Resume".to_string()),
                backend: Some(BackendKind::Claude),
                model: Some("my-org/custom-model".to_string()),
                autonomy_mode: None,
                acp_agent: None,
                reasoning_effort: None,
            },
            true,
        )
        .await
        .expect("create")
    {
        CommandOutcome::Accepted {
            session_id: Some(id),
        } => id,
        other => panic!("expected Accepted, got {other:?}"),
    };

    for prompt in ["turn 1", "turn 2"] {
        engine
            .handle_command(
                ClientCommand::SendMessage {
                    session_id: session_id.clone(),
                    content: prompt.to_string(),
                },
                true,
            )
            .await
            .expect("send");

        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if matches!(
                    rx.recv().await.expect("recv").event,
                    ServerEvent::AgentStateChanged { state } if state == "idle"
                ) {
                    break;
                }
            }
        })
        .await
        .expect("wait idle");
    }

    assert_eq!(
        *seen_ids.lock().expect("lock"),
        vec![None, Some("claude-sess-42".to_string())]
    );
    assert_eq!(
        *seen_models.lock().expect("lock"),
        vec![
            Some("my-org/custom-model".to_string()),
            Some("my-org/custom-model".to_string()),
        ]
    );

    // Custom model ID survives reopening the store and switching to Codex and back.
    let reopened = EventStore::open(&state.path().join("zeal.db")).expect("reopen");
    assert_eq!(
        reopened
            .get_session(&session_id)
            .expect("get")
            .model
            .as_deref(),
        Some("my-org/custom-model")
    );
    engine
        .handle_command(
            ClientCommand::SetSessionBackend {
                session_id: session_id.clone(),
                backend: BackendKind::Codex,
                model: Some("my-org/custom-model".to_string()),
                acp_agent: None,
                reasoning_effort: None,
            },
            true,
        )
        .await
        .expect("switch to codex");
    engine
        .handle_command(
            ClientCommand::SetSessionBackend {
                session_id: session_id.clone(),
                backend: BackendKind::Claude,
                model: Some("my-org/custom-model".to_string()),
                acp_agent: None,
                reasoning_effort: None,
            },
            true,
        )
        .await
        .expect("switch back to claude");
    assert_eq!(
        engine.list_sessions().await.expect("list")[0]
            .model
            .as_deref(),
        Some("my-org/custom-model")
    );

    // Blank model is stored as None, and switching backend resets external_session_id.
    engine
        .handle_command(
            ClientCommand::SetSessionBackend {
                session_id: session_id.clone(),
                backend: BackendKind::Echo,
                model: Some("   ".to_string()),
                acp_agent: None,
                reasoning_effort: None,
            },
            true,
        )
        .await
        .expect("switch backend");

    let sessions = engine.list_sessions().await.expect("list sessions");
    assert_eq!(sessions[0].active_backend, BackendKind::Echo);
    assert_eq!(sessions[0].external_session_id, None);
    assert_eq!(sessions[0].model, None);
}

#[tokio::test]
async fn dropped_permission_future_cleans_up_pending_and_emits_resolved() {
    struct DroppingPermBackend {
        drop_now: Arc<tokio::sync::Notify>,
    }
    impl AgentBackend for DroppingPermBackend {
        fn kind(&self) -> BackendKind {
            BackendKind::Claude
        }
        fn run_turn<'a>(
            &'a self,
            _req: BackendTurnRequest,
            _event_tx: mpsc::Sender<BackendEvent>,
            on_permission: PermissionCallback,
            _on_spawn: Option<ChildPidCallback>,
            _cancel: CancellationToken,
        ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>> {
            let drop_now = Arc::clone(&self.drop_now);
            Box::pin(async move {
                let fut = on_permission(BackendPermissionQuery {
                    request_id: "req-drop".to_string(),
                    tool_name: "Edit".to_string(),
                    input: json!({ "file_path": "src/lib.rs" }),
                });
                tokio::select! {
                    _ = fut => panic!("permission future should not resolve before being dropped"),
                    () = drop_now.notified() => {}
                }
                Err(AgentError::PermissionTimeout)
            })
        }
    }

    let ws = TempDir::new().expect("ws tempdir");
    let state = TempDir::new().expect("state tempdir");
    let store = EventStore::open(&state.path().join("zeal.db")).expect("open store");
    let drop_now = Arc::new(tokio::sync::Notify::new());
    let mut registry = BackendRegistry::new();
    registry.register(Arc::new(DroppingPermBackend {
        drop_now: Arc::clone(&drop_now),
    }));

    let engine = CoreEngine::with_backends(
        store,
        ZealConfig::default(),
        state.path().to_path_buf(),
        registry,
        BackendKind::Claude,
    );
    let mut rx = engine.subscribe_broadcast();

    let session_id = match engine
        .handle_command(
            ClientCommand::CreateSession {
                account: None,
                workspace_root: ws.path().to_string_lossy().into_owned(),
                title: Some("DropTest".to_string()),
                backend: Some(BackendKind::Claude),
                model: None,
                autonomy_mode: Some(AutonomyMode::Supervised),
                acp_agent: None,
                reasoning_effort: None,
            },
            true,
        )
        .await
        .expect("create")
    {
        CommandOutcome::Accepted {
            session_id: Some(id),
        } => id,
        other => panic!("expected Accepted, got {other:?}"),
    };

    engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: session_id.clone(),
                content: "go".to_string(),
            },
            true,
        )
        .await
        .expect("send");

    let mut request_id = String::new();
    let mut saw_resolved = false;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match rx.recv().await.expect("recv").event {
                ServerEvent::PermissionRequested {
                    request_id: rid, ..
                } => {
                    request_id = rid;
                    drop_now.notify_one();
                }
                ServerEvent::PermissionResolved {
                    request_id: rid,
                    decision,
                    decided_by,
                } if rid == request_id => {
                    assert_eq!(decision, PermissionDecision::Deny);
                    assert_ne!(decided_by, "user");
                    saw_resolved = true;
                }
                ServerEvent::AgentStateChanged { state } if state == "idle" => break,
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for idle");

    assert!(
        saw_resolved,
        "dropped permission future must emit PermissionResolved"
    );
    let stale_approve = engine
        .handle_command(
            ClientCommand::ApprovePermission {
                request_id,
                scope: PermissionScope::Session,
            },
            true,
        )
        .await
        .expect("stale approve");
    assert!(
        matches!(stale_approve, CommandOutcome::Rejected { .. }),
        "stale request_id must be removed from pending_permissions: {stale_approve:?}"
    );
    let audit = engine
        .list_permission_audit(&session_id)
        .await
        .expect("audit");
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0].decision, PermissionDecision::Deny);
    assert_ne!(audit[0].decided_by, "user");
}

#[tokio::test]
async fn tool_output_streaming_redaction_paging_and_cancel_drain() {
    use zeal_protocol::ToolCallStatus;

    struct ToolPipelineBackend;

    impl AgentBackend for ToolPipelineBackend {
        fn kind(&self) -> BackendKind {
            BackendKind::Claude
        }

        fn run_turn<'a>(
            &'a self,
            req: BackendTurnRequest,
            event_tx: mpsc::Sender<BackendEvent>,
            on_permission: PermissionCallback,
            _on_spawn: Option<ChildPidCallback>,
            cancel: CancellationToken,
        ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>> {
            Box::pin(async move {
                if req.prompt == "deny-then-fail" {
                    let _ = event_tx
                        .send(BackendEvent::ToolCallStarted {
                            call_id: "call-denied".to_string(),
                            tool_name: "Bash".to_string(),
                            input_summary: "rm -rf /".to_string(),
                            target: Some("rm -rf /".to_string()),
                            detail: None,
                        })
                        .await;
                    let _ = on_permission(BackendPermissionQuery {
                        request_id: "req-deny".to_string(),
                        tool_name: "Bash".to_string(),
                        input: json!({ "command": "rm -rf /" }),
                    })
                    .await;
                    let _ = event_tx
                        .send(BackendEvent::ToolCallCompleted {
                            call_id: "call-denied".to_string(),
                            is_error: true,
                            summary: "Declined".to_string(),
                            status: ToolCallStatus::Denied,
                            output: None,
                            total_output_bytes: None,
                            truncated: false,
                        })
                        .await;
                    let _ = event_tx
                        .send(BackendEvent::ToolCallStarted {
                            call_id: "call-failed".to_string(),
                            tool_name: "Bash".to_string(),
                            input_summary: "false".to_string(),
                            target: Some("false".to_string()),
                            detail: None,
                        })
                        .await;
                    let _ = event_tx
                        .send(BackendEvent::ToolCallCompleted {
                            call_id: "call-failed".to_string(),
                            is_error: true,
                            summary: "Exit 1".to_string(),
                            status: ToolCallStatus::Failed,
                            output: None,
                            total_output_bytes: None,
                            truncated: false,
                        })
                        .await;
                    let _ = event_tx.send(BackendEvent::TurnCompleted).await;
                    return Ok(());
                }
                if req.prompt == "cancel-me" {
                    let _ = event_tx
                        .send(BackendEvent::ToolCallStarted {
                            call_id: "call-hang".to_string(),
                            tool_name: "Bash".to_string(),
                            input_summary: "sleep 60".to_string(),
                            target: Some("sleep 60".to_string()),
                            detail: None,
                        })
                        .await;
                    cancel.cancelled().await;
                    return Err(AgentError::Cancelled);
                }

                // Emit a call with split secret, ANSI escapes, and >4 KiB output for paging.
                let _ = event_tx
                    .send(BackendEvent::ToolCallStarted {
                        call_id: "call-big".to_string(),
                        tool_name: "Bash".to_string(),
                        input_summary: "cargo test".to_string(),
                        target: Some("cargo test".to_string()),
                        detail: Some("cwd: /repo\ncargo test".to_string()),
                    })
                    .await;
                let _ = event_tx
                    .send(BackendEvent::ToolCallOutput {
                        call_id: "call-big".to_string(),
                        chunk: "\x1b[32mtoken=github_pat_".to_string(),
                        is_error: false,
                    })
                    .await;
                let _ = event_tx
                    .send(BackendEvent::ToolCallOutput {
                        call_id: "call-big".to_string(),
                        chunk: "11ABCDEF1234567890\x1b[0m\n".to_string(),
                        is_error: false,
                    })
                    .await;
                let big_line = "x".repeat(200) + "\n";
                for _ in 0..35 {
                    let _ = event_tx
                        .send(BackendEvent::ToolCallOutput {
                            call_id: "call-big".to_string(),
                            chunk: big_line.clone(),
                            is_error: false,
                        })
                        .await;
                }
                let _ = event_tx
                    .send(BackendEvent::ToolCallCompleted {
                        call_id: "call-big".to_string(),
                        is_error: false,
                        summary: "Exit 0".to_string(),
                        status: ToolCallStatus::Completed,
                        output: None,
                        total_output_bytes: None,
                        truncated: false,
                    })
                    .await;
                let _ = event_tx.send(BackendEvent::TurnCompleted).await;
                Ok(())
            })
        }
    }

    let tmp = TempDir::new().expect("tempdir");
    let store = EventStore::open(&tmp.path().join("state.db")).expect("open");
    let mut registry = BackendRegistry::new();
    registry.register(Arc::new(ToolPipelineBackend));
    let engine = CoreEngine::with_backends(
        store,
        ZealConfig::default(),
        tmp.path().to_path_buf(),
        registry,
        BackendKind::Claude,
    );
    let mut rx = engine.subscribe_broadcast();

    let session_id = match engine
        .handle_command(
            ClientCommand::CreateSession {
                account: None,
                workspace_root: tmp.path().to_string_lossy().to_string(),
                title: Some("tool-pipeline".to_string()),
                backend: Some(BackendKind::Claude),
                model: None,
                autonomy_mode: Some(AutonomyMode::Supervised),
                acp_agent: None,
                reasoning_effort: None,
            },
            true,
        )
        .await
        .expect("create")
    {
        CommandOutcome::Accepted {
            session_id: Some(id),
        } => id,
        other => panic!("expected Accepted, got {other:?}"),
    };

    engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: session_id.clone(),
                content: "run".to_string(),
            },
            true,
        )
        .await
        .expect("send");

    let mut streamed = String::new();
    let mut saw_completed = false;
    let mut has_more = false;
    let mut saw_duration = false;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match rx.recv().await.expect("recv").event {
                ServerEvent::ToolCallOutput { call_id, chunk, .. } if call_id == "call-big" => {
                    streamed.push_str(&chunk);
                }
                ServerEvent::ToolCallCompleted {
                    call_id,
                    status,
                    duration_ms,
                    truncated,
                    has_more_output,
                    ..
                } if call_id == "call-big" => {
                    assert_eq!(status, Some(ToolCallStatus::Completed));
                    saw_duration = duration_ms.is_some();
                    assert!(truncated);
                    has_more = has_more_output;
                    saw_completed = true;
                    // Finding 5: tool_call_details must already be persisted before
                    // ToolCallCompleted is broadcast, so an immediate page query succeeds.
                    let immediate = engine
                        .handle_command(
                            ClientCommand::GetToolCallOutput {
                                session_id: session_id.clone(),
                                call_id: "call-big".to_string(),
                                offset_bytes: streamed.len() as u64,
                                max_bytes: 512,
                            },
                            true,
                        )
                        .await
                        .expect("immediate page");
                    assert!(
                        matches!(
                            immediate,
                            CommandOutcome::Direct(ServerEvent::ToolCallOutputPage { .. })
                        ),
                        "expected immediate ToolCallOutputPage without race, got {immediate:?}"
                    );
                }
                ServerEvent::AgentStateChanged { state } if state == "idle" => break,
                _ => {}
            }
        }
    })
    .await
    .expect("wait idle");

    assert!(saw_completed);
    assert!(saw_duration);
    assert!(has_more);
    assert!(!streamed.contains("github_pat_"));
    assert!(!streamed.contains("11ABCDEF1234567890"));
    assert!(streamed.contains("[REDACTED]"));
    assert!(!streamed.contains("\x1b["));

    // Page remaining output via GetToolCallOutput.
    let page = engine
        .handle_command(
            ClientCommand::GetToolCallOutput {
                session_id: session_id.clone(),
                call_id: "call-big".to_string(),
                offset_bytes: streamed.len() as u64,
                max_bytes: 4096,
            },
            true,
        )
        .await
        .expect("page");
    match page {
        CommandOutcome::Direct(ServerEvent::ToolCallOutputPage {
            content,
            next_offset_bytes,
            total_bytes,
            ..
        }) => {
            assert!(!content.is_empty());
            assert!(next_offset_bytes > streamed.len() as u64);
            assert!(total_bytes > streamed.len() as u64);
        }
        other => panic!("expected ToolCallOutputPage, got {other:?}"),
    }

    // Cancel an in-flight tool call and verify it drains as Cancelled (never stuck Running).
    engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: session_id.clone(),
                content: "cancel-me".to_string(),
            },
            true,
        )
        .await
        .expect("send cancel-me");

    let mut saw_cancelled_drain = false;
    let mut saw_turn_cancelled = false;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match rx.recv().await.expect("recv").event {
                ServerEvent::ToolCallStarted { call_id, .. } if call_id == "call-hang" => {
                    engine
                        .handle_command(
                            ClientCommand::CancelTurn {
                                session_id: session_id.clone(),
                            },
                            true,
                        )
                        .await
                        .expect("cancel");
                }
                ServerEvent::ToolCallCompleted {
                    call_id,
                    status,
                    is_error,
                    ..
                } if call_id == "call-hang" => {
                    assert_eq!(status, Some(ToolCallStatus::Cancelled));
                    assert!(!is_error);
                    saw_cancelled_drain = true;
                }
                ServerEvent::TurnCancelled => {
                    saw_turn_cancelled = true;
                }
                ServerEvent::AgentStateChanged { state } if state == "idle" => break,
                _ => {}
            }
        }
    })
    .await
    .expect("wait cancel idle");
    assert!(saw_cancelled_drain);
    assert!(saw_turn_cancelled, "expected TurnCancelled before idle");

    // Finding 2: a directly-reported Denied call pops its denied_tools entry so a
    // subsequent Failed call for the same tool is not misclassified as Denied.
    engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: session_id.clone(),
                content: "deny-then-fail".to_string(),
            },
            true,
        )
        .await
        .expect("send deny-then-fail");

    let mut denied_status = None;
    let mut failed_status = None;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match rx.recv().await.expect("recv").event {
                ServerEvent::ToolCallCompleted {
                    call_id, status, ..
                } if call_id == "call-denied" => {
                    denied_status = status;
                }
                ServerEvent::ToolCallCompleted {
                    call_id, status, ..
                } if call_id == "call-failed" => {
                    failed_status = status;
                }
                ServerEvent::AgentStateChanged { state } if state == "idle" => break,
                _ => {}
            }
        }
    })
    .await
    .expect("wait deny-then-fail idle");
    assert_eq!(denied_status, Some(ToolCallStatus::Denied));
    assert_eq!(failed_status, Some(ToolCallStatus::Failed));
}

#[tokio::test]
async fn turn_summary_records_execution_evidence_outcomes_and_crash_recovery() {
    use zeal_protocol::{
        ToolCallStatus, TurnCategoryStatus, TurnChangesScope, TurnCheckKind, TurnCheckOutcome,
        TurnOutcome,
    };

    struct SummaryBackend;

    impl AgentBackend for SummaryBackend {
        fn kind(&self) -> BackendKind {
            BackendKind::Echo
        }

        fn run_turn<'a>(
            &'a self,
            request: BackendTurnRequest,
            events: mpsc::Sender<BackendEvent>,
            _on_permission: PermissionCallback,
            _on_spawn: Option<ChildPidCallback>,
            cancel: CancellationToken,
        ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>> {
            Box::pin(async move {
                match request.prompt.as_str() {
                    "casual" => {
                        let _ = events
                            .send(BackendEvent::TokenDelta("Hello there!".to_string()))
                            .await;
                        let _ = events
                            .send(BackendEvent::UsageUpdated {
                                input_tokens: Some(100),
                                cached_tokens: None,
                                output_tokens: Some(25),
                                cost_micros: Some(500),
                                context_window_tokens: None,
                            })
                            .await;
                        Ok(())
                    }
                    "coding" => {
                        // Edit a real file in the workspace so shadow-repo delta sees it.
                        let path = request.workspace_root.join("src").join("lib.rs");
                        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                        std::fs::write(&path, "pub fn answer() -> u32 {\n    42\n}\n").unwrap();

                        let _ = events
                            .send(BackendEvent::ToolCallStarted {
                                call_id: "edit-1".to_string(),
                                tool_name: "write_file".to_string(),
                                input_summary: "src/lib.rs".to_string(),
                                target: Some("src/lib.rs".to_string()),
                                detail: None,
                            })
                            .await;
                        let _ = events
                            .send(BackendEvent::ToolCallCompleted {
                                call_id: "edit-1".to_string(),
                                is_error: false,
                                summary: "Wrote src/lib.rs".to_string(),
                                status: ToolCallStatus::Completed,
                                output: None,
                                total_output_bytes: None,
                                truncated: false,
                            })
                            .await;

                        let _ = events
                            .send(BackendEvent::ToolCallStarted {
                                call_id: "test-1".to_string(),
                                tool_name: "run_shell".to_string(),
                                input_summary: "cargo test -p demo".to_string(),
                                target: Some("cargo test -p demo".to_string()),
                                detail: None,
                            })
                            .await;
                        let _ = events
                            .send(BackendEvent::ToolCallCompleted {
                                call_id: "test-1".to_string(),
                                is_error: false,
                                summary: "ok".to_string(),
                                status: ToolCallStatus::Completed,
                                output: Some("test result: ok".to_string()),
                                total_output_bytes: Some(15),
                                truncated: false,
                            })
                            .await;

                        let _ = events
                            .send(BackendEvent::ToolCallStarted {
                                call_id: "gh-1".to_string(),
                                tool_name: "run_shell".to_string(),
                                input_summary: "gh pr create --fill".to_string(),
                                target: Some("gh pr create --fill".to_string()),
                                detail: None,
                            })
                            .await;
                        let _ = events
                            .send(BackendEvent::ToolCallCompleted {
                                call_id: "gh-1".to_string(),
                                is_error: false,
                                summary: "Created".to_string(),
                                status: ToolCallStatus::Completed,
                                output: Some("https://github.com/Acme/Zeal/pull/99\n".to_string()),
                                total_output_bytes: Some(36),
                                truncated: false,
                            })
                            .await;

                        // Assistant falsely claims build and lint passed in prose!
                        let _ = events
                            .send(BackendEvent::TokenDelta(
                                "Done! Build and lint checks passed with zero warnings."
                                    .to_string(),
                            ))
                            .await;
                        Ok(())
                    }
                    "cancel-check" => {
                        let _ = events
                            .send(BackendEvent::ToolCallStarted {
                                call_id: "hang-test".to_string(),
                                tool_name: "run_shell".to_string(),
                                input_summary: "cargo test --workspace".to_string(),
                                target: Some("cargo test --workspace".to_string()),
                                detail: None,
                            })
                            .await;
                        cancel.cancelled().await;
                        Err(AgentError::Cancelled)
                    }
                    _ => Err(AgentError::Protocol(
                        "simulated backend failure".to_string(),
                    )),
                }
            })
        }
    }

    let tmp = TempDir::new().expect("tempdir");
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let db = tmp.path().join("state.db");
    let store = EventStore::open(&db).expect("open store");
    let mut registry = BackendRegistry::new();
    registry.register(Arc::new(SummaryBackend));
    let engine = CoreEngine::with_backends(
        store,
        ZealConfig::default(),
        tmp.path().to_path_buf(),
        registry,
        BackendKind::Echo,
    );
    let mut rx = engine.subscribe_broadcast();

    let session_id = match engine
        .handle_command(
            ClientCommand::CreateSession {
                account: None,
                workspace_root: ws.to_string_lossy().into_owned(),
                title: Some("summary-test".to_string()),
                backend: Some(BackendKind::Echo),
                model: None,
                autonomy_mode: Some(AutonomyMode::AutoWorkspace),
                acp_agent: None,
                reasoning_effort: None,
            },
            true,
        )
        .await
        .expect("create session")
    {
        CommandOutcome::Accepted {
            session_id: Some(id),
        } => id,
        other => panic!("unexpected: {other:?}"),
    };

    // 1. Casual chat turn -> lightweight summary, zero files/checks.
    engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: session_id.clone(),
                content: "casual".to_string(),
            },
            true,
        )
        .await
        .expect("send casual");
    let mut casual_summary = None;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match rx.recv().await.expect("recv").event {
                ServerEvent::TurnSummary { summary } => casual_summary = Some(summary),
                ServerEvent::AgentStateChanged { state } if state == "idle" => break,
                _ => {}
            }
        }
    })
    .await
    .expect("casual idle");
    let casual = casual_summary.expect("casual TurnSummary");
    assert_eq!(casual.outcome, TurnOutcome::Completed);
    assert!(!casual.is_meaningful_coding_turn());
    assert!(casual.changes.files.is_empty());
    assert!(casual.checks.is_empty());
    assert_eq!(casual.usage.total_tokens(), Some(125));

    // 2. Coding turn -> exact execution evidence, never trusting prose claims.
    engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: session_id.clone(),
                content: "coding".to_string(),
            },
            true,
        )
        .await
        .expect("send coding");
    let mut coding_summary = None;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match rx.recv().await.expect("recv").event {
                ServerEvent::TurnSummary { summary } => coding_summary = Some(summary),
                ServerEvent::AgentStateChanged { state } if state == "idle" => break,
                _ => {}
            }
        }
    })
    .await
    .expect("coding idle");
    let coding = coding_summary.expect("coding TurnSummary");
    assert_eq!(coding.outcome, TurnOutcome::Completed);
    assert!(coding.is_meaningful_coding_turn());
    assert_eq!(
        coding.category_status(TurnCheckKind::Test),
        TurnCategoryStatus::Passed
    );
    assert_eq!(
        coding.category_status(TurnCheckKind::Build),
        TurnCategoryStatus::Unrun
    );
    assert_eq!(
        coding.category_status(TurnCheckKind::Lint),
        TurnCategoryStatus::Unrun
    );
    assert_eq!(coding.pull_requests.len(), 1);
    assert_eq!(
        coding.pull_requests[0].url(),
        "https://github.com/Acme/Zeal/pull/99"
    );

    // 3. Cancelled turn -> TurnOutcome::Cancelled + Aborted in-flight check.
    engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: session_id.clone(),
                content: "cancel-check".to_string(),
            },
            true,
        )
        .await
        .expect("send cancel-check");
    let mut cancelled_summary = None;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match rx.recv().await.expect("recv").event {
                ServerEvent::ToolCallStarted { call_id, .. } if call_id == "hang-test" => {
                    engine
                        .handle_command(
                            ClientCommand::CancelTurn {
                                session_id: session_id.clone(),
                            },
                            true,
                        )
                        .await
                        .expect("cancel");
                }
                ServerEvent::TurnSummary { summary } => cancelled_summary = Some(summary),
                ServerEvent::AgentStateChanged { state } if state == "idle" => break,
                _ => {}
            }
        }
    })
    .await
    .expect("cancel idle");
    let cancelled = cancelled_summary.expect("cancelled TurnSummary");
    assert_eq!(cancelled.outcome, TurnOutcome::Cancelled);
    assert_eq!(cancelled.checks.len(), 1);
    assert_eq!(cancelled.checks[0].outcome, TurnCheckOutcome::Aborted);

    // 4. Failed turn -> TurnOutcome::Failed with reason.
    engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: session_id.clone(),
                content: "fail".to_string(),
            },
            true,
        )
        .await
        .expect("send fail");
    let mut failed_summary = None;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match rx.recv().await.expect("recv").event {
                ServerEvent::TurnSummary { summary } => failed_summary = Some(summary),
                ServerEvent::AgentStateChanged { state } if state == "idle" => break,
                _ => {}
            }
        }
    })
    .await
    .expect("fail idle");
    let failed = failed_summary.expect("failed TurnSummary");
    assert_eq!(failed.outcome, TurnOutcome::Failed);
    assert!(
        failed
            .reason
            .as_deref()
            .is_some_and(|r| r.contains("simulated backend failure"))
    );

    // 5. Starting a daemon closes the turn that a crashed one left running.
    let store = EventStore::open(&db).expect("reopen store");
    let crashed_user_seq = store
        .append_event(
            &session_id,
            None,
            &ServerEvent::UserMessage {
                content: "crash mid-turn".to_string(),
            },
        )
        .unwrap()
        .seq;
    store
        .append_event(
            &session_id,
            None,
            &ServerEvent::AgentStateChanged {
                state: "streaming".to_string(),
            },
        )
        .unwrap();
    store
        .append_event(
            &session_id,
            None,
            &ServerEvent::ModelReported {
                report: zeal_protocol::ModelReport {
                    turn_seq: crashed_user_seq,
                    backend: BackendKind::Claude,
                    requested: None,
                    model: "claude-opus-4-6".to_string(),
                },
            },
        )
        .unwrap();
    store
        .append_event(
            &session_id,
            None,
            &ServerEvent::ToolCallStarted {
                call_id: "crashed-test".to_string(),
                tool_name: "run_shell".to_string(),
                input_summary: "cargo test".to_string(),
                target: None,
                detail: None,
            },
        )
        .unwrap();
    store
        .append_event(
            &session_id,
            None,
            &ServerEvent::PermissionRequested {
                request_id: "dead-request".to_string(),
                session_id: session_id.clone(),
                tool_name: "run_shell".to_string(),
                summary: "run cargo test".to_string(),
                detail: String::new(),
                details: None,
            },
        )
        .unwrap();
    let waiting_seq = store
        .append_event(
            &session_id,
            None,
            &ServerEvent::UserMessage {
                content: "never sent".to_string(),
            },
        )
        .unwrap()
        .seq;

    let subscribe = || ClientCommand::SubscribeSession {
        session_id: session_id.clone(),
        last_seen_seq: 0,
    };
    // Only the daemon knows that no other process runs the turn, so attaching leaves it open.
    match engine.handle_command(subscribe(), true).await.unwrap() {
        CommandOutcome::Replay { events, .. } => assert!(matches!(
            events.last().map(|e| &e.event),
            Some(ServerEvent::UserMessage { .. })
        )),
        other => panic!("unexpected replay: {other:?}"),
    }
    engine.start_task_queue().await;

    let replay_events = match engine
        .handle_command(subscribe(), true)
        .await
        .expect("subscribe")
    {
        CommandOutcome::Replay { events, .. } => events,
        other => panic!("unexpected replay: {other:?}"),
    };
    let interrupted = replay_events
        .iter()
        .rev()
        .find_map(|e| match &e.event {
            ServerEvent::TurnSummary { summary } if summary.outcome == TurnOutcome::Interrupted => {
                Some(summary)
            }
            _ => None,
        })
        .expect("interrupted TurnSummary after crash recovery");
    assert_eq!(interrupted.elapsed_ms, None);
    assert!(matches!(
        interrupted.changes.scope,
        TurnChangesScope::Unavailable { .. }
    ));
    assert_eq!(interrupted.checks.len(), 1);
    assert_eq!(interrupted.checks[0].outcome, TurnCheckOutcome::Aborted);
    assert_eq!(interrupted.models, vec!["claude-opus-4-6".to_string()]);

    // Nothing waits for the permission any more, and both prompts say what became of them.
    assert!(replay_events.iter().any(|e| matches!(
        &e.event,
        ServerEvent::PermissionResolved { request_id, decision: PermissionDecision::Deny, .. }
            if request_id == "dead-request"
    )));
    let stopped: Vec<_> = replay_events
        .iter()
        .filter_map(|e| match &e.event {
            ServerEvent::TurnInterrupted {
                turn_seq,
                kind: TurnFailureKind::DaemonRestarted,
                ambiguous_tools,
                affected_tools,
                ..
            } => Some((*turn_seq, *ambiguous_tools, affected_tools.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        stopped,
        [
            (interrupted.turn_seq, true, vec!["run_shell".to_string()]),
            (waiting_seq, false, Vec::new()),
        ]
    );
}

#[tokio::test]
async fn stopped_and_failed_turns_can_be_retried_without_a_second_prompt() {
    struct RecoveryBackend {
        prompts: Arc<Mutex<Vec<String>>>,
    }

    impl AgentBackend for RecoveryBackend {
        fn kind(&self) -> BackendKind {
            BackendKind::Echo
        }

        fn run_turn<'a>(
            &'a self,
            request: BackendTurnRequest,
            events: mpsc::Sender<BackendEvent>,
            _on_permission: PermissionCallback,
            _on_spawn: Option<ChildPidCallback>,
            cancel: CancellationToken,
        ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>> {
            Box::pin(async move {
                let first_try = {
                    let mut prompts = self.prompts.lock().expect("lock");
                    let first = !prompts.contains(&request.prompt);
                    prompts.push(request.prompt.clone());
                    first
                };
                match request.prompt.as_str() {
                    "hang" => {
                        for event in [
                            BackendEvent::TokenDelta("partial".to_string()),
                            BackendEvent::ToolCallStarted {
                                call_id: "write-1".to_string(),
                                tool_name: "write_file".to_string(),
                                input_summary: "a.txt".to_string(),
                                target: None,
                                detail: None,
                            },
                        ] {
                            let _ = events.send(event).await;
                        }
                        cancel.cancelled().await;
                        Err(AgentError::Cancelled)
                    }
                    "limited" if first_try => {
                        let _ = events
                            .send(BackendEvent::RateLimitHit {
                                reset_at_unix: Some(4_000_000_000),
                                message: "slow down".to_string(),
                            })
                            .await;
                        Err(AgentError::Protocol("exit code 1".to_string()))
                    }
                    _ => Ok(()),
                }
            })
        }
    }

    let tmp = TempDir::new().expect("tempdir");
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let mut registry = BackendRegistry::new();
    registry.register(Arc::new(RecoveryBackend {
        prompts: Arc::clone(&prompts),
    }));
    let engine = CoreEngine::with_backends(
        EventStore::open(&tmp.path().join("state.db")).expect("open store"),
        ZealConfig::default(),
        tmp.path().to_path_buf(),
        registry,
        BackendKind::Echo,
    );
    let mut rx = engine.subscribe_broadcast();
    let CommandOutcome::Accepted {
        session_id: Some(session_id),
    } = engine
        .handle_command(
            ClientCommand::CreateSession {
                account: None,
                workspace_root: ws.to_string_lossy().into_owned(),
                title: None,
                backend: Some(BackendKind::Echo),
                model: None,
                autonomy_mode: Some(AutonomyMode::AutoWorkspace),
                acp_agent: None,
                reasoning_effort: None,
            },
            true,
        )
        .await
        .expect("create session")
    else {
        panic!("the session was not created");
    };
    let run = |command| {
        let engine = &engine;
        async move { engine.handle_command(command, true).await.expect("command") }
    };
    let send = |content: &str| {
        run(ClientCommand::SendPrompt {
            session_id: session_id.clone(),
            content: content.to_string(),
        })
    };
    let retry = |turn_seq| {
        run(ClientCommand::RetryTurn {
            session_id: session_id.clone(),
            turn_seq,
        })
    };
    // Collects events up to and including the one that `last` accepts.
    let mut until = async |last: &dyn Fn(&ServerEvent) -> bool| {
        tokio::time::timeout(Duration::from_secs(10), async {
            let mut seen = Vec::new();
            loop {
                let envelope = rx.recv().await.expect("recv");
                let done = last(&envelope.event);
                seen.push(envelope);
                if done {
                    return seen;
                }
            }
        })
        .await
        .expect("event")
    };
    let is_idle = |event: &ServerEvent| matches!(event, ServerEvent::AgentStateChanged { state } if state == "idle");
    let user_seq = |events: &[zeal_protocol::EventEnvelope]| {
        events
            .iter()
            .find(|e| matches!(e.event, ServerEvent::UserMessage { .. }))
            .map(|e| e.seq)
            .expect("user message")
    };

    // A message sent during a turn waits. Stopping ends the turn and drops what waits.
    send("hang").await;
    let started = until(&|e| matches!(e, ServerEvent::ToolCallStarted { .. })).await;
    let hang_seq = user_seq(&started);
    send("limited").await;
    let queued = until(&|e| matches!(e, ServerEvent::TurnQueued { .. })).await;
    let limited_seq = user_seq(&queued);
    assert!(matches!(
        queued.last().map(|e| &e.event),
        Some(ServerEvent::TurnQueued { user_seq, position: 1 }) if *user_seq == limited_seq
    ));
    assert!(
        matches!(retry(limited_seq).await, CommandOutcome::Rejected { .. }),
        "a running session has nothing to retry"
    );
    run(ClientCommand::CancelTurn {
        session_id: session_id.clone(),
    })
    .await;
    let mut stopped = until(&is_idle).await;
    stopped.extend(until(&is_idle).await);
    let reports: Vec<_> = stopped
        .iter()
        .filter_map(|e| match &e.event {
            ServerEvent::TurnInterrupted {
                turn_seq,
                kind: TurnFailureKind::Interrupted,
                has_partial_output,
                ambiguous_tools,
                affected_tools,
                ..
            } => Some((
                *turn_seq,
                *has_partial_output,
                *ambiguous_tools,
                affected_tools.clone(),
            )),
            _ => None,
        })
        .collect();
    assert_eq!(
        reports,
        [
            (hang_seq, true, true, vec!["write_file".to_string()]),
            (limited_seq, false, false, Vec::new()),
        ]
    );
    assert_eq!(*prompts.lock().expect("lock"), ["hang"]);

    // Only the latest message can be retried. The first try hits a limit.
    assert!(matches!(
        retry(hang_seq).await,
        CommandOutcome::Rejected { .. }
    ));
    assert!(matches!(
        retry(limited_seq).await,
        CommandOutcome::Accepted { .. }
    ));
    let limited = until(&is_idle).await;
    assert!(limited.iter().any(|e| matches!(
        &e.event,
        ServerEvent::TurnInterrupted {
            turn_seq,
            kind: TurnFailureKind::RateLimit,
            reset_at_unix: Some(4_000_000_000),
            had_side_effects: false,
            ..
        } if *turn_seq == limited_seq
    )));

    // The second try completes, and then there is nothing left to retry.
    assert!(matches!(
        retry(limited_seq).await,
        CommandOutcome::Accepted { .. }
    ));
    let completed = until(&is_idle).await;
    assert!(
        completed
            .iter()
            .any(|e| matches!(e.event, ServerEvent::TurnCompleted))
    );
    assert!(matches!(
        retry(limited_seq).await,
        CommandOutcome::Rejected { .. }
    ));
    assert_eq!(
        *prompts.lock().expect("lock"),
        ["hang", "limited", "limited"]
    );
    let stored = engine.events_since(&session_id, 0).await.expect("events");
    let user_messages = stored
        .iter()
        .filter(|e| matches!(e.event, ServerEvent::UserMessage { .. }))
        .count();
    assert_eq!(user_messages, 2, "a retry must not add a user message");
}

#[tokio::test]
async fn reported_model_is_stored_apart_from_the_selection() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct MultiModelBackend {
        turn_num: Arc<AtomicUsize>,
    }
    impl AgentBackend for MultiModelBackend {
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
            let n = self.turn_num.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                match n {
                    0 => {
                        let _ = event_tx
                            .send(BackendEvent::ModelReported("model-a".to_string()))
                            .await;
                        let _ = event_tx
                            .send(BackendEvent::TokenDelta("hel".to_string()))
                            .await;
                        let _ = event_tx
                            .send(BackendEvent::ModelReported("model-a".to_string()))
                            .await;
                        let _ = event_tx
                            .send(BackendEvent::ModelReported("model-b".to_string()))
                            .await;
                        let _ = event_tx
                            .send(BackendEvent::TokenDelta("lo".to_string()))
                            .await;
                        let _ = event_tx
                            .send(BackendEvent::UsageUpdated {
                                input_tokens: Some(10),
                                cached_tokens: None,
                                output_tokens: Some(5),
                                cost_micros: Some(100),
                                context_window_tokens: None,
                            })
                            .await;
                        let _ = event_tx.send(BackendEvent::TurnCompleted).await;
                        Ok(())
                    }
                    1 => {
                        let _ = event_tx
                            .send(BackendEvent::ModelReported("model-c".to_string()))
                            .await;
                        let _ = event_tx
                            .send(BackendEvent::TokenDelta("second".to_string()))
                            .await;
                        let _ = event_tx.send(BackendEvent::TurnCompleted).await;
                        Ok(())
                    }
                    _ => Err(AgentError::Protocol(
                        "There's an issue with the selected model (bad-model).".to_string(),
                    )),
                }
            })
        }
    }

    struct UnusedCodex {
        calls: Arc<AtomicUsize>,
    }
    impl AgentBackend for UnusedCodex {
        fn kind(&self) -> BackendKind {
            BackendKind::Codex
        }
        fn run_turn<'a>(
            &'a self,
            _req: BackendTurnRequest,
            _event_tx: mpsc::Sender<BackendEvent>,
            _on_permission: PermissionCallback,
            _on_spawn: Option<ChildPidCallback>,
            _cancel: CancellationToken,
        ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(()) })
        }
    }

    let ws = TempDir::new().expect("ws");
    let state = TempDir::new().expect("state");
    let db = state.path().join("zeal.db");
    let store = Arc::new(EventStore::open(&db).expect("store"));
    let codex_calls = Arc::new(AtomicUsize::new(0));
    let mut registry = BackendRegistry::new();
    registry.register(Arc::new(MultiModelBackend {
        turn_num: Arc::new(AtomicUsize::new(0)),
    }));
    registry.register(Arc::new(UnusedCodex {
        calls: Arc::clone(&codex_calls),
    }));

    let engine = CoreEngine::with_shared_store(
        Arc::clone(&store),
        ZealConfig::default(),
        state.path().to_path_buf(),
        registry,
        BackendKind::Claude,
    );
    let mut rx = engine.subscribe_broadcast();

    let session_id = match engine
        .handle_command(
            ClientCommand::CreateSession {
                account: None,
                workspace_root: ws.path().to_string_lossy().into_owned(),
                title: Some("ModelReport".to_string()),
                backend: Some(BackendKind::Claude),
                model: Some("req-1".to_string()),
                autonomy_mode: None,
                acp_agent: None,
                reasoning_effort: None,
            },
            true,
        )
        .await
        .expect("create")
    {
        CommandOutcome::Accepted {
            session_id: Some(id),
        } => id,
        other => panic!("unexpected: {other:?}"),
    };

    async fn wait_idle(rx: &mut tokio::sync::broadcast::Receiver<zeal_protocol::EventEnvelope>) {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if matches!(
                    rx.recv().await.expect("recv").event,
                    ServerEvent::AgentStateChanged { state } if state == "idle"
                ) {
                    break;
                }
            }
        })
        .await
        .expect("wait idle");
    }

    // Turn 1: A, A, B between text deltas.
    engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: session_id.clone(),
                content: "first".to_string(),
            },
            true,
        )
        .await
        .expect("send 1");
    wait_idle(&mut rx).await;

    let events1 = engine.events_since(&session_id, 0).await.expect("events1");
    let user1_seq = events1
        .iter()
        .find(|e| matches!(e.event, ServerEvent::UserMessage { .. }))
        .unwrap()
        .seq;
    let reports1: Vec<_> = events1
        .iter()
        .filter_map(|e| match &e.event {
            ServerEvent::ModelReported { report } => Some(report.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(reports1.len(), 2, "duplicate A must be suppressed");
    assert_eq!(reports1[0].turn_seq, user1_seq);
    assert_eq!(reports1[0].requested.as_deref(), Some("req-1"));
    assert_eq!(reports1[0].model, "model-a");
    assert_eq!(reports1[1].model, "model-b");

    let text1: String = events1
        .iter()
        .filter_map(|e| match &e.event {
            ServerEvent::TokenDelta { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(text1, "hello");

    let summary1 = events1
        .iter()
        .find_map(|e| match &e.event {
            ServerEvent::TurnSummary { summary } => Some(summary.clone()),
            _ => None,
        })
        .expect("summary1");
    assert_eq!(summary1.models, vec!["model-a", "model-b"]);
    assert_eq!(
        store.get_session(&session_id).unwrap().model.as_deref(),
        Some("req-1"),
        "provider report must never overwrite sessions.model"
    );
    let usage_rows = store.usage_totals(Some(&session_id), 0).unwrap();
    assert_eq!(usage_rows.len(), 1);
    assert_eq!(usage_rows[0].model.as_deref(), Some("model-b"));

    // Turn 2: change selection -> first summary unchanged, new report carries new requested.
    engine
        .handle_command(
            ClientCommand::SetSessionBackend {
                session_id: session_id.clone(),
                backend: BackendKind::Claude,
                model: Some("req-2".to_string()),
                acp_agent: None,
                reasoning_effort: None,
            },
            true,
        )
        .await
        .expect("set backend");
    engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: session_id.clone(),
                content: "second".to_string(),
            },
            true,
        )
        .await
        .expect("send 2");
    wait_idle(&mut rx).await;

    let events2 = engine.events_since(&session_id, 0).await.expect("events2");
    let summaries: Vec<_> = events2
        .iter()
        .filter_map(|e| match &e.event {
            ServerEvent::TurnSummary { summary } => Some(summary.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(summaries.len(), 2);
    assert_eq!(summaries[0].models, vec!["model-a", "model-b"]);
    assert_eq!(summaries[1].models, vec!["model-c"]);
    let last_report = events2
        .iter()
        .rev()
        .find_map(|e| match &e.event {
            ServerEvent::ModelReported { report } => Some(report.clone()),
            _ => None,
        })
        .expect("last report");
    assert_eq!(last_report.requested.as_deref(), Some("req-2"));
    assert_eq!(last_report.model, "model-c");

    // Turn 3: rejected model fails cleanly without switching model or backend.
    engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: session_id.clone(),
                content: "third".to_string(),
            },
            true,
        )
        .await
        .expect("send 3");
    wait_idle(&mut rx).await;

    let sess_after = store.get_session(&session_id).unwrap();
    assert_eq!(sess_after.active_backend, BackendKind::Claude);
    assert_eq!(sess_after.model.as_deref(), Some("req-2"));
    assert_eq!(codex_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn cancel_during_backend_error_yields_single_cancelled_outcome_and_keeps_partial_answer() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct PartialThenBrokenBackend {
        started_tx: tokio::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
        attempt: AtomicUsize,
    }

    impl AgentBackend for PartialThenBrokenBackend {
        fn kind(&self) -> BackendKind {
            BackendKind::Codex
        }

        fn run_turn<'a>(
            &'a self,
            _req: BackendTurnRequest,
            event_tx: mpsc::Sender<BackendEvent>,
            _on_permission: zeal_agents::PermissionCallback,
            _on_spawn: Option<zeal_agents::ChildPidCallback>,
            cancel: CancellationToken,
        ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>> {
            Box::pin(async move {
                let n = self.attempt.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    let _ = event_tx
                        .send(BackendEvent::TokenDelta("partial answer ".to_string()))
                        .await;
                    if let Some(tx) = self.started_tx.lock().await.take() {
                        let _ = tx.send(());
                    }
                    cancel.cancelled().await;
                    // Simulate child dying with a transport error right as Stop landed.
                    Err(AgentError::Protocol("broken pipe".to_string()))
                } else {
                    let _ = event_tx
                        .send(BackendEvent::TokenDelta("recovered".to_string()))
                        .await;
                    let _ = event_tx.send(BackendEvent::TurnCompleted).await;
                    Ok(())
                }
            })
        }
    }

    let ws = TempDir::new().expect("ws tempdir");
    let state_dir = TempDir::new().expect("state tempdir");
    let db = state_dir.path().join("zeal.db");
    let store = Arc::new(EventStore::open(&db).expect("store"));
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let backend = Arc::new(PartialThenBrokenBackend {
        started_tx: tokio::sync::Mutex::new(Some(started_tx)),
        attempt: AtomicUsize::new(0),
    });
    let mut registry = BackendRegistry::new();
    registry.register(backend);
    let engine = CoreEngine::with_shared_store(
        store,
        ZealConfig::default(),
        state_dir.path().to_path_buf(),
        registry,
        BackendKind::Codex,
    );
    let mut rx = engine.subscribe_broadcast();

    let created = engine
        .handle_command(
            ClientCommand::CreateSession {
                workspace_root: ws.path().to_string_lossy().to_string(),
                backend: Some(BackendKind::Codex),
                model: None,
                acp_agent: None,
                reasoning_effort: None,
                account: None,
                title: Some("cancel-race".to_string()),
                autonomy_mode: None,
            },
            true,
        )
        .await
        .expect("create");
    let session_id = match created {
        CommandOutcome::Accepted {
            session_id: Some(id),
        } => id,
        other => panic!("unexpected create outcome: {other:?}"),
    };

    engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: session_id.clone(),
                content: "first".to_string(),
            },
            true,
        )
        .await
        .expect("send 1");

    tokio::time::timeout(Duration::from_secs(5), started_rx)
        .await
        .expect("delta sent")
        .expect("channel open");

    // Repeat CancelTurn must still produce exactly one terminal outcome.
    for _ in 0..2 {
        engine
            .handle_command(
                ClientCommand::CancelTurn {
                    session_id: session_id.clone(),
                },
                true,
            )
            .await
            .expect("cancel");
    }

    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if matches!(
                rx.recv().await.expect("recv").event,
                ServerEvent::AgentStateChanged { state } if state == "idle"
            ) {
                break;
            }
        }
    })
    .await
    .expect("idle after cancel");

    let events = engine.events_since(&session_id, 0).await.expect("events");
    assert!(
        events.iter().any(
            |e| matches!(&e.event, ServerEvent::TokenDelta { text } if text == "partial answer ")
        ),
        "partial answer must be kept"
    );
    let summaries: Vec<_> = events
        .iter()
        .filter_map(|e| match &e.event {
            ServerEvent::TurnSummary { summary } => Some(summary.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(summaries.len(), 1, "expected exactly one TurnSummary");
    assert_eq!(summaries[0].outcome, zeal_protocol::TurnOutcome::Cancelled);
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e.event, ServerEvent::TurnCancelled))
            .count(),
        1
    );
    assert!(
        !events.iter().any(|e| matches!(
            e.event,
            ServerEvent::TurnCompleted | ServerEvent::Error { .. }
        )),
        "cancelled turn must not emit TurnCompleted or Error: {events:?}"
    );
    assert!(events.iter().any(|e| matches!(
        &e.event,
        ServerEvent::TurnInterrupted {
            kind: zeal_protocol::TurnFailureKind::Interrupted,
            has_partial_output: true,
            ..
        }
    )));

    // Subsequent send on the same session recovers cleanly.
    engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: session_id.clone(),
                content: "second".to_string(),
            },
            true,
        )
        .await
        .expect("send 2");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if matches!(
                rx.recv().await.expect("recv").event,
                ServerEvent::AgentStateChanged { state } if state == "idle"
            ) {
                break;
            }
        }
    })
    .await
    .expect("idle after send 2");
    let events2 = engine.events_since(&session_id, 0).await.expect("events2");
    assert!(
        events2
            .iter()
            .any(|e| matches!(&e.event, ServerEvent::TokenDelta { text } if text == "recovered"))
    );
    assert!(
        events2
            .iter()
            .any(|e| matches!(e.event, ServerEvent::TurnCompleted))
    );
}

#[tokio::test]
async fn core_tracks_authoritative_session_activity_for_concurrent_approvals_and_outcomes() {
    use zeal_protocol::SessionActivity;

    struct TwoApprovalBackend;
    impl AgentBackend for TwoApprovalBackend {
        fn kind(&self) -> BackendKind {
            BackendKind::Claude
        }
        fn run_turn<'a>(
            &'a self,
            _req: BackendTurnRequest,
            event_tx: mpsc::Sender<BackendEvent>,
            on_permission: PermissionCallback,
            _on_spawn: Option<ChildPidCallback>,
            cancel: CancellationToken,
        ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>> {
            Box::pin(async move {
                let on_p1 = Arc::clone(&on_permission);
                let on_p2 = Arc::clone(&on_permission);
                let (r1, r2) = tokio::join!(
                    on_p1(BackendPermissionQuery {
                        request_id: "r1".to_string(),
                        tool_name: "Bash".to_string(),
                        input: json!({ "command": "echo 1" }),
                    }),
                    on_p2(BackendPermissionQuery {
                        request_id: "r2".to_string(),
                        tool_name: "Bash".to_string(),
                        input: json!({ "command": "echo 2" }),
                    }),
                );
                if cancel.is_cancelled() {
                    return Err(AgentError::Cancelled);
                }
                let _ = (r1, r2);
                let _ = event_tx.send(BackendEvent::TurnCompleted).await;
                Ok(())
            })
        }
    }

    let ws = TempDir::new().expect("ws tempdir");
    let state = TempDir::new().expect("state tempdir");
    let store = EventStore::open(&state.path().join("zeal.db")).expect("open store");
    let mut registry = BackendRegistry::new();
    registry.register(Arc::new(TwoApprovalBackend));
    let engine = CoreEngine::with_backends(
        store,
        ZealConfig::default(),
        state.path().to_path_buf(),
        registry,
        BackendKind::Claude,
    );
    let mut rx = engine.subscribe_broadcast();

    let create_sid = |title: &'static str| {
        let engine = &engine;
        let ws_root = ws.path().to_string_lossy().into_owned();
        async move {
            match engine
                .handle_command(
                    ClientCommand::CreateSession {
                        account: None,
                        workspace_root: ws_root,
                        title: Some(title.to_string()),
                        backend: Some(BackendKind::Claude),
                        model: None,
                        autonomy_mode: Some(AutonomyMode::Supervised),
                        acp_agent: None,
                        reasoning_effort: None,
                    },
                    true,
                )
                .await
                .expect("create")
            {
                CommandOutcome::Accepted {
                    session_id: Some(id),
                } => id,
                other => panic!("expected Accepted, got {other:?}"),
            }
        }
    };

    let sid = create_sid("MultiApproval").await;
    let idle_sid = create_sid("Idle").await;

    // Newly created sessions report Idle.
    let list_activity = |target: &str| {
        let engine = &engine;
        let target = target.to_string();
        async move {
            match engine
                .handle_command(ClientCommand::ListSessions, true)
                .await
                .expect("list")
            {
                CommandOutcome::Sessions(list) => {
                    list.into_iter()
                        .find(|s| s.session_id == target)
                        .expect("session present")
                        .activity
                }
                other => panic!("expected Sessions, got {other:?}"),
            }
        }
    };
    assert_eq!(list_activity(&sid).await, SessionActivity::Idle);
    assert_eq!(list_activity(&idle_sid).await, SessionActivity::Idle);

    engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: sid.clone(),
                content: "run two".to_string(),
            },
            true,
        )
        .await
        .expect("send");

    // Collect both pending permission requests and confirm global Working/WaitingApproval broadcasts.
    let mut req_ids = Vec::new();
    let mut saw_global_working = false;
    let mut saw_global_waiting = false;
    tokio::time::timeout(Duration::from_secs(5), async {
        while req_ids.len() < 2 || !saw_global_working || !saw_global_waiting {
            let env = rx.recv().await.expect("recv");
            match env.event {
                ServerEvent::PermissionRequested { request_id, .. } if env.session_id == sid => {
                    req_ids.push(request_id);
                }
                ServerEvent::SessionActivityChanged {
                    session_id,
                    activity: SessionActivity::Working,
                } if env.session_id.is_empty() && env.seq == 0 && session_id == sid => {
                    saw_global_working = true;
                }
                ServerEvent::SessionActivityChanged {
                    session_id,
                    activity: SessionActivity::WaitingApproval,
                } if env.session_id.is_empty() && env.seq == 0 && session_id == sid => {
                    saw_global_waiting = true;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("timed out waiting for two permissions");
    assert_eq!(list_activity(&sid).await, SessionActivity::WaitingApproval);
    assert_eq!(list_activity(&idle_sid).await, SessionActivity::Idle);

    // Resolving only the first approval must keep WaitingApproval.
    engine
        .handle_command(
            ClientCommand::ApprovePermission {
                request_id: req_ids[0].clone(),
                scope: PermissionScope::Once,
            },
            true,
        )
        .await
        .expect("approve 1");
    assert_eq!(list_activity(&sid).await, SessionActivity::WaitingApproval);

    // Resolving the second approval resumes Working and finishes Completed.
    engine
        .handle_command(
            ClientCommand::ApprovePermission {
                request_id: req_ids[1].clone(),
                scope: PermissionScope::Once,
            },
            true,
        )
        .await
        .expect("approve 2");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let env = rx.recv().await.expect("recv");
            if matches!(
                env.event,
                ServerEvent::SessionActivityChanged {
                    ref session_id,
                    activity: SessionActivity::Completed,
                } if env.session_id.is_empty() && env.seq == 0 && session_id == &sid
            ) {
                break;
            }
        }
    })
    .await
    .expect("timed out waiting for Completed activity");
    assert_eq!(list_activity(&sid).await, SessionActivity::Completed);
    assert_eq!(list_activity(&idle_sid).await, SessionActivity::Idle);
}

#[tokio::test]
async fn core_manual_cancel_reports_idle_activity_not_interrupted() {
    use zeal_protocol::SessionActivity;

    struct WaitBackend;
    impl AgentBackend for WaitBackend {
        fn kind(&self) -> BackendKind {
            BackendKind::Claude
        }
        fn run_turn<'a>(
            &'a self,
            _req: BackendTurnRequest,
            event_tx: mpsc::Sender<BackendEvent>,
            _on_permission: PermissionCallback,
            _on_spawn: Option<ChildPidCallback>,
            cancel: CancellationToken,
        ) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>> {
            Box::pin(async move {
                let _ = event_tx
                    .send(BackendEvent::TokenDelta("hi there\n".to_string()))
                    .await;
                cancel.cancelled().await;
                Err(AgentError::Cancelled)
            })
        }
    }

    let ws = TempDir::new().expect("ws tempdir");
    let state = TempDir::new().expect("state tempdir");
    let store = EventStore::open(&state.path().join("zeal.db")).expect("open store");
    let mut registry = BackendRegistry::new();
    registry.register(Arc::new(WaitBackend));
    let engine = CoreEngine::with_backends(
        store,
        ZealConfig::default(),
        state.path().to_path_buf(),
        registry,
        BackendKind::Claude,
    );
    let mut rx = engine.subscribe_broadcast();

    let sid = match engine
        .handle_command(
            ClientCommand::CreateSession {
                account: None,
                workspace_root: ws.path().to_string_lossy().into_owned(),
                title: Some("CancelMe".to_string()),
                backend: Some(BackendKind::Claude),
                model: None,
                autonomy_mode: Some(AutonomyMode::Supervised),
                acp_agent: None,
                reasoning_effort: None,
            },
            true,
        )
        .await
        .expect("create")
    {
        CommandOutcome::Accepted {
            session_id: Some(id),
        } => id,
        other => panic!("expected Accepted, got {other:?}"),
    };

    engine
        .handle_command(
            ClientCommand::SendMessage {
                session_id: sid.clone(),
                content: "wait".to_string(),
            },
            true,
        )
        .await
        .expect("send");

    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if matches!(
                rx.recv().await.expect("recv").event,
                ServerEvent::TokenDelta { .. }
            ) {
                break;
            }
        }
    })
    .await
    .expect("token delta");

    engine
        .handle_command(
            ClientCommand::CancelTurn {
                session_id: sid.clone(),
            },
            true,
        )
        .await
        .expect("cancel");

    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if matches!(
                rx.recv().await.expect("recv").event,
                ServerEvent::AgentStateChanged { ref state } if state == "idle"
            ) {
                break;
            }
        }
    })
    .await
    .expect("idle");

    let list = match engine
        .handle_command(ClientCommand::ListSessions, true)
        .await
        .expect("list")
    {
        CommandOutcome::Sessions(list) => list,
        other => panic!("expected Sessions, got {other:?}"),
    };
    let s = list
        .into_iter()
        .find(|s| s.session_id == sid)
        .expect("session");
    assert_eq!(s.activity, SessionActivity::Idle);
}
