#[path = "support/fake_login.rs"]
mod fake_login;

use serde_json::json;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use zeal_agents::login::{
    LoginContext, LoginOutcome, LoginProgress, ModelListError, parse_claude_auth_status,
    parse_cli_version, parse_codex_account_read_result, probe_cli, run_claude_models_protocol,
    run_codex_login_protocol, run_codex_probe_protocol, sign_in, sign_out, terminal_command,
    url_host, validate_login_url,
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
        (
            include_str!("fixtures/claude_auth_status_signed_out.json"),
            CliSignIn::SignedOut,
        ),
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
fn cli_version_accepts_only_a_short_version() {
    assert_eq!(parse_cli_version("2.1.358"), Some("2.1.358".to_string()));
    assert_eq!(
        parse_cli_version("0.40.0-alpha.1+x"),
        Some("0.40.0-alpha.1+x".to_string())
    );
    let long = "1".repeat(200);
    for bad in ["", "/home/example/bin", "v2.0", "2.0 (Claude Code)", &long] {
        assert_eq!(parse_cli_version(bad), None, "accepted {bad:?}");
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
        terminal_command(
            BackendKind::Claude,
            ProviderLoginMethod::Browser,
            None,
            None
        ),
        "claude auth login"
    );
    let custom_claude = terminal_command(
        BackendKind::Claude,
        ProviderLoginMethod::Browser,
        Some(r"C:\Program Files\Claude\claude.exe"),
        None,
    );
    assert!(custom_claude.contains(r"C:\Program Files\Claude\claude.exe"));
    assert!(custom_claude.ends_with(" auth login"));
    let custom_claude_logout = zeal_agents::login::logout_terminal_command(
        BackendKind::Claude,
        Some(r"C:\Program Files\Claude\claude.exe"),
        None,
    );
    assert!(custom_claude_logout.contains(r"C:\Program Files\Claude\claude.exe"));
    assert!(custom_claude_logout.ends_with(" auth logout"));
    assert_eq!(
        terminal_command(BackendKind::Codex, ProviderLoginMethod::Browser, None, None),
        "codex login"
    );
    assert_eq!(
        terminal_command(
            BackendKind::Codex,
            ProviderLoginMethod::DeviceCode,
            None,
            None
        ),
        "codex login --device-auth"
    );
    let custom = terminal_command(
        BackendKind::Codex,
        ProviderLoginMethod::Browser,
        Some(r"C:\Program Files\Codex\codex.exe"),
        None,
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
            None,
        ),
        r"& 'C:\$x\it''s\codex.exe' login"
    );

    let claude_dir = std::path::Path::new(r"C:\Users\me\.claude-work");
    let codex_dir = std::path::Path::new(r"C:\Users\me\.codex-work");
    #[cfg(windows)]
    {
        assert_eq!(
            terminal_command(
                BackendKind::Claude,
                ProviderLoginMethod::Browser,
                None,
                Some(claude_dir),
            ),
            r"$old = $env:CLAUDE_CONFIG_DIR; try { $env:CLAUDE_CONFIG_DIR = 'C:\Users\me\.claude-work'; claude auth login } finally { $env:CLAUDE_CONFIG_DIR = $old }"
        );
        assert_eq!(
            zeal_agents::login::logout_terminal_command(BackendKind::Codex, None, Some(codex_dir),),
            r"$old = $env:CODEX_HOME; try { $env:CODEX_HOME = 'C:\Users\me\.codex-work'; codex logout } finally { $env:CODEX_HOME = $old }"
        );
    }
    #[cfg(not(windows))]
    {
        assert_eq!(
            terminal_command(
                BackendKind::Claude,
                ProviderLoginMethod::Browser,
                None,
                Some(claude_dir),
            ),
            r"CLAUDE_CONFIG_DIR='C:\Users\me\.claude-work' claude auth login"
        );
        assert_eq!(
            zeal_agents::login::logout_terminal_command(BackendKind::Codex, None, Some(codex_dir),),
            r"CODEX_HOME='C:\Users\me\.codex-work' codex logout"
        );
    }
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

    // Account read fixture (ends in EOF before model/list)
    {
        let (mut server_out, client_in) = tokio::io::duplex(8192);
        let (client_out, _server_in) = tokio::io::duplex(8192);
        let fixture = include_str!("fixtures/codex_account_read.ndjson");
        server_out.write_all(fixture.as_bytes()).await.unwrap();
        drop(server_out);

        let probe = run_codex_probe_protocol(
            BufReader::new(client_in),
            client_out,
            Duration::from_secs(5),
            |_, _| {},
        )
        .await;
        assert_eq!(
            probe.sign_in,
            CliSignIn::SignedIn {
                method: CliAuthMethod::Subscription
            }
        );
        assert!(probe.account.is_some());
        assert_eq!(probe.version.as_deref(), Some("0.180.0"));
        let debug = format!("{probe:?}");
        assert!(!debug.contains("/home/example"), "{debug}");
        assert!(!debug.contains("person@example.test"), "{debug}");
        assert_eq!(probe.models, Some(Err(ModelListError::Failed)));
    }
}

