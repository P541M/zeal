use tokio::io::AsyncWriteExt;
use zeal_protocol::{
    AttachedItem, AutonomyMode, BackendKind, CheckoutMode, CheckpointKind, CheckpointSummary,
    ClientCommand, ClientKind, CrossReviewSummary, DiffHunk, DiffLine, DiffLineKind, EventEnvelope,
    ExtensionScope, FileDiff, FileDiffStatus, Hello, HelloResponse, HookStage, LlmProviderKind,
    MAX_FRAME_BYTES, McpServerInfo, McpServerState, MemoryChange, MemoryEntry, MemoryProvenance,
    MemoryScope, MentionSuggestion, MentionSuggestionKind, PROTOCOL_VERSION, PermissionDecision,
    PermissionScope, PinSource, PinnedItem, PluginInfo, ProjectConfigFile, ProtocolError,
    ReviewFinding, ReviewSeverity, SecretText, ServerEvent, SessionSearchMatch, SessionSummary,
    SkillInfo, SkillState, SubagentSummary, TaskIsolation, TaskStatus, TaskSummary, UsageRow,
    WorkspaceFileEntry, WorkspaceRef, WorkspaceTrustState, WorktreeStatus, WorktreeSummary,
    read_frame, write_frame,
};

#[tokio::test]
async fn roundtrip_hello_and_commands() {
    let (mut client, mut server) = tokio::io::duplex(4096);

    let hello = Hello {
        protocol_version: PROTOCOL_VERSION,
        client_kind: ClientKind::Tui,
        control_token: "test-token-256bit".to_string(),
    };
    let hello_resp = HelloResponse::Accepted { daemon_pid: 4242 };
    let create_cmd = ClientCommand::CreateSession {
        workspace_root: "C:\\workspace\\demo".to_string(),
        title: Some("Initial session".to_string()),
        backend: Some(BackendKind::Claude),
        model: Some("sonnet".to_string()),
        autonomy_mode: Some(AutonomyMode::Supervised),
        acp_agent: None,
    };
    let send_cmd = ClientCommand::SendMessage {
        session_id: "sess-1".to_string(),
        content: "hello zeal".to_string(),
    };
    let envelope = EventEnvelope {
        session_id: "sess-1".to_string(),
        seq: 7,
        event: ServerEvent::TokenDelta {
            text: "streaming chunk".to_string(),
        },
    };

    write_frame(&mut client, &hello).await.unwrap();
    let decoded_hello: Option<Hello> = read_frame(&mut server).await.unwrap();
    assert_eq!(decoded_hello, Some(hello));

    write_frame(&mut server, &hello_resp).await.unwrap();
    let decoded_resp: Option<HelloResponse> = read_frame(&mut client).await.unwrap();
    assert_eq!(decoded_resp, Some(hello_resp));

    write_frame(&mut client, &create_cmd).await.unwrap();
    let decoded_create: Option<ClientCommand> = read_frame(&mut server).await.unwrap();
    assert_eq!(decoded_create, Some(create_cmd));

    write_frame(&mut client, &send_cmd).await.unwrap();
    let decoded_send: Option<ClientCommand> = read_frame(&mut server).await.unwrap();
    assert_eq!(decoded_send, Some(send_cmd));

    write_frame(&mut server, &envelope).await.unwrap();
    let decoded_envelope: Option<EventEnvelope> = read_frame(&mut client).await.unwrap();
    assert_eq!(decoded_envelope, Some(envelope));
}

#[tokio::test]
async fn roundtrip_phase_1a_commands_and_events() {
    let (mut client, mut server) = tokio::io::duplex(16 * 1024);

    assert_eq!(PROTOCOL_VERSION, 11);

    let commands = [
        ClientCommand::ListSessions,
        ClientCommand::ApprovePermission {
            request_id: "req-1".to_string(),
            scope: PermissionScope::Session,
        },
        ClientCommand::DenyPermission {
            request_id: "req-2".to_string(),
            reason: Some("unsafe".to_string()),
        },
        ClientCommand::SetSessionBackend {
            session_id: "sess-1".to_string(),
            backend: BackendKind::Echo,
            model: Some("echo-1".to_string()),
            acp_agent: None,
        },
    ];

    for cmd in commands {
        write_frame(&mut client, &cmd).await.unwrap();
        let decoded: Option<ClientCommand> = read_frame(&mut server).await.unwrap();
        assert_eq!(decoded, Some(cmd));
    }

    let events = [
        ServerEvent::SessionList {
            sessions: vec![SessionSummary {
                session_id: "sess-1".to_string(),
                title: "Main".to_string(),
                workspace_root: "C:\\repo".to_string(),
                autonomy_mode: AutonomyMode::Supervised,
                active_backend: BackendKind::Claude,
                model: Some("sonnet".to_string()),
                acp_agent: None,
                created_at: 1_700_000_000,
            }],
        },
        ServerEvent::SessionUpdated {
            session_id: "sess-1".to_string(),
            autonomy_mode: AutonomyMode::AutoWorkspace,
            active_backend: BackendKind::Claude,
            model: None,
            acp_agent: None,
        },
        ServerEvent::ReplayComplete {
            session_id: "sess-1".to_string(),
            last_seq: 12,
        },
        ServerEvent::ThinkingDelta {
            text: "hmm...".to_string(),
        },
        ServerEvent::ToolCallStarted {
            call_id: "call-1".to_string(),
            tool_name: "Bash".to_string(),
            input_summary: "cargo test".to_string(),
        },
        ServerEvent::ToolCallOutput {
            call_id: "call-1".to_string(),
            chunk: "running 1 test".to_string(),
            is_error: false,
        },
        ServerEvent::ToolCallCompleted {
            call_id: "call-1".to_string(),
            is_error: false,
            summary: "ok".to_string(),
        },
        ServerEvent::PermissionRequested {
            request_id: "req-1".to_string(),
            session_id: "sess-1".to_string(),
            tool_name: "Bash".to_string(),
            summary: "Run cargo test".to_string(),
            detail: "{\"command\":\"cargo test\"}".to_string(),
        },
        ServerEvent::PermissionResolved {
            request_id: "req-1".to_string(),
            decision: PermissionDecision::AllowSession,
            decided_by: "user".to_string(),
        },
        ServerEvent::UsageUpdated {
            input_tokens: Some(120),
            cached_tokens: Some(40),
            output_tokens: Some(30),
            cost_micros: Some(4500),
        },
        ServerEvent::Error {
            message: "backend failed".to_string(),
        },
    ];

    for (idx, event) in events.into_iter().enumerate() {
        let env = EventEnvelope {
            session_id: "sess-1".to_string(),
            seq: (idx as u64) + 1,
            event,
        };
        write_frame(&mut server, &env).await.unwrap();
        let decoded: Option<EventEnvelope> = read_frame(&mut client).await.unwrap();
        assert_eq!(decoded, Some(env));
    }
}

