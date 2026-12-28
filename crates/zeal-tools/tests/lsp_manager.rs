#[path = "support/fake_lsp.rs"]
mod fake_lsp;

use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use zeal_tools::lsp::{
    ExcludeFn, LspManager, LspStatus, ProcessHooks, ServerSpec, Severity, WorkspaceServers,
};

fn default_exclude() -> ExcludeFn {
    Arc::new(|rel: &str, globs: &[String]| {
        globs.iter().any(|g| {
            let prefix = g.trim_end_matches("/**");
            rel == prefix || rel.starts_with(&format!("{prefix}/"))
        })
    })
}

type PidLog = Arc<Mutex<Vec<u32>>>;

fn recording_hooks() -> (ProcessHooks, PidLog, PidLog) {
    let spawned = Arc::new(Mutex::new(Vec::new()));
    let exited = Arc::new(Mutex::new(Vec::new()));
    let s = Arc::clone(&spawned);
    let e = Arc::clone(&exited);
    let hooks = ProcessHooks {
        on_spawn: Arc::new(move |pid| {
            s.lock().expect("spawn lock").push(pid);
        }),
        on_exit: Arc::new(move |pid| {
            e.lock().expect("exit lock").push(pid);
        }),
    };
    (hooks, spawned, exited)
}

fn rust_ws(dir: &TempDir) -> (PathBuf, PathBuf) {
    let root = dir.path().to_path_buf();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .expect("Cargo.toml");
    let src = root.join("src");
    fs::create_dir_all(&src).expect("src dir");
    let lib = src.join("lib.rs");
    fs::write(&lib, "pub fn ok() {}\n").expect("lib.rs");
    (root, lib)
}

fn fake_spec(name: &str, ext: &str, scenario: &str, log: &Path) -> ServerSpec {
    ServerSpec {
        name: name.to_string(),
        command: fake_lsp::command(scenario, log),
        extensions: vec![ext.to_string()],
        language_id: name.to_string(),
        from_project: false,
    }
}

fn read_log(path: &Path) -> Vec<Value> {
    let Ok(content) = fs::read_to_string(path) else {
        return Vec::new();
    };
    content
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .collect()
}

#[cfg(windows)]
fn process_is_alive(pid: u32) -> bool {
    let output = std::process::Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/NH"])
        .output();
    output
        .map(|o| String::from_utf8_lossy(&o.stdout).contains(&pid.to_string()))
        .unwrap_or(false)
}

#[cfg(not(windows))]
fn process_is_alive(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

#[tokio::test]
async fn reports_an_error_introduced_by_an_edit() {
    let ws = TempDir::new().expect("ws");
    let log_dir = TempDir::new().expect("log");
    let log = log_dir.path().join("lsp.jsonl");
    let (root, lib) = rust_ws(&ws);

    let (hooks, _, _) = recording_hooks();
    let mgr = LspManager::new(hooks, Duration::from_secs(600), default_exclude());
    mgr.configure(
        &root,
        Some(WorkspaceServers {
            servers: vec![fake_spec("rust", "rs", "normal", &log)],
            run_project_code: false,
            protected_globs: vec![],
        }),
    );

    mgr.open(&root, &lib);

    // Edit to introduce BROKEN.
    fs::write(&lib, "pub fn ok() { BROKEN }\n").expect("write broken");
    let report = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.after_edit(&root, &lib, Duration::from_secs(5)),
    )
    .await
    .expect("after_edit timeout")
    .expect("rust server report");
    assert_eq!(report.status, LspStatus::Confirmed);
    assert_eq!(report.new.len(), 1);
    assert_eq!(report.new[0].severity, Severity::Error);
    assert_eq!(report.new[0].code.as_deref(), Some("E0308"));

    // Fix the file.
    fs::write(&lib, "pub fn ok() {}\n").expect("write fixed");
    let report2 = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.after_edit(&root, &lib, Duration::from_secs(5)),
    )
    .await
    .expect("after_edit 2 timeout")
    .expect("rust server report 2");
    assert_eq!(report2.status, LspStatus::Confirmed);
    assert!(
        report2.new.is_empty(),
        "expected no new problems: {report2:?}"
    );
}

