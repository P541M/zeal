//! Integration tests for MCP stdio client behavior.

#[path = "support/fake_mcp.rs"]
mod fake_mcp;

use serde_json::json;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use zeal_mcp::{
    Limits, ManagerHooks, McpError, McpManager, McpServerConfig, Origin, Resolver, ServerSpec,
    ValueRef, build_child_env,
};
use zeal_protocol::{McpServerState, SandboxMode};
use zeal_sandbox::{SandboxPolicy, clean_temp_path};

fn test_limits() -> Limits {
    Limits {
        start_timeout: Duration::from_secs(10),
        probe_timeout: Duration::from_millis(400),
        call_timeout: Duration::from_secs(5),
        max_call_timeout: Duration::from_secs(60),
        shutdown_timeout: Duration::from_secs(2),
        idle_timeout: Duration::from_secs(60),
        max_message_bytes: 64 * 1024,
        max_non_json_lines: 100,
        max_tool_list_pages: 20,
        max_failed_starts: 3,
    }
}

fn empty_resolver() -> Resolver {
    Arc::new(|vref| Err(format!("missing {vref}")))
}

fn stdio_spec(name: &str, scenario: &str, log: &Path, ws: &Path) -> ServerSpec {
    ServerSpec {
        name: name.to_string(),
        config: McpServerConfig {
            command: fake_mcp::command(scenario, log),
            ..Default::default()
        },
        origin: Origin::Global,
        workspace_root: ws.to_path_buf(),
        cwd: ws.to_path_buf(),
        sandbox_policy: None,
    }
}

/// A server that starts after the probe's time answers the probe and `initialize` in one go.
#[tokio::test]
async fn a_late_answer_to_the_probe_counts_more_than_the_legacy_handshake() {
    let ws = TempDir::new().expect("ws");
    let log_dir = TempDir::new().expect("logs");
    let mut limits = test_limits();
    limits.probe_timeout = Duration::from_millis(1);
    let mgr = McpManager::new(ManagerHooks::default(), empty_resolver(), limits);

    // The answers race, so one server alone would prove little.
    let specs = (0..8)
        .map(|index| {
            let name = format!("late-{index}");
            let log = log_dir.path().join(format!("{name}.jsonl"));
            stdio_spec(&name, "modern", &log, ws.path())
        })
        .collect();
    let statuses = tokio::time::timeout(
        Duration::from_secs(20),
        mgr.ensure(ws.path(), specs, Duration::from_secs(15)),
    )
    .await
    .expect("ensure timeout");
    assert_eq!(statuses.len(), 8);
    for status in statuses {
        assert_eq!(
            status.state,
            McpServerState::Ready,
            "{}: {:?}",
            status.name,
            status.detail
        );
    }
    mgr.shutdown().await;
}

#[tokio::test]
async fn modern_and_legacy_servers_list_and_call() {
    let ws = TempDir::new().expect("ws");
    let log_dir = TempDir::new().expect("logs");
    let mgr = McpManager::new(ManagerHooks::default(), empty_resolver(), test_limits());

    for scenario in ["modern", "legacy", "silent_probe", "modern_slow_start"] {
        let log = log_dir.path().join(format!("{scenario}.jsonl"));
        let spec = stdio_spec(scenario, scenario, &log, ws.path());
        let statuses = tokio::time::timeout(
            Duration::from_secs(10),
            mgr.ensure(ws.path(), vec![spec], Duration::from_secs(8)),
        )
        .await
        .expect("ensure timeout");

        let st = statuses
            .iter()
            .find(|s| s.name == scenario)
            .expect("status present");
        assert_eq!(
            st.state,
            McpServerState::Ready,
            "scenario {scenario} not ready: {:?}",
            st.detail
        );
        assert_eq!(st.tools.len(), 1, "scenario {scenario} tools");
        assert_eq!(st.tools[0].name, "echo");
        assert!(!st.tools[0].declared_write);

        let cancel = CancellationToken::new();
        let res = tokio::time::timeout(
            Duration::from_secs(5),
            mgr.call(
                ws.path(),
                scenario,
                "echo",
                json!({"text": "hello"}),
                &cancel,
            ),
        )
        .await
        .expect("call timeout")
        .expect("call ok");
        assert_eq!(res.text, "echo:hello");
        assert!(!res.is_error);
    }

    // Also verify paginated tools/list (`many_tools` scenario).
    let many_log = log_dir.path().join("many_tools.jsonl");
    let many_spec = stdio_spec("many", "many_tools", &many_log, ws.path());
    let statuses = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.ensure(ws.path(), vec![many_spec], Duration::from_secs(8)),
    )
    .await
    .expect("ensure many");
    assert_eq!(statuses[0].state, McpServerState::Ready);
    let names: Vec<&str> = statuses[0].tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, vec!["tool_1", "tool_2", "tool_3"]);

    mgr.shutdown().await;
}

