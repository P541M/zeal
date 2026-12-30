use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use uuid::Uuid;

struct ChildGuard {
    child: Child,
}

impl ChildGuard {
    fn new(child: Child) -> Self {
        Self { child }
    }

    fn is_running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn zeal_bin() -> &'static str {
    env!("CARGO_BIN_EXE_zeal")
}

fn unique_ipc_endpoint(state_dir: &Path) -> String {
    if cfg!(windows) {
        format!(r"\\.\pipe\zeal-cli-test-{}", Uuid::new_v4())
    } else {
        // Short, because macOS allows only 104 bytes for the path of a socket.
        state_dir.join("daemon.sock").to_string_lossy().into_owned()
    }
}

fn parse_session_id(stdout: &str) -> Option<String> {
    stdout
        .lines()
        .find_map(|line| line.strip_prefix("session: "))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

#[test]
fn cli_help_lists_expected_flags_and_subcommands() {
    let output = Command::new(zeal_bin())
        .arg("--help")
        .output()
        .expect("run zeal --help");

    assert!(
        output.status.success(),
        "zeal --help failed: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    for expected in ["--no-daemon", "--session", "daemon", "send"] {
        assert!(
            stdout.contains(expected),
            "zeal --help missing `{expected}`:\n{stdout}"
        );
    }
}

#[test]
fn cli_send_no_daemon_roundtrip() {
    let state_dir = TempDir::new().expect("create state temp dir");
    let config_dir = TempDir::new().expect("create config temp dir");

    let output = Command::new(zeal_bin())
        .args(["send", "--no-daemon", "hello local"])
        .env("ZEAL_STATE_DIR", state_dir.path())
        .env("ZEAL_CONFIG_DIR", config_dir.path())
        .output()
        .expect("run zeal send --no-daemon");

    assert!(
        output.status.success(),
        "zeal send --no-daemon failed: status={:?}, stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("echo: hello local"),
        "expected echoed response in stdout:\n{stdout}"
    );
    assert!(
        parse_session_id(&stdout).is_some(),
        "expected session ID in stdout:\n{stdout}"
    );
}

#[test]
fn cli_send_auto_spawns_daemon_and_reuses_session() {
    let state_dir = TempDir::new().expect("create state temp dir");
    let config_dir = TempDir::new().expect("create config temp dir");
    let endpoint = unique_ipc_endpoint(state_dir.path());

    let daemon_child = Command::new(zeal_bin())
        .arg("daemon")
        .env("ZEAL_STATE_DIR", state_dir.path())
        .env("ZEAL_CONFIG_DIR", config_dir.path())
        .env("ZEAL_IPC_ENDPOINT", &endpoint)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn zeal daemon");
    let mut daemon = ChildGuard::new(daemon_child);

    // Wait for daemon to finish binding and writing its control token.
    let token_path = state_dir.path().join("control.token");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !token_path.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        daemon.is_running(),
        "zeal daemon exited prematurely before accepting connections"
    );

    let first = Command::new(zeal_bin())
        .args(["send", "hello daemon"])
        .env("ZEAL_STATE_DIR", state_dir.path())
        .env("ZEAL_CONFIG_DIR", config_dir.path())
        .env("ZEAL_IPC_ENDPOINT", &endpoint)
        .output()
        .expect("run first zeal send");

    assert!(
        first.status.success(),
        "first zeal send failed: status={:?}, stderr={}",
        first.status,
        String::from_utf8_lossy(&first.stderr)
    );

    let first_stdout = String::from_utf8_lossy(&first.stdout);
    assert!(
        first_stdout.contains("echo: hello daemon"),
        "first stdout missing echoed reply:\n{first_stdout}"
    );
    let session_id = parse_session_id(&first_stdout)
        .unwrap_or_else(|| panic!("missing session ID in first stdout:\n{first_stdout}"));

    let second = Command::new(zeal_bin())
        .args(["send", "--session", &session_id, "second msg"])
        .env("ZEAL_STATE_DIR", state_dir.path())
        .env("ZEAL_CONFIG_DIR", config_dir.path())
        .env("ZEAL_IPC_ENDPOINT", &endpoint)
        .output()
        .expect("run second zeal send");

    assert!(
        second.status.success(),
        "second zeal send failed: status={:?}, stderr={}",
        second.status,
        String::from_utf8_lossy(&second.stderr)
    );

    let second_stdout = String::from_utf8_lossy(&second.stdout);
    assert!(
        second_stdout.contains("echo: second msg"),
        "second stdout missing echoed reply:\n{second_stdout}"
    );
    assert_eq!(
        parse_session_id(&second_stdout).as_deref(),
        Some(session_id.as_str()),
        "second send should reuse the same session ID:\n{second_stdout}"
    );
    assert!(
        !second_stdout.contains("echo: hello daemon"),
        "second send should only print the new turn's reply, not replayed turn 1:\n{second_stdout}"
    );
    assert!(
        daemon.is_running(),
        "zeal daemon should still be running after client commands complete"
    );
}

