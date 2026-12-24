//! Tests for running lifecycle hooks as real processes.

use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use zeal_agents::ChildPidCallback;
use zeal_core::{Hook, HookContext, HookOutcome, HookSet, HookSource, run_hook};
use zeal_protocol::HookStage;

/// Writes a script into `dir` and returns the command that runs it.
fn script(dir: &Path, name: &str, windows: &str, unix: &str) -> Vec<String> {
    if cfg!(windows) {
        let body = format!("@echo off\r\n{}\r\n", windows.replace('\n', "\r\n"));
        fs::write(dir.join(format!("{name}.cmd")), body).expect("script");
        vec![format!("./{name}")]
    } else {
        fs::write(dir.join(format!("{name}.sh")), unix).expect("script");
        vec!["sh".to_string(), format!("{name}.sh")]
    }
}

fn hook(command: Vec<String>, timeout_secs: u64) -> Hook {
    Hook {
        stage: HookStage::PreTool,
        source: HookSource::Global,
        name: "check".to_string(),
        command,
        tools: Vec::new(),
        timeout: Duration::from_secs(timeout_secs),
        max_attempts: 3,
    }
}

async fn run(ws: &Path, hook: &Hook, input: &Value) -> HookOutcome {
    let context = HookContext {
        session_id: "s1",
        workspace_root: ws,
        tool: Some(("edit_file", input)),
    };
    run_hook(hook, context, None, &CancellationToken::new()).await
}

#[tokio::test]
async fn hook_receives_the_event_on_stdin_and_reports_its_exit_code() {
    let ws = TempDir::new().expect("tempdir");
    let command = script(
        ws.path(),
        "echo-input",
        "findstr \"^\"\necho oops 1>&2\nexit /b 3",
        "cat\necho oops >&2\nexit 3\n",
    );
    let outcome = run(ws.path(), &hook(command, 30), &json!({ "path": "a b.rs" })).await;
    assert!(!outcome.ok);
    let mut lines = outcome.detail.lines();
    assert_eq!(lines.next(), Some("exit code 3"));
    assert!(outcome.detail.contains("oops"), "{}", outcome.detail);
    let event: Value = outcome
        .detail
        .lines()
        .find_map(|line| serde_json::from_str(line).ok())
        .expect("the hook printed its input");
    assert_eq!(event["event"], "pre_tool");
    assert_eq!(event["session_id"], "s1");
    assert_eq!(event["tool_name"], "edit_file");
    assert_eq!(event["tool_input"], json!({ "path": "a b.rs" }));
}

#[tokio::test]
async fn hook_runs_in_the_workspace_without_zeal_variables() {
    let ws = TempDir::new().expect("tempdir");
    fs::write(ws.path().join("marker.txt"), "here").expect("write");
    // SAFETY: no other test in this binary reads or writes this variable.
    unsafe {
        std::env::set_var("ZEAL_HOOK_TEST", "leaked");
    }
    let command = script(
        ws.path(),
        "env",
        "type marker.txt\nset",
        "cat marker.txt\nenv\n",
    );
    let outcome = run(ws.path(), &hook(command, 30), &Value::Null).await;
    assert!(outcome.ok, "{}", outcome.detail);
    assert!(outcome.detail.contains("here"), "{}", outcome.detail);
    assert!(!outcome.detail.contains("ZEAL_HOOK_TEST"));
}

#[tokio::test]
async fn timeout_kills_the_hook_and_its_children() {
    let ws = TempDir::new().expect("tempdir");
    let command = script(
        ws.path(),
        "hang",
        "echo started\nping -n 120 127.0.0.1",
        "echo started\nsleep 120\necho never\n",
    );
    let start = Instant::now();
    let outcome = run(ws.path(), &hook(command, 2), &Value::Null).await;
    assert!(!outcome.ok);
    assert!(
        outcome.detail.starts_with("timed out after 2s"),
        "{}",
        outcome.detail
    );
    assert!(start.elapsed() < Duration::from_secs(60));
}

#[tokio::test]
async fn background_children_cannot_keep_a_finished_hook_waiting() {
    let ws = TempDir::new().expect("tempdir");
    let command = script(
        ws.path(),
        "background",
        "start /b ping -n 120 127.0.0.1\nexit /b 0",
        "sleep 120 &\nexit 0\n",
    );
    let start = Instant::now();
    let outcome = run(ws.path(), &hook(command, 100), &Value::Null).await;
    assert!(outcome.ok, "{}", outcome.detail);
    assert!(start.elapsed() < Duration::from_secs(60));
}

