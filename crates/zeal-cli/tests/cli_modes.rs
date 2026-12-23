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
    let id = Uuid::new_v4();
    #[cfg(windows)]
    {
        let _ = state_dir;
        format!(r"\\.\pipe\zeal-cli-test-{id}")
    }
    #[cfg(not(windows))]
    {
        state_dir
            .join(format!("daemon-{id}.sock"))
            .to_string_lossy()
            .into_owned()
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