#[tokio::test]
async fn silent_server_does_not_delay_an_edit_beyond_the_wait() {
    let ws = TempDir::new().expect("ws");
    let log_dir = TempDir::new().expect("log");
    let log = log_dir.path().join("lsp.jsonl");
    let (root, lib) = rust_ws(&ws);

    let (hooks, _, _) = recording_hooks();
    let mgr = LspManager::new(hooks, Duration::from_secs(600), default_exclude());
    mgr.configure(
        &root,
        Some(WorkspaceServers {
            servers: vec![fake_spec("rust", "rs", "silent", &log)],
            run_project_code: false,
            protected_globs: vec![],
        }),
    );

    let report = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.after_edit(&root, &lib, Duration::from_millis(200)),
    )
    .await
    .expect("after_edit timeout")
    .expect("report");
    assert_eq!(report.status, LspStatus::NoResultYet);
}

#[tokio::test]
async fn missing_program_and_early_exit_are_reported() {
    let ws = TempDir::new().expect("ws");
    let log_dir = TempDir::new().expect("log");
    let log = log_dir.path().join("lsp.jsonl");
    let (root, lib) = rust_ws(&ws);

    let (hooks, _, _) = recording_hooks();
    let mgr = LspManager::new(hooks, Duration::from_secs(600), default_exclude());

    // 1. Unknown program name.
    mgr.configure(
        &root,
        Some(WorkspaceServers {
            servers: vec![ServerSpec {
                name: "rust".to_string(),
                command: vec!["zeal_nonexistent_lsp_binary_999".to_string()],
                extensions: vec!["rs".to_string()],
                language_id: "rust".to_string(),
                from_project: false,
            }],
            run_project_code: false,
            protected_globs: vec![],
        }),
    );
    let r1 = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.after_edit(&root, &lib, Duration::from_secs(2)),
    )
    .await
    .expect("timeout")
    .expect("report 1");
    assert!(matches!(r1.status, LspStatus::Unavailable(_)), "got {r1:?}");

    // 2. Program that exits immediately with stderr message.
    mgr.configure(
        &root,
        Some(WorkspaceServers {
            servers: vec![fake_spec("rust", "rs", "exit", &log)],
            run_project_code: false,
            protected_globs: vec![],
        }),
    );
    let r2 = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.after_edit(&root, &lib, Duration::from_secs(2)),
    )
    .await
    .expect("timeout")
    .expect("report 2");
    match &r2.status {
        LspStatus::Unavailable(msg) => {
            assert!(
                msg.contains("component is missing"),
                "expected stderr message, got: {msg}"
            );
        }
        other => panic!("expected Unavailable, got {other:?}"),
    }
}

#[tokio::test]
async fn crashed_server_is_restarted_at_most_twice() {
    let ws = TempDir::new().expect("ws");
    let log_dir = TempDir::new().expect("log");
    let log = log_dir.path().join("lsp.jsonl");
    let (root, lib) = rust_ws(&ws);

    let (hooks, _, _) = recording_hooks();
    let mgr = LspManager::new(hooks, Duration::from_secs(600), default_exclude());
    mgr.configure(
        &root,
        Some(WorkspaceServers {
            servers: vec![fake_spec("rust", "rs", "crash_on_change", &log)],
            run_project_code: false,
            protected_globs: vec![],
        }),
    );

    for i in 0..5 {
        fs::write(&lib, format!("pub fn v{i}() {{}}\n")).expect("write");
        let report = tokio::time::timeout(
            Duration::from_secs(10),
            mgr.after_edit(&root, &lib, Duration::from_secs(2)),
        )
        .await
        .expect("timeout")
        .expect("report");
        assert!(
            matches!(report.status, LspStatus::Unavailable(_)),
            "edit {i} expected Unavailable, got {report:?}"
        );
    }

    let entries = read_log(&log);
    let init_count = entries
        .iter()
        .filter(|v| v.get("method").and_then(Value::as_str) == Some("initialize"))
        .count();
    assert_eq!(
        init_count, 3,
        "expected 3 initialize calls, got {init_count}"
    );
}

