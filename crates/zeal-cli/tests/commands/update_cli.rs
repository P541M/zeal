//! `zeal update` and `zeal daemon stop` of the built program. No request leaves the computer:
//! the test build has no update key.

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::Duration;
use tempfile::TempDir;
use uuid::Uuid;

const HANG_GUARD: Duration = Duration::from_secs(30);

struct Home {
    state: TempDir,
    config: TempDir,
    endpoint: String,
}

impl Home {
    fn new() -> Self {
        let state = TempDir::new().expect("state directory");
        let endpoint = if cfg!(windows) {
            format!(r"\\.\pipe\zeal-update-test-{}", Uuid::new_v4())
        } else {
            // Short, because macOS allows only 104 bytes for the path of a socket.
            state
                .path()
                .join("daemon.sock")
                .to_string_lossy()
                .into_owned()
        };
        Self {
            state,
            config: TempDir::new().expect("config directory"),
            endpoint,
        }
    }

    fn zeal(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_zeal"));
        command
            .args(args)
            .env("ZEAL_STATE_DIR", self.state.path())
            .env("ZEAL_CONFIG_DIR", self.config.path())
            .env("ZEAL_IPC_ENDPOINT", &self.endpoint)
            .env_remove("RUST_LOG")
            .stdin(Stdio::null());
        command
    }

    /// Runs a command that has to end by itself.
    fn run(&self, args: &[&str]) -> Output {
        let child = self
            .zeal(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start zeal");
        let (tx, rx) = channel();
        std::thread::spawn(move || tx.send(child.wait_with_output()));
        rx.recv_timeout(HANG_GUARD)
            .expect("zeal ends in time")
            .expect("output")
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn a_build_without_a_key_says_so_and_exits_1() {
    assert!(
        option_env!("ZEAL_UPDATE_PUBLIC_KEY").is_none(),
        "unset ZEAL_UPDATE_PUBLIC_KEY to run the tests: they must not ask for releases"
    );
    let home = Home::new();
    for args in [&["update"][..], &["update", "--check"]] {
        // A `-cli` build for macOS or Linux refuses to install before it looks for a key.
        if args.len() == 1 && cfg!(all(not(windows), not(feature = "gui"))) {
            continue;
        }
        let output = home.run(args);
        assert_eq!(output.status.code(), Some(1), "{}", text(&output.stderr));
        assert!(
            text(&output.stderr).contains("no embedded update verification key"),
            "{}",
            text(&output.stderr)
        );
    }
}

#[test]
fn daemon_stop_without_a_daemon_exits_0() {
    let home = Home::new();
    let output = home.run(&["daemon", "stop"]);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    assert_eq!(text(&output.stdout).trim(), "Zeal is not running.");
}

struct Daemon {
    child: Child,
    /// Lines of the daemon's log. Closed when the process is gone.
    log: Receiver<String>,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Daemon {
    fn start(home: &Home) -> Self {
        let mut child = home
            .zeal(&["daemon", "--background"])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start the daemon");
        let stderr = child.stderr.take().expect("stderr");
        let (tx, log) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                let _ = tx.send(line);
            }
        });
        let daemon = Self { child, log };
        // Written after the endpoint is bound.
        loop {
            let line = daemon
                .log
                .recv_timeout(HANG_GUARD)
                .expect("the daemon starts");
            if line.contains("starting zeal daemon") {
                return daemon;
            }
        }
    }
}

#[test]
fn daemon_stop_ends_a_running_daemon() {
    let home = Home::new();
    let mut daemon = Daemon::start(&home);

    let output = home.run(&["daemon", "stop"]);
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    assert_eq!(text(&output.stdout).trim(), "Zeal stopped.");
    // On Windows the command returns only after the process has ended.
    #[cfg(windows)]
    assert!(daemon.child.try_wait().expect("status").is_some());
    loop {
        match daemon.log.recv_timeout(HANG_GUARD) {
            Ok(_) => {}
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => panic!("the daemon is still running"),
        }
    }
    assert!(daemon.child.wait().expect("exit").success());
}
