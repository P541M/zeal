//! `zeal sandbox-exec`, the hidden subcommand that sandboxes start `zeal` with.

use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

/// Only guards against hanging.
const WAIT: Duration = Duration::from_secs(60);

fn exit_code_of(args: &[&str]) -> Option<i32> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_zeal"));
    command
        .arg("sandbox-exec")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let (done, finished) = mpsc::channel();
    std::thread::spawn(move || done.send(command.output()));
    let output = finished.recv_timeout(WAIT).expect("in time").expect("zeal");
    output.status.code()
}

#[test]
fn zeal_starts_the_program_of_a_spec_and_returns_its_exit_code() {
    let program: &[&str] = if cfg!(windows) {
        &["cmd.exe", "/C", "exit 7"]
    } else {
        &["sh", "-c", "exit 7"]
    };
    let spec = r#"{"proxy":null,"syscall_filter":false,"no_unix_sockets":false,"container":null}"#;
    let mut args = vec!["--spec", spec, "--"];
    args.extend(program);
    assert_eq!(exit_code_of(&args), Some(7));
    assert_eq!(exit_code_of(&["--spec", "{}", "--", "zeal"]), Some(2));
}

#[test]
fn zeal_sandbox_revoke_says_when_there_is_nothing_to_remove() {
    // Its own state directory, so that the record of the user is not touched.
    let dir = tempfile::TempDir::new().expect("tempdir");
    let mut command = Command::new(env!("CARGO_BIN_EXE_zeal"));
    command
        .args(["sandbox", "revoke"])
        .env("ZEAL_STATE_DIR", dir.path().join("state"))
        .env("ZEAL_CONFIG_DIR", dir.path().join("config"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let (done, finished) = mpsc::channel();
    std::thread::spawn(move || done.send(command.output()));
    let output = finished.recv_timeout(WAIT).expect("in time").expect("zeal");
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim_end(),
        "No file permissions to remove."
    );
}

#[cfg(windows)]
#[test]
fn zeal_sandbox_revoke_restores_recorded_grant_end_to_end() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let state_dir = dir.path().join("state");
    let config_dir = dir.path().join("config");
    let target = dir.path().join("ws");
    std::fs::create_dir_all(&target).expect("mkdir ws");

    let mut ledger =
        zeal_sandbox::GrantLedger::open(&state_dir.join("sandbox")).expect("open grant ledger");
    ledger
        .grant(&target, zeal_sandbox::GrantRight::ReadWrite)
        .expect("grant read/write");
    drop(ledger);

    let run_revoke = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_zeal"));
        command
            .args(["sandbox", "revoke"])
            .env("ZEAL_STATE_DIR", &state_dir)
            .env("ZEAL_CONFIG_DIR", &config_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let (done, finished) = mpsc::channel();
        std::thread::spawn(move || done.send(command.output()));
        finished.recv_timeout(WAIT).expect("in time").expect("zeal")
    };

    let first = run_revoke();
    assert!(first.status.success(), "{first:?}");
    let first_out = String::from_utf8_lossy(&first.stdout);
    assert!(
        !first_out.contains("No file permissions to remove."),
        "expected revocation output, got: {first_out}"
    );

    let second = run_revoke();
    assert!(second.status.success(), "{second:?}");
    assert_eq!(
        String::from_utf8_lossy(&second.stdout).trim_end(),
        "No file permissions to remove."
    );
}