#[tokio::test]
async fn roundtrip_phase_1b_backends_and_rate_limit() {
    let (mut client, mut server) = tokio::io::duplex(4096);

    assert_eq!(BackendKind::Native.as_str(), "native");
    assert_eq!(BackendKind::Claude.as_str(), "claude");
    assert_eq!(BackendKind::Codex.as_str(), "codex");
    assert_eq!(BackendKind::Echo.as_str(), "echo");

    for backend in [BackendKind::Native, BackendKind::Codex] {
        let cmd = ClientCommand::SetSessionBackend {
            session_id: "sess-1b".to_string(),
            backend,
            model: Some("test-model".to_string()),
            acp_agent: None,
        };
        write_frame(&mut client, &cmd).await.unwrap();
        let decoded: Option<ClientCommand> = read_frame(&mut server).await.unwrap();
        assert_eq!(decoded, Some(cmd));
    }

    assert_eq!(LlmProviderKind::Anthropic.as_str(), "anthropic");
    assert_eq!(LlmProviderKind::OpenAi.as_str(), "openai");
    assert_eq!(LlmProviderKind::Gemini.as_str(), "gemini");

    for provider in [
        LlmProviderKind::Anthropic,
        LlmProviderKind::OpenAi,
        LlmProviderKind::Gemini,
    ] {
        write_frame(&mut client, &provider).await.unwrap();
        let decoded: Option<LlmProviderKind> = read_frame(&mut server).await.unwrap();
        assert_eq!(decoded, Some(provider));
    }

    let rate_limit_env = EventEnvelope {
        session_id: "sess-1b".to_string(),
        seq: 1,
        event: ServerEvent::RateLimitHit {
            backend: BackendKind::Codex,
            reset_at_unix: Some(1_760_000_000),
            message: "quota reached".to_string(),
        },
    };
    write_frame(&mut server, &rate_limit_env).await.unwrap();
    let decoded: Option<EventEnvelope> = read_frame(&mut client).await.unwrap();
    assert_eq!(decoded, Some(rate_limit_env));
}

#[test]
fn privileged_command_classification() {
    let privileged = [
        ClientCommand::SetSessionBackend {
            session_id: "sess-1".to_string(),
            backend: BackendKind::Claude,
            model: None,
            acp_agent: None,
        },
        ClientCommand::SwitchBackend {
            session_id: "sess-1".to_string(),
            target_backend: BackendKind::Codex,
            target_model: None,
            target_acp_agent: None,
            reason: None,
        },
        ClientCommand::ApprovePermission {
            request_id: "req-1".to_string(),
            scope: PermissionScope::Once,
        },
        ClientCommand::DenyPermission {
            request_id: "req-2".to_string(),
            reason: None,
        },
        ClientCommand::SetAutonomyMode {
            session_id: "sess-1".to_string(),
            mode: AutonomyMode::AutoWorkspace,
        },
        ClientCommand::TrustWorkspace {
            workspace: WorkspaceRef::Session {
                session_id: "sess-1".to_string(),
            },
            bundle_sha256: "ab".repeat(32),
        },
        ClientCommand::RevokeWorkspaceTrust {
            workspace: WorkspaceRef::Path {
                workspace_root: "C:\\repo".to_string(),
            },
        },
        ClientCommand::RestoreCheckpoint {
            session_id: "sess-1".to_string(),
            checkpoint_id: "cp-1".to_string(),
        },
        ClientCommand::UpdateSettings {
            raw_toml: "autonomy = \"supervised\"".to_string(),
        },
        ClientCommand::CompactSession {
            session_id: "sess-1".to_string(),
        },
        ClientCommand::PinContext {
            session_id: "sess-1".to_string(),
            source: PinSource::Text {
                content: "keep this".to_string(),
            },
        },
        ClientCommand::UnpinContext {
            session_id: "sess-1".to_string(),
            pin_id: "pin-1".to_string(),
        },
        ClientCommand::SaveMemory {
            session_id: "sess-1".to_string(),
            scope: MemoryScope::Workspace,
            content: "uses cargo".to_string(),
        },
        ClientCommand::ApproveMemory {
            session_id: "sess-1".to_string(),
            memory_id: "mem-1".to_string(),
        },
        ClientCommand::DeleteMemory {
            session_id: "sess-1".to_string(),
            memory_id: "mem-1".to_string(),
        },
        ClientCommand::SendPrompt {
            session_id: "sess-1".to_string(),
            content: "check @src/lib.rs".to_string(),
        },
        ClientCommand::SendSideChatMessage {
            session_id: "sess-1".to_string(),
            content: "what does this do?".to_string(),
            fresh: false,
        },
        ClientCommand::PromoteSideChatToMain {
            session_id: "sess-1".to_string(),
            question_seq: Some(5),
        },
        ClientCommand::RestartMcpServer {
            session_id: "sess-1".to_string(),
            server: "docs".to_string(),
        },
    ];

    for cmd in privileged {
        assert!(cmd.is_privileged(), "expected privileged: {cmd:?}");
    }

    let unprivileged = [
        ClientCommand::CreateSession {
            workspace_root: ".".to_string(),
            title: None,
            backend: None,
            model: None,
            autonomy_mode: None,
            acp_agent: None,
        },
        ClientCommand::ListSessions,
        ClientCommand::SubscribeSession {
            session_id: "sess-1".to_string(),
            last_seen_seq: 0,
        },
        ClientCommand::SendMessage {
            session_id: "sess-1".to_string(),
            content: "hi".to_string(),
        },
        ClientCommand::CancelTurn {
            session_id: "sess-1".to_string(),
        },
        ClientCommand::GetWorkspaceTrust {
            workspace: WorkspaceRef::Session {
                session_id: "sess-1".to_string(),
            },
        },
        ClientCommand::ResyncSession {
            session_id: "sess-1".to_string(),
        },
        ClientCommand::ListCheckpoints {
            session_id: "sess-1".to_string(),
        },
        ClientCommand::ListPins {
            session_id: "sess-1".to_string(),
        },
        ClientCommand::ListMemories {
            session_id: "sess-1".to_string(),
            query: None,
        },
        ClientCommand::GetUsage {
            session_id: None,
            days: 30,
        },
        ClientCommand::CancelSideChat {
            session_id: "sess-1".to_string(),
        },
        ClientCommand::ListExtensions {
            session_id: "sess-1".to_string(),
        },
    ];

    for cmd in unprivileged {
        assert!(!cmd.is_privileged(), "expected unprivileged: {cmd:?}");
    }
}

