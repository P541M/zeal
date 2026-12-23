use tokio::io::AsyncWriteExt;
use zeal_protocol::{
    AutonomyMode, ClientCommand, ClientKind, EventEnvelope, Hello, HelloResponse, MAX_FRAME_BYTES,
    PROTOCOL_VERSION, ProtocolError, ServerEvent, read_frame, write_frame,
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

#[test]
fn privileged_command_classification() {
    let privileged = [
        ClientCommand::ApprovePermission {
            request_id: "req-1".to_string(),
        },
        ClientCommand::SetAutonomyMode {
            session_id: "sess-1".to_string(),
            mode: AutonomyMode::AutoWorkspace,
        },
        ClientCommand::TrustWorkspace {
            workspace_id: "ws-1".to_string(),
        },
        ClientCommand::UpdateSettings {
            raw_toml: "autonomy = \"supervised\"".to_string(),
        },
    ];

    for cmd in privileged {
        assert!(cmd.is_privileged(), "expected privileged: {cmd:?}");
    }

    let unprivileged = [
        ClientCommand::CreateSession {
            workspace_root: ".".to_string(),
            title: None,
        },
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