#[tokio::test]
async fn codex_model_list_pagination_fixture_and_error_cases() {
    // Paginated fixture with hidden entry, id != model, unrelated notification, and custom effort.
    {
        let (mut server_out, client_in) = tokio::io::duplex(16384);
        let (client_out, server_in) = tokio::io::duplex(16384);
        let fixture = include_str!("fixtures/codex_model_list.ndjson");
        server_out.write_all(fixture.as_bytes()).await.unwrap();
        drop(server_out);

        let probe = run_codex_probe_protocol(
            BufReader::new(client_in),
            client_out,
            Duration::from_secs(5),
            |_, _| {},
        )
        .await;
        assert_eq!(
            probe.sign_in,
            CliSignIn::SignedIn {
                method: CliAuthMethod::Subscription
            }
        );
        assert!(probe.account.is_some());
        let models = probe
            .models
            .expect("models asked")
            .expect("models succeeded");
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "gpt-9-future");
        assert_eq!(models[0].display_name, "GPT-9 Future");
        assert!(models[0].is_default);
        assert_eq!(models[0].reasoning_efforts, vec!["low", "high", "ultra"]);
        assert_eq!(models[0].default_reasoning_effort.as_deref(), Some("high"));
        assert_eq!(models[0].input_modalities, vec!["text", "image"]);
        assert_eq!(models[1].id, "gpt-5.4-mini");
        assert!(!models[1].is_default);

        // Verify the second model/list request carried the cursor from page 1.
        let mut lines = BufReader::new(server_in).lines();
        let mut requests = Vec::new();
        while let Ok(Some(line)) = lines.next_line().await {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) {
                requests.push(v);
            }
        }
        let model_reqs: Vec<_> = requests
            .iter()
            .filter(|r| r.get("method").and_then(|m| m.as_str()) == Some("model/list"))
            .collect();
        assert_eq!(model_reqs.len(), 2);
        assert_eq!(model_reqs[0]["params"], json!({}));
        assert_eq!(
            model_reqs[1]["params"],
            json!({ "cursor": "page-2-cursor" })
        );
    }

    // Inline error and signed-out cases.
    let init = r#"{"jsonrpc":"2.0","id":1,"result":{}}"#;
    let signed_in = r#"{"jsonrpc":"2.0","id":2,"result":{"account":{"type":"chatgpt","email":"a@example.test"},"requiresOpenaiAuth":true}}"#;
    let signed_out =
        r#"{"jsonrpc":"2.0","id":2,"result":{"account":null,"requiresOpenaiAuth":true}}"#;

    type ModelListCase = (
        &'static str,
        String,
        CliSignIn,
        Option<Result<(), ModelListError>>,
        bool,
    );
    let cases: &[ModelListCase] = &[
        (
            "method not found",
            format!(
                "{init}\n{signed_in}\n{{\"jsonrpc\":\"2.0\",\"id\":3,\"error\":{{\"code\":-32601,\"message\":\"method not found\"}}}}\n"
            ),
            CliSignIn::SignedIn {
                method: CliAuthMethod::Subscription,
            },
            Some(Err(ModelListError::Unsupported)),
            true,
        ),
        (
            "unknown variant on older app-server",
            format!(
                "{init}\n{signed_in}\n{{\"jsonrpc\":\"2.0\",\"id\":3,\"error\":{{\"code\":-32600,\"message\":\"unknown variant `model/list`\"}}}}\n"
            ),
            CliSignIn::SignedIn {
                method: CliAuthMethod::Subscription,
            },
            Some(Err(ModelListError::Unsupported)),
            true,
        ),
        (
            "generic rpc error",
            format!(
                "{init}\n{signed_in}\n{{\"jsonrpc\":\"2.0\",\"id\":3,\"error\":{{\"code\":-32000,\"message\":\"internal\"}}}}\n"
            ),
            CliSignIn::SignedIn {
                method: CliAuthMethod::Subscription,
            },
            Some(Err(ModelListError::Failed)),
            true,
        ),
        (
            "eof before model/list reply",
            format!("{init}\n{signed_in}\n"),
            CliSignIn::SignedIn {
                method: CliAuthMethod::Subscription,
            },
            Some(Err(ModelListError::Failed)),
            true,
        ),
        (
            "repeated cursor",
            format!(
                "{init}\n{signed_in}\n\
                 {{\"jsonrpc\":\"2.0\",\"id\":3,\"result\":{{\"data\":[],\"nextCursor\":\"loop\"}}}}\n\
                 {{\"jsonrpc\":\"2.0\",\"id\":4,\"result\":{{\"data\":[],\"nextCursor\":\"loop\"}}}}\n"
            ),
            CliSignIn::SignedIn {
                method: CliAuthMethod::Subscription,
            },
            Some(Err(ModelListError::Failed)),
            true,
        ),
        (
            "signed out skips model/list",
            format!("{init}\n{signed_out}\n"),
            CliSignIn::SignedOut,
            None,
            false,
        ),
    ];

    for (name, script, expected_sign_in, expected_models, expect_model_req) in cases {
        let (mut server_out, client_in) = tokio::io::duplex(8192);
        let (client_out, server_in) = tokio::io::duplex(8192);
        server_out.write_all(script.as_bytes()).await.unwrap();
        drop(server_out);

        let probe = run_codex_probe_protocol(
            BufReader::new(client_in),
            client_out,
            Duration::from_secs(5),
            |_, _| {},
        )
        .await;
        assert_eq!(probe.sign_in, *expected_sign_in, "case: {name}");
        assert_eq!(
            probe
                .models
                .as_ref()
                .map(|r| r.as_ref().map(|_| ()).map_err(|e| *e)),
            *expected_models,
            "case: {name}"
        );

        let mut lines = BufReader::new(server_in).lines();
        let mut saw_model_list = false;
        while let Ok(Some(line)) = lines.next_line().await {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&line)
                && v.get("method").and_then(|m| m.as_str()) == Some("model/list")
            {
                saw_model_list = true;
            }
        }
        assert_eq!(saw_model_list, *expect_model_req, "case: {name}");
    }
}