#[tokio::test]
async fn rejects_oversized_frame_without_allocating() {
    let (mut writer, mut reader) = tokio::io::duplex(64);

    let oversized_len = (MAX_FRAME_BYTES as u32) + 1;
    writer
        .write_all(&oversized_len.to_be_bytes())
        .await
        .unwrap();
    writer.shutdown().await.unwrap();

    let result: Result<Option<Hello>, ProtocolError> = read_frame(&mut reader).await;
    assert!(
        matches!(result, Err(ProtocolError::FrameTooLarge { .. })),
        "expected FrameTooLarge, got: {result:?}"
    );
}

#[tokio::test]
async fn clean_eof_and_truncated_frame() {
    // Clean EOF at frame boundary -> Ok(None)
    let (mut writer, mut reader) = tokio::io::duplex(64);
    writer.shutdown().await.unwrap();
    let clean: Result<Option<Hello>, ProtocolError> = read_frame(&mut reader).await;
    assert_eq!(clean.unwrap(), None);

    // Truncated length header -> Err(UnexpectedEof)
    let (mut writer, mut reader) = tokio::io::duplex(64);
    writer.write_all(&[0x00, 0x01]).await.unwrap();
    writer.shutdown().await.unwrap();
    let trunc_header: Result<Option<Hello>, ProtocolError> = read_frame(&mut reader).await;
    assert!(
        matches!(trunc_header, Err(ProtocolError::UnexpectedEof)),
        "expected UnexpectedEof on truncated header, got: {trunc_header:?}"
    );

    // Truncated payload -> Err(UnexpectedEof)
    let (mut writer, mut reader) = tokio::io::duplex(64);
    writer.write_all(&10u32.to_be_bytes()).await.unwrap();
    writer.write_all(b"{\"type\"").await.unwrap();
    writer.shutdown().await.unwrap();
    let trunc_payload: Result<Option<Hello>, ProtocolError> = read_frame(&mut reader).await;
    assert!(
        matches!(trunc_payload, Err(ProtocolError::UnexpectedEof)),
        "expected UnexpectedEof on truncated payload, got: {trunc_payload:?}"
    );
}

#[tokio::test]
async fn roundtrip_phase_2a_events() {
    let checkpoint = CheckpointSummary {
        checkpoint_id: "cp-1".to_string(),
        kind: CheckpointKind::PreShell,
        summary: "Before: cargo test".to_string(),
        created_at: 1_760_000_000,
        skipped_files: 2,
    };
    let events = [
        ServerEvent::WorkspaceTrustStatus {
            workspace_root: "C:\\repo".to_string(),
            state: WorkspaceTrustState::Changed,
            bundle_sha256: Some("ab".repeat(32)),
            files: vec![ProjectConfigFile {
                path: ".zeal/hooks.toml".to_string(),
                content: "[[on_stop]]".to_string(),
            }],
            notices: vec!["ignored key: llm".to_string()],
        },
        ServerEvent::CheckpointCreated {
            checkpoint: checkpoint.clone(),
        },
        ServerEvent::CheckpointFailed {
            kind: CheckpointKind::Turn,
            reason: "git not found".to_string(),
        },
        ServerEvent::CheckpointList {
            session_id: "sess-1".to_string(),
            checkpoints: vec![checkpoint],
        },
        ServerEvent::CheckpointRestored {
            checkpoint_id: "cp-1".to_string(),
            safety_checkpoint_id: "cp-2".to_string(),
            restored_files: 3,
            deleted_files: 1,
            skipped: vec!["big.bin".to_string()],
        },
        ServerEvent::HookCompleted {
            stage: HookStage::PostEdit,
            hook: "fmt".to_string(),
            ok: true,
            detail: String::new(),
        },
        ServerEvent::VerificationFailed {
            hook: "tests".to_string(),
            attempt: 1,
            max_attempts: 3,
            feedback: "tests failed".to_string(),
        },
    ];

    for (idx, event) in events.into_iter().enumerate() {
        let (mut client, mut server) = tokio::io::duplex(16 * 1024);
        let envelope = EventEnvelope {
            session_id: "sess-1".to_string(),
            seq: idx as u64 + 1,
            event,
        };
        write_frame(&mut server, &envelope).await.unwrap();
        let decoded: Option<EventEnvelope> = read_frame(&mut client).await.unwrap();
        assert_eq!(decoded, Some(envelope));
    }
}

#[test]
fn restricted_trust_states() {
    assert!(!WorkspaceTrustState::NotRequired.is_restricted());
    assert!(!WorkspaceTrustState::Trusted.is_restricted());
    assert!(WorkspaceTrustState::Untrusted.is_restricted());
    assert!(WorkspaceTrustState::Changed.is_restricted());
    assert!(WorkspaceTrustState::Invalid.is_restricted());
}