#[tokio::test]
async fn static_profile_refuses_other_servers_and_blockers() {
    let ws = TempDir::new().expect("ws");
    let log_dir = TempDir::new().expect("log");
    let log = log_dir.path().join("lsp.jsonl");
    let (root, lib) = rust_ws(&ws);
    let py = root.join("app.py");
    fs::write(&py, "x = 1\n").expect("write py");

    let (hooks, spawned, _) = recording_hooks();
    let mgr = LspManager::new(hooks, Duration::from_secs(600), default_exclude());
    mgr.configure(
        &root,
        Some(WorkspaceServers {
            servers: vec![
                fake_spec("python", "py", "normal", &log),
                fake_spec("rust", "rs", "normal", &log),
            ],
            run_project_code: false,
            protected_globs: vec![],
        }),
    );

    // Non-rust server refused in static profile.
    let py_rep = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.after_edit(&root, &py, Duration::from_secs(2)),
    )
    .await
    .expect("timeout")
    .expect("py report");
    assert!(
        matches!(&py_rep.status, LspStatus::Unavailable(m) if m.contains("run_project_code = true")),
        "got {py_rep:?}"
    );

    // Blocker prevents rust server from starting.
    fs::create_dir_all(root.join(".cargo")).expect("mkdir .cargo");
    fs::write(root.join(".cargo/config.toml"), "[build]\n").expect("write cargo config");
    let rs_rep = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.after_edit(&root, &lib, Duration::from_secs(2)),
    )
    .await
    .expect("timeout")
    .expect("rs report");
    assert!(
        matches!(rs_rep.status, LspStatus::Unavailable(_)),
        "got {rs_rep:?}"
    );

    assert!(
        spawned.lock().expect("lock").is_empty(),
        "on_spawn must never be called"
    );
}

#[tokio::test]
async fn editing_a_blocker_stops_the_server_first() {
    let ws = TempDir::new().expect("ws");
    let log_dir = TempDir::new().expect("log");
    let log = log_dir.path().join("lsp.jsonl");
    let (root, lib) = rust_ws(&ws);

    let (hooks, spawned, exited) = recording_hooks();
    let mgr = LspManager::new(hooks, Duration::from_secs(600), default_exclude());
    mgr.configure(
        &root,
        Some(WorkspaceServers {
            servers: vec![fake_spec("rust", "rs", "normal", &log)],
            run_project_code: false,
            protected_globs: vec![],
        }),
    );

    // Start the server via after_edit so it is definitely running.
    let r = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.after_edit(&root, &lib, Duration::from_secs(5)),
    )
    .await
    .expect("timeout")
    .expect("report");
    assert_eq!(r.status, LspStatus::Confirmed);
    let pid = *spawned.lock().expect("lock").first().expect("spawned pid");

    // before_edit on `.cargo/config.toml` must stop the server before returning.
    tokio::time::timeout(
        Duration::from_secs(10),
        mgr.before_edit(&root, &root.join(".cargo/config.toml")),
    )
    .await
    .expect("before_edit timeout");

    let exited_pids = exited.lock().expect("lock").clone();
    assert!(
        exited_pids.contains(&pid),
        "expected on_exit({pid}) before before_edit returned, got {exited_pids:?}"
    );
}