#[test]
fn cli_help_lists_run_and_phase_1a_flags() {
    let top = Command::new(zeal_bin())
        .arg("--help")
        .output()
        .expect("run zeal --help");
    assert!(top.status.success());
    let top_stdout = String::from_utf8_lossy(&top.stdout);
    for expected in [
        "run",
        "--no-daemon",
        "--session",
        "--backend",
        "--model",
        "--mode",
    ] {
        assert!(
            top_stdout.contains(expected),
            "zeal --help missing `{expected}`:\n{top_stdout}"
        );
    }

    let run_help = Command::new(zeal_bin())
        .args(["run", "--help"])
        .output()
        .expect("run zeal run --help");
    assert!(run_help.status.success());
    let run_stdout = String::from_utf8_lossy(&run_help.stdout);
    for expected in ["--json", "--backend", "--model", "--mode", "--session"] {
        assert!(
            run_stdout.contains(expected),
            "zeal run --help missing `{expected}`:\n{run_stdout}"
        );
    }
}

#[test]
fn cli_run_json_streams_ndjson_envelopes_and_clean_stdout() {
    let state_dir = TempDir::new().expect("create state temp dir");
    let config_dir = TempDir::new().expect("create config temp dir");

    let output = Command::new(zeal_bin())
        .args([
            "run",
            "--no-daemon",
            "--backend",
            "echo",
            "--json",
            "hello json",
        ])
        .env("ZEAL_STATE_DIR", state_dir.path())
        .env("ZEAL_CONFIG_DIR", config_dir.path())
        .output()
        .expect("run zeal run --json");

    assert!(
        output.status.success(),
        "zeal run --json failed: status={:?}, stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !stdout.trim().is_empty(),
        "expected NDJSON output on stdout"
    );

    let mut echoed = String::new();
    let mut saw_completed = false;
    for line in stdout.lines() {
        let env: zeal_protocol::EventEnvelope = serde_json::from_str(line)
            .unwrap_or_else(|e| panic!("non-JSON stdout line `{line}`: {e}"));
        match env.event {
            zeal_protocol::ServerEvent::TokenDelta { text } => echoed.push_str(&text),
            zeal_protocol::ServerEvent::TurnCompleted => saw_completed = true,
            _ => {}
        }
    }
    assert_eq!(echoed, "echo: hello json");
    assert!(saw_completed, "expected TurnCompleted envelope in NDJSON");
}