#[tokio::test]
async fn roundtrip_phase_3a_acp_and_worktree_types() {
    let (mut client, mut server) = tokio::io::duplex(32 * 1024);

    assert_eq!(PROTOCOL_VERSION, 11);
    assert_eq!(BackendKind::Acp.as_str(), "acp");

    for mode in [CheckoutMode::Local, CheckoutMode::Worktree] {
        write_frame(&mut client, &mode).await.unwrap();
        let decoded: Option<CheckoutMode> = read_frame(&mut server).await.unwrap();
        assert_eq!(decoded, Some(mode));
    }

    let wt = WorktreeSummary {
        id: "wt-1".to_string(),
        session_id: "sess-3a".to_string(),
        path: "C:\\repo\\.zeal\\worktrees\\wt-1".to_string(),
        branch: "zeal/sess-3a/wt-1".to_string(),
        base_oid: "abc123".to_string(),
        changed_files: 2,
        status: WorktreeStatus::Active,
        created_at: 1_760_000_000,
    };
    let diff = FileDiff {
        path: "src/lib.rs".to_string(),
        status: FileDiffStatus::Modified,
        hunks: vec![DiffHunk {
            id: "src/lib.rs#deadbeef".to_string(),
            old_start: 1,
            old_lines: 2,
            new_start: 1,
            new_lines: 2,
            lines: vec![
                DiffLine {
                    kind: DiffLineKind::Context,
                    content: "fn a() {}".to_string(),
                },
                DiffLine {
                    kind: DiffLineKind::Remove,
                    content: "let x = 1;".to_string(),
                },
                DiffLine {
                    kind: DiffLineKind::Add,
                    content: "let x = 2;".to_string(),
                },
            ],
        }],
    };

    let commands = [
        ClientCommand::CreateSession {
            workspace_root: "C:\\repo".to_string(),
            title: Some("ACP".to_string()),
            backend: Some(BackendKind::Acp),
            model: None,
            autonomy_mode: Some(AutonomyMode::Supervised),
            acp_agent: Some("agy".to_string()),
        },
        ClientCommand::SetSessionBackend {
            session_id: "sess-3a".to_string(),
            backend: BackendKind::Acp,
            model: None,
            acp_agent: Some("gemini".to_string()),
        },
        ClientCommand::CreateWorktree {
            session_id: "sess-3a".to_string(),
            label: Some("feature".to_string()),
        },
        ClientCommand::ListWorktrees {
            session_id: "sess-3a".to_string(),
        },
        ClientCommand::GetWorktreeDiff {
            worktree_id: "wt-1".to_string(),
        },
        ClientCommand::ApplyWorktreeHunks {
            worktree_id: "wt-1".to_string(),
            selected_hunk_ids: vec!["src/lib.rs#deadbeef".to_string()],
        },
        ClientCommand::RemoveWorktree {
            worktree_id: "wt-1".to_string(),
            force: true,
        },
    ];
    for cmd in &commands {
        write_frame(&mut client, cmd).await.unwrap();
        let decoded: Option<ClientCommand> = read_frame(&mut server).await.unwrap();
        assert_eq!(decoded.as_ref(), Some(cmd));
    }

    assert!(
        commands[5].is_privileged(),
        "ApplyWorktreeHunks must be privileged"
    );
    assert!(
        commands[6].is_privileged(),
        "RemoveWorktree must be privileged"
    );
    assert!(
        !commands[2].is_privileged(),
        "CreateWorktree must be non-privileged"
    );
    assert!(
        !commands[3].is_privileged(),
        "ListWorktrees must be non-privileged"
    );
    assert!(
        !commands[4].is_privileged(),
        "GetWorktreeDiff must be non-privileged"
    );

    let events = [
        ServerEvent::SessionList {
            sessions: vec![SessionSummary {
                session_id: "sess-3a".to_string(),
                title: "ACP".to_string(),
                workspace_root: "C:\\repo".to_string(),
                autonomy_mode: AutonomyMode::Supervised,
                active_backend: BackendKind::Acp,
                model: None,
                acp_agent: Some("agy".to_string()),
                created_at: 1_760_000_000,
            }],
        },
        ServerEvent::SessionUpdated {
            session_id: "sess-3a".to_string(),
            autonomy_mode: AutonomyMode::Supervised,
            active_backend: BackendKind::Acp,
            model: None,
            acp_agent: Some("agy".to_string()),
        },
        ServerEvent::WorktreeStatusChanged {
            worktree: wt.clone(),
        },
        ServerEvent::WorktreeList {
            worktrees: vec![wt],
        },
        ServerEvent::DiffUpdated {
            worktree_id: "wt-1".to_string(),
            files: vec![diff],
        },
        ServerEvent::WorktreeMerged {
            worktree_id: "wt-1".to_string(),
            applied_files: vec!["src/lib.rs".to_string()],
            applied_hunks: 1,
            applied_hunk_ids: vec!["src/lib.rs#deadbeef".to_string()],
        },
    ];
    for (idx, event) in events.into_iter().enumerate() {
        let env = EventEnvelope {
            session_id: "sess-3a".to_string(),
            seq: idx as u64 + 1,
            event,
        };
        write_frame(&mut server, &env).await.unwrap();
        let decoded: Option<EventEnvelope> = read_frame(&mut client).await.unwrap();
        assert_eq!(decoded, Some(env));
    }

    // Ensure v4 JSON without `acp_agent` still deserializes cleanly via #[serde(default)].
    let legacy_json =
        r#"{"type":"set_session_backend","session_id":"s1","backend":"claude","model":null}"#;
    let decoded: ClientCommand = serde_json::from_str(legacy_json).unwrap();
    assert!(matches!(
        decoded,
        ClientCommand::SetSessionBackend {
            acp_agent: None,
            ..
        }
    ));
}

#[tokio::test]
async fn roundtrip_phase_3b_handoff_and_health_types() {
    use zeal_protocol::{ProviderHealthEntry, ProviderHealthStatus, SandboxMode};

    let (mut client, mut server) = tokio::io::duplex(32 * 1024);

    assert_eq!(PROTOCOL_VERSION, 11);
    assert_eq!(SandboxMode::default(), SandboxMode::WorkspaceWrite);

    for mode in [
        SandboxMode::Off,
        SandboxMode::WorkspaceWrite,
        SandboxMode::ReadOnly,
    ] {
        write_frame(&mut client, &mode).await.unwrap();
        let decoded: Option<SandboxMode> = read_frame(&mut server).await.unwrap();
        assert_eq!(decoded, Some(mode));
    }

    let entries = vec![
        ProviderHealthEntry {
            backend: BackendKind::Native,
            acp_agent: None,
            status: ProviderHealthStatus::Ready,
            last_checked_at: 1_760_000_000,
        },
        ProviderHealthEntry {
            backend: BackendKind::Claude,
            acp_agent: None,
            status: ProviderHealthStatus::RateLimited {
                reset_at_unix: Some(1_760_000_500),
            },
            last_checked_at: 1_760_000_000,
        },
        ProviderHealthEntry {
            backend: BackendKind::Acp,
            acp_agent: Some("agy".to_string()),
            status: ProviderHealthStatus::Unavailable {
                reason: "not installed".to_string(),
            },
            last_checked_at: 1_760_000_000,
        },
    ];

    let commands = [
        ClientCommand::SwitchBackend {
            session_id: "sess-3b".to_string(),
            target_backend: BackendKind::Codex,
            target_model: Some("o4-mini".to_string()),
            target_acp_agent: None,
            reason: Some("rate limit".to_string()),
        },
        ClientCommand::CheckProviderHealth,
    ];
    for cmd in &commands {
        let switches = matches!(cmd, ClientCommand::SwitchBackend { .. });
        assert_eq!(cmd.is_privileged(), switches, "{cmd:?}");
        write_frame(&mut client, cmd).await.unwrap();
        let decoded: Option<ClientCommand> = read_frame(&mut server).await.unwrap();
        assert_eq!(decoded.as_ref(), Some(cmd));
    }

    let events = [
        ServerEvent::HandoffCreated {
            handoff_id: "ho-1".to_string(),
            session_id: "sess-3b".to_string(),
            from_backend: BackendKind::Claude,
            to_backend: BackendKind::Codex,
            reason: "rate limit".to_string(),
            summary_md: "## Handoff".to_string(),
        },
        ServerEvent::ProviderHealthUpdated { providers: entries },
    ];
    for (idx, event) in events.into_iter().enumerate() {
        let env = EventEnvelope {
            session_id: "sess-3b".to_string(),
            seq: idx as u64 + 1,
            event,
        };
        write_frame(&mut server, &env).await.unwrap();
        let decoded: Option<EventEnvelope> = read_frame(&mut client).await.unwrap();
        assert_eq!(decoded, Some(env));
    }
}