#[tokio::test]
async fn project_program_may_be_in_the_workspace_user_program_may_not() {
    let ws = TempDir::new().expect("ws");
    let log_dir = TempDir::new().expect("log");
    let log = log_dir.path().join("lsp.jsonl");
    let (root, lib) = rust_ws(&ws);

    let tools_dir = root.join("tools");
    fs::create_dir_all(&tools_dir).expect("tools dir");
    let exe_name = if cfg!(windows) {
        "fake-lsp.exe"
    } else {
        "fake-lsp"
    };
    let copied = tools_dir.join(exe_name);
    fs::copy(std::env::current_exe().expect("current_exe"), &copied).expect("copy test exe");

    let mut base_cmd = fake_lsp::command("normal", &log);
    base_cmd[0] = format!("tools/{exe_name}");

    let (hooks, _, _) = recording_hooks();
    let mgr = LspManager::new(hooks, Duration::from_secs(600), default_exclude());

    // 1. User program (from_project = false) inside workspace -> Unavailable.
    let mut abs_cmd = base_cmd.clone();
    abs_cmd[0] = copied.to_string_lossy().into_owned();
    mgr.configure(
        &root,
        Some(WorkspaceServers {
            servers: vec![ServerSpec {
                name: "rust".to_string(),
                command: abs_cmd,
                extensions: vec!["rs".to_string()],
                language_id: "rust".to_string(),
                from_project: false,
            }],
            run_project_code: true,
            protected_globs: vec![],
        }),
    );
    let r1 = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.after_edit(&root, &lib, Duration::from_secs(2)),
    )
    .await
    .expect("timeout")
    .expect("r1");
    assert!(matches!(r1.status, LspStatus::Unavailable(_)), "got {r1:?}");

    // 2. Trusted project program (from_project = true) with relative path -> Confirmed.
    mgr.configure(
        &root,
        Some(WorkspaceServers {
            servers: vec![ServerSpec {
                name: "rust".to_string(),
                command: base_cmd,
                extensions: vec!["rs".to_string()],
                language_id: "rust".to_string(),
                from_project: true,
            }],
            run_project_code: true,
            protected_globs: vec![],
        }),
    );
    let r2 = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.after_edit(&root, &lib, Duration::from_secs(5)),
    )
    .await
    .expect("timeout")
    .expect("r2");
    assert_eq!(r2.status, LspStatus::Confirmed, "got {r2:?}");
}

#[tokio::test]
async fn environment_is_scrubbed_and_pid_is_registered_until_exit() {
    let ws = TempDir::new().expect("ws");
    let log_dir = TempDir::new().expect("log");
    let log = log_dir.path().join("lsp.jsonl");
    let (root, lib) = rust_ws(&ws);

    let (hooks, spawned, exited) = recording_hooks();
    let mgr = LspManager::new(hooks, Duration::from_secs(600), default_exclude());
    mgr.configure(
        &root,
        Some(WorkspaceServers {
            servers: vec![fake_spec("rust", "rs", "normal", &log)],
            run_project_code: false,
            protected_globs: vec![],
        }),
    );

    let r = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.after_edit(&root, &lib, Duration::from_secs(5)),
    )
    .await
    .expect("timeout")
    .expect("report");
    assert_eq!(r.status, LspStatus::Confirmed);

    let pid = *spawned.lock().expect("lock").first().expect("spawned pid");
    assert!(
        exited.lock().expect("lock").is_empty(),
        "on_exit must not be called while running"
    );

    let entries = read_log(&log);
    let start_entry = entries
        .iter()
        .find(|v| v.get("event").and_then(Value::as_str) == Some("start"))
        .expect("start log entry");
    assert_eq!(
        start_entry["zeal_env"].as_array().expect("zeal_env").len(),
        0,
        "ZEAL_* must be scrubbed: {start_entry}"
    );

    // Stop the server and wait for on_exit(pid).
    mgr.configure(&root, None);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if exited.lock().expect("lock").contains(&pid) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "on_exit({pid}) was not called after configure(None)"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn stopping_kills_the_process_tree() {
    let ws = TempDir::new().expect("ws");
    let log_dir = TempDir::new().expect("log");
    let log = log_dir.path().join("lsp.jsonl");
    let (root, lib) = rust_ws(&ws);

    let (hooks, spawned, _) = recording_hooks();
    let mgr = LspManager::new(hooks, Duration::from_secs(600), default_exclude());
    mgr.configure(
        &root,
        Some(WorkspaceServers {
            servers: vec![fake_spec("rust", "rs", "child", &log)],
            run_project_code: false,
            protected_globs: vec![],
        }),
    );

    let r = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.after_edit(&root, &lib, Duration::from_secs(5)),
    )
    .await
    .expect("timeout")
    .expect("report");
    assert_eq!(r.status, LspStatus::Confirmed);

    let server_pid = *spawned.lock().expect("lock").first().expect("server pid");
    let entries = read_log(&log);
    let child_pid = entries
        .iter()
        .find(|v| v.get("event").and_then(Value::as_str) == Some("child"))
        .and_then(|v| v.get("pid").and_then(Value::as_u64))
        .expect("child pid in log") as u32;

    drop(mgr);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if !process_is_alive(server_pid) && !process_is_alive(child_pid) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "process tree still alive: server={server_pid} ({}), child={child_pid} ({})",
            process_is_alive(server_pid),
            process_is_alive(child_pid)
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn protected_files_are_never_sent() {
    let ws = TempDir::new().expect("ws");
    let log_dir = TempDir::new().expect("log");
    let log = log_dir.path().join("lsp.jsonl");
    let (root, lib) = rust_ws(&ws);
    let priv_dir = root.join("private");
    fs::create_dir_all(&priv_dir).expect("private dir");
    let secret_file = priv_dir.join("secret.rs");
    fs::write(&secret_file, "const TOP_SECRET: &str = \"DO_NOT_SEND\";\n").expect("secret.rs");

    let (hooks, _, _) = recording_hooks();
    let mgr = LspManager::new(hooks, Duration::from_secs(600), default_exclude());
    mgr.configure(
        &root,
        Some(WorkspaceServers {
            servers: vec![fake_spec("rust", "rs", "normal", &log)],
            run_project_code: false,
            protected_globs: vec!["private/**".to_string()],
        }),
    );

    // Start server on normal file first.
    let r = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.after_edit(&root, &lib, Duration::from_secs(5)),
    )
    .await
    .expect("timeout")
    .expect("report");
    assert_eq!(r.status, LspStatus::Confirmed);

    // Attempt open and after_edit on protected file.
    mgr.open(&root, &secret_file);
    let secret_rep = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.after_edit(&root, &secret_file, Duration::from_secs(2)),
    )
    .await
    .expect("timeout");
    assert!(
        secret_rep.is_none(),
        "protected file should return None: {secret_rep:?}"
    );

    let raw_log = fs::read_to_string(&log).unwrap_or_default();
    assert!(
        !raw_log.contains("DO_NOT_SEND"),
        "protected file content leaked to server log"
    );
}

