use serde_json::Value;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

use super::git_support;
use git_support::run_git;

fn zeal_bin() -> &'static str {
    env!("CARGO_BIN_EXE_zeal")
}

fn configure_isolated_env(cmd: &mut Command, state: &Path, config: &Path, pipe: &str) {
    cmd.env("ZEAL_STATE_DIR", state)
        .env("ZEAL_CONFIG_DIR", config)
        .env("ZEAL_IPC_ENDPOINT", pipe);
}

fn unique_pipe(state: &std::path::Path) -> String {
    if cfg!(windows) {
        format!(r"\\.\pipe\zeal-test-queue-{}", uuid::Uuid::new_v4())
    } else {
        // Short, because macOS allows only 104 bytes for the path of a socket.
        state.join("daemon.sock").to_string_lossy().into_owned()
    }
}

#[test]
fn cli_help_lists_queue_and_review_subcommands() {
    let top = Command::new(zeal_bin())
        .arg("--help")
        .output()
        .expect("zeal --help");
    assert!(top.status.success());
    let stdout = String::from_utf8_lossy(&top.stdout);
    for expected in ["queue", "review"] {
        assert!(
            stdout.contains(expected),
            "zeal --help missing `{expected}`:\n{stdout}"
        );
    }

    let q_help = Command::new(zeal_bin())
        .args(["queue", "--help"])
        .output()
        .expect("zeal queue --help");
    assert!(q_help.status.success());
    let q_out = String::from_utf8_lossy(&q_help.stdout);
    for sub in ["add", "ls", "cancel"] {
        assert!(
            q_out.contains(sub),
            "zeal queue --help missing `{sub}`:\n{q_out}"
        );
    }
}

#[test]
fn cli_queue_add_ls_and_cancel_roundtrip_against_daemon() {
    let state = TempDir::new().expect("state");
    let config = TempDir::new().expect("config");
    let repo = TempDir::new().expect("repo");
    let pipe = unique_pipe(state.path());

    run_git(repo.path(), &["init", "-b", "main"]);
    run_git(repo.path(), &["config", "user.email", "test@zeal.local"]);
    run_git(repo.path(), &["config", "user.name", "Zeal Test"]);
    std::fs::write(repo.path().join("README.md"), "hello\n").expect("write readme");
    run_git(repo.path(), &["add", "."]);
    run_git(repo.path(), &["commit", "-m", "init"]);

    // Disable OS desktop notifications during automated CI tests.
    std::fs::write(
        config.path().join("config.toml"),
        "[queue]\nnotifications_enabled = false\n",
    )
    .expect("write config.toml");

    // Start an isolated daemon with null stdio so it never leaks or blocks Command::output().
    struct ChildGuard(std::process::Child);
    impl Drop for ChildGuard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let mut daemon_cmd = Command::new(zeal_bin());
    configure_isolated_env(&mut daemon_cmd, state.path(), config.path(), &pipe);
    let _daemon = ChildGuard(
        daemon_cmd
            .arg("daemon")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn daemon"),
    );
    let token_path = state.path().join("control.token");
    let token_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !token_path.exists() && std::time::Instant::now() < token_deadline {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(token_path.exists(), "daemon did not write control.token");

    // Enqueue a task using the built-in echo backend in an isolated worktree.
    let mut add_cmd = Command::new(zeal_bin());
    configure_isolated_env(&mut add_cmd, state.path(), config.path(), &pipe);
    let add_out = add_cmd
        .current_dir(repo.path())
        .args([
            "queue",
            "add",
            "hello from queue",
            "--backend",
            "echo",
            "--isolation",
            "worktree",
            "--json",
        ])
        .output()
        .expect("zeal queue add");
    assert!(
        add_out.status.success(),
        "zeal queue add failed:\nstderr: {}\nstdout: {}",
        String::from_utf8_lossy(&add_out.stderr),
        String::from_utf8_lossy(&add_out.stdout)
    );
    let add_json: Value = serde_json::from_slice(&add_out.stdout).expect("json array");
    let tasks = add_json.as_array().expect("tasks array");
    assert_eq!(tasks.len(), 1);
    let task_id = tasks[0]["id"].as_str().expect("task id").to_string();

    // Poll `zeal queue ls --json` until the echo task finishes Done.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut done = false;
    while std::time::Instant::now() < deadline {
        let mut ls_cmd = Command::new(zeal_bin());
        configure_isolated_env(&mut ls_cmd, state.path(), config.path(), &pipe);
        let ls_out = ls_cmd
            .current_dir(repo.path())
            .args(["queue", "ls", "--json"])
            .output()
            .expect("zeal queue ls");
        assert!(
            ls_out.status.success(),
            "zeal queue ls failed: {}",
            String::from_utf8_lossy(&ls_out.stderr)
        );
        let ls_json: Value = serde_json::from_slice(&ls_out.stdout).expect("ls json");
        if let Some(t) = ls_json
            .as_array()
            .and_then(|arr| arr.iter().find(|t| t["id"].as_str() == Some(&task_id)))
            && t["status"].as_str() == Some("done")
        {
            assert!(
                t["worktree_id"].as_str().is_some(),
                "worktree task should record worktree_id: {t}"
            );
            done = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(done, "queued echo task did not reach done state");

    // Calling cancel on a completed task succeeds cleanly via daemon IPC.
    let mut cancel_cmd = Command::new(zeal_bin());
    configure_isolated_env(&mut cancel_cmd, state.path(), config.path(), &pipe);
    let cancel_out = cancel_cmd
        .current_dir(repo.path())
        .args(["queue", "cancel", &task_id])
        .output()
        .expect("zeal queue cancel");
    assert!(
        cancel_out.status.success(),
        "zeal queue cancel failed: {}",
        String::from_utf8_lossy(&cancel_out.stderr)
    );
}