#[test]
fn cli_run_reads_piped_stdin_and_combines_with_prompt() {
    use std::io::Write;
    let state_dir = TempDir::new().expect("create state temp dir");
    let config_dir = TempDir::new().expect("create config temp dir");

    let mut child = Command::new(zeal_bin())
        .args(["run", "--no-daemon", "--backend", "echo", "review this"])
        .env("ZEAL_STATE_DIR", state_dir.path())
        .env("ZEAL_CONFIG_DIR", config_dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn zeal run");

    child
        .stdin
        .as_mut()
        .expect("stdin pipe")
        .write_all(b"diff line 1\ndiff line 2")
        .expect("write stdin");
    drop(child.stdin.take());

    let output = child.wait_with_output().expect("wait zeal run");
    assert!(
        output.status.success(),
        "zeal run with stdin failed: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("review this"),
        "stdout missing prompt: {stdout}"
    );
    assert!(
        stdout.contains("diff line 1"),
        "stdout missing stdin: {stdout}"
    );
}

#[test]
fn cli_run_against_daemon_reuses_session_via_replay_complete() {
    let state_dir = TempDir::new().expect("create state temp dir");
    let config_dir = TempDir::new().expect("create config temp dir");
    let endpoint = unique_ipc_endpoint(state_dir.path());

    let daemon_child = Command::new(zeal_bin())
        .arg("daemon")
        .env("ZEAL_STATE_DIR", state_dir.path())
        .env("ZEAL_CONFIG_DIR", config_dir.path())
        .env("ZEAL_IPC_ENDPOINT", &endpoint)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn zeal daemon");
    let mut daemon = ChildGuard::new(daemon_child);

    let token_path = state_dir.path().join("control.token");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !token_path.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(daemon.is_running());

    let first = Command::new(zeal_bin())
        .args(["run", "--backend", "echo", "--json", "first run"])
        .env("ZEAL_STATE_DIR", state_dir.path())
        .env("ZEAL_CONFIG_DIR", config_dir.path())
        .env("ZEAL_IPC_ENDPOINT", &endpoint)
        .output()
        .expect("first run");
    assert!(
        first.status.success(),
        "first run failed: stderr={}",
        String::from_utf8_lossy(&first.stderr)
    );
    let first_stdout = String::from_utf8_lossy(&first.stdout);
    let first_env: zeal_protocol::EventEnvelope = first_stdout
        .lines()
        .find_map(|line| serde_json::from_str::<zeal_protocol::EventEnvelope>(line).ok())
        .expect("first envelope");
    let session_id = first_env.session_id;
    assert!(!session_id.is_empty());

    let second = Command::new(zeal_bin())
        .args([
            "run",
            "--backend",
            "echo",
            "--session",
            &session_id,
            "second run",
        ])
        .env("ZEAL_STATE_DIR", state_dir.path())
        .env("ZEAL_CONFIG_DIR", config_dir.path())
        .env("ZEAL_IPC_ENDPOINT", &endpoint)
        .output()
        .expect("second run");
    assert!(
        second.status.success(),
        "second run failed: stderr={}",
        String::from_utf8_lossy(&second.stderr)
    );
    let second_stdout = String::from_utf8_lossy(&second.stdout);
    assert!(
        second_stdout.contains("echo: second run"),
        "missing second turn output:\n{second_stdout}"
    );
    assert!(
        !second_stdout.contains("echo: first run"),
        "second run must not reprint replayed turn 1:\n{second_stdout}"
    );
}

#[test]
fn cli_help_lists_native_codex_backends_and_auth_subcommand() {
    let top = Command::new(zeal_bin())
        .arg("--help")
        .output()
        .expect("zeal --help");
    assert!(top.status.success());
    let top_stdout = String::from_utf8_lossy(&top.stdout);
    assert!(
        top_stdout.contains("auth"),
        "zeal --help missing `auth`:\n{top_stdout}"
    );

    let run_help = Command::new(zeal_bin())
        .args(["run", "--help"])
        .output()
        .expect("zeal run --help");
    assert!(run_help.status.success());
    let run_stdout = String::from_utf8_lossy(&run_help.stdout);
    for expected in ["native", "claude", "codex", "echo"] {
        assert!(
            run_stdout.contains(expected),
            "zeal run --help missing backend `{expected}`:\n{run_stdout}"
        );
    }
}

#[test]
fn cli_auth_status_reports_env_key_without_leaking_secret() {
    let state_dir = TempDir::new().expect("state");
    let config_dir = TempDir::new().expect("config");
    let fake_secret = "sk-ant-test-supersecret-12345";

    let output = Command::new(zeal_bin())
        .args(["auth", "status"])
        .env("ZEAL_STATE_DIR", state_dir.path())
        .env("ZEAL_CONFIG_DIR", config_dir.path())
        .env("ANTHROPIC_API_KEY", fake_secret)
        .output()
        .expect("zeal auth status");
    assert!(
        output.status.success(),
        "zeal auth status failed: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stdout.contains("anthropic: configured"),
        "unexpected auth status stdout:\n{stdout}"
    );
    assert!(
        !stdout.contains(fake_secret),
        "stdout leaked secret!\n{stdout}"
    );
    assert!(
        !stderr.contains(fake_secret),
        "stderr leaked secret!\n{stderr}"
    );
}

#[tokio::test]
async fn cli_run_native_backend_against_mock_http_sse_server() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let sse = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":12,\"cache_read_input_tokens\":0}}}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hello from native!\"}}\n\n",
        "event: content_block_stop\n",
        "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":4}}\n\n",
        "event: message_stop\n",
        "data: {\"type\":\"message_stop\"}\n\n"
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.expect("accept");
        let mut buf = [0u8; 4096];
        let _ = sock.read(&mut buf).await;
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
            sse.len()
        );
        let _ = sock.write_all(resp.as_bytes()).await;
        let _ = sock.shutdown().await;
    });

    let state_dir = TempDir::new().expect("state");
    let config_dir = TempDir::new().expect("config");
    std::fs::write(
        config_dir.path().join("config.toml"),
        format!("[llm]\nanthropic_base_url = \"http://{addr}\"\n"),
    )
    .expect("write config.toml");

    let bin = zeal_bin();
    let state_path = state_dir.path().to_path_buf();
    let config_path = config_dir.path().to_path_buf();
    let output = tokio::task::spawn_blocking(move || {
        Command::new(bin)
            .args([
                "run",
                "--no-daemon",
                "--backend",
                "native",
                "--model",
                "claude-sonnet-4-20250514",
                "--json",
                "say hi",
            ])
            .env("ZEAL_STATE_DIR", state_path)
            .env("ZEAL_CONFIG_DIR", config_path)
            .env("ANTHROPIC_API_KEY", "test-key")
            .output()
            .expect("run zeal native")
    })
    .await
    .expect("join blocking");
    let _ = tokio::time::timeout(Duration::from_secs(5), server).await;

    assert!(
        output.status.success(),
        "zeal run --backend native failed: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut text = String::new();
    let mut saw_completed = false;
    for line in stdout.lines() {
        let env: zeal_protocol::EventEnvelope =
            serde_json::from_str(line).unwrap_or_else(|e| panic!("bad JSON `{line}`: {e}"));
        match env.event {
            zeal_protocol::ServerEvent::TokenDelta { text: t } => text.push_str(&t),
            zeal_protocol::ServerEvent::TurnCompleted => saw_completed = true,
            _ => {}
        }
    }
    assert_eq!(text, "Hello from native!");
    assert!(saw_completed, "expected TurnCompleted in NDJSON");
}