fn servers(scenario: &str, log: &Path, protected_globs: &[&str]) -> Option<WorkspaceServers> {
    Some(WorkspaceServers {
        servers: vec![fake_spec("rust", "rs", scenario, log)],
        run_project_code: false,
        protected_globs: protected_globs.iter().map(ToString::to_string).collect(),
    })
}

async fn edit(mgr: &LspManager, root: &Path, file: &Path) -> LspStatus {
    let wait = Duration::from_secs(5);
    tokio::time::timeout(Duration::from_secs(10), mgr.after_edit(root, file, wait))
        .await
        .expect("after_edit timeout")
        .expect("report")
        .status
}

fn count_starts(log: &Path) -> usize {
    let entries = read_log(log);
    entries.iter().filter(|e| e["event"] == "start").count()
}

#[tokio::test]
async fn server_that_breaks_the_protocol_is_given_up() {
    let (ws, logs) = (TempDir::new().expect("ws"), TempDir::new().expect("log"));
    let log = logs.path().join("lsp.jsonl");
    let (root, lib) = rust_ws(&ws);
    let (hooks, _, _) = recording_hooks();
    let mgr = LspManager::new(hooks, Duration::from_secs(600), default_exclude());
    mgr.configure(&root, servers("garbage", &log, &[]));
    for _ in 0..5 {
        let status = edit(&mgr, &root, &lib).await;
        assert!(matches!(status, LspStatus::Unavailable(_)), "{status:?}");
    }
    assert_eq!(count_starts(&log), 3);
}

#[tokio::test]
async fn new_protected_globs_restart_the_server() {
    let (ws, logs) = (TempDir::new().expect("ws"), TempDir::new().expect("log"));
    let log = logs.path().join("lsp.jsonl");
    let (root, lib) = rust_ws(&ws);
    let (hooks, _, _) = recording_hooks();
    let mgr = LspManager::new(hooks, Duration::from_secs(600), default_exclude());
    for globs in [&[][..], &[], &["private/**"]] {
        mgr.configure(&root, servers("normal", &log, globs));
        assert_eq!(edit(&mgr, &root, &lib).await, LspStatus::Confirmed);
    }
    assert_eq!(count_starts(&log), 2);
}