#[tokio::test(start_paused = true)]
async fn slow_model_list_does_not_hold_back_the_sign_in_state() {
    let (mut server_out, client_in) = tokio::io::duplex(8192);
    let (client_out, _server_in) = tokio::io::duplex(8192);
    let fixture = include_str!("fixtures/codex_account_read.ndjson");
    server_out.write_all(fixture.as_bytes()).await.unwrap();

    // `server_out` stays open, so the model list never answers.
    let started = tokio::time::Instant::now();
    let mut reported = None;
    let probe = run_codex_probe_protocol(
        BufReader::new(client_in),
        client_out,
        Duration::from_secs(5),
        |sign_in, _| reported = Some((sign_in, started.elapsed())),
    )
    .await;
    assert_eq!(reported, Some((probe.sign_in, Duration::ZERO)));
    assert_eq!(probe.models, Some(Err(ModelListError::Failed)));
}

#[tokio::test]
async fn claude_model_list_fixture_and_error_cases() {
    // Sanitized initialize fixture with preceding system hook line.
    {
        let (mut server_out, client_in) = tokio::io::duplex(16384);
        let (client_out, server_in) = tokio::io::duplex(16384);
        let fixture = include_str!("fixtures/claude_initialize.ndjson");
        server_out.write_all(fixture.as_bytes()).await.unwrap();
        drop(server_out);

        let models = run_claude_models_protocol(
            BufReader::new(client_in),
            client_out,
            Duration::from_secs(5),
        )
        .await
        .expect("fixture models");

        assert_eq!(models.len(), 4);
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["default", "opus", "sonnet[1m]", "claude-future-9"]
        );
        assert_eq!(models[0].display_name, "Default (recommended)");
        assert!(models[0].is_default);
        assert_eq!(
            models[0].reasoning_efforts,
            vec!["low", "medium", "high", "xhigh", "max"]
        );
        assert_eq!(models[1].display_name, "Opus 9");
        assert!(!models[1].is_default);
        assert_eq!(models[1].reasoning_efforts, vec!["low", "high"]);
        assert_eq!(models[2].display_name, "Sonnet 9 (1M)");
        assert!(!models[2].is_default);
        assert!(models[2].reasoning_efforts.is_empty());
        assert_eq!(models[3].display_name, "Future 9");
        assert!(!models[3].is_default);

        // Verify exactly one line was written, it is the initialize request, and no user prompt.
        let mut lines = BufReader::new(server_in).lines();
        let mut sent = Vec::new();
        while let Ok(Some(line)) = lines.next_line().await {
            if !line.trim().is_empty() {
                sent.push(serde_json::from_str::<serde_json::Value>(&line).expect("json"));
            }
        }
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["type"], "control_request");
        assert_eq!(sent[0]["request_id"], "zeal-models");
        assert_eq!(sent[0]["request"]["subtype"], "initialize");
        assert!(sent.iter().all(|m| m["type"] != "user"));
    }

    let cases: &[(&str, &str, Result<usize, ModelListError>)] = &[
        (
            "success without models array is Unsupported",
            "{\"type\":\"control_response\",\"response\":{\"subtype\":\"success\",\"request_id\":\"zeal-models\",\"response\":{\"commands\":[]}}}\n",
            Err(ModelListError::Unsupported),
        ),
        (
            "unsupported_request error_code is Unsupported",
            "{\"type\":\"control_response\",\"response\":{\"subtype\":\"error\",\"request_id\":\"zeal-models\",\"error\":\"Unsupported control request subtype: initialize\",\"error_code\":\"unsupported_request\"}}\n",
            Err(ModelListError::Unsupported),
        ),
        (
            "other error is Failed",
            "{\"type\":\"control_response\",\"response\":{\"subtype\":\"error\",\"request_id\":\"zeal-models\",\"error\":\"internal failure\"}}\n",
            Err(ModelListError::Failed),
        ),
        ("end of stream is Failed", "", Err(ModelListError::Failed)),
        (
            "empty models array is Ok(empty)",
            "{\"type\":\"control_response\",\"response\":{\"subtype\":\"success\",\"request_id\":\"zeal-models\",\"response\":{\"models\":[]}}}\n",
            Ok(0),
        ),
        (
            "other request_id is skipped before matching reply",
            "{\"type\":\"control_response\",\"response\":{\"subtype\":\"error\",\"request_id\":\"other-id\",\"error\":\"ignore\"}}\n\
             {\"type\":\"control_response\",\"response\":{\"subtype\":\"success\",\"request_id\":\"zeal-models\",\"response\":{\"models\":[{\"value\":\"opus\",\"displayName\":\"Opus\"}]}}}\n",
            Ok(1),
        ),
    ];

    for (name, script, expected) in cases {
        let (mut server_out, client_in) = tokio::io::duplex(8192);
        let (client_out, _server_in) = tokio::io::duplex(8192);
        server_out.write_all(script.as_bytes()).await.unwrap();
        drop(server_out);

        let res = run_claude_models_protocol(
            BufReader::new(client_in),
            client_out,
            Duration::from_secs(5),
        )
        .await;
        assert_eq!(res.map(|v| v.len()), *expected, "case: {name}");
    }
}