/// A `PATH` directory, so `zeal health` never probes the developer's real CLIs.
/// It holds a signed-out `claude` and no `codex`.
fn fake_cli_path() -> TempDir {
    let dir = TempDir::new().expect("fake PATH dir");
    let status = r#"{"loggedIn":false,"authMethod":"none","email":"tester@example.test"}"#;
    #[cfg(windows)]
    std::fs::write(
        dir.path().join("claude.cmd"),
        format!(
            "@echo off\r\nif \"%~1\"==\"--version\" goto version\r\necho {status}\r\n\
             exit /b 1\r\n:version\r\necho 2.1.358 (Claude Code)\r\n"
        ),
    )
    .expect("write fake claude");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let script = dir.path().join("claude");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nif [ \"$1\" = --version ]; then echo '2.1.358 (Claude Code)'; exit 0; fi\n\
                 echo '{status}'\nexit 1\n"
            ),
        )
        .expect("write fake claude");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
            .expect("make executable");
    }
    dir
}

/// Dead loopback ports, so `zeal health` lists no models from a real provider, even
/// with a key in the developer's keychain.
const DEAD_LLM: &str = "[llm]\nanthropic_base_url = \"http://127.0.0.1:1\"\nopenai_base_url = \"http://127.0.0.1:1\"\ngemini_base_url = \"http://127.0.0.1:1\"\n";