#[tokio::test]
async fn noise_is_skipped_and_garbage_stops_the_server() {
    let ws = TempDir::new().expect("ws");
    let log_dir = TempDir::new().expect("logs");
    let mgr = McpManager::new(ManagerHooks::default(), empty_resolver(), test_limits());

    let noise_log = log_dir.path().join("noise.jsonl");
    let noise_spec = stdio_spec("noise", "noise", &noise_log, ws.path());
    let statuses = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.ensure(ws.path(), vec![noise_spec], Duration::from_secs(8)),
    )
    .await
    .expect("ensure noise");
    assert_eq!(statuses[0].state, McpServerState::Ready);

    let cancel = CancellationToken::new();
    let res = tokio::time::timeout(
        Duration::from_secs(5),
        mgr.call(ws.path(), "noise", "echo", json!({"text": "ok"}), &cancel),
    )
    .await
    .expect("call noise")
    .expect("noise call succeeds");
    assert_eq!(res.text, "echo:ok");

    let garbage_log = log_dir.path().join("garbage.jsonl");
    let garbage_spec = stdio_spec("garbage", "garbage", &garbage_log, ws.path());
    let statuses = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.ensure(ws.path(), vec![garbage_spec], Duration::from_secs(8)),
    )
    .await
    .expect("ensure garbage");
    assert_eq!(statuses[0].state, McpServerState::Failed);

    mgr.shutdown().await;
}

#[tokio::test]
async fn oversized_message_ends_the_call_not_the_process() {
    let ws = TempDir::new().expect("ws");
    let log_dir = TempDir::new().expect("logs");
    let mut limits = test_limits();
    limits.max_message_bytes = 8 * 1024;
    let mgr = McpManager::new(ManagerHooks::default(), empty_resolver(), limits);

    let log = log_dir.path().join("oversized.jsonl");
    let spec = stdio_spec("oversized", "oversized", &log, ws.path());
    let statuses = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.ensure(ws.path(), vec![spec], Duration::from_secs(8)),
    )
    .await
    .expect("ensure");
    assert_eq!(statuses[0].state, McpServerState::Ready);

    let cancel = CancellationToken::new();
    let err = tokio::time::timeout(
        Duration::from_secs(5),
        mgr.call(
            ws.path(),
            "oversized",
            "echo",
            json!({"bytes": 32768}),
            &cancel,
        ),
    )
    .await
    .expect("oversized call timeout")
    .expect_err("oversized call must error");
    let msg = err.to_string().to_ascii_lowercase();
    assert!(
        msg.contains("size") || msg.contains("oversized") || msg.contains("limit"),
        "unexpected error: {err}"
    );
    assert!(
        msg.contains("may have run"),
        "error should note call may have run: {err}"
    );

    // Also if the message shows the ID of something else first.
    let nested = json!({ "nested_id": true });
    let err = tokio::time::timeout(
        Duration::from_secs(5),
        mgr.call(ws.path(), "oversized", "echo", nested, &cancel),
    )
    .await
    .expect("oversized call timeout")
    .expect_err("oversized call must error");
    assert!(err.to_string().contains("oversized"), "{err}");

    // The server process is still alive and serves the next call.
    let res = tokio::time::timeout(
        Duration::from_secs(5),
        mgr.call(
            ws.path(),
            "oversized",
            "echo",
            json!({"text": "after"}),
            &cancel,
        ),
    )
    .await
    .expect("second call timeout")
    .expect("second call succeeds");
    assert_eq!(res.text, "echo:after");

    let starts = fake_mcp::read_log(&log)
        .into_iter()
        .filter(|e| e["event"] == "start")
        .count();
    assert_eq!(starts, 1, "process must not have restarted");

    mgr.shutdown().await;
}