#[tokio::test]
async fn fake_cli_claude_exit_1_with_and_without_json_and_sign_out() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let log = dir.path().join("log.jsonl");
    let state = dir.path().join("state.txt");
    let models_file = dir.path().join("models.json");

    let ctx = LoginContext {
        excluded_roots: vec![ws],
        working_dir: dir.path().to_path_buf(),
        config_dir: None,
        on_spawn: None,
        on_exit: None,
    };

    // Exit 1 WITH valid JSON (`loggedIn: false`) => SignedOut, models None, no model process spawned.
    std::fs::write(&state, "signed_out").unwrap();
    let prog = fake_login::claude_program(
        "claude_signed_out",
        &log,
        &[("state", state.display().to_string())],
    );
    let signed_out_probe = probe_cli(BackendKind::Claude, &prog, &ctx, |_, _| {}).await;
    assert_eq!(signed_out_probe.sign_in, CliSignIn::SignedOut);
    assert_eq!(signed_out_probe.version.as_deref(), Some("2.1.358"));
    assert_eq!(signed_out_probe.models, None);
    assert!(
        !fake_login::read_log(&log)
            .iter()
            .any(|e| e["is_claude_models"] == true),
        "signed-out probe must not spawn the model process"
    );

    // Exit 1 WITHOUT valid JSON => Unknown, models Failed.
    std::fs::write(&state, "unknown").unwrap();
    let unknown_probe = probe_cli(BackendKind::Claude, &prog, &ctx, |_, _| {}).await;
    assert_eq!(unknown_probe.sign_in, CliSignIn::Unknown);
    assert_eq!(unknown_probe.models, Some(Err(ModelListError::Failed)));

    // Signed in: models arrive, account hash is set, and changing loginExpiresAt keeps the hash.
    std::fs::write(&state, "signed_in").unwrap();
    std::fs::write(
        &models_file,
        json!({
            "email": fake_login::FAKE_EMAIL,
            "loginExpiresAt": "2026-12-30T01:00:00Z",
            "models": [
                { "value": "default", "displayName": "Default", "supportedEffortLevels": ["low", "high"] },
                { "value": "opus", "displayName": "Opus 9", "supportedEffortLevels": ["low", "high"] }
            ]
        })
        .to_string(),
    )
    .unwrap();
    let signed_in_prog = fake_login::claude_program(
        "claude_ok",
        &log,
        &[
            ("state", state.display().to_string()),
            ("models", models_file.display().to_string()),
        ],
    );
    let probe_a = probe_cli(BackendKind::Claude, &signed_in_prog, &ctx, |_, _| {}).await;
    assert_eq!(
        probe_a.sign_in,
        CliSignIn::SignedIn {
            method: CliAuthMethod::Subscription
        }
    );
    assert!(probe_a.account.is_some());
    let models_a = probe_a
        .models
        .expect("models requested")
        .expect("models ok");
    assert_eq!(models_a.len(), 2);
    assert_eq!(models_a[1].id, "opus");

    std::fs::write(
        &models_file,
        json!({
            "email": fake_login::FAKE_EMAIL,
            "loginExpiresAt": "2026-12-31T23:59:59Z",
            "models": [
                { "value": "opus", "displayName": "Opus 9" }
            ]
        })
        .to_string(),
    )
    .unwrap();
    let probe_b = probe_cli(BackendKind::Claude, &signed_in_prog, &ctx, |_, _| {}).await;
    assert_eq!(
        probe_b.account, probe_a.account,
        "changing only loginExpiresAt must not change the account hash"
    );

    // Older CLI rejecting `--safe-mode` => Unsupported.
    let old_prog = fake_login::claude_program(
        "claude_old",
        &log,
        &[("state", state.display().to_string())],
    );
    let old_probe = probe_cli(BackendKind::Claude, &old_prog, &ctx, |_, _| {}).await;
    assert_eq!(
        old_probe.sign_in,
        CliSignIn::SignedIn {
            method: CliAuthMethod::Subscription
        }
    );
    assert_eq!(old_probe.models, Some(Err(ModelListError::Unsupported)));

    // Without `--safe-mode` the user's hooks would run, so no probe may omit it or retry without it.
    let model_runs: Vec<_> = fake_login::read_log(&log)
        .into_iter()
        .filter(|e| e["is_claude_models"] == true)
        .collect();
    assert_eq!(model_runs.len(), 3);
    assert!(model_runs.iter().all(|e| e["safe_mode"] == true));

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
        config_dir: None,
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