#[test]
fn cli_health_json_reports_providers_and_sandbox_capabilities() {
    let state_dir = TempDir::new().expect("state dir");
    let config_dir = TempDir::new().expect("config dir");
    let work_dir = TempDir::new().expect("work dir");
    let codex_work = work_dir.path().join("codex-work");
    let fake_openai = "sk-proj-health-check-never-leak-55555";
    std::fs::write(
        config_dir.path().join("config.toml"),
        format!(
            "{DEAD_LLM}default_model = \"claude-sonnet-4-6\"\n\n[accounts.codex]\nWork = '{}'\n",
            codex_work.to_string_lossy()
        ),
    )
    .expect("write config.toml");

    let path_dir = fake_cli_path();
    let output = Command::new(zeal_bin())
        .args(["health", "--no-daemon", "--json"])
        .env("PATH", path_dir.path())
        .env("ZEAL_STATE_DIR", state_dir.path())
        .env("ZEAL_CONFIG_DIR", config_dir.path())
        .env("OPENAI_API_KEY", fake_openai)
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("GEMINI_API_KEY")
        .output()
        .expect("run zeal health --no-daemon --json");

    assert!(
        output.status.success(),
        "zeal health failed: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stdout.contains(fake_openai) && !stderr.contains(fake_openai),
        "health output leaked API key"
    );
    let json: serde_json::Value =
        serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("invalid JSON `{stdout}`: {e}"));

    assert_eq!(
        json.pointer("/defaults/default_model_provider")
            .and_then(|v| v.as_str()),
        Some("anthropic")
    );
    assert_eq!(
        json.pointer("/defaults/default_model_ready")
            .and_then(|v| v.as_bool()),
        Some(false)
    );
    let native_providers = json
        .get("native_providers")
        .and_then(|v| v.as_array())
        .expect("missing native_providers array");
    for expected in ["anthropic", "open_ai", "gemini"] {
        assert!(
            native_providers
                .iter()
                .any(|p| p.get("provider").and_then(|x| x.as_str()) == Some(expected)),
            "missing native provider '{expected}' in {native_providers:?}"
        );
    }
    let openai_entry = native_providers
        .iter()
        .find(|p| p.get("provider").and_then(|x| x.as_str()) == Some("open_ai"))
        .expect("openai native provider entry");
    assert_eq!(
        openai_entry.get("configured").and_then(|v| v.as_bool()),
        Some(true)
    );
    let codex_accounts = json
        .get("providers")
        .and_then(|v| v.as_array())
        .and_then(|arr| {
            arr.iter()
                .find(|p| p.get("backend").and_then(|b| b.as_str()) == Some("codex"))
        })
        .and_then(|p| p.get("named_accounts"))
        .and_then(|a| a.as_array())
        .expect("missing codex accounts array");
    assert_eq!(codex_accounts.len(), 1);
    assert_eq!(
        codex_accounts[0].get("name").and_then(|v| v.as_str()),
        Some("Work")
    );
    assert_eq!(
        codex_accounts[0].get("dir").and_then(|v| v.as_str()),
        Some(codex_work.to_string_lossy().as_ref())
    );
    assert!(
        json.pointer("/git/checkpoints_enabled")
            .and_then(|v| v.as_bool())
            .is_some()
    );
    assert!(
        json.pointer("/git/git_ready")
            .and_then(|v| v.as_bool())
            .is_some()
    );
    let warnings = json
        .get("warnings")
        .and_then(|v| v.as_array())
        .expect("missing warnings array");
    assert!(
        warnings.iter().any(|w| {
            w.as_str()
                .is_some_and(|s| s.contains("anthropic") && s.contains("openai"))
        }),
        "expected warning for missing anthropic key while openai is configured: {warnings:?}"
    );
    let recommendations = json
        .get("recommendations")
        .and_then(|v| v.as_array())
        .expect("missing recommendations array");
    assert!(
        !recommendations.is_empty(),
        "expected setup recommendations"
    );

    let caps = json
        .pointer("/sandbox/capabilities")
        .expect("missing sandbox.capabilities");
    assert!(
        caps.get("process_tree_kill")
            .and_then(|v| v.as_bool())
            .is_some()
    );
    assert!(
        caps.get("resource_quotas")
            .and_then(|v| v.as_bool())
            .is_some()
    );
    assert!(
        caps.get("restricted_token")
            .and_then(|v| v.as_bool())
            .is_some()
    );
    assert!(
        caps.get("fs_write_isolation")
            .and_then(|v| v.as_bool())
            .is_some()
    );

    let providers = json
        .get("providers")
        .and_then(|v| v.as_array())
        .expect("missing providers array");
    for expected in ["native", "claude", "codex", "acp"] {
        assert!(
            providers
                .iter()
                .any(|p| p.get("backend").and_then(|b| b.as_str()) == Some(expected)),
            "missing backend '{expected}' in {providers:?}"
        );
    }
    let cli = |backend: &str| {
        providers
            .iter()
            .find(|p| p["backend"] == backend)
            .expect("CLI entry")
    };
    assert_eq!(cli("claude")["sign_in"]["state"], "signed_out");
    assert_eq!(cli("claude")["cli_version"], "2.1.358");
    assert_eq!(cli("codex")["status"]["type"], "unavailable");
    assert!(!stdout.contains("tester@example.test"), "{stdout}");
    let aggregate_native = providers
        .iter()
        .find(|p| {
            p.get("backend").and_then(|b| b.as_str()) == Some("native")
                && p.get("llm_provider").is_none()
        })
        .expect("aggregate native entry");
    assert_eq!(
        aggregate_native
            .pointer("/status/type")
            .and_then(|v| v.as_str()),
        Some("unavailable")
    );
    for preset in ["agy", "gemini", "opencode"] {
        assert!(
            providers
                .iter()
                .any(|p| p.get("acp_agent").and_then(|a| a.as_str()) == Some(preset)),
            "missing ACP preset '{preset}' in {providers:?}"
        );
    }
}

