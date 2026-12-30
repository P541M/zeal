#[path = "support/fake_login.rs"]
mod fake_login;

use serde_json::json;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use zeal_agents::login::{
    LoginContext, LoginOutcome, LoginProgress, parse_claude_auth_status,
    parse_codex_account_read_result, probe_sign_in, run_codex_account_read_protocol,
    run_codex_login_protocol, sign_in, sign_out, terminal_command, url_host, validate_login_url,
};
use zeal_protocol::{
    BackendKind, CliAuthMethod, CliSignIn, ProviderLoginFailure, ProviderLoginMethod,
};

#[test]
fn claude_auth_status_table_mapping() {
    let fixture = include_str!("fixtures/claude_auth_status.json");
    assert_eq!(
        parse_claude_auth_status(fixture),
        CliSignIn::SignedIn {
            method: CliAuthMethod::Subscription
        }
    );

    let cases = [
        (
            r#"prefix noise {"loggedIn":true,"authMethod":"oauth_token"} trailing"#,
            CliSignIn::SignedIn {
                method: CliAuthMethod::Subscription,
            },
        ),
        (
            r#"{"loggedIn":true,"authMethod":"api_key"}"#,
            CliSignIn::SignedIn {
                method: CliAuthMethod::ApiKey,
            },
        ),
        (
            r#"{"loggedIn":true,"authMethod":"api_key_helper"}"#,
            CliSignIn::SignedIn {
                method: CliAuthMethod::ApiKey,
            },
        ),
        (
            r#"{"loggedIn":true,"authMethod":"third_party"}"#,
            CliSignIn::SignedIn {
                method: CliAuthMethod::Other,
            },
        ),
        (
            r#"{"loggedIn":false,"authMethod":"none"}"#,
            CliSignIn::SignedOut,
        ),
        (r#"{"loggedIn":false}"#, CliSignIn::SignedOut),
        ("error: not logged in", CliSignIn::Unknown),
        ("", CliSignIn::Unknown),
        (r#"{"authMethod":"claude.ai"}"#, CliSignIn::Unknown),
    ];

    for (input, expected) in cases {
        assert_eq!(
            parse_claude_auth_status(input),
            expected,
            "failed for input: {input}"
        );
    }
}

#[test]
fn codex_account_read_table_mapping() {
    let cases = [
        (
            json!({ "account": { "type": "chatgpt" }, "requiresOpenaiAuth": true }),
            CliSignIn::SignedIn {
                method: CliAuthMethod::Subscription,
            },
        ),
        (
            json!({ "account": { "type": "apiKey" }, "requiresOpenaiAuth": true }),
            CliSignIn::SignedIn {
                method: CliAuthMethod::ApiKey,
            },
        ),
        (
            json!({ "account": { "type": "enterprise" }, "requiresOpenaiAuth": true }),
            CliSignIn::SignedIn {
                method: CliAuthMethod::Other,
            },
        ),
        (
            json!({ "account": null, "requiresOpenaiAuth": true }),
            CliSignIn::SignedOut,
        ),
        (
            json!({ "account": null, "requiresOpenaiAuth": false }),
            CliSignIn::Unknown,
        ),
        (json!({}), CliSignIn::Unknown),
    ];
    for (input, expected) in cases {
        assert_eq!(
            parse_codex_account_read_result(&input),
            expected,
            "failed for input: {input}"
        );
    }
}

#[test]
fn login_url_validation_and_host_extraction() {
    assert!(validate_login_url("https://auth.example.test/oauth?x=1").is_some());
    assert_eq!(
        url_host("https://auth.example.test:8443/oauth?token=secret"),
        Some("auth.example.test".to_string())
    );
    assert!(validate_login_url("http://auth.example.test/oauth").is_none());
    // A multi-byte character across the scheme boundary must not panic.
    assert!(validate_login_url("https:/é.test").is_none());
    assert_eq!(url_host("https:/é.test"), None);
    assert!(validate_login_url("https://user:pass@auth.example.test/oauth").is_none());
    assert!(validate_login_url("https://auth.example.test/\nfoo").is_none());
    assert!(validate_login_url("https://auth.example.test/with space").is_none());
    assert!(validate_login_url(&format!("https://a.test/{}", "x".repeat(9000))).is_none());
}

#[test]
fn terminal_command_formatting() {
    assert_eq!(
        terminal_command(BackendKind::Claude, ProviderLoginMethod::Browser, None),
        "claude auth login"
    );
    assert_eq!(
        terminal_command(BackendKind::Codex, ProviderLoginMethod::Browser, None),
        "codex login"
    );
    assert_eq!(
        terminal_command(BackendKind::Codex, ProviderLoginMethod::DeviceCode, None),
        "codex login --device-auth"
    );
    let custom = terminal_command(
        BackendKind::Codex,
        ProviderLoginMethod::Browser,
        Some(r"C:\Program Files\Codex\codex.exe"),
    );
    assert!(custom.contains(r"C:\Program Files\Codex\codex.exe"));
    assert!(custom.ends_with(" login"));
    // `$` must reach the shell unexpanded.
    #[cfg(windows)]
    assert_eq!(
        terminal_command(
            BackendKind::Codex,
            ProviderLoginMethod::Browser,
            Some(r"C:\$x\it's\codex.exe"),
        ),
        r"& 'C:\$x\it''s\codex.exe' login"
    );
}

#[tokio::test]
async fn codex_browser_device_failed_and_account_read_fixtures() {
    // Browser fixture
    {
        let (mut server_out, client_in) = tokio::io::duplex(8192);
        let (client_out, _server_in) = tokio::io::duplex(8192);
        let fixture = include_str!("fixtures/codex_login_browser.ndjson");
        server_out.write_all(fixture.as_bytes()).await.unwrap();
        drop(server_out);

        let (tx, mut rx) = mpsc::channel(4);
        let outcome = run_codex_login_protocol(
            BufReader::new(client_in),
            client_out,
            ProviderLoginMethod::Browser,
            tx,
            CancellationToken::new(),
            Duration::from_secs(5),
            Duration::from_secs(5),
        )
        .await;
        assert_eq!(
            outcome,
            LoginOutcome::Succeeded(CliSignIn::SignedIn {
                method: CliAuthMethod::Subscription
            })
        );
        let progress = rx.recv().await.expect("waiting progress");
        match progress {
            LoginProgress::Waiting(Some(prompt)) => {
                assert_eq!(
                    prompt.url.expose(),
                    "https://auth.example.test/login?state=invented-browser-state"
                );
                assert!(prompt.user_code.is_none());
            }
            other => panic!("unexpected progress: {other:?}"),
        }
    }

    // Device fixture
    {
        let (mut server_out, client_in) = tokio::io::duplex(8192);
        let (client_out, _server_in) = tokio::io::duplex(8192);
        let fixture = include_str!("fixtures/codex_login_device.ndjson");
        server_out.write_all(fixture.as_bytes()).await.unwrap();
        drop(server_out);

        let (tx, mut rx) = mpsc::channel(4);
        let outcome = run_codex_login_protocol(
            BufReader::new(client_in),
            client_out,
            ProviderLoginMethod::DeviceCode,
            tx,
            CancellationToken::new(),
            Duration::from_secs(5),
            Duration::from_secs(5),
        )
        .await;
        assert_eq!(
            outcome,
            LoginOutcome::Succeeded(CliSignIn::SignedIn {
                method: CliAuthMethod::Subscription
            })
        );
        let progress = rx.recv().await.expect("waiting progress");
        match progress {
            LoginProgress::Waiting(Some(prompt)) => {
                assert_eq!(prompt.url.expose(), "https://auth.example.test/device");
                assert_eq!(
                    prompt.user_code.as_ref().map(|c| c.expose()),
                    Some("FAKE-4829")
                );
            }
            other => panic!("unexpected progress: {other:?}"),
        }
    }

    // Failed fixture
    {
        let (mut server_out, client_in) = tokio::io::duplex(8192);
        let (client_out, _server_in) = tokio::io::duplex(8192);
        let fixture = include_str!("fixtures/codex_login_failed.ndjson");
        server_out.write_all(fixture.as_bytes()).await.unwrap();
        drop(server_out);

        let (tx, _rx) = mpsc::channel(4);
        let outcome = run_codex_login_protocol(
            BufReader::new(client_in),
            client_out,
            ProviderLoginMethod::Browser,
            tx,
            CancellationToken::new(),
            Duration::from_secs(5),
            Duration::from_secs(5),
        )
        .await;
        assert_eq!(
            outcome,
            LoginOutcome::Failed(ProviderLoginFailure::CliFailed)
        );
    }

    // Account read fixture
    {
        let (mut server_out, client_in) = tokio::io::duplex(8192);
        let (client_out, _server_in) = tokio::io::duplex(8192);
        let fixture = include_str!("fixtures/codex_account_read.ndjson");
        server_out.write_all(fixture.as_bytes()).await.unwrap();
        drop(server_out);

        let status = run_codex_account_read_protocol(
            BufReader::new(client_in),
            client_out,
            Duration::from_secs(5),
        )
        .await;
        assert_eq!(
            status,
            CliSignIn::SignedIn {
                method: CliAuthMethod::Subscription
            }
        );
    }
}

#[tokio::test]
async fn fake_cli_claude_exit_1_with_and_without_json_and_sign_out() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let log = dir.path().join("log.jsonl");
    let state = dir.path().join("state.txt");

    let ctx = LoginContext {
        excluded_roots: vec![ws],
        working_dir: dir.path().to_path_buf(),
        on_spawn: None,
        on_exit: None,
    };

    // Exit 1 WITH valid JSON (`loggedIn: false`) => SignedOut.
    std::fs::write(&state, "signed_out").unwrap();
    let prog = fake_login::claude_program(
        "claude_signed_out",
        &log,
        &[("state", state.display().to_string())],
    );
    assert_eq!(
        probe_sign_in(BackendKind::Claude, &prog, &ctx).await,
        CliSignIn::SignedOut
    );

    // Exit 1 WITHOUT valid JSON => Unknown.
    std::fs::write(&state, "unknown").unwrap();
    assert_eq!(
        probe_sign_in(BackendKind::Claude, &prog, &ctx).await,
        CliSignIn::Unknown
    );

    // DeviceCode on Claude => Unsupported without spawning.
    let (tx, _rx) = mpsc::channel(4);
    assert_eq!(
        sign_in(
            BackendKind::Claude,
            ProviderLoginMethod::DeviceCode,
            &prog,
            &ctx,
            tx,
            CancellationToken::new(),
        )
        .await,
        LoginOutcome::Failed(ProviderLoginFailure::Unsupported)
    );

    // Sign in then sign out with fake Claude CLI.
    std::fs::write(&state, "signed_out").unwrap();
    let ok_prog =
        fake_login::claude_program("claude_ok", &log, &[("state", state.display().to_string())]);
    let (tx, _rx) = mpsc::channel(4);
    assert_eq!(
        sign_in(
            BackendKind::Claude,
            ProviderLoginMethod::Browser,
            &ok_prog,
            &ctx,
            tx,
            CancellationToken::new(),
        )
        .await,
        LoginOutcome::Succeeded(CliSignIn::SignedIn {
            method: CliAuthMethod::Subscription
        })
    );
    assert_eq!(
        sign_out(BackendKind::Claude, &ok_prog, &ctx).await,
        LoginOutcome::Succeeded(CliSignIn::SignedOut)
    );
}

#[tokio::test]
async fn claude_cancel_returns_while_a_surviving_child_holds_the_output() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let ready = dir.path().join("ready");
    // The holder keeps the pipes until this file is gone.
    let release = dir.path().join("release");
    std::fs::write(&release, "").expect("holder file");
    let ctx = LoginContext {
        excluded_roots: Vec::new(),
        working_dir: dir.path().to_path_buf(),
        on_spawn: None,
        on_exit: None,
    };
    let prog = fake_login::claude_program(
        "claude_holds_output",
        &dir.path().join("log.jsonl"),
        &[
            ("release", release.display().to_string()),
            ("ready", ready.display().to_string()),
            ("gate", dir.path().join("never").display().to_string()),
        ],
    );
    let (tx, _rx) = mpsc::channel(4);
    let cancel = CancellationToken::new();
    let login = sign_in(
        BackendKind::Claude,
        ProviderLoginMethod::Browser,
        &prog,
        &ctx,
        tx,
        cancel.clone(),
    );
    let cancel_once_held = async {
        while !ready.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        cancel.cancel();
    };
    // Well under the 30 s for which the holder keeps the pipes.
    let outcome = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(login, cancel_once_held).0
    })
    .await;
    // Lets the holder exit, so that the runtime can end its pipe reads.
    std::fs::remove_file(&release).expect("release holder");
    assert_eq!(
        outcome.expect("cancel must not wait"),
        LoginOutcome::Cancelled
    );
}