#[tokio::test]
async fn a_server_that_floods_with_requests_is_stopped() {
    let ws = TempDir::new().expect("ws");
    let log_dir = TempDir::new().expect("logs");
    let mut limits = test_limits();
    limits.call_timeout = Duration::from_secs(20);
    let mgr = McpManager::new(ManagerHooks::default(), empty_resolver(), limits);
    let log = log_dir.path().join("flood.jsonl");
    let spec = stdio_spec("flood", "flood", &log, ws.path());
    let statuses = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.ensure(ws.path(), vec![spec], Duration::from_secs(8)),
    )
    .await
    .expect("ensure");
    assert_eq!(statuses[0].state, McpServerState::Ready);

    let cancel = CancellationToken::new();
    let err = tokio::time::timeout(
        Duration::from_secs(30),
        mgr.call(ws.path(), "flood", "echo", json!({}), &cancel),
    )
    .await
    .expect("call returns")
    .expect_err("call fails");
    assert!(err.to_string().contains("does not read"), "{err}");
    mgr.shutdown().await;
}

#[tokio::test]
async fn crash_during_a_call_is_an_error_that_says_it_may_have_run() {
    let ws = TempDir::new().expect("ws");
    let log_dir = TempDir::new().expect("logs");
    let mgr = McpManager::new(ManagerHooks::default(), empty_resolver(), test_limits());

    let log = log_dir.path().join("crash.jsonl");
    let spec = stdio_spec("crash", "crash_on_call", &log, ws.path());
    let statuses = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.ensure(ws.path(), vec![spec], Duration::from_secs(8)),
    )
    .await
    .expect("ensure");
    assert_eq!(statuses[0].state, McpServerState::Ready);

    let cancel = CancellationToken::new();
    let err = tokio::time::timeout(
        Duration::from_secs(5),
        mgr.call(ws.path(), "crash", "echo", json!({"text": "boom"}), &cancel),
    )
    .await
    .expect("call timeout")
    .expect_err("crash must return error");
    assert!(
        err.to_string()
            .to_ascii_lowercase()
            .contains("may have run"),
        "error must say call may have run: {err}"
    );

    let calls = fake_mcp::read_log(&log)
        .into_iter()
        .filter(|e| e["event"] == "message" && e["method"] == "tools/call")
        .count();
    assert_eq!(calls, 1, "must not auto-retry crashed call");

    mgr.shutdown().await;
}

#[tokio::test]
async fn hanging_call_times_out_and_the_server_is_stopped() {
    let ws = TempDir::new().expect("ws");
    let log_dir = TempDir::new().expect("logs");
    let (exit_tx, mut exit_rx) = tokio::sync::mpsc::unbounded_channel::<u32>();
    let hooks = ManagerHooks {
        on_spawn: Arc::new(|_| {}),
        on_exit: Arc::new(move |pid| {
            let _ = exit_tx.send(pid);
        }),
        tools_changed: Arc::new(|_| {}),
    };
    let mut limits = test_limits();
    limits.call_timeout = Duration::from_millis(300);
    let mgr = McpManager::new(hooks, empty_resolver(), limits);

    let log = log_dir.path().join("hang.jsonl");
    let spec = stdio_spec("hang", "hang", &log, ws.path());
    let statuses = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.ensure(ws.path(), vec![spec], Duration::from_secs(8)),
    )
    .await
    .expect("ensure");
    assert_eq!(statuses[0].state, McpServerState::Ready);

    let cancel = CancellationToken::new();
    let err = tokio::time::timeout(
        Duration::from_secs(5),
        mgr.call(ws.path(), "hang", "echo", json!({"hang": true}), &cancel),
    )
    .await
    .expect("outer timeout")
    .expect_err("hanging call must time out");
    assert_eq!(err, McpError::Timeout);

    // Server process must be stopped after timeout.
    tokio::time::timeout(Duration::from_secs(5), exit_rx.recv())
        .await
        .expect("on_exit timeout")
        .expect("on_exit pid");

    mgr.shutdown().await;
}

#[tokio::test]
async fn cancel_returns_at_once_and_notifies() {
    let ws = TempDir::new().expect("ws");
    let log_dir = TempDir::new().expect("logs");
    let mgr = McpManager::new(ManagerHooks::default(), empty_resolver(), test_limits());

    let log = log_dir.path().join("cancel.jsonl");
    let spec = stdio_spec("hang", "hang", &log, ws.path());
    let statuses = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.ensure(ws.path(), vec![spec], Duration::from_secs(8)),
    )
    .await
    .expect("ensure");
    assert_eq!(statuses[0].state, McpServerState::Ready);

    let cancel = CancellationToken::new();
    let cancel_clone = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        cancel_clone.cancel();
    });

    let started = Instant::now();
    let err = tokio::time::timeout(
        Duration::from_secs(5),
        mgr.call(ws.path(), "hang", "echo", json!({"hang": true}), &cancel),
    )
    .await
    .expect("outer timeout")
    .expect_err("cancelled call must return Cancelled");
    assert_eq!(err, McpError::Cancelled);
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "cancel took too long: {:?}",
        started.elapsed()
    );

    // The server stays running and handles the next call.
    let next_cancel = CancellationToken::new();
    let res = tokio::time::timeout(
        Duration::from_secs(5),
        mgr.call(
            ws.path(),
            "hang",
            "echo",
            json!({"hang": false, "text": "still-alive"}),
            &next_cancel,
        ),
    )
    .await
    .expect("second call timeout")
    .expect("second call succeeds");
    assert_eq!(res.text, "echo:still-alive");

    let entries = fake_mcp::read_log(&log);
    assert!(
        entries
            .iter()
            .any(|e| e["event"] == "message" && e["method"] == "notifications/cancelled"),
        "expected notifications/cancelled in log: {entries:?}"
    );

    mgr.shutdown().await;
}

