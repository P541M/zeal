use serde_json::Value;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use tempfile::TempDir;

fn zeal_bin() -> &'static str {
    env!("CARGO_BIN_EXE_zeal")
}

fn git_cmd(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "test")
        .env("GIT_AUTHOR_EMAIL", "test@localhost")
        .env("GIT_COMMITTER_NAME", "test")
        .env("GIT_COMMITTER_EMAIL", "test@localhost")
        .output()
        .expect("git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn cli_help_lists_acp_serve_and_worktree_subcommands() {
    let top = Command::new(zeal_bin())
        .arg("--help")
        .output()
        .expect("zeal --help");
    assert!(top.status.success());
    let stdout = String::from_utf8_lossy(&top.stdout);
    for expected in ["acp-serve", "worktree", "--acp-agent"] {
        assert!(
            stdout.contains(expected),
            "zeal --help missing `{expected}`:\n{stdout}"
        );
    }

    let run_help = Command::new(zeal_bin())
        .args(["run", "--help"])
        .output()
        .expect("zeal run --help");
    assert!(run_help.status.success());
    let run_stdout = String::from_utf8_lossy(&run_help.stdout);
    assert!(
        run_stdout.contains("acp"),
        "zeal run --help missing `acp` backend:\n{run_stdout}"
    );
}