#[tokio::test]
async fn reading_an_unchanged_file_again_sends_nothing() {
    let (ws, logs) = (TempDir::new().expect("ws"), TempDir::new().expect("log"));
    let log = logs.path().join("lsp.jsonl");
    let (root, lib) = rust_ws(&ws);
    let (hooks, _, _) = recording_hooks();
    let mgr = LspManager::new(hooks, Duration::from_secs(600), default_exclude());
    mgr.configure(&root, servers("normal", &log, &[]));
    assert_eq!(edit(&mgr, &root, &lib).await, LspStatus::Confirmed);
    mgr.open(&root, &lib);
    fs::write(&lib, "pub fn other() {}\n").expect("write");
    assert_eq!(edit(&mgr, &root, &lib).await, LspStatus::Confirmed);
    let changes = read_log(&log)
        .iter()
        .filter(|e| e["method"] == "textDocument/didChange")
        .count();
    assert_eq!(changes, 1);
}

#[tokio::test]
async fn file_too_large_for_the_server_is_reported_at_once() {
    let (ws, logs) = (TempDir::new().expect("ws"), TempDir::new().expect("log"));
    let log = logs.path().join("lsp.jsonl");
    let (root, lib) = rust_ws(&ws);
    fs::write(&lib, "// 45678\n".repeat(120_000)).expect("write");
    let (hooks, _, _) = recording_hooks();
    let mgr = LspManager::new(hooks, Duration::from_secs(600), default_exclude());
    mgr.configure(&root, servers("normal", &log, &[]));
    let status = edit(&mgr, &root, &lib).await;
    assert!(matches!(status, LspStatus::Unavailable(_)), "{status:?}");
}

#[tokio::test]
async fn a_blocker_that_appears_stops_the_server_after_any_edit() {
    let (ws, logs) = (TempDir::new().expect("ws"), TempDir::new().expect("log"));
    let log = logs.path().join("lsp.jsonl");
    let (root, lib) = rust_ws(&ws);
    let (hooks, spawned, exited) = recording_hooks();
    let mgr = LspManager::new(hooks, Duration::from_secs(600), default_exclude());
    mgr.configure(&root, servers("normal", &log, &[]));
    assert_eq!(edit(&mgr, &root, &lib).await, LspStatus::Confirmed);

    fs::write(root.join("rust-analyzer.toml"), "").expect("write");
    let notes = root.join("notes.txt");
    fs::write(&notes, "text").expect("write");
    let after = mgr.after_edit(&root, &notes, Duration::from_secs(5));
    let report = tokio::time::timeout(Duration::from_secs(10), after).await;
    assert_eq!(report.expect("timeout"), None);
    assert_eq!(
        *exited.lock().expect("exited"),
        *spawned.lock().expect("spawned")
    );
}

fn started(scenario: &str, log: &Path, root: &Path) -> (LspManager, PidLog) {
    let (hooks, _, exited) = recording_hooks();
    let mgr = LspManager::new(hooks, Duration::from_secs(600), default_exclude());
    mgr.configure(root, servers(scenario, log, &[]));
    (mgr, exited)
}