#[tokio::test]
async fn a_cli_that_rejects_what_zeal_needs_is_incompatible_and_a_silent_one_is_not() {
    let dir = tempfile::tempdir().expect("temp dir");
    let log = dir.path().join("fake.jsonl");
    let ctx = LoginContext {
        excluded_roots: Vec::new(),
        working_dir: dir.path().to_path_buf(),
        config_dir: None,
        on_spawn: None,
        on_exit: None,
    };

    let mut old_codex = fake_login::codex_program("codex_old", &log, &[]);
    old_codex.extra_args.push("--".to_string());
    let probe = probe_cli(BackendKind::Codex, &old_codex, &ctx, |_, _| {}).await;
    assert!(probe.incompatible);
    assert_eq!(probe.version.as_deref(), Some("0.40.0"));

    // Real old releases exit successfully or wait for input instead of failing.
    let mut prompting = fake_login::codex_program("codex_old_prompt", &log, &[]);
    prompting.extra_args.push("--".to_string());
    let probe = probe_cli(BackendKind::Codex, &prompting, &ctx, |_, _| {}).await;
    assert!(probe.incompatible);
    assert_eq!(probe.version.as_deref(), Some("0.40.0"));

    // A broken config also ends `app-server`, but an update would not help.
    let mut broken = fake_login::codex_program("codex_bad_config", &log, &[]);
    broken.extra_args.push("--".to_string());
    let probe = probe_cli(BackendKind::Codex, &broken, &ctx, |_, _| {}).await;
    assert!(!probe.incompatible);
    assert_eq!(probe.version.as_deref(), Some("0.180.0"));

    let old_claude = fake_login::claude_program("claude_no_auth", &log, &[]);
    let probe = probe_cli(BackendKind::Claude, &old_claude, &ctx, |_, _| {}).await;
    assert!(probe.incompatible);
    assert_eq!(probe.version.as_deref(), Some("2.1.358"));

    // No answer in time says nothing about the interface.
    let (_keep, silent) = tokio::io::duplex(64);
    let probe = run_codex_probe_protocol(
        BufReader::new(silent),
        tokio::io::sink(),
        Duration::from_millis(50),
        |_, _| {},
    )
    .await;
    assert!(!probe.incompatible);
}