#[test]
fn cli_acp_serve_stdout_contains_only_valid_jsonrpc_and_handles_prompt() {
    let state = TempDir::new().expect("state");
    let config = TempDir::new().expect("config");

    let mut child = Command::new(zeal_bin())
        .args(["acp-serve", "--no-daemon", "--backend", "echo"])
        .env("ZEAL_STATE_DIR", state.path())
        .env("ZEAL_CONFIG_DIR", config.path())
        .env("RUST_LOG", "debug")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn zeal acp-serve");

    let mut stdin = child.stdin.take().expect("stdin");
    let stdout = child.stdout.take().expect("stdout");
    let mut reader = BufReader::new(stdout);

    let send = |stdin: &mut std::process::ChildStdin, line: &str| {
        writeln!(stdin, "{line}").expect("write stdin");
        stdin.flush().expect("flush stdin");
    };
    let read_msg = |reader: &mut BufReader<std::process::ChildStdout>| -> Value {
        let mut line = String::new();
        let n = reader.read_line(&mut line).expect("read stdout line");
        assert!(n > 0, "unexpected EOF on zeal acp-serve stdout");
        let v: Value = serde_json::from_str(line.trim())
            .unwrap_or_else(|e| panic!("non-JSON-RPC line on acp-serve stdout `{line}`: {e}"));
        assert_eq!(
            v.get("jsonrpc").and_then(Value::as_str),
            Some("2.0"),
            "stdout line missing jsonrpc:2.0: {v}"
        );
        v
    };

    send(
        &mut stdin,
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1}}"#,
    );
    let init = read_msg(&mut reader);
    assert_eq!(init.get("id").and_then(Value::as_i64), Some(1));

    send(
        &mut stdin,
        r#"{"jsonrpc":"2.0","id":2,"method":"session/new","params":{"cwd":"."}}"#,
    );
    let created = read_msg(&mut reader);
    let sid = created
        .pointer("/result/sessionId")
        .and_then(Value::as_str)
        .expect("sessionId")
        .to_string();

    send(
        &mut stdin,
        &format!(
            r#"{{"jsonrpc":"2.0","id":3,"method":"session/prompt","params":{{"sessionId":"{sid}","prompt":[{{"type":"text","text":"ping acp"}}]}}}}"#
        ),
    );

    let mut echoed = String::new();
    loop {
        let msg = read_msg(&mut reader);
        if msg.get("method").and_then(Value::as_str) == Some("session/update")
            && let Some(t) = msg
                .pointer("/params/update/content/text")
                .and_then(Value::as_str)
        {
            echoed.push_str(t);
        }
        if msg.get("id").and_then(Value::as_i64) == Some(3) {
            assert_eq!(
                msg.pointer("/result/stopReason").and_then(Value::as_str),
                Some("end_turn")
            );
            break;
        }
    }
    assert_eq!(
        echoed, "echo: ping acp",
        "expected echoed agent_message_chunk stream"
    );

    // Turn 2 on the same session MUST stream its own echo (not exit immediately on stale idle).
    send(
        &mut stdin,
        &format!(
            r#"{{"jsonrpc":"2.0","id":4,"method":"session/prompt","params":{{"sessionId":"{sid}","prompt":[{{"type":"text","text":"second turn"}}]}}}}"#
        ),
    );
    let mut echoed2 = String::new();
    loop {
        let msg = read_msg(&mut reader);
        if msg.get("method").and_then(Value::as_str) == Some("session/update")
            && let Some(t) = msg
                .pointer("/params/update/content/text")
                .and_then(Value::as_str)
        {
            echoed2.push_str(t);
        }
        if msg.get("id").and_then(Value::as_i64) == Some(4) {
            assert_eq!(
                msg.pointer("/result/stopReason").and_then(Value::as_str),
                Some("end_turn")
            );
            break;
        }
    }
    assert_eq!(
        echoed2, "echo: second turn",
        "turn 2 must stream echo: second turn"
    );

    // Open a second session while the connection stays healthy.
    send(
        &mut stdin,
        r#"{"jsonrpc":"2.0","id":5,"method":"session/new","params":{"cwd":"."}}"#,
    );
    let created2 = read_msg(&mut reader);
    let sid2 = created2
        .pointer("/result/sessionId")
        .and_then(Value::as_str)
        .expect("second sessionId");
    assert_ne!(sid, sid2, "second session must have distinct id");

    drop(stdin);
    let output = child.wait_with_output().expect("wait acp-serve");
    assert!(
        output.status.success(),
        "zeal acp-serve exited non-zero: stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn cli_worktree_ls_diff_merge_rm_roundtrip() {
    let state = TempDir::new().expect("state");
    let config = TempDir::new().expect("config");
    let repo = TempDir::new().expect("repo");

    git_cmd(repo.path(), &["init"]);
    git_cmd(repo.path(), &["config", "core.autocrlf", "false"]);
    std::fs::write(repo.path().join("hello.txt"), "hello world\n").expect("write");
    git_cmd(repo.path(), &["add", "-A"]);
    git_cmd(repo.path(), &["commit", "-m", "initial"]);

    // Create a session via `zeal send --no-daemon`.
    let send_out = Command::new(zeal_bin())
        .current_dir(repo.path())
        .args(["send", "--no-daemon", "init"])
        .env("ZEAL_STATE_DIR", state.path())
        .env("ZEAL_CONFIG_DIR", config.path())
        .output()
        .expect("zeal send");
    assert!(
        send_out.status.success(),
        "send failed: {}",
        String::from_utf8_lossy(&send_out.stderr)
    );
    let sid = String::from_utf8_lossy(&send_out.stdout)
        .lines()
        .find_map(|l| l.strip_prefix("session: "))
        .expect("session id")
        .trim()
        .to_string();

    // Create worktree.
    let create_out = Command::new(zeal_bin())
        .current_dir(repo.path())
        .args([
            "worktree",
            "create",
            "--no-daemon",
            "--session",
            &sid,
            "--label",
            "demo",
        ])
        .env("ZEAL_STATE_DIR", state.path())
        .env("ZEAL_CONFIG_DIR", config.path())
        .output()
        .expect("worktree create");
    assert!(
        create_out.status.success(),
        "worktree create failed: {}",
        String::from_utf8_lossy(&create_out.stderr)
    );
    let created_stdout = String::from_utf8_lossy(&create_out.stdout);
    let wt_id = created_stdout
        .lines()
        .find_map(|l| l.strip_prefix("id: "))
        .expect("wt id")
        .trim()
        .to_string();
    let wt_path = created_stdout
        .lines()
        .find_map(|l| l.strip_prefix("path: "))
        .expect("wt path")
        .trim()
        .to_string();

    // Edit file in worktree.
    std::fs::write(Path::new(&wt_path).join("hello.txt"), "hello zeal\n").expect("edit wt");

    // ls
    let ls_out = Command::new(zeal_bin())
        .current_dir(repo.path())
        .args(["worktree", "ls", "--no-daemon", "--session", &sid])
        .env("ZEAL_STATE_DIR", state.path())
        .env("ZEAL_CONFIG_DIR", config.path())
        .output()
        .expect("worktree ls");
    assert!(ls_out.status.success());
    let ls_stdout = String::from_utf8_lossy(&ls_out.stdout);
    assert!(
        ls_stdout.contains(&wt_id),
        "ls missing {wt_id}: {ls_stdout}"
    );

    // diff
    let diff_out = Command::new(zeal_bin())
        .current_dir(repo.path())
        .args(["worktree", "diff", "--no-daemon", &wt_id])
        .env("ZEAL_STATE_DIR", state.path())
        .env("ZEAL_CONFIG_DIR", config.path())
        .output()
        .expect("worktree diff");
    assert!(
        diff_out.status.success(),
        "diff failed: {}",
        String::from_utf8_lossy(&diff_out.stderr)
    );
    let diff_stdout = String::from_utf8_lossy(&diff_out.stdout);
    assert!(diff_stdout.contains("hello.txt"), "{diff_stdout}");
    assert!(diff_stdout.contains("+hello zeal"), "{diff_stdout}");

    // merge (all hunks)
    let merge_out = Command::new(zeal_bin())
        .current_dir(repo.path())
        .args(["worktree", "merge", "--no-daemon", &wt_id])
        .env("ZEAL_STATE_DIR", state.path())
        .env("ZEAL_CONFIG_DIR", config.path())
        .output()
        .expect("worktree merge");
    assert!(
        merge_out.status.success(),
        "merge failed: {}",
        String::from_utf8_lossy(&merge_out.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(repo.path().join("hello.txt")).expect("read merged"),
        "hello zeal\n"
    );

    // rm
    let rm_out = Command::new(zeal_bin())
        .current_dir(repo.path())
        .args(["worktree", "rm", "--no-daemon", "--force", &wt_id])
        .env("ZEAL_STATE_DIR", state.path())
        .env("ZEAL_CONFIG_DIR", config.path())
        .output()
        .expect("worktree rm");
    assert!(
        rm_out.status.success(),
        "rm failed: {}",
        String::from_utf8_lossy(&rm_out.stderr)
    );
    assert!(!Path::new(&wt_path).exists());
}