#[tokio::test]
async fn phase_2b2_types_round_trip() {
    let (mut client, mut server) = tokio::io::duplex(32 * 1024);

    assert_eq!(PROTOCOL_VERSION, 11);

    let commands = [
        ClientCommand::CompactSession {
            session_id: "sess-2b2".to_string(),
        },
        ClientCommand::PinContext {
            session_id: "sess-2b2".to_string(),
            source: PinSource::File {
                path: "docs/spec.md".to_string(),
            },
        },
        ClientCommand::PinContext {
            session_id: "sess-2b2".to_string(),
            source: PinSource::Text {
                content: "always run clippy".to_string(),
            },
        },
        ClientCommand::UnpinContext {
            session_id: "sess-2b2".to_string(),
            pin_id: "pin-1".to_string(),
        },
        ClientCommand::SaveMemory {
            session_id: "sess-2b2".to_string(),
            scope: MemoryScope::Global,
            content: "prefer snake_case".to_string(),
        },
        ClientCommand::ApproveMemory {
            session_id: "sess-2b2".to_string(),
            memory_id: "mem-1".to_string(),
        },
        ClientCommand::DeleteMemory {
            session_id: "sess-2b2".to_string(),
            memory_id: "mem-1".to_string(),
        },
        ClientCommand::ListPins {
            session_id: "sess-2b2".to_string(),
        },
        ClientCommand::ListMemories {
            session_id: "sess-2b2".to_string(),
            query: Some("clippy".to_string()),
        },
        ClientCommand::GetUsage {
            session_id: Some("sess-2b2".to_string()),
            days: 30,
        },
    ];
    for cmd in commands {
        write_frame(&mut client, &cmd).await.unwrap();
        let decoded: Option<ClientCommand> = read_frame(&mut server).await.unwrap();
        assert_eq!(decoded, Some(cmd));
    }

    // Optional fields `query` and `session_id` may be omitted on the wire.
    let list_mem_json = r#"{"type":"list_memories","session_id":"sess-2b2"}"#;
    let decoded_list: ClientCommand = serde_json::from_str(list_mem_json).unwrap();
    assert_eq!(
        decoded_list,
        ClientCommand::ListMemories {
            session_id: "sess-2b2".to_string(),
            query: None,
        }
    );

    let get_usage_json = r#"{"type":"get_usage","days":7}"#;
    let decoded_usage: ClientCommand = serde_json::from_str(get_usage_json).unwrap();
    assert_eq!(
        decoded_usage,
        ClientCommand::GetUsage {
            session_id: None,
            days: 7,
        }
    );

    let memory = MemoryEntry {
        id: "mem-1".to_string(),
        scope: MemoryScope::Workspace,
        content: "cargo test -j 4".to_string(),
        provenance: MemoryProvenance::ExternalTainted,
        approved: false,
        source_session_id: Some("sess-2b2".to_string()),
        updated_at: 1_760_000_000,
    };

    let events = [
        ServerEvent::ContextCompacted {
            summary: "Goal: ship 2B-2".to_string(),
            through_seq: 42,
            tokens_before: 150_000,
            tokens_after: 40_000,
            automatic: true,
        },
        ServerEvent::ContextCompactionFailed {
            reason: "provider timeout".to_string(),
        },
        ServerEvent::ContextTainted {
            source: "run_shell".to_string(),
        },
        ServerEvent::PinnedContext {
            session_id: "sess-2b2".to_string(),
            pins: vec![
                PinnedItem {
                    id: "pin-1".to_string(),
                    source: PinSource::File {
                        path: "Cargo.toml".to_string(),
                    },
                },
                PinnedItem {
                    id: "pin-2".to_string(),
                    source: PinSource::Text {
                        content: "note".to_string(),
                    },
                },
            ],
        },
        ServerEvent::MemoryList {
            memories: vec![memory.clone()],
        },
        ServerEvent::MemoryChanged {
            change: MemoryChange::Saved,
            memory: MemoryEntry {
                provenance: MemoryProvenance::User,
                approved: true,
                ..memory.clone()
            },
        },
        ServerEvent::MemoryChanged {
            change: MemoryChange::Approved,
            memory: MemoryEntry {
                provenance: MemoryProvenance::VerifiedTurn,
                approved: true,
                ..memory.clone()
            },
        },
        ServerEvent::MemoryChanged {
            change: MemoryChange::Deleted,
            memory,
        },
        ServerEvent::UsageReport {
            days: 30,
            rows: vec![UsageRow {
                backend: BackendKind::Native,
                provider: Some("anthropic".to_string()),
                model: Some("claude-sonnet-4-20250514".to_string()),
                turns: 5,
                incomplete_turns: 1,
                has_gaps: true,
                input_tokens: Some(12_000),
                cached_tokens: Some(4_000),
                output_tokens: Some(2_000),
                cost_micros: None,
            }],
        },
    ];
    for (idx, event) in events.into_iter().enumerate() {
        let env = EventEnvelope {
            session_id: "sess-2b2".to_string(),
            seq: idx as u64 + 1,
            event,
        };
        write_frame(&mut server, &env).await.unwrap();
        let decoded: Option<EventEnvelope> = read_frame(&mut client).await.unwrap();
        assert_eq!(decoded, Some(env));
    }
}