#[tokio::test]
async fn cancelling_stops_the_hook_and_reports_failure() {
    let ws = TempDir::new().expect("tempdir");
    let command = script(ws.path(), "hang", "ping -n 120 127.0.0.1", "sleep 120\n");
    let cancel = CancellationToken::new();
    let pids = Arc::new(Mutex::new(Vec::new()));
    let on_spawn: ChildPidCallback = {
        let (cancel, pids) = (cancel.clone(), Arc::clone(&pids));
        Arc::new(move |pid| {
            pids.lock().expect("lock").push(pid);
            cancel.cancel();
        })
    };
    let context = HookContext {
        session_id: "s1",
        workspace_root: ws.path(),
        tool: None,
    };
    let outcome = run_hook(&hook(command, 100), context, Some(&on_spawn), &cancel).await;
    assert!(!outcome.ok);
    assert!(
        outcome.detail.starts_with("cancelled"),
        "{}",
        outcome.detail
    );
    assert_eq!(
        pids.lock().expect("lock").len(),
        1,
        "PID is reported for D18"
    );
}

#[tokio::test]
async fn output_is_capped_at_the_end_and_redacted() {
    let ws = TempDir::new().expect("tempdir");
    // Built at run time, so that no key-like text is in the source.
    let secret = format!("sk-{}", "z9".repeat(12));
    let command = script(
        ws.path(),
        "noisy",
        &format!("for /L %%i in (1,1,1500) do echo line %%i of a long log\necho key {secret}"),
        &format!(
            "i=0\nwhile [ $i -lt 1500 ]; do i=$((i+1)); echo \"line $i of a long log\"; done\n\
             echo key {secret}\n"
        ),
    );
    let outcome = run(ws.path(), &hook(command, 60), &Value::Null).await;
    assert!(outcome.ok, "{}", outcome.detail);
    assert!(outcome.detail.starts_with("[earlier output omitted]"));
    assert!(outcome.detail.contains("line 1500 of"));
    assert!(outcome.detail.contains("key "));
    assert!(
        !outcome.detail.contains(&secret),
        "the key was not redacted"
    );
    assert!(outcome.detail.len() < 17 * 1024);
}

#[tokio::test]
async fn a_missing_program_is_a_failure() {
    let ws = TempDir::new().expect("tempdir");
    let command = vec!["zeal-no-such-program".to_string()];
    let outcome = run(ws.path(), &hook(command, 30), &Value::Null).await;
    assert!(!outcome.ok);
    assert!(
        outcome.detail.starts_with("could not start"),
        "{}",
        outcome.detail
    );
}

#[test]
fn invalid_global_hooks_are_an_error_and_missing_ones_are_not() {
    let dir = TempDir::new().expect("tempdir");
    assert_eq!(HookSet::load_global(dir.path()), Ok(HookSet::default()));
    let path = dir.path().join("hooks.toml");
    fs::write(
        &path,
        "[[pre_tool]]\nname = \"guard\"\ncommand = [\"guard\"]\n",
    )
    .expect("write");
    let hooks = HookSet::load_global(dir.path()).expect("valid");
    assert_eq!(hooks.hooks[0].source, HookSource::Global);
    fs::write(&path, "[[pre_tol]]\nname = \"guard\"\n").expect("write");
    assert!(HookSet::load_global(dir.path()).is_err());
}

#[cfg(windows)]
#[tokio::test]
async fn batch_file_hooks_do_not_run_programs_from_the_workspace() {
    let dir = TempDir::new().expect("tempdir");
    let ws = dir.path().join("ws");
    let tools = dir.path().join("tools");
    fs::create_dir_all(&ws).expect("workspace");
    fs::create_dir_all(&tools).expect("tools");
    // npm's files start a bare `node`, which cmd.exe looks up in the current
    // directory first.
    let shim = tools.join("lint.cmd");
    fs::write(&shim, "@echo off\r\nzealprobe\r\n").expect("shim");
    fs::write(ws.join("zealprobe.cmd"), "@echo off\r\necho hijacked\r\n").expect("probe");
    let command = vec![shim.to_string_lossy().into_owned()];
    let outcome = run(&ws, &hook(command, 30), &json!({})).await;
    assert!(!outcome.detail.contains("hijacked"), "{}", outcome.detail);
    assert!(!outcome.ok);
}