#[tokio::test]
async fn server_requests_are_refused() {
    let ws = TempDir::new().expect("ws");
    let log_dir = TempDir::new().expect("logs");
    let mgr = McpManager::new(ManagerHooks::default(), empty_resolver(), test_limits());

    let log = log_dir.path().join("asks.jsonl");
    let spec = stdio_spec("asks", "asks_user", &log, ws.path());
    let statuses = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.ensure(ws.path(), vec![spec], Duration::from_secs(8)),
    )
    .await
    .expect("ensure");
    assert_eq!(statuses[0].state, McpServerState::Ready);

    let cancel = CancellationToken::new();
    let err = tokio::time::timeout(
        Duration::from_secs(5),
        mgr.call(ws.path(), "asks", "echo", json!({}), &cancel),
    )
    .await
    .expect("call timeout")
    .expect_err("elicitation call must fail");
    assert!(!err.to_string().is_empty());

    let entries = fake_mcp::read_log(&log);
    assert!(
        entries.iter().any(|e| {
            e["event"] == "elicitation_reply"
                && e.pointer("/response/error/code").and_then(|v| v.as_i64()) == Some(-32601)
        }),
        "expected -32601 reply to elicitation/create in log: {entries:?}"
    );

    // Also test stateless resultType: input_required -> McpError::Rejected.
    let err2 = tokio::time::timeout(
        Duration::from_secs(5),
        mgr.call(
            ws.path(),
            "asks",
            "echo",
            json!({"mode": "input_required"}),
            &cancel,
        ),
    )
    .await
    .expect("input_required timeout")
    .expect_err("input_required must be rejected");
    assert!(
        matches!(err2, McpError::Rejected(_)),
        "expected Rejected, got {err2:?}"
    );

    mgr.shutdown().await;
}

#[tokio::test]
async fn secrets_never_leave() {
    let ws = TempDir::new().expect("ws");
    let log_dir = TempDir::new().expect("logs");
    let secret_val = "topsecret-mcp-value-987654321";

    let resolver: Resolver = Arc::new(move |vref| match vref {
        ValueRef::Secret(name) if name == "my-secret" => Ok(secret_val.to_string()),
        other => Err(format!("missing {other}")),
    });
    let mgr = McpManager::new(ManagerHooks::default(), resolver, test_limits());

    let log = log_dir.path().join("secret.jsonl");
    let spec = ServerSpec {
        name: "secret".to_string(),
        config: McpServerConfig {
            command: fake_mcp::command("echo_secret", &log),
            env_from: BTreeMap::from([(
                "MY_SECRET".to_string(),
                ValueRef::Secret("my-secret".to_string()),
            )]),
            ..Default::default()
        },
        origin: Origin::Global,
        workspace_root: ws.path().to_path_buf(),
        cwd: ws.path().to_path_buf(),
        sandbox_policy: None,
    };

    // Debug output of ServerSpec must never contain secrets.
    let spec_debug = format!("{spec:?}");
    assert!(!spec_debug.contains(secret_val));

    let statuses = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.ensure(ws.path(), vec![spec], Duration::from_secs(8)),
    )
    .await
    .expect("ensure");
    assert_eq!(statuses[0].state, McpServerState::Ready);

    let status_debug = format!("{statuses:?}");
    assert!(
        !status_debug.contains(secret_val),
        "status leaked secret: {status_debug}"
    );

    let cancel = CancellationToken::new();
    let res = tokio::time::timeout(
        Duration::from_secs(5),
        mgr.call(ws.path(), "secret", "return_secret", json!({}), &cancel),
    )
    .await
    .expect("return_secret timeout")
    .expect("return_secret ok");
    assert!(
        !res.text.contains(secret_val),
        "result leaked secret: {}",
        res.text
    );

    let err = tokio::time::timeout(
        Duration::from_secs(5),
        mgr.call(ws.path(), "secret", "error_secret", json!({}), &cancel),
    )
    .await
    .expect("error_secret timeout")
    .expect_err("error_secret returns error");
    assert!(
        !err.to_string().contains(secret_val),
        "error leaked secret: {err}"
    );
    assert!(
        !format!("{err:?}").contains(secret_val),
        "error Debug leaked secret: {err:?}"
    );

    mgr.shutdown().await;
}