#[tokio::test]
async fn phase_2b3_types_round_trip() {
    let (mut client, mut server) = tokio::io::duplex(32 * 1024);

    assert_eq!(PROTOCOL_VERSION, 11);

    let commands = [
        ClientCommand::SendPrompt {
            session_id: "sess-2b3".to_string(),
            content: "review @github:pr/123".to_string(),
        },
        ClientCommand::SendSideChatMessage {
            session_id: "sess-2b3".to_string(),
            content: "quick question".to_string(),
            fresh: true,
        },
        ClientCommand::PromoteSideChatToMain {
            session_id: "sess-2b3".to_string(),
            question_seq: Some(12),
        },
        ClientCommand::CancelSideChat {
            session_id: "sess-2b3".to_string(),
        },
        ClientCommand::ListExtensions {
            session_id: "sess-2b3".to_string(),
        },
        ClientCommand::RestartMcpServer {
            session_id: "sess-2b3".to_string(),
            server: "docs".to_string(),
        },
    ];
    for cmd in commands {
        write_frame(&mut client, &cmd).await.unwrap();
        let decoded: Option<ClientCommand> = read_frame(&mut server).await.unwrap();
        assert_eq!(decoded, Some(cmd));
    }

    // Optional fields `fresh` and `question_seq` may be omitted on the wire.
    let side_json = r#"{"type":"send_side_chat_message","session_id":"sess-2b3","content":"hi"}"#;
    let decoded_side: ClientCommand = serde_json::from_str(side_json).unwrap();
    assert_eq!(
        decoded_side,
        ClientCommand::SendSideChatMessage {
            session_id: "sess-2b3".to_string(),
            content: "hi".to_string(),
            fresh: false,
        }
    );

    let promote_json = r#"{"type":"promote_side_chat_to_main","session_id":"sess-2b3"}"#;
    let decoded_promote: ClientCommand = serde_json::from_str(promote_json).unwrap();
    assert_eq!(
        decoded_promote,
        ClientCommand::PromoteSideChatToMain {
            session_id: "sess-2b3".to_string(),
            question_seq: None,
        }
    );

    let events = [
        ServerEvent::ContextAttached {
            items: vec![
                AttachedItem {
                    label: "src/lib.rs".to_string(),
                    bytes: 1024,
                    truncated: false,
                    error: None,
                },
                AttachedItem {
                    label: ".env".to_string(),
                    bytes: 0,
                    truncated: false,
                    error: Some("protected path".to_string()),
                },
            ],
        },
        ServerEvent::ExtensionNotice {
            source: "docs".to_string(),
            message: "server starting in background".to_string(),
        },
        ServerEvent::SideChatQuestion {
            content: "what does this do?".to_string(),
            fresh: false,
        },
        ServerEvent::SideChatAnswer {
            question_seq: 10,
            content: "it validates configs".to_string(),
            error: None,
        },
        ServerEvent::SideChatPromoted { question_seq: 10 },
        ServerEvent::ExtensionList {
            servers: vec![McpServerInfo {
                name: "docs".to_string(),
                scope: ExtensionScope::Global,
                target: "mcp-docs".to_string(),
                state: McpServerState::Ready,
                tools: vec!["search".to_string()],
                variables: vec!["DOCS_TOKEN".to_string()],
                detail: None,
            }],
            plugins: vec![PluginInfo {
                id: "github".to_string(),
                name: "GitHub".to_string(),
                enabled: true,
                mentions: vec!["pr/{number}".to_string()],
                error: None,
            }],
            skills: vec![SkillInfo {
                name: "rust".to_string(),
                description: "Rust guidance".to_string(),
                scope: ExtensionScope::Project,
                path: ".zeal/skills/rust/SKILL.md".to_string(),
                bytes: 512,
                state: SkillState::Active,
                detail: None,
            }],
        },
    ];
    for (idx, event) in events.into_iter().enumerate() {
        let env = EventEnvelope {
            session_id: "sess-2b3".to_string(),
            seq: idx as u64 + 1,
            event,
        };
        write_frame(&mut server, &env).await.unwrap();
        let decoded: Option<EventEnvelope> = read_frame(&mut client).await.unwrap();
        assert_eq!(decoded, Some(env));
    }
}

/// Tool results of a server can be megabytes of text that someone else wrote.
#[test]
fn redaction_takes_linear_time_for_repeated_markers() {
    let (done, ended) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for marker in [
            "-----BEGIN ",
            "-----END ",
            "bearer ",
            "sk-",
            "Bearer sk-ant-",
        ] {
            let text = marker.repeat(2_000_000 / marker.len());
            let _ = zeal_protocol::redact_secrets(&text);
        }
        let _ = done.send(());
    });
    ended
        .recv_timeout(std::time::Duration::from_secs(30))
        .expect("redaction is too slow");
}