#[tokio::test]
async fn a_blocker_that_appears_during_the_load_stops_the_server() {
    let ws = TempDir::new().expect("ws");
    let log_dir = TempDir::new().expect("log");
    let (root, lib) = rust_ws(&ws);
    let (mgr, exited) = started("normal", &log_dir.path().join("l"), &root);
    assert_eq!(edit(&mgr, &root, &lib).await, LspStatus::Confirmed);

    // Created by another program; nobody tells the manager.
    fs::write(root.join("rust-analyzer.toml"), "").expect("write");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while exited.lock().expect("exited").is_empty() {
        assert!(tokio::time::Instant::now() < deadline, "still running");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn editing_a_manifest_during_the_load_stops_the_server_first() {
    let ws = TempDir::new().expect("ws");
    let log_dir = TempDir::new().expect("log");
    let (root, lib) = rust_ws(&ws);
    let (mgr, exited) = started("normal", &log_dir.path().join("l"), &root);
    assert_eq!(edit(&mgr, &root, &lib).await, LspStatus::Confirmed);
    mgr.before_edit(&root, &root.join("Cargo.toml")).await;
    assert_eq!(exited.lock().expect("exited").len(), 1);
}

#[tokio::test]
async fn the_final_check_uses_the_text_on_disk() {
    for fix in ["rewrite", "delete"] {
        let ws = TempDir::new().expect("ws");
        let log_dir = TempDir::new().expect("log");
        let (root, lib) = rust_ws(&ws);
        let (mgr, _) = started("normal", &log_dir.path().join("l"), &root);
        fs::write(&lib, "BROKEN\n").expect("write");
        // Sends the broken text without waiting for the result.
        mgr.after_edit(&root, &lib, Duration::ZERO).await;
        if fix == "delete" {
            fs::remove_file(&lib).expect("remove");
        } else {
            fs::write(&lib, "pub fn ok() {}\n").expect("write");
        }
        let reports = mgr.unreported_errors(&root, Duration::from_secs(5)).await;
        assert!(reports.is_empty(), "{fix}: {reports:?}");
    }
}

#[tokio::test]
async fn an_error_survives_a_manifest_edit_during_the_load() {
    for next in ["finish", "read"] {
        let ws = TempDir::new().expect("ws");
        let log_dir = TempDir::new().expect("log");
        let (root, lib) = rust_ws(&ws);
        let log = log_dir.path().join("l");
        let (mgr, _) = started("normal", &log, &root);
        let other = root.join("src").join("other.rs");
        fs::write(&other, "pub fn other() {}\n").expect("write");
        fs::write(&lib, "BROKEN\n").expect("write");
        // Sends the broken text without waiting for the result.
        mgr.after_edit(&root, &lib, Duration::ZERO).await;

        let manifest = root.join("Cargo.toml");
        mgr.before_edit(&root, &manifest).await;
        if next == "read" {
            mgr.open(&root, &other);
        } else {
            mgr.after_edit(&root, &manifest, Duration::ZERO).await;
        }
        let reports = mgr.unreported_errors(&root, Duration::from_secs(5)).await;
        assert_eq!(count_starts(&log), 2, "{next}");
        assert_eq!(reports.len(), 1, "{next}");
        assert_eq!(reports[0].new.len(), 1, "{next}");
    }
}

#[tokio::test]
async fn an_error_survives_a_blocker_that_disappears_again() {
    let ws = TempDir::new().expect("ws");
    let log_dir = TempDir::new().expect("log");
    let (root, lib) = rust_ws(&ws);
    let (mgr, exited) = started("normal", &log_dir.path().join("l"), &root);
    fs::write(&lib, "BROKEN\n").expect("write");
    mgr.after_edit(&root, &lib, Duration::ZERO).await;

    let blocker = root.join("rust-analyzer.toml");
    fs::write(&blocker, "").expect("write");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while exited.lock().expect("exited").is_empty() {
        assert!(tokio::time::Instant::now() < deadline, "still running");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    fs::remove_file(&blocker).expect("remove");
    let reports = mgr.unreported_errors(&root, Duration::from_secs(5)).await;
    assert_eq!(reports.len(), 1);
}

#[tokio::test]
async fn a_pause_stops_the_server_and_delays_the_next_start() {
    let ws = TempDir::new().expect("ws");
    let log_dir = TempDir::new().expect("log");
    let (root, lib) = rust_ws(&ws);
    let log = log_dir.path().join("l");
    let (mgr, exited) = started("normal", &log, &root);
    fs::write(&lib, "BROKEN\n").expect("write");
    mgr.after_edit(&root, &lib, Duration::ZERO).await;

    // A change of a directory above the workspace can add settings for it too.
    let parent = root.parent().expect("parent").to_path_buf();
    let pause = mgr.pause(&parent).await;
    let second = mgr.pause(&root).await;
    assert_eq!(exited.lock().expect("exited").len(), 1);
    drop(second);
    mgr.open(&root, &lib);
    assert!(matches!(
        edit(&mgr, &root, &lib).await,
        LspStatus::Unavailable(_)
    ));
    assert_eq!(count_starts(&log), 1);

    drop(pause);
    let reports = mgr.unreported_errors(&root, Duration::from_secs(5)).await;
    assert_eq!(reports.len(), 1);
    assert_eq!(count_starts(&log), 2);
}

#[tokio::test]
async fn an_error_survives_a_read_while_a_blocker_exists() {
    let ws = TempDir::new().expect("ws");
    let log_dir = TempDir::new().expect("log");
    let (root, lib) = rust_ws(&ws);
    let (mgr, _) = started("normal", &log_dir.path().join("l"), &root);
    fs::write(&lib, "BROKEN\n").expect("write");
    mgr.after_edit(&root, &lib, Duration::ZERO).await;

    let blocker = root.join("rust-analyzer.toml");
    fs::write(&blocker, "").expect("write");
    mgr.open(&root, &lib);
    fs::remove_file(&blocker).expect("remove");
    let reports = mgr.unreported_errors(&root, Duration::from_secs(5)).await;
    assert_eq!(reports.len(), 1);
}

#[tokio::test]
async fn a_second_stop_waits_for_the_server_that_is_still_stopping() {
    let ws = TempDir::new().expect("ws");
    let log_dir = TempDir::new().expect("log");
    let (root, lib) = rust_ws(&ws);
    let log = log_dir.path().join("l");
    let (mgr, exited) = started("normal", &log, &root);
    let exits = || exited.lock().expect("exited").len();

    assert_eq!(edit(&mgr, &root, &lib).await, LspStatus::Confirmed);
    let pause = async || {
        let pause = mgr.pause(&root).await;
        (pause, exits())
    };
    let (first, second) = tokio::join!(pause(), pause());
    assert_eq!((first.1, second.1), (1, 1));
    drop((first, second));

    // The same after a stop that does not wait.
    assert_eq!(edit(&mgr, &root, &lib).await, LspStatus::Confirmed);
    mgr.configure(&root, None);
    let _pause = mgr.pause(&root).await;
    assert_eq!(exits(), 2);
}

#[tokio::test]
async fn a_cancelled_pause_ends() {
    let ws = TempDir::new().expect("ws");
    let log_dir = TempDir::new().expect("log");
    let (root, lib) = rust_ws(&ws);
    let (mgr, _) = started("normal", &log_dir.path().join("l"), &root);
    assert_eq!(edit(&mgr, &root, &lib).await, LspStatus::Confirmed);

    tokio::select! {
        biased;
        _ = mgr.pause(&root) => panic!("the pause did not wait for the server"),
        () = std::future::ready(()) => {}
    }
    assert_eq!(edit(&mgr, &root, &lib).await, LspStatus::Confirmed);
}

#[tokio::test]
async fn a_blocker_in_a_lower_workspace_keeps_the_upper_server() {
    let ws = TempDir::new().expect("ws");
    let log_dir = TempDir::new().expect("log");
    let (root, lib) = rust_ws(&ws);
    let (mgr, exited) = started("normal", &log_dir.path().join("upper"), &root);
    let member = root.join("member");
    let member_lib = member.join("src").join("lib.rs");
    for dir in ["src", ".cargo"] {
        fs::create_dir_all(member.join(dir)).expect("mkdir");
    }
    fs::write(member.join("Cargo.toml"), "[package]\nname = \"m\"\n").expect("write");
    fs::write(member.join(".cargo").join("config.toml"), "").expect("write");
    fs::write(&member_lib, "").expect("write");
    mgr.configure(
        &member,
        servers("normal", &log_dir.path().join("lower"), &[]),
    );

    assert_eq!(edit(&mgr, &root, &lib).await, LspStatus::Confirmed);
    assert!(matches!(
        edit(&mgr, &member, &member_lib).await,
        LspStatus::Unavailable(_)
    ));
    mgr.unreported_errors(&member, Duration::ZERO).await;
    assert!(exited.lock().expect("exited").is_empty());
}

#[tokio::test]
async fn an_error_survives_new_settings_during_the_load() {
    let ws = TempDir::new().expect("ws");
    let log_dir = TempDir::new().expect("log");
    let (root, lib) = rust_ws(&ws);
    let log = log_dir.path().join("l");
    let (mgr, _) = started("normal", &log, &root);
    fs::write(&lib, "BROKEN\n").expect("write");
    mgr.after_edit(&root, &lib, Duration::ZERO).await;

    mgr.configure(&root, servers("normal", &log, &["private/**"]));
    let reports = mgr.unreported_errors(&root, Duration::from_secs(5)).await;
    assert_eq!(reports.len(), 1);
}