#[test]
fn environment_is_scrubbed() {
    let base = vec![
        ("PATH".to_string(), "/usr/bin".to_string()),
        ("ZEAL_CONTROL_TOKEN".to_string(), "tok".to_string()),
        ("zeal_state_dir".to_string(), "/tmp".to_string()),
        ("OPENAI_API_KEY".to_string(), "sk-openai".to_string()),
        ("ANTHROPIC_API_KEY".to_string(), "sk-ant".to_string()),
        ("MY_TOKEN".to_string(), "secret-tok".to_string()),
        ("DB_PASSWORD".to_string(), "pw".to_string()),
        ("APP_SECRET".to_string(), "sec".to_string()),
        ("AWS_ACCESS_KEY".to_string(), "ak".to_string()),
        ("NORMAL_VAR".to_string(), "keep".to_string()),
    ];
    let plain = BTreeMap::from([("PLAIN_VAR".to_string(), "plain".to_string())]);
    let resolved = BTreeMap::from([("ALLOWED_TOKEN".to_string(), "explicit".to_string())]);

    let result: BTreeMap<String, String> = build_child_env(base, &plain, &resolved)
        .into_iter()
        .collect();

    assert_eq!(result.get("PATH").map(String::as_str), Some("/usr/bin"));
    assert_eq!(result.get("NORMAL_VAR").map(String::as_str), Some("keep"));
    assert_eq!(result.get("PLAIN_VAR").map(String::as_str), Some("plain"));
    assert_eq!(
        result.get("ALLOWED_TOKEN").map(String::as_str),
        Some("explicit")
    );

    for forbidden in [
        "ZEAL_CONTROL_TOKEN",
        "zeal_state_dir",
        "OPENAI_API_KEY",
        "ANTHROPIC_API_KEY",
        "MY_TOKEN",
        "DB_PASSWORD",
        "APP_SECRET",
        "AWS_ACCESS_KEY",
    ] {
        assert!(
            !result.contains_key(forbidden),
            "{forbidden} should have been scrubbed"
        );
    }
}

#[tokio::test]
async fn stateless_meta_sent_only_to_stateless_servers() {
    let ws = TempDir::new().expect("ws");
    let log_dir = TempDir::new().expect("logs");
    let mgr = McpManager::new(ManagerHooks::default(), empty_resolver(), test_limits());

    let legacy_log = log_dir.path().join("legacy_meta.jsonl");
    let spec = stdio_spec("legacy", "legacy", &legacy_log, ws.path());
    let statuses = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.ensure(ws.path(), vec![spec], Duration::from_secs(8)),
    )
    .await
    .expect("ensure");
    assert_eq!(statuses[0].state, McpServerState::Ready);

    let cancel = CancellationToken::new();
    mgr.call(ws.path(), "legacy", "echo", json!({"text": "x"}), &cancel)
        .await
        .expect("call ok");

    let entries = fake_mcp::read_log(&legacy_log);
    for entry in entries.iter().filter(|e| e["event"] == "message") {
        let method = entry["method"].as_str().unwrap_or("");
        if matches!(method, "initialize" | "tools/list" | "tools/call") {
            assert!(
                entry.pointer("/params/_meta").is_none(),
                "legacy {method} must not include _meta: {entry}"
            );
        }
    }

    mgr.shutdown().await;
}

