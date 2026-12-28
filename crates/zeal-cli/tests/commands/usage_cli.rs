use std::process::Command;
use tempfile::TempDir;

fn zeal_bin() -> &'static str {
    env!("CARGO_BIN_EXE_zeal")
}

#[test]
fn usage_without_turns_says_so() {
    let state_dir = TempDir::new().expect("create state temp dir");
    let config_dir = TempDir::new().expect("create config temp dir");

    let output = Command::new(zeal_bin())
        .args(["usage", "--no-daemon"])
        .env("ZEAL_STATE_DIR", state_dir.path())
        .env("ZEAL_CONFIG_DIR", config_dir.path())
        .output()
        .expect("run zeal usage --no-daemon");

    assert!(
        output.status.success(),
        "zeal usage failed: status={:?}, stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("no usage recorded"),
        "expected 'no usage recorded' in stdout:\n{stdout}"
    );
}

#[test]
fn usage_lists_a_turn_with_unknown_tokens_as_dash() {
    let state_dir = TempDir::new().expect("create state temp dir");
    let config_dir = TempDir::new().expect("create config temp dir");

    let send = Command::new(zeal_bin())
        .args(["send", "--no-daemon", "hello usage"])
        .env("ZEAL_STATE_DIR", state_dir.path())
        .env("ZEAL_CONFIG_DIR", config_dir.path())
        .output()
        .expect("run zeal send --no-daemon");
    assert!(
        send.status.success(),
        "zeal send failed: stderr={}",
        String::from_utf8_lossy(&send.stderr)
    );

    let usage = Command::new(zeal_bin())
        .args(["usage", "--no-daemon", "--days", "30"])
        .env("ZEAL_STATE_DIR", state_dir.path())
        .env("ZEAL_CONFIG_DIR", config_dir.path())
        .output()
        .expect("run zeal usage --no-daemon");
    assert!(
        usage.status.success(),
        "zeal usage failed: stderr={}",
        String::from_utf8_lossy(&usage.stderr)
    );

    let stdout = String::from_utf8_lossy(&usage.stdout);
    assert!(
        stdout.contains("backend") && stdout.contains("turns") && stdout.contains("cost"),
        "expected header columns in stdout:\n{stdout}"
    );
    let echo_line = stdout
        .lines()
        .find(|line| line.starts_with("echo"))
        .unwrap_or_else(|| panic!("expected echo row in stdout:\n{stdout}"));
    let cols: Vec<&str> = echo_line.split_whitespace().collect();
    // backend  model  turns  input  cached  output  cost
    assert_eq!(cols.len(), 7, "expected 7 columns in row: {echo_line}");
    assert_eq!(cols[0], "echo");
    assert_eq!(cols[1], "-");
    assert_eq!(cols[2], "1");
    assert_eq!(cols[3], "-");
    assert_eq!(cols[4], "-");
    assert_eq!(cols[5], "-");
    assert_eq!(cols[6], "-");
}