#[tokio::test]
async fn roundtrip_phase_3c_orchestration_queue_and_review_types() {
    let (mut client, mut server) = tokio::io::duplex(32 * 1024);

    assert_eq!(PROTOCOL_VERSION, 11);
    assert_eq!(HookStage::PreMerge.as_str(), "pre_merge");
    assert_eq!(TaskIsolation::default(), TaskIsolation::Worktree);

    let task = TaskSummary {
        id: "task-1".to_string(),
        workspace_root: "C:\\repo".to_string(),
        prompt: "implement feature".to_string(),
        backend: Some(BackendKind::Codex),
        acp_agent: None,
        isolation: TaskIsolation::Worktree,
        autonomy_mode: AutonomyMode::AutoWorkspace,
        status: TaskStatus::Parked,
        session_id: Some("sess-q1".to_string()),
        worktree_id: Some("wt-q1".to_string()),
        error: None,
        created_at: 1_760_000_000,
        finished_at: None,
    };

    let subagent = SubagentSummary {
        agent_id: "ag-1".to_string(),
        parent_agent_id: Some("ag-root".to_string()),
        session_id: "sess-1".to_string(),
        backend: BackendKind::Claude,
        worktree_id: Some("wt-child".to_string()),
        branch: Some("zeal/sess-1/wt-child".to_string()),
        autonomy_mode: AutonomyMode::Supervised,
        status: "running".to_string(),
    };

    let review = CrossReviewSummary {
        id: "rev-1".to_string(),
        session_id: "sess-1".to_string(),
        worktree_id: "wt-q1".to_string(),
        author_backend: BackendKind::Claude,
        reviewer_backend: BackendKind::Codex,
        status: "completed".to_string(),
        findings: vec![
            ReviewFinding {
                file: "src/lib.rs".to_string(),
                line: Some(42),
                severity: ReviewSeverity::Warning,
                comment: "handle error path".to_string(),
            },
            ReviewFinding {
                file: "src/main.rs".to_string(),
                line: None,
                severity: ReviewSeverity::Info,
                comment: "looks clean".to_string(),
            },
        ],
        created_at: 1_760_000_100,
    };

    for status in [
        TaskStatus::Queued,
        TaskStatus::Running,
        TaskStatus::Parked,
        TaskStatus::Done,
        TaskStatus::Failed,
        TaskStatus::Cancelled,
    ] {
        write_frame(&mut client, &status).await.unwrap();
        let decoded: Option<TaskStatus> = read_frame(&mut server).await.unwrap();
        assert_eq!(decoded, Some(status));
    }

    for iso in [TaskIsolation::Worktree, TaskIsolation::Local] {
        write_frame(&mut client, &iso).await.unwrap();
        let decoded: Option<TaskIsolation> = read_frame(&mut server).await.unwrap();
        assert_eq!(decoded, Some(iso));
    }

    for sev in [
        ReviewSeverity::Info,
        ReviewSeverity::Warning,
        ReviewSeverity::Critical,
    ] {
        write_frame(&mut client, &sev).await.unwrap();
        let decoded: Option<ReviewSeverity> = read_frame(&mut server).await.unwrap();
        assert_eq!(decoded, Some(sev));
    }

    let commands = [
        (
            ClientCommand::SpawnAgent {
                session_id: "sess-1".to_string(),
                prompt: "audit auth".to_string(),
                backend: BackendKind::Codex,
                model: Some("o4-mini".to_string()),
                acp_agent: None,
                read_only: true,
            },
            true,
        ),
        (
            ClientCommand::EnqueueTask {
                workspace_root: "C:\\repo".to_string(),
                prompt: "run fix".to_string(),
                backend: None,
                model: None,
                acp_agent: None,
                isolation: TaskIsolation::Worktree,
                autonomy_mode: AutonomyMode::AutoWorkspace,
                verification_gate: Some("cargo test".to_string()),
            },
            true,
        ),
        (ClientCommand::ListTasks, false),
        (
            ClientCommand::CancelTask {
                task_id: "task-1".to_string(),
            },
            true,
        ),
        (
            ClientCommand::RequestCrossReview {
                session_id: "sess-1".to_string(),
                worktree_id: "wt-q1".to_string(),
                reviewer_backend: Some(BackendKind::Codex),
                reviewer_model: None,
            },
            true,
        ),
        (
            ClientCommand::AddressReviewFindings {
                session_id: "sess-1".to_string(),
                review_id: "rev-1".to_string(),
            },
            true,
        ),
    ];

    for (cmd, expected_privileged) in commands {
        assert_eq!(
            cmd.is_privileged(),
            expected_privileged,
            "unexpected privilege for {cmd:?}"
        );
        write_frame(&mut client, &cmd).await.unwrap();
        let decoded: Option<ClientCommand> = read_frame(&mut server).await.unwrap();
        assert_eq!(decoded, Some(cmd));
    }

    // Default isolation for EnqueueTask when omitted on the wire.
    let enqueue_json = r#"{"type":"enqueue_task","workspace_root":".","prompt":"hi","autonomy_mode":{"type":"supervised"}}"#;
    let decoded_enqueue: ClientCommand = serde_json::from_str(enqueue_json).unwrap();
    assert!(matches!(
        decoded_enqueue,
        ClientCommand::EnqueueTask {
            isolation: TaskIsolation::Worktree,
            backend: None,
            verification_gate: None,
            ..
        }
    ));

    let events = [
        ServerEvent::SubagentUpdated { agent: subagent },
        ServerEvent::TaskQueueUpdated { tasks: vec![task] },
        ServerEvent::CrossReviewCompleted { review },
        ServerEvent::HookCompleted {
            stage: HookStage::PreMerge,
            hook: "checks".to_string(),
            ok: false,
            detail: "failed".to_string(),
        },
    ];
    for (idx, event) in events.into_iter().enumerate() {
        let env = EventEnvelope {
            session_id: "sess-1".to_string(),
            seq: idx as u64 + 1,
            event,
        };
        write_frame(&mut server, &env).await.unwrap();
        let decoded: Option<EventEnvelope> = read_frame(&mut client).await.unwrap();
        assert_eq!(decoded, Some(env));
    }
}

#[tokio::test]
async fn roundtrip_phase_4a_search_mentions_and_workspace_info() {
    let (mut client, mut server) = tokio::io::duplex(32 * 1024);

    assert_eq!(PROTOCOL_VERSION, 11);

    let kinds = [
        MentionSuggestionKind::File,
        MentionSuggestionKind::Folder,
        MentionSuggestionKind::Symbol,
        MentionSuggestionKind::Git,
        MentionSuggestionKind::Plugin,
        MentionSuggestionKind::Builtin,
    ];
    for kind in kinds {
        write_frame(&mut client, &kind).await.unwrap();
        let decoded: Option<MentionSuggestionKind> = read_frame(&mut server).await.unwrap();
        assert_eq!(decoded, Some(kind));
    }

    let commands = [
        ClientCommand::SearchSessions {
            query: "composer markdown".to_string(),
            limit: 15,
        },
        ClientCommand::ResolveMentionQuery {
            session_id: "sess-4a".to_string(),
            query: "comp".to_string(),
            limit: 20,
        },
        ClientCommand::GetWorkspaceInfo {
            workspace_root: "C:\\repo".to_string(),
        },
    ];
    for cmd in &commands {
        assert!(!cmd.is_privileged(), "expected non-privileged: {cmd:?}");
        write_frame(&mut client, cmd).await.unwrap();
        let decoded: Option<ClientCommand> = read_frame(&mut server).await.unwrap();
        assert_eq!(decoded.as_ref(), Some(cmd));
    }

    // Verify #[serde(default)] on limit for SearchSessions and ResolveMentionQuery.
    let search_json = r#"{"type":"search_sessions","query":"hello"}"#;
    let decoded_search: ClientCommand = serde_json::from_str(search_json).unwrap();
    assert!(matches!(
        decoded_search,
        ClientCommand::SearchSessions { ref query, limit: 0 } if query == "hello"
    ));

    let mention_json = r#"{"type":"resolve_mention_query","session_id":"s1","query":"src"}"#;
    let decoded_mention: ClientCommand = serde_json::from_str(mention_json).unwrap();
    assert!(matches!(
        decoded_mention,
        ClientCommand::ResolveMentionQuery { ref session_id, ref query, limit: 0 }
            if session_id == "s1" && query == "src"
    ));

    let events = [
        ServerEvent::SessionSearchResults {
            query: "composer".to_string(),
            matches: vec![SessionSearchMatch {
                session_id: "sess-4a".to_string(),
                title: "Build composer".to_string(),
                workspace_root: "C:\\repo".to_string(),
                snippet: "rendering the composer view...".to_string(),
                created_at: 1_760_000_000,
            }],
        },
        ServerEvent::MentionSuggestions {
            query: "comp".to_string(),
            items: vec![
                MentionSuggestion {
                    kind: MentionSuggestionKind::File,
                    label: "src/composer.rs".to_string(),
                    detail: "file".to_string(),
                    insert_text: "@src/composer.rs".to_string(),
                },
                MentionSuggestion {
                    kind: MentionSuggestionKind::Symbol,
                    label: "render_composer".to_string(),
                    detail: "src/composer.rs:42".to_string(),
                    insert_text: "@symbol:render_composer".to_string(),
                },
            ],
        },
        ServerEvent::WorkspaceInfo {
            workspace_root: "C:\\repo".to_string(),
            hostname: "dev-box".to_string(),
            git_branch: Some("main".to_string()),
            is_git_repo: true,
        },
    ];
    for (idx, event) in events.into_iter().enumerate() {
        let env = EventEnvelope {
            session_id: String::new(),
            seq: idx as u64,
            event,
        };
        write_frame(&mut server, &env).await.unwrap();
        let decoded: Option<EventEnvelope> = read_frame(&mut client).await.unwrap();
        assert_eq!(decoded, Some(env));
    }
}