#[tokio::test]
async fn discover_supported_versions_and_32022_negotiation() {
    let ws = TempDir::new().expect("ws");
    let log_dir = TempDir::new().expect("logs");
    let mgr = McpManager::new(ManagerHooks::default(), empty_resolver(), test_limits());

    // 1. server/discover returns supportedVersions with only legacy -> falls back to initialize.
    for scenario in ["discover_legacy_only", "error_32022_legacy"] {
        let log = log_dir.path().join(format!("{scenario}.jsonl"));
        let spec = stdio_spec(scenario, scenario, &log, ws.path());
        let statuses = tokio::time::timeout(
            Duration::from_secs(10),
            mgr.ensure(ws.path(), vec![spec], Duration::from_secs(8)),
        )
        .await
        .expect("ensure");
        assert_eq!(
            statuses[0].state,
            McpServerState::Ready,
            "{scenario} failed: {:?}",
            statuses[0].detail
        );
    }

    // 2. server/discover or -32022 returns unsupported version only -> start error naming version.
    for scenario in ["discover_unsupported", "error_32022_unsupported"] {
        let log = log_dir.path().join(format!("{scenario}.jsonl"));
        let spec = stdio_spec(scenario, scenario, &log, ws.path());
        let statuses = tokio::time::timeout(
            Duration::from_secs(10),
            mgr.ensure(ws.path(), vec![spec], Duration::from_secs(8)),
        )
        .await
        .expect("ensure");
        assert_eq!(statuses[0].state, McpServerState::Failed);
        let detail = statuses[0].detail.as_deref().unwrap_or("");
        assert!(
            detail.contains("2099-01-01"),
            "{scenario} error should name supported versions: {detail}"
        );
    }

    mgr.shutdown().await;
}

#[tokio::test]
async fn non_complete_result_type_is_rejected_for_list_and_call() {
    let ws = TempDir::new().expect("ws");
    let log_dir = TempDir::new().expect("logs");
    let mgr = McpManager::new(ManagerHooks::default(), empty_resolver(), test_limits());

    // tools/list returning resultType: "pending" fails startup.
    let list_log = log_dir.path().join("list_pending.jsonl");
    let list_spec = stdio_spec("list-pend", "list_non_complete", &list_log, ws.path());
    let statuses = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.ensure(ws.path(), vec![list_spec], Duration::from_secs(8)),
    )
    .await
    .expect("ensure");
    assert_eq!(statuses[0].state, McpServerState::Failed);

    // tools/call returning resultType: "pending" returns McpError::Rejected.
    let call_log = log_dir.path().join("call_pending.jsonl");
    let call_spec = stdio_spec("asks", "asks_user", &call_log, ws.path());
    let statuses = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.ensure(ws.path(), vec![call_spec], Duration::from_secs(8)),
    )
    .await
    .expect("ensure");
    assert_eq!(statuses[0].state, McpServerState::Ready);

    let cancel = CancellationToken::new();
    let err = mgr
        .call(
            ws.path(),
            "asks",
            "echo",
            json!({"result_type": "pending"}),
            &cancel,
        )
        .await
        .expect_err("non-complete resultType must be rejected");
    assert!(
        matches!(err, McpError::Rejected(_)),
        "expected Rejected, got {err:?}"
    );

    mgr.shutdown().await;
}

#[tokio::test]
async fn stderr_tail_drops_partial_first_line_and_keeps_end() {
    let ws = TempDir::new().expect("ws");
    let log_dir = TempDir::new().expect("logs");
    let secret_val = "split-boundary-secret-value-99999";
    let resolver: Resolver = Arc::new(move |_| Ok(secret_val.to_string()));
    let mgr = McpManager::new(ManagerHooks::default(), resolver, test_limits());

    let log = log_dir.path().join("long_stderr.jsonl");
    let spec = ServerSpec {
        name: "long-err".to_string(),
        config: McpServerConfig {
            command: fake_mcp::command("fail_long_stderr", &log),
            env_from: BTreeMap::from([(
                "MY_SECRET".to_string(),
                ValueRef::Secret("s".to_string()),
            )]),
            ..Default::default()
        },
        origin: Origin::Global,
        workspace_root: ws.path().to_path_buf(),
        cwd: ws.path().to_path_buf(),
        sandbox_policy: None,
    };

    let statuses = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.ensure(ws.path(), vec![spec], Duration::from_secs(8)),
    )
    .await
    .expect("ensure");
    assert_eq!(statuses[0].state, McpServerState::Failed);
    let detail = statuses[0].detail.as_deref().unwrap_or("");
    assert!(
        detail.contains("FINAL_ROOT_CAUSE_LINE"),
        "stderr detail should keep the end: {detail}"
    );
    assert!(
        !detail.contains("99999") && !detail.contains("split-boundary"),
        "stderr detail leaked secret fragment: {detail}"
    );

    mgr.shutdown().await;
}