/// Only refused input: a value that is accepted would reach the real keychain.
#[test]
fn set_secret_rejects_an_empty_value_and_never_prints_it() {
    let dir = TempDir::new().expect("tempdir");
    let run = |name: &str, input: &str| {
        let mut child = Command::new(zeal_bin())
            .args(["auth", "set-secret", name])
            .env("ZEAL_CONFIG_DIR", dir.path().join("config"))
            .env("ZEAL_STATE_DIR", dir.path().join("state"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start");
        // A refused name ends the program before it reads: the pipe may be closed then.
        if let Err(err) =
            std::io::Write::write_all(&mut child.stdin.take().expect("stdin"), input.as_bytes())
        {
            assert_eq!(err.kind(), std::io::ErrorKind::BrokenPipe, "write: {err}");
        }
        let output = child.wait_with_output().expect("output");
        let text = [output.stdout, output.stderr].concat();
        (
            output.status.success(),
            String::from_utf8_lossy(&text).into_owned(),
        )
    };
    let (ok, text) = run("github", " \n");
    assert!(!ok);
    assert!(text.contains("must not be empty"), "{text}");

    let (ok, text) = run("not a valid name!", "typed-value-4711\n");
    assert!(!ok);
    assert!(text.contains("name"), "{text}");
    assert!(!text.contains("typed-value-4711"), "{text}");
}

#[test]
fn cli_help_lists_gui_subcommand() {
    let top = Command::new(zeal_bin())
        .arg("--help")
        .output()
        .expect("run zeal --help");
    assert!(
        top.status.success(),
        "zeal --help failed: stderr={}",
        String::from_utf8_lossy(&top.stderr)
    );
    let top_stdout = String::from_utf8_lossy(&top.stdout);
    assert!(
        top_stdout.contains("gui"),
        "zeal --help missing `gui`:\n{top_stdout}"
    );

    let gui_help = Command::new(zeal_bin())
        .args(["gui", "--help"])
        .output()
        .expect("run zeal gui --help");
    assert!(
        gui_help.status.success(),
        "zeal gui --help failed: stderr={}",
        String::from_utf8_lossy(&gui_help.stderr)
    );
    let gui_stdout = String::from_utf8_lossy(&gui_help.stdout);
    for expected in [
        "--no-daemon",
        "--session",
        "--backend",
        "--model",
        "--acp-agent",
        "--mode",
    ] {
        assert!(
            gui_stdout.contains(expected),
            "zeal gui --help missing `{expected}`:\n{gui_stdout}"
        );
    }
}

#[cfg(not(feature = "gui"))]
#[test]
fn gui_subcommand_reports_missing_gui_feature_without_stdout() {
    let output = Command::new(zeal_bin())
        .arg("gui")
        .output()
        .expect("run zeal gui");
    assert!(
        !output.status.success(),
        "zeal gui should fail when built without the `gui` feature"
    );
    assert!(
        output.stdout.is_empty(),
        "expected empty stdout, got {:?}",
        String::from_utf8_lossy(&output.stdout)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    for expected in [
        "without desktop GUI support",
        "`gui`",
        "`zeal`",
        "`zeal run",
        "--features gui",
    ] {
        assert!(
            stderr.contains(expected),
            "zeal gui stderr missing `{expected}`:\n{stderr}"
        );
    }
}

#[test]
fn browser_host_without_arguments_exits_2_and_prints_nothing_to_stdout() {
    let output = Command::new(zeal_bin())
        .arg("browser-host")
        .output()
        .expect("run zeal browser-host");
    assert_eq!(
        output.status.code(),
        Some(2),
        "expected exit code 2, got {:?}, stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stdout.is_empty(),
        "expected empty stdout, got {:?}",
        String::from_utf8_lossy(&output.stdout)
    );

    let help = Command::new(zeal_bin())
        .arg("--help")
        .output()
        .expect("run zeal --help");
    assert!(help.status.success());
    let stdout = String::from_utf8_lossy(&help.stdout);
    assert!(
        !stdout.contains("browser-host"),
        "helper subcommand must not appear in --help:\n{stdout}"
    );
}

#[test]
fn daemon_stop_works_with_malformed_config_and_leaves_it_intact() {
    let state_dir = TempDir::new().expect("create state temp dir");
    let config_dir = TempDir::new().expect("create config temp dir");
    let endpoint = unique_ipc_endpoint(state_dir.path());
    let config_path = config_dir.path().join("config.toml");
    let bad_toml = b"[appearance\nsecret = \"sk-ant-api03-supersecretconfigvalue123456\"\n";
    std::fs::write(&config_path, bad_toml).expect("write malformed config");

    // 1. Not running: still exits 0 and never overwrites config.toml.
    let stopped = Command::new(zeal_bin())
        .args(["daemon", "stop"])
        .env("ZEAL_STATE_DIR", state_dir.path())
        .env("ZEAL_CONFIG_DIR", config_dir.path())
        .env("ZEAL_IPC_ENDPOINT", &endpoint)
        .output()
        .expect("run zeal daemon stop with malformed config");
    assert!(
        stopped.status.success(),
        "zeal daemon stop should succeed with malformed config: stderr={}",
        String::from_utf8_lossy(&stopped.stderr)
    );
    let stdout = String::from_utf8_lossy(&stopped.stdout);
    assert!(
        stdout.contains("not running"),
        "unexpected stdout: {stdout}"
    );
    assert_eq!(std::fs::read(&config_path).expect("read config"), bad_toml);

    // 2. Running daemon: corrupt config.toml while running, then stop safely.
    let live_config_dir = TempDir::new().expect("create live config temp dir");
    let live_state_dir = TempDir::new().expect("create live state temp dir");
    let live_endpoint = unique_ipc_endpoint(live_state_dir.path());
    let live_config_path = live_config_dir.path().join("config.toml");

    let daemon_child = Command::new(zeal_bin())
        .arg("daemon")
        .env("ZEAL_STATE_DIR", live_state_dir.path())
        .env("ZEAL_CONFIG_DIR", live_config_dir.path())
        .env("ZEAL_IPC_ENDPOINT", &live_endpoint)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn zeal daemon");
    let mut daemon = ChildGuard::new(daemon_child);

    let token_path = live_state_dir.path().join("control.token");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !token_path.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(daemon.is_running(), "daemon exited prematurely");

    std::fs::write(&live_config_path, bad_toml).expect("corrupt live config");

    let stop_live = Command::new(zeal_bin())
        .args(["daemon", "stop"])
        .env("ZEAL_STATE_DIR", live_state_dir.path())
        .env("ZEAL_CONFIG_DIR", live_config_dir.path())
        .env("ZEAL_IPC_ENDPOINT", &live_endpoint)
        .output()
        .expect("run zeal daemon stop against running daemon");
    assert!(
        stop_live.status.success(),
        "zeal daemon stop failed against running daemon: stderr={}",
        String::from_utf8_lossy(&stop_live.stderr)
    );
    let stop_live_stdout = String::from_utf8_lossy(&stop_live.stdout);
    assert!(
        stop_live_stdout.contains("stopped"),
        "expected daemon stop confirmation, got: {stop_live_stdout}"
    );
    assert_eq!(
        std::fs::read(&live_config_path).expect("read live config"),
        bad_toml
    );
    let stop_deadline = Instant::now() + Duration::from_secs(5);
    while daemon.is_running() && Instant::now() < stop_deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        !daemon.is_running(),
        "daemon should have stopped after zeal daemon stop"
    );
}

#[test]
fn auth_status_and_sandbox_revoke_work_with_malformed_config() {
    let state_dir = TempDir::new().expect("create state temp dir");
    let config_dir = TempDir::new().expect("create config temp dir");
    let config_path = config_dir.path().join("config.toml");
    let bad_toml = b"not valid toml = = =";
    std::fs::write(&config_path, bad_toml).expect("write malformed config");

    let auth = Command::new(zeal_bin())
        .args(["auth", "status"])
        .env("ZEAL_STATE_DIR", state_dir.path())
        .env("ZEAL_CONFIG_DIR", config_dir.path())
        .output()
        .expect("run zeal auth status with malformed config");
    assert!(
        auth.status.success(),
        "zeal auth status should succeed with malformed config: stderr={}",
        String::from_utf8_lossy(&auth.stderr)
    );
    assert_eq!(std::fs::read(&config_path).expect("read config"), bad_toml);

    let revoke = Command::new(zeal_bin())
        .args(["sandbox", "revoke"])
        .env("ZEAL_STATE_DIR", state_dir.path())
        .env("ZEAL_CONFIG_DIR", config_dir.path())
        .output()
        .expect("run zeal sandbox revoke with malformed config");
    assert!(
        revoke.status.success(),
        "zeal sandbox revoke should succeed with malformed config: stderr={}",
        String::from_utf8_lossy(&revoke.stderr)
    );
    assert_eq!(std::fs::read(&config_path).expect("read config"), bad_toml);
}

#[test]
fn invalid_config_and_inaccessible_dirs_fail_with_sanitized_diagnostics() {
    // 1. Malformed config.toml with embedded secret value.
    let state_dir = TempDir::new().expect("create state temp dir");
    let config_dir = TempDir::new().expect("create config temp dir");
    let config_path = config_dir.path().join("config.toml");
    let secret = "sk-ant-api03-supersecretconfigvalue123456";
    let bad_toml = format!("[appearance\napi_key = \"{secret}\"\n");
    std::fs::write(&config_path, &bad_toml).expect("write malformed config");

    let invalid = Command::new(zeal_bin())
        .args(["send", "--no-daemon", "hi"])
        .env("ZEAL_STATE_DIR", state_dir.path())
        .env("ZEAL_CONFIG_DIR", config_dir.path())
        .output()
        .expect("run zeal send with malformed config");
    assert!(!invalid.status.success());
    let stderr = String::from_utf8_lossy(&invalid.stderr);
    assert!(
        stderr.contains("config.toml"),
        "expected config.toml path in diagnostic:\n{stderr}"
    );
    assert!(
        stderr.contains("zeal daemon stop"),
        "expected daemon stop recovery hint in diagnostic:\n{stderr}"
    );
    assert!(
        !stderr.contains(secret),
        "diagnostic must not disclose secret from config.toml:\n{stderr}"
    );
    assert_eq!(
        std::fs::read_to_string(&config_path).expect("read config"),
        bad_toml
    );

    // 2. ZEAL_CONFIG_DIR pointing to an existing regular file.
    let blocker_dir = TempDir::new().expect("create blocker temp dir");
    let cfg_file = blocker_dir.path().join("not-a-dir-cfg");
    std::fs::write(&cfg_file, b"blocker").expect("write cfg blocker file");

    let bad_cfg_dir = Command::new(zeal_bin())
        .args(["send", "--no-daemon", "hi"])
        .env("ZEAL_STATE_DIR", state_dir.path())
        .env("ZEAL_CONFIG_DIR", &cfg_file)
        .output()
        .expect("run zeal send with file as ZEAL_CONFIG_DIR");
    assert!(!bad_cfg_dir.status.success());
    let stderr = String::from_utf8_lossy(&bad_cfg_dir.stderr);
    assert!(
        stderr.contains(&cfg_file.display().to_string()),
        "expected inaccessible config path in diagnostic:\n{stderr}"
    );
    assert!(!stderr.contains("panicked"), "must not panic:\n{stderr}");

    // 3. ZEAL_STATE_DIR pointing to an existing regular file.
    let state_file = blocker_dir.path().join("not-a-dir-state");
    std::fs::write(&state_file, b"blocker").expect("write state blocker file");
    let empty_cfg = TempDir::new().expect("create empty config temp dir");
    let bad_state_dir = Command::new(zeal_bin())
        .args(["send", "--no-daemon", "hi"])
        .env("ZEAL_STATE_DIR", &state_file)
        .env("ZEAL_CONFIG_DIR", empty_cfg.path())
        .output()
        .expect("run zeal send with file as ZEAL_STATE_DIR");
    assert!(!bad_state_dir.status.success());
    let state_stderr = String::from_utf8_lossy(&bad_state_dir.stderr);
    assert!(
        state_stderr.contains(&state_file.display().to_string()),
        "expected inaccessible state path in diagnostic:\n{state_stderr}"
    );
    assert!(
        !state_stderr.contains("panicked"),
        "must not panic:\n{state_stderr}"
    );
}

#[test]
fn cli_health_human_output_explains_capabilities_and_default_limits() {
    let state_dir = TempDir::new().expect("create state temp dir");
    let config_dir = TempDir::new().expect("create config temp dir");
    let work_dir = TempDir::new().expect("create work account parent");
    let claude_work = work_dir.path().join("claude-work");
    std::fs::write(
        config_dir.path().join("config.toml"),
        format!(
            "{DEAD_LLM}\n[accounts.claude]\nWork = '{}'\n",
            claude_work.to_string_lossy()
        ),
    )
    .expect("write config.toml");

    let path_dir = fake_cli_path();
    let output = Command::new(zeal_bin())
        .args(["health", "--no-daemon"])
        .env("PATH", path_dir.path())
        .env("ZEAL_STATE_DIR", state_dir.path())
        .env("ZEAL_CONFIG_DIR", config_dir.path())
        // With a dead endpoint, no key of the developer is used either.
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("OPENAI_API_KEY")
        .env_remove("GEMINI_API_KEY")
        .output()
        .expect("run zeal health --no-daemon");

    assert!(
        output.status.success(),
        "zeal health --no-daemon failed: status={:?}, stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("installed 2.1.358, signed out"),
        "expected the fake claude in:\n{stdout}"
    );
    assert!(
        stdout.contains("account Work") && stdout.contains("signed out"),
        "expected configured Claude account in:\n{stdout}"
    );
    assert!(
        stdout.contains("Enforced capabilities:"),
        "expected capabilities summary in:\n{stdout}"
    );
    if cfg!(windows) {
        assert!(
            stdout.contains("Default limits:"),
            "expected default FS/network limitation notice on Windows:\n{stdout}"
        );
        assert!(
            stdout.contains("NUL device in a container:"),
            "expected NUL device status on Windows:\n{stdout}"
        );
        assert!(
            stdout.contains("Windows "),
            "expected Windows version/build context on Windows:\n{stdout}"
        );
        assert!(
            stdout.contains("experimental") && stdout.contains("unverified"),
            "expected AppContainer experimental/unverified notice on Windows:\n{stdout}"
        );
    }
}
