use tokio::io::AsyncWriteExt;
use zeal_protocol::{
    ActivityKind, AdvertisedModel, ApiKeySource, AttachedItem, AuditLogEntry, AutonomyMode,
    BackendAvailability, BackendKind, CheckoutMode, CheckpointKind, CheckpointSummary,
    CliAuthMethod, CliSignIn, ClientCommand, ClientKind, ConnectionAccessHint, ConnectionAction,
    ConnectionEntry, ConnectionHealth, ConnectionKey, ConnectionMembership, ConnectionMutation,
    ConnectionPrerequisiteCheck, ConnectionRequirement, ConnectionRequirementKind,
    ConnectionRequirementStatus, ConnectionSourceKind, CrossReviewSummary, DailyActivityBucket,
    DiffHunk, DiffLine, DiffLineKind, DiskUsageReport, EventEnvelope, ExtensionScope, FileDiff,
    FileDiffStatus, Hello, HelloResponse, HookStage, KeptWorktree, LlmProviderKind,
    MAX_FRAME_BYTES, McpServerInfo, McpServerState, MemoryChange, MemoryEntry, MemoryProvenance,
    MemoryScope, MentionSuggestion, MentionSuggestionKind, ModelCatalog, ModelReport, NamedCount,
    PROTOCOL_VERSION, PermissionDecision, PermissionScope, PinSource, PinnedItem, PluginInfo,
    ProfileStats, ProjectConfigFile, ProtocolError, ProviderKeyStatus, ProviderLoginAction,
    ProviderLoginMethod, ProviderLoginPhase, ProviderLoginStatus, ProviderModels,
    PullDiscoveryPolicy, RepoPullDiscovery, ReviewFinding, ReviewSeverity, SecretText, ServerEvent,
    SessionSearchMatch, SessionSummary, SideChatTarget, SkillInfo, SkillState,
    SubagentActivityStep, SubagentStatus, SubagentSummary, TaskIsolation, TaskStatus, TaskSummary,
    TurnFailureKind, UsageRow, WorkspaceFileEntry, WorkspaceRef, WorkspaceTrustState,
    WorktreeLocation, WorktreeStatus, WorktreeSummary, read_frame, write_frame,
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
        account: None,
        workspace_root: "C:\\workspace\\demo".to_string(),
        title: Some("Initial session".to_string()),
        backend: Some(BackendKind::Claude),
        model: Some("sonnet".to_string()),
        autonomy_mode: Some(AutonomyMode::Supervised),
        acp_agent: None,
        reasoning_effort: None,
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

    assert_eq!(PROTOCOL_VERSION, 45);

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
            reasoning_effort: None,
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
                account: None,
                session_id: "sess-1".to_string(),
                title: "Main".to_string(),
                workspace_root: "C:\\repo".to_string(),
                autonomy_mode: AutonomyMode::Supervised,
                active_backend: BackendKind::Claude,
                model: Some("sonnet".to_string()),
                acp_agent: None,
                reasoning_effort: None,
                pinned: false,
                archived: false,
                last_message_at: 1_700_000_000,
                created_at: 1_700_000_000,
                activity: zeal_protocol::SessionActivity::default(),
            }],
        },
        ServerEvent::SessionUpdated {
            account: None,
            session_id: "sess-1".to_string(),
            autonomy_mode: AutonomyMode::AutoWorkspace,
            active_backend: BackendKind::Claude,
            model: None,
            acp_agent: None,
            reasoning_effort: None,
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
            target: Some("cargo test".to_string()),
            detail: None,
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
            status: Some(zeal_protocol::ToolCallStatus::Completed),
            duration_ms: Some(42),
            output_preview: None,
            total_output_bytes: Some(14),
            truncated: false,
            has_more_output: false,
        },
        ServerEvent::PermissionRequested {
            request_id: "req-1".to_string(),
            session_id: "sess-1".to_string(),
            tool_name: "Bash".to_string(),
            summary: "Run cargo test".to_string(),
            detail: "{\"command\":\"cargo test\"}".to_string(),
            details: Some(zeal_protocol::PermissionRequestDetails {
                command: Some("cargo test".to_string()),
                paths: vec!["/repo".to_string()],
                allow_session: true,
                session_scope: Some("All non-protected Bash (shell) calls in this session".into()),
                rule: Some("supervised:shell".to_string()),
            }),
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
            context_window_tokens: Some(200_000),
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

    // Legacy PermissionRequested rows persisted without `details` still deserialize cleanly.
    let legacy = r#"{"type":"permission_requested","request_id":"r-old","session_id":"s1","tool_name":"Bash","summary":"Run","detail":"ls"}"#;
    let decoded: ServerEvent = serde_json::from_str(legacy).unwrap();
    assert_eq!(
        decoded,
        ServerEvent::PermissionRequested {
            request_id: "r-old".to_string(),
            session_id: "s1".to_string(),
            tool_name: "Bash".to_string(),
            summary: "Run".to_string(),
            detail: "ls".to_string(),
            details: None,
        }
    );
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
            reasoning_effort: None,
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
            reasoning_effort: None,
        },
        ClientCommand::SwitchBackend {
            target_account: None,
            session_id: "sess-1".to_string(),
            target_backend: BackendKind::Codex,
            target_model: None,
            target_acp_agent: None,
            target_reasoning_effort: None,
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
            raw_toml: SecretText::from("autonomy = \"supervised\""),
            expected_sha256: None,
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
            thread_id: None,
            quote: None,
            target: None,
        },
        ClientCommand::PromoteSideChatToMain {
            session_id: "sess-1".to_string(),
            question_seq: Some(5),
        },
        ClientCommand::RestartMcpServer {
            session_id: "sess-1".to_string(),
            server: "docs".to_string(),
        },
        ClientCommand::StartProviderLogin {
            backend: BackendKind::Codex,
            method: ProviderLoginMethod::Browser,
            session_id: None,
            account: None,
        },
        ClientCommand::GetProviderLoginPrompt {
            login_id: "login-1".to_string(),
        },
        ClientCommand::CancelProviderLogin {
            login_id: "login-1".to_string(),
        },
        ClientCommand::SignOutProvider {
            backend: BackendKind::Claude,
            session_id: None,
            account: None,
        },
        ClientCommand::CheckCliUpdates,
        ClientCommand::StartProviderSetup {
            backend: BackendKind::Claude,
            command: "npm install -g @anthropic-ai/claude-code@latest".to_string(),
        },
    ];

    for cmd in privileged {
        assert!(cmd.is_privileged(), "expected privileged: {cmd:?}");
    }

    let unprivileged = [
        ClientCommand::CreateSession {
            account: None,
            workspace_root: ".".to_string(),
            title: None,
            backend: None,
            model: None,
            autonomy_mode: None,
            acp_agent: None,
            reasoning_effort: None,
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
            question_seq: None,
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

    assert_eq!(PROTOCOL_VERSION, 45);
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
            account: None,
            workspace_root: "C:\\repo".to_string(),
            title: Some("ACP".to_string()),
            backend: Some(BackendKind::Acp),
            model: None,
            autonomy_mode: Some(AutonomyMode::Supervised),
            acp_agent: Some("agy".to_string()),
            reasoning_effort: None,
        },
        ClientCommand::SetSessionBackend {
            session_id: "sess-3a".to_string(),
            backend: BackendKind::Acp,
            model: None,
            acp_agent: Some("gemini".to_string()),
            reasoning_effort: None,
        },
        ClientCommand::CreateWorktree {
            session_id: "sess-3a".to_string(),
            label: Some("feature".to_string()),
            base: None,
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
        ClientCommand::CreateWorktree {
            session_id: "sess-3a".to_string(),
            label: None,
            base: Some("main".to_string()),
        },
        ClientCommand::ListCheckoutBranches {
            session_id: "sess-3a".to_string(),
        },
        ClientCommand::SwitchCheckoutBranch {
            session_id: "sess-3a".to_string(),
            branch: "main".to_string(),
        },
    ];
    for cmd in &commands {
        write_frame(&mut client, cmd).await.unwrap();
        let decoded: Option<ClientCommand> = read_frame(&mut server).await.unwrap();
        assert_eq!(decoded.as_ref(), Some(cmd));
    }

    assert!(
        commands[7..].iter().all(ClientCommand::is_privileged),
        "choosing a branch must be privileged"
    );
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
                account: None,
                session_id: "sess-3a".to_string(),
                title: "ACP".to_string(),
                workspace_root: "C:\\repo".to_string(),
                autonomy_mode: AutonomyMode::Supervised,
                active_backend: BackendKind::Acp,
                model: None,
                acp_agent: Some("agy".to_string()),
                reasoning_effort: None,
                pinned: false,
                archived: false,
                last_message_at: 1_760_000_000,
                created_at: 1_760_000_000,
                activity: zeal_protocol::SessionActivity::default(),
            }],
        },
        ServerEvent::SessionUpdated {
            account: None,
            session_id: "sess-3a".to_string(),
            autonomy_mode: AutonomyMode::Supervised,
            active_backend: BackendKind::Acp,
            model: None,
            acp_agent: Some("agy".to_string()),
            reasoning_effort: None,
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

    assert_eq!(PROTOCOL_VERSION, 45);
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
            llm_provider: Some(LlmProviderKind::OpenAi),
            detail: Some("env:OPENAI_API_KEY".to_string()),
            status: ProviderHealthStatus::Ready,
            sign_in: None,
            cli_version: None,
            sign_in_checking: false,
            setup: None,
            accounts: Vec::new(),
            named_accounts: Vec::new(),
            last_checked_at: 1_760_000_000,
        },
        ProviderHealthEntry {
            backend: BackendKind::Claude,
            acp_agent: None,
            llm_provider: None,
            detail: None,
            status: ProviderHealthStatus::ExecutableFound {
                detail: "CLI executable found; authentication not verified".to_string(),
            },
            sign_in: None,
            cli_version: None,
            sign_in_checking: false,
            setup: None,
            accounts: Vec::new(),
            named_accounts: vec![zeal_protocol::CliAccount {
                name: "Work".to_string(),
                dir: "C:\\Users\\me\\.claude-work".to_string(),
                sign_in: Some(CliSignIn::SignedIn {
                    method: CliAuthMethod::Subscription,
                }),
                sign_in_checking: false,
                rate_limited_until: Some(1_760_000_900),
            }],
            last_checked_at: 1_760_000_000,
        },
        ProviderHealthEntry {
            backend: BackendKind::Codex,
            acp_agent: None,
            llm_provider: None,
            detail: None,
            status: ProviderHealthStatus::RateLimited {
                reset_at_unix: Some(1_760_000_500),
            },
            sign_in: Some(CliSignIn::SignedIn {
                method: CliAuthMethod::Subscription,
            }),
            cli_version: Some("0.180.0".to_string()),
            sign_in_checking: true,
            setup: None,
            accounts: vec![zeal_protocol::ProviderAccountInfo {
                masked_identity: "p•••@example.test".to_string(),
                avatar_initial: Some('P'),
                avatar_tone: 2,
                auth_method: CliAuthMethod::Subscription,
                plan: Some("ChatGPT Plus".to_string()),
                in_use: true,
                quota_status: zeal_protocol::ProviderQuotaStatus::Reported,
                quota_windows: vec![
                    zeal_protocol::ProviderQuotaWindow {
                        label: "Session".to_string(),
                        used_percent: 60,
                        window_minutes: Some(300),
                        resets_at_unix: Some(1_760_000_500),
                    },
                    zeal_protocol::ProviderQuotaWindow {
                        label: "Week".to_string(),
                        used_percent: 25,
                        window_minutes: Some(10_080),
                        resets_at_unix: Some(1_760_500_000),
                    },
                ],
                quota_updated_at_unix: Some(1_760_000_000),
            }],
            named_accounts: Vec::new(),
            last_checked_at: 1_760_000_000,
        },
        ProviderHealthEntry {
            backend: BackendKind::Acp,
            acp_agent: Some("agy".to_string()),
            llm_provider: None,
            detail: None,
            status: ProviderHealthStatus::Unavailable {
                reason: "not installed".to_string(),
            },
            sign_in: None,
            cli_version: None,
            sign_in_checking: false,
            setup: None,
            accounts: Vec::new(),
            named_accounts: Vec::new(),
            last_checked_at: 1_760_000_000,
        },
    ];

    // Backward-compatible deserialization of legacy entries without optional fields.
    let legacy: ProviderHealthEntry = serde_json::from_str(
        r#"{"backend":"claude","acp_agent":null,"status":{"type":"ready"},"last_checked_at":1760000000}"#,
    )
    .expect("legacy ProviderHealthEntry");
    assert_eq!(legacy.llm_provider, None);
    assert_eq!(legacy.detail, None);
    assert_eq!(legacy.sign_in, None);
    assert!(legacy.accounts.is_empty());
    assert_eq!(legacy.cli_version, None);
    assert!(!legacy.sign_in_checking);
    assert_eq!(legacy.status, ProviderHealthStatus::Ready);

    // ExecutableFound serializes with snake_case type tag.
    let found_json = serde_json::to_value(&entries[1]).expect("serialize ExecutableFound");
    assert_eq!(found_json["status"]["type"], "executable_found");
    assert_eq!(
        found_json["status"]["detail"],
        "CLI executable found; authentication not verified"
    );

    let commands = [
        ClientCommand::SwitchBackend {
            target_account: None,
            session_id: "sess-3b".to_string(),
            target_backend: BackendKind::Codex,
            target_model: Some("o4-mini".to_string()),
            target_acp_agent: None,
            target_reasoning_effort: None,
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

    assert_eq!(PROTOCOL_VERSION, 45);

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

    assert_eq!(PROTOCOL_VERSION, 45);

    let commands = [
        ClientCommand::SendPrompt {
            session_id: "sess-2b3".to_string(),
            content: "review @github:pr/123".to_string(),
        },
        ClientCommand::SendSideChatMessage {
            session_id: "sess-2b3".to_string(),
            content: "quick question".to_string(),
            fresh: true,
            thread_id: Some("thread-a".to_string()),
            quote: Some("quoted line".to_string()),
            target: Some(SideChatTarget {
                backend: BackendKind::Native,
                model: Some("openai/gpt-5.4".to_string()),
                acp_agent: None,
                reasoning_effort: Some("high".to_string()),
            }),
        },
        ClientCommand::PromoteSideChatToMain {
            session_id: "sess-2b3".to_string(),
            question_seq: Some(12),
        },
        ClientCommand::CancelSideChat {
            session_id: "sess-2b3".to_string(),
            question_seq: Some(12),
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
            thread_id: None,
            quote: None,
            target: None,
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

    let old_side_event_json =
        r#"{"type":"side_chat_question","content":"old question","fresh":false}"#;
    let decoded_side_event: ServerEvent = serde_json::from_str(old_side_event_json).unwrap();
    assert_eq!(
        decoded_side_event,
        ServerEvent::SideChatQuestion {
            content: "old question".to_string(),
            fresh: false,
            thread_id: None,
            quote: None,
            target: None,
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
            thread_id: None,
            quote: None,
            target: Some(SideChatTarget {
                backend: BackendKind::Native,
                model: Some("anthropic/claude-sonnet-4-5".to_string()),
                acp_agent: None,
                reasoning_effort: Some("medium".to_string()),
            }),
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

    assert_eq!(PROTOCOL_VERSION, 45);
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
        model: Some("sonnet".to_string()),
        acp_agent: None,
        worktree_id: Some("wt-child".to_string()),
        branch: Some("zeal/sess-1/wt-child".to_string()),
        autonomy_mode: AutonomyMode::Supervised,
        status: SubagentStatus::Running,
        prompt: "Audit authentication handlers".to_string(),
        summary: None,
        error: None,
        diff_stat: None,
        plan: Vec::new(),
        recent_activity: Vec::new(),
        created_at: 1_760_000_050,
        finished_at: None,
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

    assert_eq!(PROTOCOL_VERSION, 45);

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

    assert_eq!(PROTOCOL_VERSION, 45);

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
                request_id: Some(7),
            },
            false,
        ),
        (
            ClientCommand::ReadWorkspaceFile {
                session_id: "sess-4b".to_string(),
                path: "src/lib.rs".to_string(),
                start_line: Some(10),
                end_line: Some(40),
                request_id: Some(8),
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
            request_id: None,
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
            request_id: None,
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
            request_id: Some(7),
        },
        ServerEvent::WorkspaceFileContent {
            session_id: "sess-4b".to_string(),
            path: "src/lib.rs".to_string(),
            start_line: 10,
            total_lines: 120,
            truncated: false,
            content: "pub fn demo() {}\n".to_string(),
            request_id: Some(8),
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

#[tokio::test]
async fn roundtrip_phase_4c_settings_profile_and_skills_types() {
    let (mut client, mut server) = tokio::io::duplex(64 * 1024);

    assert_eq!(PROTOCOL_VERSION, 45);

    let commands: Vec<(ClientCommand, bool)> = vec![
        (ClientCommand::GetSettings, true),
        (
            ClientCommand::UpdateSettings {
                raw_toml: SecretText::from("default_backend = \"claude\"\n"),
                expected_sha256: Some("ab".repeat(32)),
            },
            true,
        ),
        (ClientCommand::GetProfileStats { days: 90 }, false),
        (ClientCommand::GetProfileStats { days: 0 }, false),
        (
            ClientCommand::ToggleSkill {
                skill_id: "global:review".to_string(),
                enabled: false,
                workspace_root: None,
            },
            true,
        ),
        (
            ClientCommand::ToggleSkill {
                skill_id: "project:lint".to_string(),
                enabled: true,
                workspace_root: Some("C:\\repo".to_string()),
            },
            true,
        ),
        (
            ClientCommand::SaveSkill {
                name: "code-review".to_string(),
                content: SecretText::from(
                    "---\nname: code-review\ndescription: Review diffs\n---\nBody\n",
                ),
                expected_sha256: Some("ab".repeat(32)),
            },
            true,
        ),
        (
            ClientCommand::GetSkillContent {
                name: "code-review".to_string(),
                workspace_root: Some("C:\\repo".to_string()),
            },
            false,
        ),
        (
            ClientCommand::SetProviderApiKey {
                provider: LlmProviderKind::Anthropic,
                api_key: SecretText::from("sk-ant-secret-key-value"),
            },
            true,
        ),
        (
            ClientCommand::DeleteProviderApiKey {
                provider: LlmProviderKind::Anthropic,
            },
            true,
        ),
        (
            ClientCommand::GetAuditLog {
                session_id: Some("sess-1".to_string()),
                limit: 50,
            },
            true,
        ),
        (
            ClientCommand::GetDiskUsage {
                workspace_root: "C:\\repo".to_string(),
            },
            false,
        ),
        (
            ClientCommand::CleanupOrphanWorktrees {
                workspace_root: "C:\\repo".to_string(),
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

    // Verify optional expected_sha256 defaults to None for older callers.
    let update_json = r#"{"type":"update_settings","raw_toml":"[general]\n"}"#;
    let decoded_update: ClientCommand = serde_json::from_str(update_json).unwrap();
    assert_eq!(
        decoded_update,
        ClientCommand::UpdateSettings {
            raw_toml: SecretText::from("[general]\n"),
            expected_sha256: None,
        }
    );

    // Verify SkillState::Disabled roundtrips.
    let disabled_skill = SkillInfo {
        name: "lint".to_string(),
        description: "Lint helper".to_string(),
        scope: ExtensionScope::Global,
        path: "C:\\cfg\\skills\\lint\\SKILL.md".to_string(),
        bytes: 42,
        state: SkillState::Disabled,
        detail: Some("disabled by user".to_string()),
    };
    write_frame(&mut client, &disabled_skill).await.unwrap();
    let decoded_skill: Option<SkillInfo> = read_frame(&mut server).await.unwrap();
    assert_eq!(decoded_skill, Some(disabled_skill));

    // Verify ActivityKind roundtrips.
    for kind in [
        ActivityKind::SkillCall,
        ActivityKind::SubagentCall,
        ActivityKind::McpCall,
    ] {
        write_frame(&mut client, &kind).await.unwrap();
        let decoded: Option<ActivityKind> = read_frame(&mut server).await.unwrap();
        assert_eq!(decoded, Some(kind));
    }

    let profile_stats = ProfileStats {
        days: 90,
        total_tokens: 14_800_000,
        total_turns: 420,
        total_cost_micros: Some(12_345_000),
        streak_days: 19,
        daily_heatmap: vec![DailyActivityBucket {
            day: "2026-12-25".to_string(),
            total_tokens: 250_000,
            turn_count: 12,
            session_count: 3,
            top_backend: Some("claude".to_string()),
            intensity: 4,
        }],
        by_backend: vec![UsageRow {
            backend: BackendKind::Claude,
            provider: Some("anthropic".to_string()),
            model: None,
            turns: 200,
            incomplete_turns: 0,
            has_gaps: false,
            input_tokens: Some(10_000_000),
            cached_tokens: Some(2_000_000),
            output_tokens: Some(2_800_000),
            cost_micros: Some(12_345_000),
        }],
        by_model: vec![UsageRow {
            backend: BackendKind::Claude,
            provider: Some("anthropic".to_string()),
            model: Some("claude-opus".to_string()),
            turns: 200,
            incomplete_turns: 0,
            has_gaps: false,
            input_tokens: Some(10_000_000),
            cached_tokens: Some(2_000_000),
            output_tokens: Some(2_800_000),
            cost_micros: Some(12_345_000),
        }],
        skill_calls: 342,
        subagent_calls: 189,
        mcp_calls: 1204,
        top_skills: vec![NamedCount {
            name: "code-review".to_string(),
            count: 90,
        }],
        top_mcp: vec![NamedCount {
            name: "github".to_string(),
            count: 400,
        }],
    };

    let events: Vec<(ServerEvent, bool)> = vec![
        (
            ServerEvent::SettingsSnapshot {
                raw_toml: SecretText::from("[appearance]\ntheme_mode = \"dark\"\n"),
                sha256: "cd".repeat(32),
                provider_keys: vec![
                    ProviderKeyStatus {
                        provider: LlmProviderKind::Anthropic,
                        source: ApiKeySource::Keychain,
                    },
                    ProviderKeyStatus {
                        provider: LlmProviderKind::OpenAi,
                        source: ApiKeySource::Environment,
                    },
                    ProviderKeyStatus {
                        provider: LlmProviderKind::Gemini,
                        source: ApiKeySource::None,
                    },
                ],
                available_backends: Vec::new(),
                restart_required: vec!["ipc_endpoint".to_string()],
                problem: None,
                sandbox_support: None,
                setup_status: None,
                has_prior_sessions: false,
                provider_health: Vec::new(),
            },
            true,
        ),
        (
            ServerEvent::SettingsReloaded {
                raw_toml: SecretText::from("[appearance]\ntheme_mode = \"light\"\n"),
                sha256: "ef".repeat(32),
                provider_keys: vec![ProviderKeyStatus {
                    provider: LlmProviderKind::Anthropic,
                    source: ApiKeySource::Keychain,
                }],
                available_backends: Vec::new(),
                restart_required: vec![],
                problem: Some("line 3: invalid type".to_string()),
                sandbox_support: None,
                setup_status: None,
                has_prior_sessions: false,
                provider_health: Vec::new(),
            },
            true,
        ),
        (
            ServerEvent::ProfileStatsReport {
                stats: profile_stats,
            },
            false,
        ),
        (
            ServerEvent::SkillSaved {
                name: "code-review".to_string(),
                path: "C:\\cfg\\skills\\code-review\\SKILL.md".to_string(),
                sha256: "ab".repeat(32),
            },
            false,
        ),
        (
            ServerEvent::SkillContent {
                name: "code-review".to_string(),
                scope: ExtensionScope::Global,
                path: "C:\\cfg\\skills\\code-review\\SKILL.md".to_string(),
                sha256: "ab".repeat(32),
                content: SecretText::from("---\nname: code-review\n---\nBody\n"),
            },
            false,
        ),
        (
            ServerEvent::AuditLogReport {
                entries: vec![AuditLogEntry {
                    id: "aud-1".to_string(),
                    session_id: "sess-1".to_string(),
                    backend: "claude".to_string(),
                    tool_name: "Bash".to_string(),
                    args_json: "{\"command\":\"cargo test\"}".to_string(),
                    decision: PermissionDecision::AllowOnce,
                    rule_matched: "user_approved".to_string(),
                    decided_by: "user".to_string(),
                    created_at: 1_766_600_000,
                }],
            },
            true,
        ),
        (
            ServerEvent::DiskUsageReportEvent {
                report: DiskUsageReport {
                    db_bytes: 1_048_576,
                    shadow_bytes: 2_097_152,
                    worktree_count: 2,
                },
            },
            false,
        ),
        (
            ServerEvent::OrphanWorktreesCleaned {
                removed: 1,
                kept: vec![KeptWorktree {
                    worktree_id: "wt-dirty".to_string(),
                    path: "C:\\repo\\.zeal\\worktrees\\wt-dirty".to_string(),
                    reason: "uncommitted changes".to_string(),
                }],
            },
            false,
        ),
        (
            ServerEvent::TerminalStarted {
                session_id: "sess-4c".to_string(),
                terminal_id: 7,
                output_seq: 3,
                tail: "recent output".to_string(),
            },
            true,
        ),
    ];

    for (idx, (event, expected_privileged)) in events.into_iter().enumerate() {
        assert_eq!(
            event.is_privileged(),
            expected_privileged,
            "unexpected event privilege for {event:?}"
        );
        let env = EventEnvelope {
            session_id: String::new(),
            seq: idx as u64 + 1,
            event,
        };
        write_frame(&mut server, &env).await.unwrap();
        let decoded: Option<EventEnvelope> = read_frame(&mut client).await.unwrap();
        assert_eq!(decoded, Some(env));
    }
}

#[test]
fn phase_4c_sensitive_fields_are_redacted_in_debug() {
    let api_secret = "sk-ant-api03-very-secret-key";
    let key_cmd = ClientCommand::SetProviderApiKey {
        provider: LlmProviderKind::Anthropic,
        api_key: SecretText::from(api_secret),
    };
    let key_dbg = format!("{key_cmd:?}");
    assert!(key_dbg.contains("<redacted>"), "key debug: {key_dbg}");
    assert!(!key_dbg.contains(api_secret), "key debug leaked secret");

    let toml_secret = "unique-settings-body-marker-42";
    let settings_cmd = ClientCommand::UpdateSettings {
        raw_toml: SecretText::from(toml_secret),
        expected_sha256: None,
    };
    let settings_dbg = format!("{settings_cmd:?}");
    assert!(
        settings_dbg.contains("<redacted>"),
        "settings debug: {settings_dbg}"
    );
    assert!(
        !settings_dbg.contains(toml_secret),
        "settings debug leaked raw_toml"
    );

    let skill_secret = "unique-skill-markdown-body-99";
    let skill_cmd = ClientCommand::SaveSkill {
        name: "my-skill".to_string(),
        content: SecretText::from(skill_secret),
        expected_sha256: None,
    };
    let skill_dbg = format!("{skill_cmd:?}");
    assert!(skill_dbg.contains("<redacted>"), "skill debug: {skill_dbg}");
    assert!(
        !skill_dbg.contains(skill_secret),
        "skill debug leaked content"
    );
}

#[tokio::test]
async fn roundtrip_reasoning_effort_and_backend_availability() {
    let (mut client, mut server) = tokio::io::duplex(8192);

    let avail = vec![
        BackendAvailability {
            backend: BackendKind::Claude,
            acp_agent: None,
            available: true,
        },
        BackendAvailability {
            backend: BackendKind::Acp,
            acp_agent: Some("agy".to_string()),
            available: false,
        },
    ];

    let cmds = vec![
        ClientCommand::CreateSession {
            account: None,
            workspace_root: "/tmp/ws".to_string(),
            title: Some("t".to_string()),
            backend: Some(BackendKind::Native),
            model: Some("anthropic/claude-opus-4-6".to_string()),
            autonomy_mode: None,
            acp_agent: None,
            reasoning_effort: Some("high".to_string()),
        },
        ClientCommand::SetSessionBackend {
            session_id: "s1".to_string(),
            backend: BackendKind::Native,
            model: Some("gemini/gemini-2.5-pro".to_string()),
            acp_agent: None,
            reasoning_effort: Some("xhigh".to_string()),
        },
        ClientCommand::SwitchBackend {
            target_account: None,
            session_id: "s1".to_string(),
            target_backend: BackendKind::Codex,
            target_model: Some("gpt-5.4".to_string()),
            target_acp_agent: None,
            target_reasoning_effort: Some("medium".to_string()),
            reason: None,
        },
    ];
    for cmd in cmds {
        write_frame(&mut client, &cmd).await.unwrap();
        let decoded: Option<ClientCommand> = read_frame(&mut server).await.unwrap();
        assert_eq!(decoded, Some(cmd));
    }

    let evs = vec![
        ServerEvent::SessionUpdated {
            account: None,
            session_id: "s1".to_string(),
            autonomy_mode: AutonomyMode::Supervised,
            active_backend: BackendKind::Native,
            model: Some("gemini/gemini-2.5-pro".to_string()),
            acp_agent: None,
            reasoning_effort: Some("xhigh".to_string()),
        },
        ServerEvent::SettingsSnapshot {
            raw_toml: SecretText::from(""),
            sha256: "abc".to_string(),
            provider_keys: Vec::new(),
            available_backends: avail.clone(),
            restart_required: Vec::new(),
            problem: None,
            sandbox_support: None,
            setup_status: None,
            has_prior_sessions: false,
            provider_health: Vec::new(),
        },
        ServerEvent::SettingsReloaded {
            raw_toml: SecretText::from(""),
            sha256: "abc".to_string(),
            provider_keys: Vec::new(),
            available_backends: avail,
            restart_required: Vec::new(),
            problem: None,
            sandbox_support: None,
            setup_status: None,
            has_prior_sessions: false,
            provider_health: Vec::new(),
        },
    ];
    for (idx, event) in evs.into_iter().enumerate() {
        let env = EventEnvelope {
            session_id: "s1".to_string(),
            seq: idx as u64 + 1,
            event,
        };
        write_frame(&mut server, &env).await.unwrap();
        let decoded: Option<EventEnvelope> = read_frame(&mut client).await.unwrap();
        assert_eq!(decoded, Some(env));
    }

    // Legacy JSON without new fields must still deserialize cleanly.
    let legacy_cmd: ClientCommand = serde_json::from_str(
        r#"{"type":"set_session_backend","session_id":"s1","backend":"claude","model":null}"#,
    )
    .expect("legacy SetSessionBackend");
    assert!(matches!(
        legacy_cmd,
        ClientCommand::SetSessionBackend {
            reasoning_effort: None,
            ..
        }
    ));
}

#[test]
fn protocol_version_is_43() {
    assert_eq!(PROTOCOL_VERSION, 45);
}

#[tokio::test]
async fn phase_5_commands_and_events_round_trip() {
    use zeal_protocol::{
        BrowserInput, BrowserKey, BrowserLogEntry, BrowserLogKind, BrowserMouseKind, BrowserPhase,
        DetectedBrowser,
    };

    let (mut client, mut server) = tokio::io::duplex(32 * 1024);

    let commands = [
        ClientCommand::BrowserNavigate {
            session_id: "sess-5".to_string(),
            url: SecretText::from("https://example.com/?token=secret"),
        },
        ClientCommand::OpenBrowserTab {
            session_id: "sess-5".to_string(),
        },
        ClientCommand::SearchBrowser {
            session_id: "sess-5".to_string(),
            query: SecretText::from("rust lifetimes"),
        },
        ClientCommand::BrowserUserInput {
            session_id: "sess-5".to_string(),
            input: BrowserInput::Mouse {
                kind: BrowserMouseKind::Down,
                x: 120,
                y: 240,
                click_count: 1,
                page: (1280, 800),
            },
        },
        ClientCommand::BrowserUserInput {
            session_id: "sess-5".to_string(),
            input: BrowserInput::Wheel {
                x: 100,
                y: 200,
                dy: -120,
                page: (1280, 800),
            },
        },
        ClientCommand::BrowserUserInput {
            session_id: "sess-5".to_string(),
            input: BrowserInput::Text {
                text: SecretText::from("hello"),
            },
        },
        ClientCommand::BrowserUserInput {
            session_id: "sess-5".to_string(),
            input: BrowserInput::Key {
                key: BrowserKey::SelectAll,
                shift: true,
            },
        },
        ClientCommand::BrowserUserInput {
            session_id: "sess-5".to_string(),
            input: BrowserInput::Back,
        },
        ClientCommand::BrowserUserInput {
            session_id: "sess-5".to_string(),
            input: BrowserInput::Forward,
        },
        ClientCommand::BrowserUserInput {
            session_id: "sess-5".to_string(),
            input: BrowserInput::Reload,
        },
        ClientCommand::BrowserTakeover {
            session_id: "sess-5".to_string(),
            take: true,
        },
        ClientCommand::WatchBrowser {
            session_id: "sess-5".to_string(),
            watch: true,
        },
        ClientCommand::ResizeBrowser {
            session_id: "sess-5".to_string(),
            width: 800,
            height: 600,
            scale_percent: 150,
        },
        ClientCommand::CloseBrowser {
            session_id: "sess-5".to_string(),
        },
        ClientCommand::ClearBrowserProfile {
            workspace_root: "C:\\repo".to_string(),
        },
        ClientCommand::GetBrowserInfo {
            workspace_root: Some("C:\\repo".to_string()),
        },
        ClientCommand::GetBrowserHistory {
            workspace_root: "C:\\repo".to_string(),
            query: SecretText::from("docs"),
        },
        ClientCommand::DeleteBrowserHistoryEntry {
            workspace_root: "C:\\repo".to_string(),
            entry_id: 7,
        },
        ClientCommand::ClearBrowserHistory {
            workspace_root: "C:\\repo".to_string(),
        },
        ClientCommand::CheckForUpdate,
        ClientCommand::ShutdownDaemon { force: true },
    ];

    for cmd in commands {
        write_frame(&mut client, &cmd).await.unwrap();
        let decoded: Option<ClientCommand> = read_frame(&mut server).await.unwrap();
        assert_eq!(decoded, Some(cmd));
    }

    for mouse_kind in [
        BrowserMouseKind::Move,
        BrowserMouseKind::Down,
        BrowserMouseKind::Up,
    ] {
        write_frame(&mut client, &mouse_kind).await.unwrap();
        let decoded: Option<BrowserMouseKind> = read_frame(&mut server).await.unwrap();
        assert_eq!(decoded, Some(mouse_kind));
    }

    for key in [
        BrowserKey::Enter,
        BrowserKey::Tab,
        BrowserKey::Escape,
        BrowserKey::Backspace,
        BrowserKey::Delete,
        BrowserKey::Left,
        BrowserKey::Right,
        BrowserKey::Up,
        BrowserKey::Down,
        BrowserKey::Home,
        BrowserKey::End,
        BrowserKey::PageUp,
        BrowserKey::PageDown,
        BrowserKey::SelectAll,
    ] {
        write_frame(&mut client, &key).await.unwrap();
        let decoded: Option<BrowserKey> = read_frame(&mut server).await.unwrap();
        assert_eq!(decoded, Some(key));
    }

    for log_kind in [
        BrowserLogKind::Console,
        BrowserLogKind::Exception,
        BrowserLogKind::Request,
    ] {
        write_frame(&mut client, &log_kind).await.unwrap();
        let decoded: Option<BrowserLogKind> = read_frame(&mut server).await.unwrap();
        assert_eq!(decoded, Some(log_kind));
    }

    for phase in [
        BrowserPhase::Starting,
        BrowserPhase::Ready,
        BrowserPhase::Loading,
        BrowserPhase::Closed,
        BrowserPhase::Failed,
    ] {
        write_frame(&mut client, &phase).await.unwrap();
        let decoded: Option<BrowserPhase> = read_frame(&mut server).await.unwrap();
        assert_eq!(decoded, Some(phase));
    }

    let events = [
        ServerEvent::BrowserStatus {
            session_id: "sess-5".to_string(),
            phase: BrowserPhase::Ready,
            url: SecretText::from("https://example.com/"),
            title: SecretText::from("Example Domain"),
            taken_over: false,
            message: Some("loaded".to_string()),
            click: Some((640, 12)),
        },
        ServerEvent::BrowserFrame {
            session_id: "sess-5".to_string(),
            frame_seq: 42,
            width: 1280,
            height: 800,
            data: SecretText::from("/9j/4AAQSkZJRg=="),
        },
        ServerEvent::BrowserConsoleEvent {
            session_id: "sess-5".to_string(),
            entry: BrowserLogEntry {
                seq: 1,
                kind: BrowserLogKind::Console,
                level: "error".to_string(),
                text: "boom".to_string(),
                url: "https://example.com/app.js".to_string(),
                status: Some(500),
            },
        },
        ServerEvent::BrowserInfo {
            detected: vec![DetectedBrowser {
                name: "Chrome".to_string(),
                path: "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe".to_string(),
            }],
            profile_bytes: Some(1_048_576),
        },
        ServerEvent::BrowserHistory {
            workspace_root: "C:\\repo".to_string(),
            entries: vec![zeal_protocol::BrowserHistoryEntry {
                id: 1,
                origin: SecretText::from("https://example.com"),
                title: SecretText::from("Example"),
                visited_at: 1,
            }],
        },
        ServerEvent::UpdateStatus {
            current_version: "0.1.0".to_string(),
            latest_version: Some("0.2.0".to_string()),
            message: "Zeal 0.2.0 is available.".to_string(),
            state: zeal_protocol::UpdateState::Current,
        },
        ServerEvent::DaemonStopping {
            reason: "shutdown requested".to_string(),
        },
    ];

    for (idx, event) in events.into_iter().enumerate() {
        let env = EventEnvelope {
            session_id: String::new(),
            seq: idx as u64 + 1,
            event,
        };
        write_frame(&mut server, &env).await.unwrap();
        let decoded: Option<EventEnvelope> = read_frame(&mut client).await.unwrap();
        assert_eq!(decoded, Some(env));
    }
}

#[test]
fn every_phase_5_command_and_event_is_privileged() {
    use zeal_protocol::{
        BrowserInput, BrowserLogEntry, BrowserLogKind, BrowserPhase, DetectedBrowser,
    };

    let commands = [
        ClientCommand::BrowserNavigate {
            session_id: "s1".to_string(),
            url: SecretText::from("https://example.com"),
        },
        ClientCommand::OpenBrowserTab {
            session_id: "s1".to_string(),
        },
        ClientCommand::SearchBrowser {
            session_id: "s1".to_string(),
            query: SecretText::from("words"),
        },
        ClientCommand::BrowserUserInput {
            session_id: "s1".to_string(),
            input: BrowserInput::Reload,
        },
        ClientCommand::BrowserTakeover {
            session_id: "s1".to_string(),
            take: true,
        },
        ClientCommand::WatchBrowser {
            session_id: "s1".to_string(),
            watch: true,
        },
        ClientCommand::ResizeBrowser {
            session_id: "s1".to_string(),
            width: 800,
            height: 600,
            scale_percent: 150,
        },
        ClientCommand::CloseBrowser {
            session_id: "s1".to_string(),
        },
        ClientCommand::ClearBrowserProfile {
            workspace_root: "C:\\repo".to_string(),
        },
        ClientCommand::GetBrowserInfo {
            workspace_root: None,
        },
        ClientCommand::GetBrowserHistory {
            workspace_root: "C:\\repo".to_string(),
            query: SecretText::from(""),
        },
        ClientCommand::DeleteBrowserHistoryEntry {
            workspace_root: "C:\\repo".to_string(),
            entry_id: 7,
        },
        ClientCommand::ClearBrowserHistory {
            workspace_root: "C:\\repo".to_string(),
        },
        ClientCommand::CheckForUpdate,
        ClientCommand::ShutdownDaemon { force: false },
    ];
    for cmd in commands {
        assert!(cmd.is_privileged(), "expected privileged command: {cmd:?}");
    }

    let events = [
        (
            ServerEvent::BrowserStatus {
                session_id: "s1".to_string(),
                phase: BrowserPhase::Ready,
                url: SecretText::from("https://example.com"),
                title: SecretText::from("Example"),
                taken_over: false,
                message: None,
                click: None,
            },
            true,
        ),
        (
            ServerEvent::BrowserFrame {
                session_id: "s1".to_string(),
                frame_seq: 1,
                width: 1280,
                height: 800,
                data: SecretText::from("jpeg"),
            },
            true,
        ),
        (
            ServerEvent::BrowserConsoleEvent {
                session_id: "s1".to_string(),
                entry: BrowserLogEntry {
                    seq: 1,
                    kind: BrowserLogKind::Request,
                    level: "error".to_string(),
                    text: "failed".to_string(),
                    url: "https://example.com".to_string(),
                    status: Some(404),
                },
            },
            true,
        ),
        (
            ServerEvent::BrowserInfo {
                detected: vec![DetectedBrowser {
                    name: "Edge".to_string(),
                    path: "msedge.exe".to_string(),
                }],
                profile_bytes: None,
            },
            true,
        ),
        (
            ServerEvent::BrowserHistory {
                workspace_root: "C:\\repo".to_string(),
                entries: vec![zeal_protocol::BrowserHistoryEntry {
                    id: 1,
                    origin: SecretText::from("https://example.com"),
                    title: SecretText::from("Example"),
                    visited_at: 1,
                }],
            },
            true,
        ),
        (
            ServerEvent::UpdateStatus {
                current_version: "0.1.0".to_string(),
                latest_version: None,
                message: "up to date".to_string(),
                state: zeal_protocol::UpdateState::Current,
            },
            true,
        ),
        (
            ServerEvent::DaemonStopping {
                reason: "update".to_string(),
            },
            false,
        ),
    ];
    for (event, expected_privileged) in events {
        assert_eq!(
            event.is_privileged(),
            expected_privileged,
            "unexpected privilege for {event:?}"
        );
    }
}

#[test]
fn browser_text_and_frames_are_not_in_debug_output() {
    use zeal_protocol::{BrowserInput, BrowserPhase};

    let secret = "hunter2";
    let input = BrowserInput::Text {
        text: SecretText::from(secret),
    };
    let frame = ServerEvent::BrowserFrame {
        session_id: "s1".to_string(),
        frame_seq: 1,
        width: 100,
        height: 100,
        data: SecretText::from(secret),
    };
    let status = ServerEvent::BrowserStatus {
        session_id: "s1".to_string(),
        phase: BrowserPhase::Ready,
        url: SecretText::from(format!("https://example.com/?pw={secret}")),
        title: SecretText::from(format!("Title {secret}")),
        taken_over: false,
        message: None,
        click: None,
    };
    let nav = ClientCommand::BrowserNavigate {
        session_id: "s1".to_string(),
        url: SecretText::from(format!("https://example.com/?pw={secret}")),
    };

    let search = ClientCommand::SearchBrowser {
        session_id: "s1".to_string(),
        query: SecretText::from(secret),
    };

    for dbg in [
        format!("{search:?}"),
        format!("{input:?}"),
        format!("{frame:?}"),
        format!("{status:?}"),
        format!("{nav:?}"),
    ] {
        assert!(dbg.contains("<redacted>"), "missing redaction in: {dbg}");
        assert!(!dbg.contains(secret), "debug output leaked secret: {dbg}");
    }
}

#[test]
fn settings_events_without_sandbox_support_still_parse() {
    let json = r#"{"type":"settings_snapshot","raw_toml":"","sha256":"h"}"#;
    let event: ServerEvent = serde_json::from_str(json).expect("event");
    assert!(matches!(
        event,
        ServerEvent::SettingsSnapshot {
            sandbox_support: None,
            setup_status: None,
            has_prior_sessions: false,
            provider_health,
            ..
        } if provider_health.is_empty()
    ));
}

#[tokio::test]
async fn roundtrip_session_changes_command_and_event() {
    use zeal_protocol::{
        ChangeAttribution, ChangeFileKind, ChangeUnavailableReason, SessionChangeEntry,
        SessionChangesStatus, SessionCheckoutIdentity,
    };

    assert_eq!(PROTOCOL_VERSION, 45);
    let (mut client, mut server) = tokio::io::duplex(16 * 1024);

    let cmd = ClientCommand::GetSessionChanges {
        session_id: "s1".to_string(),
        generation: 7,
        path: Some("src/lib.rs".to_string()),
    };
    assert!(cmd.is_privileged());
    write_frame(&mut client, &cmd).await.unwrap();
    let decoded_cmd: Option<ClientCommand> = read_frame(&mut server).await.unwrap();
    assert_eq!(decoded_cmd, Some(cmd));

    let checkout = SessionCheckoutIdentity {
        mode: CheckoutMode::Local,
        worktree_id: None,
        path: Some("C:\\repo".to_string()),
        branch: Some("main".to_string()),
        base_oid: Some("abc123".to_string()),
        unborn: false,
        baseline_known: true,
    };
    let events = [
        ServerEvent::SessionChanges {
            session_id: "s1".to_string(),
            generation: 7,
            checkout: checkout.clone(),
            status: SessionChangesStatus::Pending {
                message: Some("Creating".to_string()),
            },
        },
        ServerEvent::SessionChanges {
            session_id: "s1".to_string(),
            generation: 8,
            checkout: checkout.clone(),
            status: SessionChangesStatus::Summary {
                files: vec![
                    SessionChangeEntry {
                        path: "moved.rs".to_string(),
                        old_path: Some("old.rs".to_string()),
                        kind: ChangeFileKind::Renamed,
                        untracked: false,
                        index_only: false,
                        added_lines: Some(2),
                        removed_lines: Some(1),
                        unavailable: None,
                        attribution: ChangeAttribution::ChangedDuringSession,
                    },
                    SessionChangeEntry {
                        path: "bin.dat".to_string(),
                        old_path: None,
                        kind: ChangeFileKind::Modified,
                        untracked: false,
                        index_only: false,
                        added_lines: None,
                        removed_lines: None,
                        unavailable: Some(ChangeUnavailableReason::Binary),
                        attribution: ChangeAttribution::AlreadyChanged,
                    },
                ],
                partial: true,
            },
        },
        ServerEvent::SessionChanges {
            session_id: "s1".to_string(),
            generation: 9,
            checkout,
            status: SessionChangesStatus::Unavailable {
                reason: "not a repo".to_string(),
            },
        },
    ];
    for event in events {
        assert!(event.is_privileged());
        write_frame(&mut server, &event).await.unwrap();
        let decoded: Option<ServerEvent> = read_frame(&mut client).await.unwrap();
        assert_eq!(decoded, Some(event));
    }

    use zeal_protocol::{BranchComparison, BranchFileRequest, RevisionPair};
    let revs = RevisionPair {
        merge_base_oid: "1111111111111111111111111111111111111111".to_string(),
        tip_oid: "2222222222222222222222222222222222222222".to_string(),
    };
    let branch_cmds = [
        ClientCommand::GetBranchChanges {
            session_id: "s1".to_string(),
            generation: 10,
            branch: Some("refs/heads/feature".to_string()),
            base: Some("refs/remotes/origin/main".to_string()),
            file: None,
        },
        ClientCommand::GetBranchChanges {
            session_id: "s1".to_string(),
            generation: 11,
            branch: None,
            base: None,
            file: Some(BranchFileRequest {
                path: "src/lib.rs".to_string(),
                revisions: revs.clone(),
            }),
        },
    ];
    for cmd in branch_cmds {
        assert!(cmd.is_privileged());
        write_frame(&mut client, &cmd).await.unwrap();
        let decoded: Option<ClientCommand> = read_frame(&mut server).await.unwrap();
        assert_eq!(decoded, Some(cmd));
    }

    let branch_event = ServerEvent::BranchChanges {
        session_id: "s1".to_string(),
        generation: 10,
        comparison: BranchComparison {
            branch: Some("refs/heads/feature".to_string()),
            base: Some("refs/remotes/origin/main".to_string()),
            revisions: Some(revs),
            default_base: Some("refs/remotes/origin/main".to_string()),
            branches: vec![
                "refs/heads/main".to_string(),
                "refs/heads/feature".to_string(),
            ],
            branches_partial: false,
        },
        status: SessionChangesStatus::Summary {
            files: vec![SessionChangeEntry {
                path: "src/lib.rs".to_string(),
                old_path: None,
                kind: ChangeFileKind::Modified,
                untracked: false,
                index_only: false,
                added_lines: Some(4),
                removed_lines: Some(1),
                unavailable: None,
                attribution: ChangeAttribution::OriginUnknown,
            }],
            partial: false,
        },
    };
    assert!(branch_event.is_privileged());
    write_frame(&mut server, &branch_event).await.unwrap();
    let decoded: Option<ServerEvent> = read_frame(&mut client).await.unwrap();
    assert_eq!(decoded, Some(branch_event));
}

#[tokio::test]
async fn roundtrip_session_pulls_and_validation() {
    use zeal_protocol::{
        PullChecksState, PullKey, PullLink, PullLookupOutcome, PullMetadata, PullRecord,
        PullSource, PullState, PullSuggestion, parse_pull_reference,
    };

    assert_eq!(PROTOCOL_VERSION, 45);

    // Canonical URL parsing and rejections.
    assert_eq!(
        parse_pull_reference("https://github.com/Acme/Zeal/pull/42", None),
        Ok(PullKey {
            owner: "Acme".to_string(),
            repo: "Zeal".to_string(),
            number: 42,
        })
    );
    assert_eq!(
        parse_pull_reference("#7", Some(("Acme", "Zeal"))),
        Ok(PullKey {
            owner: "Acme".to_string(),
            repo: "Zeal".to_string(),
            number: 7,
        })
    );
    assert_eq!(
        parse_pull_reference("12", Some(("Acme", "Zeal"))),
        Ok(PullKey {
            owner: "Acme".to_string(),
            repo: "Zeal".to_string(),
            number: 12,
        })
    );
    assert!(parse_pull_reference("#7", None).is_err());
    for bad in [
        "",
        "0",
        "#0",
        "http://github.com/a/b/pull/1",
        "https://user@github.com/a/b/pull/1",
        "https://evil.example/a/b/pull/1",
        "https://github.com/a/b/pull/1?tab=files",
        "https://github.com/a/b/pull/1#discussion",
        "https://github.com/a/b/pull/1/files",
        "https://github.com/a/b/issues/1",
        "https://github.com/../b/pull/1",
        "https://github.com/a/./pull/1",
        "https://github.com/a/b/pull/0",
        "https://github.com/a/b/pull/notanumber",
    ] {
        assert!(
            parse_pull_reference(bad, Some(("Acme", "Zeal"))).is_err(),
            "should reject {bad:?}"
        );
    }

    let (mut client, mut server) = tokio::io::duplex(16 * 1024);
    let key = PullKey {
        owner: "Acme".to_string(),
        repo: "Zeal".to_string(),
        number: 42,
    };
    let cmds = [
        ClientCommand::SetSessionPull {
            session_id: "s1".to_string(),
            key: key.clone(),
            linked: true,
            source: Some(PullSource::Manual),
        },
        ClientCommand::GetSessionPulls {
            session_id: "s1".to_string(),
            generation: 3,
            refresh: true,
        },
        ClientCommand::SetPullDiscovery {
            session_id: "s1".to_string(),
            enabled: true,
        },
        ClientCommand::GetGitPreferences {
            workspace_root: "D:\\repo".to_string(),
        },
        ClientCommand::SetRepoPullDiscovery {
            owner: "Acme".to_string(),
            repo: "Zeal".to_string(),
            policy: PullDiscoveryPolicy::On,
        },
    ];
    for cmd in cmds {
        assert!(cmd.is_privileged());
        write_frame(&mut client, &cmd).await.unwrap();
        let decoded: Option<ClientCommand> = read_frame(&mut server).await.unwrap();
        assert_eq!(decoded, Some(cmd));
    }

    let link = PullLink {
        key: key.clone(),
        first_seq: 5,
        source: PullSource::BranchConfirmed,
    };
    let events = [
        ServerEvent::SessionPulls {
            session_id: "s1".to_string(),
            generation: 3,
            discovery_enabled: true,
            origin: Some(("Acme".to_string(), "Zeal".to_string())),
            branch: Some("feat/prs".to_string()),
            pulls: vec![PullRecord {
                link: link.clone(),
                metadata: Some(PullMetadata {
                    title: "Track pull requests".to_string(),
                    head_branch: "feat/prs".to_string(),
                    base_branch: "main".to_string(),
                    state: PullState::Draft,
                    checks: PullChecksState::Unavailable,
                    checked_at_unix: 1_700_000_000,
                    stale: true,
                }),
                outcome: Some(PullLookupOutcome::RateLimited {
                    retry_after_secs: Some(30),
                }),
                url: key.canonical_url(),
            }],
            suggestions: vec![PullSuggestion {
                key,
                title: "Candidate".to_string(),
                head_branch: "feat/prs".to_string(),
                base_branch: "main".to_string(),
                state: PullState::Open,
            }],
            discovery_outcome: Some(PullLookupOutcome::Ok),
        },
        ServerEvent::SessionPullsUpdated {
            session_id: "s1".to_string(),
            links: vec![link],
            discovery_enabled: true,
        },
        ServerEvent::GitPreferences {
            workspace_root: "D:\\repo".to_string(),
            worktrees: WorktreeLocation {
                effective_dir: Some("D:\\repo\\.zeal\\worktrees".to_string()),
                ..WorktreeLocation::default()
            },
            origin: Some(("Acme".to_string(), "Zeal".to_string())),
            repos: Vec::new(),
        },
        ServerEvent::RepoPullDiscoveryUpdated {
            repos: vec![RepoPullDiscovery {
                owner: "Acme".to_string(),
                repo: "Zeal".to_string(),
                policy: PullDiscoveryPolicy::Off,
            }],
        },
    ];
    for event in events {
        assert!(event.is_privileged());
        write_frame(&mut server, &event).await.unwrap();
        let decoded: Option<ServerEvent> = read_frame(&mut client).await.unwrap();
        assert_eq!(decoded, Some(event));
    }
}

#[tokio::test]
async fn review_commands() {
    use zeal_protocol::{
        CheckAnnotation, CheckRunDetail, ChecksPage, DiscussionPage, FeedbackPreview,
        FeedbackSourceId, GitHubAccountSummary, GitHubCredentialRole, GitHubTokenInput,
        IssueComment, JobLogExcerpt, LegacyStatusDetail, MAX_REVIEW_PAGE_SIZE, PendingPullPreview,
        PullDraftEvidence, PullIntent, PullKey, PullMergeMethod, PullMutationOutcome,
        PullRemoteOption, RequestedReviewer, ReviewComment, ReviewFailureKind, ReviewSection,
        ReviewTarget, ReviewThread, SubmittedReview, WorkflowJobDetail,
    };

    assert_eq!(PROTOCOL_VERSION, 45);
    assert_eq!(MAX_REVIEW_PAGE_SIZE, 50);

    let key = PullKey {
        owner: "Acme".to_string(),
        repo: "Zeal".to_string(),
        number: 7,
    };
    let target = ReviewTarget {
        session_id: "sess-1".to_string(),
        account_id: "acct-1".to_string(),
        pull: key.clone(),
    };
    assert_eq!(target.validated(), Some(target.clone()));

    for bad_target in [
        ReviewTarget {
            session_id: "".to_string(),
            ..target.clone()
        },
        ReviewTarget {
            session_id: "   ".to_string(),
            ..target.clone()
        },
        ReviewTarget {
            account_id: "".to_string(),
            ..target.clone()
        },
        ReviewTarget {
            account_id: "bad/id".to_string(),
            ..target.clone()
        },
        ReviewTarget {
            pull: PullKey {
                owner: "..".to_string(),
                repo: "Zeal".to_string(),
                number: 7,
            },
            ..target.clone()
        },
        ReviewTarget {
            pull: PullKey {
                owner: "Acme".to_string(),
                repo: "bad repo".to_string(),
                number: 7,
            },
            ..target.clone()
        },
        ReviewTarget {
            pull: PullKey {
                owner: "Acme".to_string(),
                repo: "Zeal".to_string(),
                number: 0,
            },
            ..target.clone()
        },
    ] {
        assert_eq!(bad_target.validated(), None, "should reject {bad_target:?}");
    }

    let raw_secret = "ghp_super_secret_review_token_123456";
    let token = GitHubTokenInput::new(raw_secret);
    assert_eq!(token.expose_secret(), raw_secret);
    let token_dbg = format!("{token:?}");
    assert!(token_dbg.contains("<redacted>"));
    assert!(!token_dbg.contains(raw_secret));

    let configure_cmd = ClientCommand::ConfigureGitHubAccount {
        account_id: "acct-1".to_string(),
        label: Some("Work".to_string()),
        role: GitHubCredentialRole::Read,
        token,
    };
    let cmd_dbg = format!("{configure_cmd:?}");
    assert!(cmd_dbg.contains("<redacted>"));
    assert!(!cmd_dbg.contains(raw_secret));

    let (mut client, mut server) = tokio::io::duplex(64 * 1024);

    let cmds = [
        ClientCommand::GetGitHubAccounts,
        configure_cmd,
        ClientCommand::SetGitHubWriteRepos {
            account_id: "acct-1".to_string(),
            repos: vec!["Acme/Zeal".to_string()],
        },
        ClientCommand::ForgetGitHubAccount {
            account_id: "acct-1".to_string(),
            role: Some(GitHubCredentialRole::Write),
        },
        ClientCommand::GetPullReviewDetails {
            request_id: 1,
            generation: 2,
            target: target.clone(),
            section: ReviewSection::Checks,
            page: 1,
            per_page: MAX_REVIEW_PAGE_SIZE,
        },
        ClientCommand::GetPullJobLogExcerpt {
            request_id: 2,
            generation: 2,
            target: target.clone(),
            head_sha: "abc123def".to_string(),
            run_id: 101,
            run_attempt: 2,
            job_id: 202,
        },
        ClientCommand::PreviewReviewFeedback {
            request_id: 3,
            target: target.clone(),
            head_sha: "abc123def".to_string(),
            sources: vec![
                FeedbackSourceId::CheckAnnotation {
                    check_run_id: 11,
                    annotation_index: 0,
                },
                FeedbackSourceId::JobLogSlice {
                    run_id: 101,
                    run_attempt: 2,
                    job_id: 202,
                    start_line: 10,
                    end_line: 25,
                },
                FeedbackSourceId::InlineComment { comment_id: 33 },
                FeedbackSourceId::IssueComment { comment_id: 44 },
                FeedbackSourceId::ReviewSummary { review_id: 55 },
            ],
        },
        ClientCommand::SendReviewFeedback {
            preview_id: "fb-1".to_string(),
        },
        ClientCommand::BuildPullDraft {
            request_id: 4,
            session_id: "sess-1".to_string(),
            target_repo: Some(Box::new(("Acme".to_string(), "Zeal".to_string()))),
            base_branch: Some("main".to_string()),
            head_owner: Some("fork-user".to_string()),
            head_repo: Some("Zeal".to_string()),
            head_branch: Some("feat/review".to_string()),
            existing_pull: Some(Box::new(key.clone())),
        },
        ClientCommand::PreparePullMutation {
            request_id: 5,
            session_id: "sess-1".to_string(),
            account_id: "acct-1".to_string(),
            intent: Box::new(PullIntent::Create {
                repo_owner: "Acme".to_string(),
                repo_name: "Zeal".to_string(),
                base_branch: "main".to_string(),
                head_owner: "Acme".to_string(),
                head_repo: "Zeal".to_string(),
                head_branch: "feat/review".to_string(),
                head_sha: "abc123def".to_string(),
                title: "Add review view".to_string(),
                body: "Details".to_string(),
            }),
        },
        ClientCommand::PreparePullMutation {
            request_id: 6,
            session_id: "sess-1".to_string(),
            account_id: "acct-1".to_string(),
            intent: Box::new(PullIntent::Update {
                pull: key.clone(),
                expected_head_sha: "abc123def".to_string(),
                original_title: "Old".to_string(),
                original_body: "Old body".to_string(),
                new_title: "New".to_string(),
                new_body: "New body".to_string(),
            }),
        },
        ClientCommand::PreparePullMutation {
            request_id: 7,
            session_id: "sess-1".to_string(),
            account_id: "acct-1".to_string(),
            intent: Box::new(PullIntent::Merge {
                pull: key.clone(),
                base_branch: "main".to_string(),
                expected_head_sha: "abc123def".to_string(),
                method: PullMergeMethod::Squash,
            }),
        },
        ClientCommand::CancelPullMutation {
            preview_id: "mut-1".to_string(),
        },
        ClientCommand::ConfirmPullMutation {
            preview_id: "mut-1".to_string(),
        },
        ClientCommand::ReconcilePullMutation {
            request_id: 8,
            session_id: "sess-1".to_string(),
            account_id: "acct-1".to_string(),
            target_repo: Box::new(("Acme".to_string(), "Zeal".to_string())),
            pull: Some(Box::new(key.clone())),
            base_branch: Some("main".to_string()),
            head_owner: Some("Acme".to_string()),
            head_repo: Some("Zeal".to_string()),
            head_branch: Some("feat/review".to_string()),
        },
    ];

    for cmd in cmds {
        assert!(cmd.is_privileged(), "command must be privileged: {cmd:?}");
        write_frame(&mut client, &cmd).await.unwrap();
        let decoded: Option<ClientCommand> = read_frame(&mut server).await.unwrap();
        assert_eq!(decoded, Some(cmd));
    }

    let events = [
        ServerEvent::GitHubAccounts {
            accounts: vec![GitHubAccountSummary {
                account_id: "acct-1".to_string(),
                label: "Work".to_string(),
                read_configured: true,
                read_login: Some("octocat".to_string()),
                read_verified_at_unix: Some(1_700_000_000),
                write_configured: false,
                write_login: None,
                write_verified_at_unix: None,
                write_repos: vec!["Acme/Zeal".to_string()],
                identity_matched: false,
                disconnected: false,
                last_error: None,
            }],
            error: None,
        },
        ServerEvent::PullReviewDetails {
            request_id: 1,
            generation: 2,
            target: target.clone(),
            resolved_head_sha: Some("abc123def".to_string()),
            section: ReviewSection::Checks,
            checks: Some(Box::new(ChecksPage {
                page: 1,
                per_page: 50,
                has_more: true,
                truncated: false,
                check_runs: vec![CheckRunDetail {
                    id: 11,
                    name: "test".to_string(),
                    provider: Some("GitHub Actions".to_string()),
                    status: "completed".to_string(),
                    conclusion: Some("failure".to_string()),
                    summary: Some("1 test failed".to_string()),
                    annotations: vec![CheckAnnotation {
                        path: Some("src/lib.rs".to_string()),
                        start_line: Some(10),
                        end_line: Some(12),
                        level: "failure".to_string(),
                        title: Some("assertion failed".to_string()),
                        message: "expected true".to_string(),
                    }],
                    workflow_name: Some("CI".to_string()),
                    run_id: Some(101),
                    run_attempt: Some(2),
                    job_id: Some(202),
                    failed_step: Some("cargo test".to_string()),
                    log_available: true,
                    safe_url: Some("https://github.com/Acme/Zeal/actions/runs/101".to_string()),
                }],
                legacy_statuses: vec![LegacyStatusDetail {
                    id: 12,
                    context: "ci/legacy".to_string(),
                    state: "failure".to_string(),
                    description: Some("broken".to_string()),
                    safe_url: None,
                    updated_at: Some("2026-12-29T00:00:00Z".to_string()),
                }],
                unmatched_jobs: vec![WorkflowJobDetail {
                    run_id: 101,
                    run_attempt: 1,
                    job_id: 201,
                    name: "lint".to_string(),
                    workflow_name: Some("CI".to_string()),
                    status: "completed".to_string(),
                    conclusion: Some("success".to_string()),
                    failed_step: None,
                    log_available: false,
                    safe_url: None,
                }],
            })),
            discussion: Some(Box::new(DiscussionPage {
                page: 1,
                per_page: 50,
                has_more: false,
                truncated: false,
                requested_reviewers: vec![
                    RequestedReviewer::User {
                        login: "alice".to_string(),
                        safe_url: None,
                    },
                    RequestedReviewer::Team {
                        name: "Platform".to_string(),
                        slug: "platform".to_string(),
                        safe_url: None,
                    },
                ],
                reviews: vec![SubmittedReview {
                    id: 55,
                    author: "bob".to_string(),
                    state: "DISMISSED".to_string(),
                    body: "Please adjust".to_string(),
                    submitted_at: Some("2026-12-29T01:00:00Z".to_string()),
                    dismissed: true,
                    safe_url: None,
                }],
                issue_comments: vec![IssueComment {
                    id: 44,
                    author: "carol".to_string(),
                    body: "Looks close".to_string(),
                    created_at: None,
                    updated_at: None,
                    safe_url: None,
                }],
                threads: vec![ReviewThread {
                    root: ReviewComment {
                        id: 33,
                        in_reply_to_id: None,
                        author: "alice".to_string(),
                        body: "Use checked_add".to_string(),
                        path: "src/lib.rs".to_string(),
                        line: None,
                        original_line: Some(42),
                        outdated: true,
                        created_at: None,
                        safe_url: None,
                    },
                    replies: vec![ReviewComment {
                        id: 34,
                        in_reply_to_id: Some(33),
                        author: "octocat".to_string(),
                        body: "Done".to_string(),
                        path: "src/lib.rs".to_string(),
                        line: None,
                        original_line: Some(42),
                        outdated: true,
                        created_at: None,
                        safe_url: None,
                    }],
                }],
            })),
            failure: Some(ReviewFailureKind::RateLimited {
                retry_after_unix: Some(1_700_000_060),
            }),
            message: Some("partial".to_string()),
            safe_url: Some(key.canonical_url()),
            fetched_at_unix: 1_700_000_000,
        },
        ServerEvent::PullJobLogExcerpt {
            request_id: 2,
            generation: 2,
            target: target.clone(),
            head_sha: "abc123def".to_string(),
            job_id: 202,
            excerpt: Some(Box::new(JobLogExcerpt {
                run_id: 101,
                run_attempt: 2,
                job_id: 202,
                text: "error[E0308]".to_string(),
                line_count: 1,
                truncated: true,
                redacted: true,
            })),
            failure: None,
            message: None,
            safe_url: None,
        },
        ServerEvent::ReviewFeedbackPreview {
            request_id: 3,
            preview: Some(Box::new(FeedbackPreview {
                preview_id: "fb-1".to_string(),
                target: target.clone(),
                head_sha: "abc123def".to_string(),
                destination_session_id: "sess-1".to_string(),
                destination_backend: BackendKind::Claude,
                destination_model: Some("sonnet".to_string()),
                quoted_text: "> comment".to_string(),
                source_labels: vec!["inline:33".to_string()],
                disclosure: "Sent to configured provider".to_string(),
                truncated: false,
                expires_at_unix: 1_700_000_060,
            })),
            error: None,
        },
        ServerEvent::ReviewFeedbackSent {
            preview_id: "fb-1".to_string(),
            sent: true,
            error: None,
        },
        ServerEvent::PullDraftBuilt {
            request_id: 4,
            session_id: "sess-1".to_string(),
            draft: Some(Box::new(PullDraftEvidence {
                session_id: "sess-1".to_string(),
                target_repo: Some(("Acme".to_string(), "Zeal".to_string())),
                available_remotes: vec![PullRemoteOption {
                    remote_name: "origin".to_string(),
                    owner: "Acme".to_string(),
                    repo: "Zeal".to_string(),
                }],
                base_branch: Some("main".to_string()),
                head_owner: Some("Acme".to_string()),
                head_repo: Some("Zeal".to_string()),
                head_branch: Some("feat/review".to_string()),
                head_sha: Some("abc123def".to_string()),
                head_published: true,
                is_fork: false,
                changed_paths: vec!["src/lib.rs".to_string()],
                omitted_protected_count: 1,
                verification_summary: "No verified test runs recorded".to_string(),
                tests_verified: false,
                suggested_title: "Add review view".to_string(),
                suggested_body: "Summary".to_string(),
                original_title: None,
                original_body: None,
                existing_pull: Some(key.clone()),
            })),
            error: None,
        },
        ServerEvent::PullMutationPrepared {
            request_id: 5,
            preview: Some(Box::new(PendingPullPreview {
                preview_id: "mut-1".to_string(),
                session_id: "sess-1".to_string(),
                account_id: "acct-1".to_string(),
                intent: PullIntent::Merge {
                    pull: key.clone(),
                    base_branch: "main".to_string(),
                    expected_head_sha: "abc123def".to_string(),
                    method: PullMergeMethod::Merge,
                },
                account_login: "octocat".to_string(),
                summary: "Merge #7".to_string(),
                expires_at_unix: 1_700_000_060,
            })),
            error: None,
        },
        ServerEvent::PullMutationCancelled {
            preview_id: "mut-1".to_string(),
            cancelled: true,
        },
        ServerEvent::PullMutationResult {
            preview_id: Some("mut-1".to_string()),
            request_id: Some(8),
            outcome: PullMutationOutcome::OutcomeUnknown {
                reason: "timeout".to_string(),
                target_repo: ("Acme".to_string(), "Zeal".to_string()),
                pull: Some(key),
            },
        },
    ];

    for event in events {
        assert!(event.is_privileged(), "event must be privileged: {event:?}");
        write_frame(&mut server, &event).await.unwrap();
        let decoded: Option<ServerEvent> = read_frame(&mut client).await.unwrap();
        assert_eq!(decoded, Some(event));
    }
}

#[tokio::test]
async fn roundtrip_tool_activity_and_output_paging() {
    use zeal_protocol::ToolCallStatus;

    let (mut client, mut server) = tokio::io::duplex(16 * 1024);

    let cmd = ClientCommand::GetToolCallOutput {
        session_id: "s1".to_string(),
        call_id: "call-42".to_string(),
        offset_bytes: 4096,
        max_bytes: 16384,
    };
    assert!(cmd.is_privileged());
    write_frame(&mut client, &cmd).await.unwrap();
    let decoded_cmd: Option<ClientCommand> = read_frame(&mut server).await.unwrap();
    assert_eq!(decoded_cmd, Some(cmd));

    let page = ServerEvent::ToolCallOutputPage {
        session_id: "s1".to_string(),
        call_id: "call-42".to_string(),
        content: "more output".to_string(),
        offset_bytes: 4096,
        next_offset_bytes: 4107,
        retained_bytes: 8192,
        total_bytes: 12000,
        truncated_at_capture: true,
        has_more: true,
    };
    assert!(page.is_privileged());
    write_frame(&mut server, &page).await.unwrap();
    let decoded_page: Option<ServerEvent> = read_frame(&mut client).await.unwrap();
    assert_eq!(decoded_page, Some(page));

    for status in [
        ToolCallStatus::Running,
        ToolCallStatus::Completed,
        ToolCallStatus::Cancelled,
        ToolCallStatus::Denied,
        ToolCallStatus::Failed,
    ] {
        let ev = ServerEvent::ToolCallCompleted {
            call_id: "c1".to_string(),
            is_error: matches!(status, ToolCallStatus::Failed | ToolCallStatus::Denied),
            summary: "summary".to_string(),
            status: Some(status),
            duration_ms: Some(150),
            output_preview: Some("preview".to_string()),
            total_output_bytes: Some(500),
            truncated: true,
            has_more_output: true,
        };
        write_frame(&mut server, &ev).await.unwrap();
        let decoded: Option<ServerEvent> = read_frame(&mut client).await.unwrap();
        assert_eq!(decoded, Some(ev));
    }

    // Legacy SQLite JSON rows without the new optional fields must still deserialize cleanly.
    let legacy_started: ServerEvent = serde_json::from_str(
        r#"{"type":"tool_call_started","call_id":"c0","tool_name":"read_file","input_summary":"src/lib.rs"}"#,
    )
    .expect("legacy ToolCallStarted");
    assert!(matches!(
        legacy_started,
        ServerEvent::ToolCallStarted {
            target: None,
            detail: None,
            ..
        }
    ));

    let legacy_completed: ServerEvent = serde_json::from_str(
        r#"{"type":"tool_call_completed","call_id":"c0","is_error":true,"summary":"boom"}"#,
    )
    .expect("legacy ToolCallCompleted");
    assert!(matches!(
        legacy_completed,
        ServerEvent::ToolCallCompleted {
            is_error: true,
            status: None,
            duration_ms: None,
            output_preview: None,
            total_output_bytes: None,
            truncated: false,
            has_more_output: false,
            ..
        }
    ));
}

#[tokio::test]
async fn roundtrip_live_task_plan_and_subagent_v19() {
    use zeal_protocol::{PlanEntry, PlanEntryStatus};

    assert_eq!(PROTOCOL_VERSION, 45);
    let (mut client, mut server) = tokio::io::duplex(32 * 1024);

    let cmds = [
        ClientCommand::ListSubagents { session_id: None },
        ClientCommand::ListSubagents {
            session_id: Some("sess-1".to_string()),
        },
        ClientCommand::CancelAgent {
            session_id: "sess-1".to_string(),
            agent_id: "ag-1".to_string(),
        },
    ];
    for cmd in cmds {
        assert!(cmd.is_privileged(), "expected privileged: {cmd:?}");
        write_frame(&mut client, &cmd).await.unwrap();
        let decoded: Option<ClientCommand> = read_frame(&mut server).await.unwrap();
        assert_eq!(decoded, Some(cmd));
    }

    let plan_entries = vec![
        PlanEntry {
            content: "Inspect protocol".to_string(),
            status: PlanEntryStatus::Completed,
            active_form: None,
        },
        PlanEntry {
            content: "Wire daemon replay".to_string(),
            status: PlanEntryStatus::InProgress,
            active_form: Some("Wiring daemon replay".to_string()),
        },
        PlanEntry {
            content: "Add tests".to_string(),
            status: PlanEntryStatus::Pending,
            active_form: None,
        },
    ];

    let subagent = SubagentSummary {
        agent_id: "ag-2".to_string(),
        parent_agent_id: Some("ag-1".to_string()),
        session_id: "sess-1".to_string(),
        backend: BackendKind::Codex,
        model: Some("o4-mini".to_string()),
        acp_agent: None,
        worktree_id: Some("wt-2".to_string()),
        branch: Some("zeal/sess-1/wt-2".to_string()),
        autonomy_mode: AutonomyMode::AutoWorkspace,
        status: SubagentStatus::Completed,
        prompt: "Implement unit tests".to_string(),
        summary: Some("Added 3 unit tests".to_string()),
        error: None,
        diff_stat: Some(" 2 files changed, 45 insertions(+)".to_string()),
        plan: plan_entries.clone(),
        recent_activity: vec![SubagentActivityStep {
            tool_name: "read_file".to_string(),
            summary: "crates/zeal-protocol/src/lib.rs".to_string(),
            completed: true,
            is_error: false,
        }],
        created_at: 1_760_000_000,
        finished_at: Some(1_760_000_042),
    };

    let events = [
        (
            ServerEvent::PlanUpdated {
                explanation: Some("Updated checklist".to_string()),
                entries: plan_entries,
            },
            false,
        ),
        (ServerEvent::TurnCancelled, false),
        (
            ServerEvent::SubagentList {
                session_id: Some("sess-1".to_string()),
                agents: vec![subagent],
            },
            true,
        ),
    ];

    for (ev, expected_priv) in events {
        assert_eq!(
            ev.is_privileged(),
            expected_priv,
            "privilege mismatch: {ev:?}"
        );
        write_frame(&mut server, &ev).await.unwrap();
        let decoded: Option<ServerEvent> = read_frame(&mut client).await.unwrap();
        assert_eq!(decoded, Some(ev));
    }

    // Legacy v18 SubagentUpdated JSON without new fields must still deserialize cleanly.
    let legacy_subagent: ServerEvent = serde_json::from_str(
        r#"{"type":"subagent_updated","agent":{"agent_id":"ag-old","parent_agent_id":null,"session_id":"s0","backend":"claude","worktree_id":null,"branch":null,"autonomy_mode":{"type":"plan"},"status":"completed"}}"#,
    )
    .expect("legacy SubagentUpdated");
    assert!(matches!(
        legacy_subagent,
        ServerEvent::SubagentUpdated {
            agent: SubagentSummary {
                status: SubagentStatus::Completed,
                model: None,
                acp_agent: None,
                prompt,
                summary: None,
                error: None,
                diff_stat: None,
                plan,
                recent_activity,
                created_at: 0,
                finished_at: None,
                ..
            }
        } if prompt.is_empty() && plan.is_empty() && recent_activity.is_empty()
    ));
}

#[tokio::test]
async fn hub_protocol() {
    let (mut client, mut server) = tokio::io::duplex(16 * 1024);

    let cmds = [
        ClientCommand::GetConnections {
            request_id: 7,
            session_id: None,
        },
        ClientCommand::GetConnections {
            request_id: 7,
            session_id: Some("sess-1".to_string()),
        },
        ClientCommand::CheckConnectionSetup {
            request_id: 8,
            key: ConnectionKey {
                source: ConnectionSourceKind::BuiltinPreset,
                id: "github".to_string(),
            },
            expected_revision: "rev-abc123".to_string(),
        },
        ClientCommand::UpdateConnection {
            request_id: 9,
            action: ConnectionMutation::EnablePlugin {
                id: "github".to_string(),
            },
            expected_revision: "rev-abc123".to_string(),
        },
        ClientCommand::UpdateConnection {
            request_id: 10,
            action: ConnectionMutation::DisablePlugin {
                id: "github".to_string(),
            },
            expected_revision: "rev-abc124".to_string(),
        },
        ClientCommand::UpdateConnection {
            request_id: 11,
            action: ConnectionMutation::RemoveGlobalMcp {
                name: "docs".to_string(),
            },
            expected_revision: "rev-abc125".to_string(),
        },
    ];
    for cmd in cmds {
        assert!(cmd.is_privileged(), "expected privileged: {cmd:?}");
        write_frame(&mut client, &cmd).await.unwrap();
        let decoded: Option<ClientCommand> = read_frame(&mut server).await.unwrap();
        assert_eq!(decoded, Some(cmd));
    }

    let entry = ConnectionEntry {
        key: ConnectionKey {
            source: ConnectionSourceKind::BuiltinPreset,
            id: "github".to_string(),
        },
        name: "GitHub".to_string(),
        source: ConnectionSourceKind::BuiltinPreset,
        scope: ExtensionScope::Plugin,
        membership: ConnectionMembership::Available,
        health: ConnectionHealth::Idle,
        access: ConnectionAccessHint::ReadOnly,
        purpose: Some("Inspect pull requests and issues.".to_string()),
        target: Some("api.githubcopilot.com".to_string()),
        mentions: vec!["@github:pr/{number}".to_string()],
        example_mentions: vec!["@github:pr/123".to_string()],
        tools: Vec::new(),
        tools_discovered: false,
        requirements: vec![ConnectionRequirement {
            kind: ConnectionRequirementKind::Secret,
            name: "github".to_string(),
            setup_command: Some("zeal auth set-secret github".to_string()),
        }],
        actions: vec![ConnectionAction::Connect],
        detail: None,
        server_name: None,
    };

    let snapshot = ServerEvent::ConnectionsSnapshot {
        request_id: 7,
        session_id: Some("sess-1".to_string()),
        revision: "rev-abc123".to_string(),
        workspace_trusted: Some(false),
        plugins_dir_hint: "C:\\Users\\demo\\.config\\zeal\\plugins".to_string(),
        entries: vec![entry],
    };
    let events = [
        snapshot,
        ServerEvent::ConnectionSetupChecked {
            request_id: 8,
            key: ConnectionKey {
                source: ConnectionSourceKind::BuiltinPreset,
                id: "github".to_string(),
            },
            revision: "rev-abc123".to_string(),
            prerequisites: vec![ConnectionPrerequisiteCheck {
                requirement: ConnectionRequirement {
                    kind: ConnectionRequirementKind::Secret,
                    name: "github".to_string(),
                    setup_command: Some("zeal auth set-secret github".to_string()),
                },
                status: ConnectionRequirementStatus::Missing,
                detail: Some("Not found in the OS keychain.".to_string()),
            }],
            ready_to_connect: false,
            detail: Some("Missing required secret.".to_string()),
        },
        ServerEvent::ConnectionUpdated {
            request_id: 9,
            action: ConnectionMutation::EnablePlugin {
                id: "github".to_string(),
            },
            revision: "rev-abc124".to_string(),
            note: None,
        },
        ServerEvent::ConnectionActionFailed {
            request_id: 10,
            reason: "Connections changed; refresh and try again.".to_string(),
        },
    ];
    for event in events {
        assert!(event.is_privileged(), "expected privileged: {event:?}");
        write_frame(&mut server, &event).await.unwrap();
        let decoded: Option<ServerEvent> = read_frame(&mut client).await.unwrap();
        assert_eq!(decoded, Some(event));
    }

    let list_cmd = ClientCommand::ListExtensions {
        session_id: "sess-1".to_string(),
    };
    assert!(!list_cmd.is_privileged());
    let list_event = ServerEvent::ExtensionList {
        servers: Vec::new(),
        plugins: Vec::new(),
        skills: Vec::new(),
    };
    assert!(!list_event.is_privileged());
}

#[tokio::test]
async fn roundtrip_turn_summary_and_helpers() {
    use zeal_protocol::{
        ChangeFileKind, ChangeUnavailableReason, TurnCategoryStatus, TurnChangedFile,
        TurnChangesScope, TurnChangesSummary, TurnCheckEntry, TurnCheckKind, TurnCheckOutcome,
        TurnCheckSource, TurnOutcome, TurnPullRequestRef, TurnPullRequestSource, TurnSummary,
        TurnUsageSummary,
    };

    assert_eq!(PROTOCOL_VERSION, 45);

    let (mut client, mut server) = tokio::io::duplex(16 * 1024);

    let pr = TurnPullRequestRef {
        owner: "Acme".to_string(),
        repo: "Zeal".to_string(),
        number: 99,
        title: Some("Add end-of-turn summary".to_string()),
        state: Some("open".to_string()),
        source: TurnPullRequestSource::Linked,
    };
    assert!(pr.is_valid());
    assert_eq!(pr.url(), "https://github.com/Acme/Zeal/pull/99");
    assert_eq!(
        pr.identity_key(),
        ("acme".to_string(), "zeal".to_string(), 99)
    );

    let coding_summary = TurnSummary {
        turn_seq: 5,
        outcome: TurnOutcome::Completed,
        reason: None,
        elapsed_ms: Some(14_250),
        usage: TurnUsageSummary {
            input_tokens: Some(12_000),
            cached_tokens: Some(4_000),
            output_tokens: Some(2_400),
            cost_micros: Some(60_000),
            incomplete: false,
        },
        mutating_tool_calls: 3,
        changes: TurnChangesSummary {
            scope: TurnChangesScope::TurnDelta,
            files: vec![
                TurnChangedFile {
                    path: "src/lib.rs".to_string(),
                    old_path: None,
                    kind: ChangeFileKind::Modified,
                    added_lines: Some(42),
                    removed_lines: Some(7),
                    unavailable: None,
                },
                TurnChangedFile {
                    path: "assets/icon.png".to_string(),
                    old_path: None,
                    kind: ChangeFileKind::Added,
                    added_lines: None,
                    removed_lines: None,
                    unavailable: Some(ChangeUnavailableReason::Binary),
                },
            ],
            total_files: 2,
            total_added: 42,
            total_removed: 7,
            partial: false,
        },
        checks: vec![
            TurnCheckEntry {
                kind: TurnCheckKind::Build,
                outcome: TurnCheckOutcome::Passed,
                source: TurnCheckSource::Shell,
                label: "cargo check".to_string(),
                stale: true,
            },
            TurnCheckEntry {
                kind: TurnCheckKind::Test,
                outcome: TurnCheckOutcome::Failed,
                source: TurnCheckSource::Shell,
                label: "cargo test".to_string(),
                stale: false,
            },
        ],
        checkpoint_id: Some("cp-1".to_string()),
        pre_shell_checkpoint_ids: vec!["cp-2".to_string()],
        checkpoint_failed: None,
        pull_requests: vec![pr],
        models: vec!["claude-opus-4-6".to_string()],
    };

    assert!(coding_summary.is_meaningful_coding_turn());
    assert!(coding_summary.has_failed_checks());
    assert!(coding_summary.should_auto_expand());
    assert_eq!(
        coding_summary.category_status(TurnCheckKind::Build),
        TurnCategoryStatus::PassedStale
    );
    assert_eq!(
        coding_summary.category_status(TurnCheckKind::Lint),
        TurnCategoryStatus::Unrun
    );
    assert_eq!(
        coding_summary.category_status(TurnCheckKind::Test),
        TurnCategoryStatus::Failed
    );
    assert!(coding_summary.usage.has_any());
    assert_eq!(coding_summary.usage.total_tokens(), Some(14_400));

    let casual_summary = TurnSummary {
        turn_seq: 1,
        outcome: TurnOutcome::Completed,
        reason: None,
        elapsed_ms: Some(1_200),
        usage: TurnUsageSummary::default(),
        mutating_tool_calls: 0,
        changes: TurnChangesSummary::empty_turn_delta(),
        checks: Vec::new(),
        checkpoint_id: None,
        pre_shell_checkpoint_ids: Vec::new(),
        checkpoint_failed: None,
        pull_requests: Vec::new(),
        models: Vec::new(),
    };
    assert!(!casual_summary.is_meaningful_coding_turn());
    assert!(!casual_summary.has_failed_checks());
    assert!(!casual_summary.should_auto_expand());
    assert!(!casual_summary.usage.has_any());
    assert_eq!(casual_summary.usage.total_tokens(), None);

    for summary in [coding_summary, casual_summary] {
        let ev = ServerEvent::TurnSummary {
            summary: Box::new(summary),
        };
        assert!(!ev.is_privileged());
        write_frame(&mut server, &ev).await.unwrap();
        let decoded: Option<ServerEvent> = read_frame(&mut client).await.unwrap();
        assert_eq!(decoded, Some(ev));
    }
}

#[tokio::test]
async fn v23_recovery_and_queue_types_roundtrip_and_privilege_gating() {
    let (mut client, mut server) = tokio::io::duplex(16 * 1024);

    let retry = ClientCommand::RetryTurn {
        session_id: "sess-1".to_string(),
        turn_seq: 7,
    };
    assert!(retry.is_privileged(), "RetryTurn must be privileged (D18)");
    write_frame(&mut client, &retry).await.unwrap();
    let decoded_cmd: Option<ClientCommand> = read_frame(&mut server).await.unwrap();
    assert_eq!(decoded_cmd, Some(retry));

    let events = [
        (
            ServerEvent::TurnInterrupted {
                turn_seq: 7,
                kind: TurnFailureKind::RateLimit,
                reason: "Rate limit reached.".to_string(),
                hint: Some("Wait for reset or switch provider.".to_string()),
                reset_at_unix: Some(1_798_500_000),
                has_partial_output: true,
                had_side_effects: true,
                ambiguous_tools: false,
                affected_tools: vec!["write_file".to_string()],
            },
            false,
        ),
        (
            ServerEvent::TurnQueued {
                user_seq: 9,
                position: 1,
            },
            false,
        ),
    ];

    for (ev, expected_priv) in events {
        assert_eq!(ev.is_privileged(), expected_priv);
        write_frame(&mut server, &ev).await.unwrap();
        let decoded: Option<ServerEvent> = read_frame(&mut client).await.unwrap();
        assert_eq!(decoded, Some(ev));
    }

    // Minimal TurnInterrupted JSON with only required fields must deserialize with defaults.
    let minimal: ServerEvent = serde_json::from_str(
        r#"{"type":"turn_interrupted","kind":"auth","reason":"Authentication failed"}"#,
    )
    .expect("minimal TurnInterrupted");
    assert_eq!(
        minimal,
        ServerEvent::TurnInterrupted {
            turn_seq: 0,
            kind: TurnFailureKind::Auth,
            reason: "Authentication failed".to_string(),
            hint: None,
            reset_at_unix: None,
            has_partial_output: false,
            had_side_effects: false,
            ambiguous_tools: false,
            affected_tools: Vec::new(),
        }
    );
}

#[tokio::test]
async fn v24_model_reported_and_turn_summary_models_roundtrip() {
    let (mut client, mut server) = tokio::io::duplex(16 * 1024);

    let events = [
        ServerEvent::ModelReported {
            report: ModelReport {
                turn_seq: 3,
                backend: BackendKind::Claude,
                requested: None,
                model: "claude-sonnet-4-6".to_string(),
            },
        },
        ServerEvent::ModelReported {
            report: ModelReport {
                turn_seq: 5,
                backend: BackendKind::Codex,
                requested: Some("gpt-5.4".to_string()),
                model: "gpt-5.4-mini".to_string(),
            },
        },
    ];

    for ev in events {
        assert!(!ev.is_privileged());
        write_frame(&mut server, &ev).await.unwrap();
        let decoded: Option<ServerEvent> = read_frame(&mut client).await.unwrap();
        assert_eq!(decoded, Some(ev));
    }

    // Legacy TurnSummary JSON without `models` must still deserialize cleanly.
    let legacy_summary: zeal_protocol::TurnSummary = serde_json::from_str(
        r#"{
            "turn_seq": 1,
            "outcome": "completed",
            "changes": {"scope": {"type": "turn_delta"}, "files": [], "total_files": 0, "total_added": 0, "total_removed": 0, "partial": false}
        }"#,
    )
    .expect("legacy TurnSummary without models");
    assert!(legacy_summary.models.is_empty());
}

#[tokio::test]
async fn provider_login_roundtrip_and_redaction() {
    let (mut client, mut server) = tokio::io::duplex(16 * 1024);

    let commands = [
        ClientCommand::StartProviderLogin {
            backend: BackendKind::Codex,
            method: ProviderLoginMethod::DeviceCode,
            session_id: Some("sess-1".to_string()),
            account: Some("C:\\Users\\me\\.codex-work".to_string()),
        },
        ClientCommand::GetProviderLoginPrompt {
            login_id: "login-1".to_string(),
        },
        ClientCommand::CancelProviderLogin {
            login_id: "login-1".to_string(),
        },
        ClientCommand::SignOutProvider {
            backend: BackendKind::Claude,
            session_id: None,
            account: Some("C:\\Users\\me\\.claude-work".to_string()),
        },
    ];
    for cmd in commands {
        assert!(cmd.is_privileged());
        write_frame(&mut client, &cmd).await.unwrap();
        let decoded: Option<ClientCommand> = read_frame(&mut server).await.unwrap();
        assert_eq!(decoded, Some(cmd));
    }

    let status_event = ServerEvent::ProviderLoginUpdated {
        status: ProviderLoginStatus {
            login_id: "login-1".to_string(),
            backend: BackendKind::Codex,
            account: Some("C:\\Users\\me\\.codex-work".to_string()),
            action: ProviderLoginAction::SignIn,
            method: ProviderLoginMethod::Browser,
            phase: ProviderLoginPhase::WaitingForBrowser { prompt_ready: true },
            terminal_command: "codex login".to_string(),
        },
    };
    let prompt_event = ServerEvent::ProviderLoginPrompt {
        login_id: "login-1".to_string(),
        url: SecretText::from("https://auth.example.test/oauth?token=secret-url-value"),
        user_code: Some(SecretText::from("ABCD-1234")),
    };

    let debug_str = format!("{prompt_event:?}");
    assert!(!debug_str.contains("secret-url-value"));
    assert!(!debug_str.contains("auth.example.test"));
    assert!(!debug_str.contains("ABCD-1234"));

    let models_event = ServerEvent::ProviderModelsUpdated {
        providers: vec![
            ProviderModels {
                backend: BackendKind::Codex,
                llm_provider: None,
                account: None,
                catalog: ModelCatalog::Live {
                    models: vec![AdvertisedModel {
                        id: "gpt-9-future".to_string(),
                        display_name: "GPT-9 Future".to_string(),
                        description: "Next-gen coding model".to_string(),
                        is_default: true,
                        reasoning_efforts: vec![
                            "low".to_string(),
                            "high".to_string(),
                            "ultra".to_string(),
                        ],
                        default_reasoning_effort: Some("high".to_string()),
                        input_modalities: vec!["text".to_string(), "image".to_string()],
                        context_window_tokens: None,
                    }],
                },
            },
            ProviderModels {
                backend: BackendKind::Claude,
                llm_provider: None,
                account: Some("C:\\Users\\me\\.claude-work".to_string()),
                catalog: ModelCatalog::Failed,
            },
            ProviderModels {
                backend: BackendKind::Native,
                llm_provider: Some(LlmProviderKind::OpenAi),
                account: None,
                catalog: ModelCatalog::Live {
                    models: vec![AdvertisedModel {
                        id: "openai/gpt-9".to_string(),
                        display_name: "gpt-9".to_string(),
                        description: String::new(),
                        is_default: false,
                        reasoning_efforts: Vec::new(),
                        default_reasoning_effort: None,
                        input_modalities: Vec::new(),
                        context_window_tokens: Some(1_000_000),
                    }],
                },
            },
        ],
    };

    // Both fields are optional on the wire.
    let old: ProviderModels =
        serde_json::from_str(r#"{"backend":"claude","catalog":{"state":"empty"}}"#).unwrap();
    assert_eq!(old.llm_provider, None);
    let old: AdvertisedModel = serde_json::from_str(r#"{"id":"a","display_name":"A"}"#).unwrap();
    assert_eq!(old.context_window_tokens, None);

    for ev in [status_event, prompt_event, models_event] {
        assert!(ev.is_privileged());
        write_frame(&mut server, &ev).await.unwrap();
        let decoded: Option<ServerEvent> = read_frame(&mut client).await.unwrap();
        assert_eq!(decoded, Some(ev));
    }
}

#[test]
fn usage_without_a_context_limit_still_decodes() {
    let old = r#"{"type":"usage_updated","input_tokens":1,"cached_tokens":null,"output_tokens":null,"cost_micros":null}"#;
    let decoded: ServerEvent = serde_json::from_str(old).unwrap();
    assert!(matches!(
        decoded,
        ServerEvent::UsageUpdated {
            context_window_tokens: None,
            ..
        }
    ));
}

#[tokio::test]
async fn roundtrip_terminal_info_and_window_focus() {
    use zeal_protocol::DetectedShell;

    assert_eq!(PROTOCOL_VERSION, 45);
    let (mut client, mut server) = tokio::io::duplex(8 * 1024);

    let cmds = [
        ClientCommand::GetTerminalInfo,
        ClientCommand::SetWindowFocus { focused: true },
        ClientCommand::SetWindowFocus { focused: false },
    ];
    for cmd in cmds {
        assert!(cmd.is_privileged(), "{cmd:?} must be privileged");
        write_frame(&mut client, &cmd).await.unwrap();
        let decoded: Option<ClientCommand> = read_frame(&mut server).await.unwrap();
        assert_eq!(decoded, Some(cmd));
    }

    let ev = ServerEvent::TerminalInfo {
        detected_shells: vec![DetectedShell {
            id: "powershell".to_string(),
            label: "Windows PowerShell".to_string(),
            path: r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe".to_string(),
        }],
        default_shell_label: "Command Prompt (cmd.exe)".to_string(),
    };
    assert!(ev.is_privileged());
    write_frame(&mut server, &ev).await.unwrap();
    let decoded: Option<ServerEvent> = read_frame(&mut client).await.unwrap();
    assert_eq!(decoded, Some(ev));
}

#[tokio::test]
async fn roundtrip_session_activity_and_default_decode() {
    use zeal_protocol::SessionActivity;

    assert_eq!(PROTOCOL_VERSION, 45);
    let old_summary = r#"{
        "session_id":"s1","title":"Old","workspace_root":"C:\\repo",
        "autonomy_mode":{"type":"supervised"},"active_backend":"echo","model":null,
        "created_at":1
    }"#;
    let decoded_summary: SessionSummary = serde_json::from_str(old_summary).unwrap();
    assert_eq!(decoded_summary.activity, SessionActivity::Idle);

    let (mut client, mut server) = tokio::io::duplex(4 * 1024);
    for activity in [
        SessionActivity::Idle,
        SessionActivity::Working,
        SessionActivity::WaitingApproval,
        SessionActivity::Paused,
        SessionActivity::Interrupted,
        SessionActivity::Failed,
        SessionActivity::Completed,
    ] {
        let ev = ServerEvent::SessionActivityChanged {
            session_id: "s1".to_string(),
            activity,
        };
        assert!(!ev.is_privileged());
        write_frame(&mut server, &ev).await.unwrap();
        let decoded: Option<ServerEvent> = read_frame(&mut client).await.unwrap();
        assert_eq!(decoded, Some(ev));
    }
}