#[tokio::test]
async fn plain_sensitive_env_values_are_scrubbed() {
    let ws = TempDir::new().expect("ws");
    let log_dir = TempDir::new().expect("logs");
    let mgr = McpManager::new(ManagerHooks::default(), empty_resolver(), test_limits());
    let plain_secret = "plain-env-token-value-777777";

    let log = log_dir.path().join("plain_sec.jsonl");
    let spec = ServerSpec {
        name: "plain-sec".to_string(),
        config: McpServerConfig {
            command: fake_mcp::command("echo_plain_secret", &log),
            env: BTreeMap::from([("API_TOKEN".to_string(), plain_secret.to_string())]),
            ..Default::default()
        },
        origin: Origin::Global,
        workspace_root: ws.path().to_path_buf(),
        cwd: ws.path().to_path_buf(),
        sandbox_policy: None,
    };

    let statuses = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.ensure(ws.path(), vec![spec], Duration::from_secs(8)),
    )
    .await
    .expect("ensure");
    assert_eq!(statuses[0].state, McpServerState::Ready);

    let cancel = CancellationToken::new();
    let res = mgr
        .call(ws.path(), "plain-sec", "return_secret", json!({}), &cancel)
        .await
        .expect("call ok");
    assert!(
        !res.text.contains(plain_secret),
        "plain sensitive env value leaked: {}",
        res.text
    );

    mgr.shutdown().await;
}

#[tokio::test]
async fn tool_whose_name_changes_on_cleaning_is_dropped() {
    let ws = TempDir::new().expect("ws");
    let log_dir = TempDir::new().expect("logs");
    let mgr = McpManager::new(ManagerHooks::default(), empty_resolver(), test_limits());

    let log = log_dir.path().join("dirty_name.jsonl");
    let spec = stdio_spec("dirty", "dirty_tool_name", &log, ws.path());
    let statuses = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.ensure(ws.path(), vec![spec], Duration::from_secs(8)),
    )
    .await
    .expect("ensure");
    assert_eq!(statuses[0].state, McpServerState::Ready);
    let names: Vec<&str> = statuses[0].tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, vec!["good_tool"]);
    assert_eq!(statuses[0].left_out, 2);

    mgr.shutdown().await;
}

#[tokio::test]
async fn sandboxed_server_runs_answers_calls_and_preserves_env() {
    let ws = TempDir::new().expect("ws");
    let sbx_tmp = TempDir::new().expect("sbx_tmp");
    let log_dir = TempDir::new().expect("logs");
    let secret_val = "mcp-sandbox-secret-token-424242";
    let resolver: Resolver = Arc::new(move |vref| match vref {
        ValueRef::Secret(name) if name == "sbx-secret" => Ok(secret_val.to_string()),
        other => Err(format!("missing {other}")),
    });
    let mgr = McpManager::new(ManagerHooks::default(), resolver, test_limits());

    let mut policy = SandboxPolicy::for_workspace(
        SandboxMode::WorkspaceWrite,
        ws.path().to_path_buf(),
        sbx_tmp.path().join("srv-tmp"),
    );
    policy.max_memory_bytes = Some(512 * 1024 * 1024);
    policy.max_processes = Some(16);
    policy
        .extra_writable_roots
        .push(log_dir.path().to_path_buf());

    let log = log_dir.path().join("sandboxed.jsonl");
    let spec = ServerSpec {
        name: "sandboxed".to_string(),
        config: McpServerConfig {
            command: fake_mcp::command("modern", &log),
            env_from: BTreeMap::from([(
                "MY_SECRET".to_string(),
                ValueRef::Secret("sbx-secret".to_string()),
            )]),
            ..Default::default()
        },
        origin: Origin::Global,
        workspace_root: ws.path().to_path_buf(),
        cwd: ws.path().to_path_buf(),
        sandbox_policy: Some(policy.clone()),
    };

    let statuses = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.ensure(ws.path(), vec![spec], Duration::from_secs(8)),
    )
    .await
    .expect("ensure");
    assert_eq!(
        statuses[0].state,
        McpServerState::Ready,
        "detail: {:?}",
        statuses[0].detail
    );

    let cancel = CancellationToken::new();
    let res = tokio::time::timeout(
        Duration::from_secs(5),
        mgr.call(
            ws.path(),
            "sandboxed",
            "echo",
            json!({"text": "hi"}),
            &cancel,
        ),
    )
    .await
    .expect("call timeout")
    .expect("call ok");
    assert_eq!(res.text, "echo:hi");

    let entries = fake_mcp::read_log(&log);
    let start = entries
        .iter()
        .find(|e| e["event"] == "start")
        .expect("start entry");
    let expected_tmp = clean_temp_path(&policy.temp_dir);
    assert_eq!(start["temp"].as_str(), Some(expected_tmp.as_str()));
    assert_eq!(start["tmpdir"].as_str(), Some(expected_tmp.as_str()));
    assert_eq!(start["my_secret"].as_str(), Some(secret_val));
    let args = start["args"].as_array().expect("args array");
    assert!(
        args.iter()
            .all(|a| !a.as_str().unwrap_or("").contains(secret_val)),
        "secret must never appear on command line: {args:?}"
    );
    let env_names = start["env_names"].as_array().expect("env_names");
    assert!(
        env_names.iter().all(|n| !n
            .as_str()
            .unwrap_or("")
            .to_ascii_uppercase()
            .starts_with("ZEAL_")),
        "ZEAL_* leaked into MCP server env"
    );
    #[cfg(windows)]
    assert_eq!(start["no_default_cwd"].as_str(), Some("1"));

    mgr.shutdown().await;
}