#[tokio::test]
async fn codex_completion_that_races_a_cancel_is_honored() {
    let (client, server) = tokio::io::duplex(4096);
    let (client_read, client_write) = tokio::io::split(client);
    let (server_read, mut server_write) = tokio::io::split(server);
    let (tx, mut rx) = mpsc::channel(4);
    let cancel = CancellationToken::new();

    let fake = async {
        let mut lines = BufReader::new(server_read).lines();
        let mut reply = async |line: serde_json::Value| {
            let line = format!("{line}\n");
            server_write
                .write_all(line.as_bytes())
                .await
                .expect("write");
        };
        lines.next_line().await.expect("initialize");
        reply(json!({ "id": 1, "result": {} })).await;
        lines.next_line().await.expect("initialized");
        lines.next_line().await.expect("login start");
        reply(json!({
            "id": 2,
            "result": { "loginId": "l1", "authUrl": "https://auth.example.test/a" }
        }))
        .await;
        rx.recv().await.expect("waiting");
        cancel.cancel();
        lines.next_line().await.expect("login cancel");
        reply(json!({ "id": 3, "result": { "status": "notFound" } })).await;
        reply(json!({
            "method": "account/login/completed",
            "params": { "loginId": "l1", "success": true }
        }))
        .await;
    };
    let login = run_codex_login_protocol(
        BufReader::new(client_read),
        client_write,
        ProviderLoginMethod::Browser,
        tx,
        cancel.clone(),
        Duration::from_secs(5),
        Duration::from_secs(5),
    );
    let (outcome, ()) = tokio::join!(login, fake);
    assert_eq!(
        outcome,
        LoginOutcome::Succeeded(CliSignIn::SignedIn {
            method: CliAuthMethod::Subscription
        })
    );
}
