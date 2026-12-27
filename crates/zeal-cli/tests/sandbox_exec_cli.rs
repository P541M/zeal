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
    let spec = r#"{"proxy":null,"syscall_filter":false,"container":null}"#;
    let mut args = vec!["--spec", spec, "--"];
    args.extend(program);
    assert_eq!(exit_code_of(&args), Some(7));
    assert_eq!(exit_code_of(&["--spec", "{}", "--", "zeal"]), Some(2));
}