#[tokio::test]
async fn sandboxed_server_kills_process_tree_in_workspace_write_and_off_modes() {
    for mode in [SandboxMode::WorkspaceWrite, SandboxMode::Off] {
        let ws = TempDir::new().expect("ws");
        let sbx_tmp = TempDir::new().expect("sbx_tmp");
        let log_dir = TempDir::new().expect("logs");
        let mgr = McpManager::new(ManagerHooks::default(), empty_resolver(), test_limits());

        let policy = if mode == SandboxMode::Off {
            SandboxPolicy::off()
        } else {
            SandboxPolicy {
                extra_writable_roots: vec![log_dir.path().to_path_buf()],
                ..SandboxPolicy::for_workspace(
                    SandboxMode::WorkspaceWrite,
                    ws.path().to_path_buf(),
                    sbx_tmp.path().join("child-tmp"),
                )
            }
        };

        let log = log_dir.path().join("child.jsonl");
        let mut spec = stdio_spec("child-srv", "child", &log, ws.path());
        spec.sandbox_policy = Some(policy);

        let statuses = tokio::time::timeout(
            Duration::from_secs(10),
            mgr.ensure(ws.path(), vec![spec], Duration::from_secs(8)),
        )
        .await
        .expect("ensure");
        assert_eq!(statuses[0].state, McpServerState::Ready);

        let entries = fake_mcp::read_log(&log);
        let child_pid = entries
            .iter()
            .find(|e| e["event"] == "child")
            .and_then(|e| e["pid"].as_u64())
            .expect("grandchild pid logged") as u32;

        mgr.shutdown().await;

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && pid_is_alive(child_pid) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(
            !pid_is_alive(child_pid),
            "grandchild pid={child_pid} survived server shutdown in mode={mode:?}"
        );
    }
}

#[tokio::test]
async fn invalid_sandbox_policy_fails_closed_without_starting_server() {
    let ws = TempDir::new().expect("ws");
    let log_dir = TempDir::new().expect("logs");
    let mgr = McpManager::new(ManagerHooks::default(), empty_resolver(), test_limits());

    let bad_policy = SandboxPolicy::for_workspace(
        SandboxMode::WorkspaceWrite,
        ws.path().join("nonexistent-root"),
        ws.path().join("tmp"),
    );

    let log = log_dir.path().join("never-started.jsonl");
    let mut spec = stdio_spec("bad-sbx", "modern", &log, ws.path());
    spec.sandbox_policy = Some(bad_policy);

    let statuses = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.ensure(ws.path(), vec![spec], Duration::from_secs(8)),
    )
    .await
    .expect("ensure");
    assert_eq!(statuses[0].state, McpServerState::Failed);
    let detail = statuses[0].detail.as_deref().unwrap_or("");
    assert!(
        detail.contains("workspace_root") || detail.contains("invalid sandbox policy"),
        "expected policy failure reason in detail, got: {detail}"
    );
    assert!(
        !log.exists(),
        "server must not start when sandbox policy is invalid"
    );

    mgr.shutdown().await;
}

#[cfg(windows)]
fn pid_is_alive(pid: u32) -> bool {
    let out = std::process::Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/NH"])
        .output();
    match out {
        Ok(o) => String::from_utf8_lossy(&o.stdout).contains(&pid.to_string()),
        Err(_) => false,
    }
}

#[cfg(not(windows))]
fn pid_is_alive(pid: u32) -> bool {
    let Ok(p) = i32::try_from(pid) else {
        return false;
    };
    // SAFETY: kill(pid, 0) checks process existence without sending a signal.
    unsafe { libc::kill(p, 0) == 0 }
}
