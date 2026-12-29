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

    let mut registry = BackendRegistry::new();
    registry.register(Arc::new(ScriptedBackend {
        kind: BackendKind::Claude,
        seen_external_ids: Arc::clone(&seen_ids),
        last_perm_reply: Arc::new(Mutex::new(None)),
        ask_permission: false,
        emit_external_id: Some("claude-sess-42".to_string()),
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
                workspace_root: ws.path().to_string_lossy().into_owned(),
                title: Some("Resume".to_string()),
                backend: Some(BackendKind::Claude),
                model: None,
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

    // Switching backend resets external_session_id.
    engine
        .handle_command(
            ClientCommand::SetSessionBackend {
                session_id: session_id.clone(),
                backend: BackendKind::Echo,
                model: None,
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