#[tokio::test]
async fn codex_probe_masks_account_identity_and_parses_reported_quotas_without_inventing_empty_tracks()
 {
    use zeal_agents::login::{mask_account_identity, parse_codex_rate_limits};
    use zeal_protocol::ProviderQuotaStatus;

    assert_eq!(
        mask_account_identity("person@example.test").as_deref(),
        Some("p\u{2022}\u{2022}\u{2022}@example.test")
    );
    assert_eq!(
        mask_account_identity("a@example.test").as_deref(),
        Some("\u{2022}@example.test")
    );
    assert_eq!(mask_account_identity("   "), None);

    let (unknown, _) = parse_codex_rate_limits(&serde_json::json!({
        "rateLimits": {"secondary": {"usedPercent": 15}}
    }));
    assert!(unknown.is_empty());

    // Partial quota data: only primary window reported -> only 1 window returned, no empty Week track.
    let (partial_windows, partial_plan) = parse_codex_rate_limits(&serde_json::json!({
        "rateLimits": {
            "primary": { "usedPercent": 42.4, "windowDurationMins": 300, "resetsAt": 1_760_003_600 },
            "planType": "plus"
        }
    }));
    assert_eq!(partial_windows.len(), 1);
    assert_eq!(partial_windows[0].label, "Session");
    assert_eq!(partial_windows[0].used_percent, 42);
    assert_eq!(partial_windows[0].resets_at_unix, Some(1_760_003_600));
    assert_eq!(partial_plan.as_deref(), Some("ChatGPT Plus"));

    // Full Codex probe with account/rateLimits/read returning Session + Week windows.
    let stream = concat!(
        r#"{"jsonrpc":"2.0","id":1,"result":{"userAgent":"codex-cli/0.180.0"}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":2,"result":{"account":{"type":"chatgpt","email":"secret.user@example.test","planType":"plus"},"requiresOpenaiAuth":true}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":3,"result":{"data":[],"nextCursor":null}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":100,"result":{"rateLimits":{"primary":{"usedPercent":60,"windowDurationMins":300,"resetsAt":1760003600},"secondary":{"usedPercent":25,"windowDurationMins":10080,"resetsAt":1760500000}}}}"#,
        "\n"
    );
    let probe = run_codex_probe_protocol(
        BufReader::new(stream.as_bytes()),
        tokio::io::sink(),
        Duration::from_secs(2),
        |_, _| {},
    )
    .await;
    assert_eq!(probe.accounts.len(), 1);
    let acc = &probe.accounts[0];
    assert_eq!(
        acc.masked_identity,
        "s\u{2022}\u{2022}\u{2022}@example.test"
    );
    assert!(!acc.masked_identity.contains("secret.user@example.test"));
    assert_eq!(acc.plan.as_deref(), Some("ChatGPT Plus"));
    assert!(acc.in_use);
    assert_eq!(acc.quota_status, ProviderQuotaStatus::Reported);
    assert_eq!(acc.quota_windows.len(), 2);
    assert_eq!(acc.quota_windows[0].label, "Session");
    assert_eq!(acc.quota_windows[0].used_percent, 60);
    assert_eq!(acc.quota_windows[1].label, "Week");
    assert_eq!(acc.quota_windows[1].used_percent, 25);

    // Unsupported account/rateLimits/read -> Unavailable with zero windows.
    let no_limits = concat!(
        r#"{"jsonrpc":"2.0","id":1,"result":{"userAgent":"codex-cli/0.180.0"}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":2,"result":{"account":{"type":"chatgpt","email":"secret.user@example.test","planType":"pro"},"requiresOpenaiAuth":true}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":3,"result":{"data":[],"nextCursor":null}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":100,"error":{"code":-32601,"message":"method not found"}}"#,
        "\n"
    );
    let probe_no_limits = run_codex_probe_protocol(
        BufReader::new(no_limits.as_bytes()),
        tokio::io::sink(),
        Duration::from_secs(2),
        |_, _| {},
    )
    .await;
    assert_eq!(probe_no_limits.accounts.len(), 1);
    assert_eq!(
        probe_no_limits.accounts[0].quota_status,
        ProviderQuotaStatus::Unavailable
    );
    assert!(probe_no_limits.accounts[0].quota_windows.is_empty());
}