#[tokio::test]
async fn roundtrip_phase_4b_files_and_terminal_types() {
    let (mut client, mut server) = tokio::io::duplex(32 * 1024);

    assert_eq!(PROTOCOL_VERSION, 11);

    let entries = vec![
        WorkspaceFileEntry {
            path: "src".to_string(),
            is_dir: true,
            size_bytes: None,
        },
        WorkspaceFileEntry {
            path: "src/lib.rs".to_string(),
            is_dir: false,
            size_bytes: Some(2048),
        },
    ];

    let commands = [
        (
            ClientCommand::ListWorkspaceFiles {
                session_id: "sess-4b".to_string(),
                path: Some("src".to_string()),
            },
            false,
        ),
        (
            ClientCommand::ReadWorkspaceFile {
                session_id: "sess-4b".to_string(),
                path: "src/lib.rs".to_string(),
                start_line: Some(10),
                end_line: Some(40),
            },
            false,
        ),
        (
            ClientCommand::StartTerminal {
                session_id: "sess-4b".to_string(),
                cols: 120,
                rows: 32,
            },
            true,
        ),
        (
            ClientCommand::RunTerminalInput {
                session_id: "sess-4b".to_string(),
                data: SecretText::from("echo hello\n"),
            },
            true,
        ),
        (
            ClientCommand::ResizeTerminal {
                session_id: "sess-4b".to_string(),
                cols: 80,
                rows: 24,
            },
            true,
        ),
        (
            ClientCommand::CloseTerminal {
                session_id: "sess-4b".to_string(),
            },
            true,
        ),
    ];

    for (cmd, expected_privileged) in &commands {
        assert_eq!(
            cmd.is_privileged(),
            *expected_privileged,
            "unexpected privilege for {cmd:?}"
        );
        write_frame(&mut client, cmd).await.unwrap();
        let decoded: Option<ClientCommand> = read_frame(&mut server).await.unwrap();
        assert_eq!(decoded.as_ref(), Some(cmd));
    }

    // Verify #[serde(default)] on optional fields.
    let list_json = r#"{"type":"list_workspace_files","session_id":"sess-4b"}"#;
    let decoded_list: ClientCommand = serde_json::from_str(list_json).unwrap();
    assert_eq!(
        decoded_list,
        ClientCommand::ListWorkspaceFiles {
            session_id: "sess-4b".to_string(),
            path: None,
        }
    );

    let read_json = r#"{"type":"read_workspace_file","session_id":"sess-4b","path":"Cargo.toml"}"#;
    let decoded_read: ClientCommand = serde_json::from_str(read_json).unwrap();
    assert_eq!(
        decoded_read,
        ClientCommand::ReadWorkspaceFile {
            session_id: "sess-4b".to_string(),
            path: "Cargo.toml".to_string(),
            start_line: None,
            end_line: None,
        }
    );

    // Verify wire format of RunTerminalInput is unchanged (transparent string).
    let input_json = r#"{"type":"run_terminal_input","session_id":"sess-4b","data":"echo hi\n"}"#;
    let decoded_input: ClientCommand = serde_json::from_str(input_json).unwrap();
    assert_eq!(
        decoded_input,
        ClientCommand::RunTerminalInput {
            session_id: "sess-4b".to_string(),
            data: SecretText::from("echo hi\n".to_string()),
        }
    );
    assert_eq!(serde_json::to_string(&decoded_input).unwrap(), input_json);

    let events = [
        ServerEvent::WorkspaceFileList {
            session_id: "sess-4b".to_string(),
            path: Some("src".to_string()),
            entries,
        },
        ServerEvent::WorkspaceFileContent {
            session_id: "sess-4b".to_string(),
            path: "src/lib.rs".to_string(),
            start_line: 10,
            total_lines: 120,
            truncated: false,
            content: "pub fn demo() {}\n".to_string(),
        },
        ServerEvent::TerminalStarted {
            session_id: "sess-4b".to_string(),
            terminal_id: 1_766_000_000_000,
            output_seq: 3,
            tail: "$ ".to_string(),
        },
        ServerEvent::TerminalOutput {
            session_id: "sess-4b".to_string(),
            terminal_id: 1_766_000_000_000,
            output_seq: 4,
            data: "\x1b[32mOK\x1b[0m\r\n".to_string(),
        },
        ServerEvent::TerminalExited {
            session_id: "sess-4b".to_string(),
            terminal_id: 1_766_000_000_000,
            exit_code: Some(0),
        },
        ServerEvent::TerminalExited {
            session_id: "sess-4b".to_string(),
            terminal_id: 1_766_000_000_000,
            exit_code: None,
        },
    ];

    for (idx, event) in events.into_iter().enumerate() {
        let env = EventEnvelope {
            session_id: "sess-4b".to_string(),
            seq: idx as u64 + 1,
            event,
        };
        write_frame(&mut server, &env).await.unwrap();
        let decoded: Option<EventEnvelope> = read_frame(&mut client).await.unwrap();
        assert_eq!(decoded, Some(env));
    }
}

#[test]
fn run_terminal_input_debug_redacts_data() {
    let secret = "super-secret-sudo-password-987654";
    let text = SecretText::from(secret);
    assert_eq!(text.expose(), secret);
    let cmd = ClientCommand::RunTerminalInput {
        session_id: "sess-4b".to_string(),
        data: text,
    };
    let compact = format!("{cmd:?}");
    let pretty = format!("{cmd:#?}");
    assert!(compact.contains("<redacted>"), "compact debug: {compact}");
    assert!(pretty.contains("<redacted>"), "pretty debug: {pretty}");
    assert!(!compact.contains(secret), "compact debug leaked secret");
    assert!(!pretty.contains(secret), "pretty debug leaked secret");
}
