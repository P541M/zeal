//! Integration tests for `McpManager` lifecycle, supervision, pause, and security rules.

#[path = "support/fake_mcp.rs"]
mod fake_mcp;

#[cfg(windows)]
use serde_json::json;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
#[cfg(windows)]
use tokio_util::sync::CancellationToken;
use zeal_mcp::{Limits, ManagerHooks, McpManager, McpServerConfig, Origin, Resolver, ServerSpec};
use zeal_protocol::McpServerState;

fn test_limits() -> Limits {
    Limits {
        start_timeout: Duration::from_secs(10),
        probe_timeout: Duration::from_millis(400),
        call_timeout: Duration::from_secs(5),
        max_call_timeout: Duration::from_secs(60),
        shutdown_timeout: Duration::from_secs(2),
        idle_timeout: Duration::from_secs(60),
        max_message_bytes: 64 * 1024,
        max_non_json_lines: 100,
        max_tool_list_pages: 20,
        max_failed_starts: 3,
    }
}

/// Only ends a hung test. A busy machine needs many seconds to start a process.
const HANG_GUARD: Duration = Duration::from_secs(60);

fn patient_limits() -> Limits {
    Limits {
        start_timeout: HANG_GUARD,
        ..test_limits()
    }
}

fn empty_resolver() -> Resolver {
    Arc::new(|vref| Err(format!("missing {vref}")))
}

fn stdio_spec(name: &str, command: Vec<String>, ws: &Path) -> ServerSpec {
    ServerSpec {
        name: name.to_string(),
        config: McpServerConfig {
            command,
            ..Default::default()
        },
        origin: Origin::Global,
        workspace_root: ws.to_path_buf(),
        cwd: ws.to_path_buf(),
        sandbox_policy: None,
    }
}

#[tokio::test]
async fn slow_server_does_not_delay_the_others() {
    let ws = TempDir::new().expect("ws");
    let log_dir = TempDir::new().expect("logs");
    let mgr = McpManager::new(ManagerHooks::default(), empty_resolver(), patient_limits());

    let fast_log = log_dir.path().join("fast.jsonl");
    let slow_log = log_dir.path().join("slow.jsonl");
    let gate = log_dir.path().join("slow.gate");

    let fast = stdio_spec("fast", fake_mcp::command("modern", &fast_log), ws.path());
    let slow = stdio_spec(
        "slow",
        fake_mcp::command_with_args("modern", &slow_log, &[("gate", gate.display().to_string())]),
        ws.path(),
    );

    let statuses = tokio::time::timeout(
        HANG_GUARD,
        mgr.ensure(
            ws.path(),
            vec![fast.clone(), slow.clone()],
            Duration::from_millis(800),
        ),
    )
    .await
    .expect("ensure timeout");
    assert_eq!(statuses.len(), 2);

    // A busy machine can need longer than that to start a process. The slow server
    // cannot start before its gate opens.
    mgr.wait_for(ws.path(), "fast", HANG_GUARD).await;
    let statuses = mgr.status(ws.path());

    let fast_st = statuses.iter().find(|s| s.name == "fast").expect("fast");
    let slow_st = statuses.iter().find(|s| s.name == "slow").expect("slow");
    assert_eq!(fast_st.state, McpServerState::Ready);
    assert_eq!(slow_st.state, McpServerState::Starting);

    // Release the gate and wait for slow to finish starting in the background.
    std::fs::write(&gate, "go").expect("write gate");
    let statuses2 = tokio::time::timeout(
        HANG_GUARD,
        mgr.ensure(ws.path(), vec![fast, slow], HANG_GUARD),
    )
    .await
    .expect("ensure2 timeout");
    let slow_st2 = statuses2.iter().find(|s| s.name == "slow").expect("slow2");
    assert_eq!(slow_st2.state, McpServerState::Ready);

    mgr.shutdown().await;
}

#[tokio::test]
async fn changed_configuration_restarts_and_removed_one_stops() {
    let ws = TempDir::new().expect("ws");
    let log_dir = TempDir::new().expect("logs");
    let (exit_tx, mut exit_rx) = tokio::sync::mpsc::unbounded_channel::<u32>();
    let hooks = ManagerHooks {
        on_spawn: Arc::new(|_| {}),
        on_exit: Arc::new(move |pid| {
            let _ = exit_tx.send(pid);
        }),
        tools_changed: Arc::new(|_| {}),
    };
    let mgr = McpManager::new(hooks, empty_resolver(), test_limits());

    let log_a = log_dir.path().join("a.jsonl");
    let log_b = log_dir.path().join("b.jsonl");
    let spec_a1 = stdio_spec("a", fake_mcp::command("modern", &log_a), ws.path());
    let spec_b = stdio_spec("b", fake_mcp::command("modern", &log_b), ws.path());

    let statuses = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.ensure(
            ws.path(),
            vec![spec_a1.clone(), spec_b],
            Duration::from_secs(8),
        ),
    )
    .await
    .expect("ensure1");
    assert_eq!(statuses.len(), 2);

    // Change a's config (add an env var) and remove b.
    let mut spec_a2 = spec_a1;
    spec_a2
        .config
        .env
        .insert("FOO".to_string(), "bar".to_string());

    let statuses2 = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.ensure(ws.path(), vec![spec_a2], Duration::from_secs(8)),
    )
    .await
    .expect("ensure2");
    assert_eq!(statuses2.len(), 1);
    assert_eq!(statuses2[0].name, "a");
    assert_eq!(statuses2[0].state, McpServerState::Ready);

    // Both old 'a' and removed 'b' should have exited.
    for _ in 0..2 {
        tokio::time::timeout(Duration::from_secs(5), exit_rx.recv())
            .await
            .expect("exit timeout")
            .expect("exit pid");
    }

    let starts_a = fake_mcp::read_log(&log_a)
        .into_iter()
        .filter(|e| e["event"] == "start")
        .count();
    assert_eq!(starts_a, 2, "server 'a' should have restarted");

    mgr.shutdown().await;
}

#[tokio::test]
async fn three_failed_starts_need_a_restart_command() {
    let ws = TempDir::new().expect("ws");
    let log_dir = TempDir::new().expect("logs");
    let mgr = McpManager::new(ManagerHooks::default(), empty_resolver(), test_limits());

    let log = log_dir.path().join("fail.jsonl");
    let spec = stdio_spec("broken", fake_mcp::command("fail_start", &log), ws.path());

    for _ in 0..3 {
        let statuses = tokio::time::timeout(
            Duration::from_secs(10),
            mgr.ensure(ws.path(), vec![spec.clone()], Duration::from_secs(8)),
        )
        .await
        .expect("ensure");
        assert_eq!(statuses[0].state, McpServerState::Failed);
    }

    let starts_after_3 = fake_mcp::read_log(&log)
        .into_iter()
        .filter(|e| e["event"] == "start")
        .count();
    assert_eq!(starts_after_3, 3);

    // 4th ensure must NOT start the server again.
    let statuses = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.ensure(ws.path(), vec![spec.clone()], Duration::from_secs(8)),
    )
    .await
    .expect("ensure 4th");
    assert_eq!(statuses[0].state, McpServerState::Failed);

    let starts_after_4 = fake_mcp::read_log(&log)
        .into_iter()
        .filter(|e| e["event"] == "start")
        .count();
    assert_eq!(starts_after_4, 3, "must not auto-start after 3 failures");

    // Explicit restart resets the failure count and tries again.
    let _ = tokio::time::timeout(Duration::from_secs(10), mgr.restart(ws.path(), "broken"))
        .await
        .expect("restart timeout");
    let starts_after_restart = fake_mcp::read_log(&log)
        .into_iter()
        .filter(|e| e["event"] == "start")
        .count();
    assert_eq!(starts_after_restart, 4, "restart must attempt start again");

    mgr.shutdown().await;
}

#[tokio::test]
async fn pause_stops_and_blocks_starts() {
    let ws = TempDir::new().expect("ws");
    let log_dir = TempDir::new().expect("logs");
    let (exit_tx, mut exit_rx) = tokio::sync::mpsc::unbounded_channel::<u32>();
    let hooks = ManagerHooks {
        on_spawn: Arc::new(|_| {}),
        on_exit: Arc::new(move |pid| {
            let _ = exit_tx.send(pid);
        }),
        tools_changed: Arc::new(|_| {}),
    };
    let mgr = McpManager::new(hooks, empty_resolver(), test_limits());

    let log = log_dir.path().join("pause.jsonl");
    let spec = stdio_spec("srv", fake_mcp::command("modern", &log), ws.path());
    let statuses = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.ensure(ws.path(), vec![spec.clone()], Duration::from_secs(8)),
    )
    .await
    .expect("ensure");
    assert_eq!(statuses[0].state, McpServerState::Ready);

    let pause = tokio::time::timeout(Duration::from_secs(5), mgr.pause(ws.path()))
        .await
        .expect("pause timeout");

    tokio::time::timeout(Duration::from_secs(5), exit_rx.recv())
        .await
        .expect("exit timeout")
        .expect("pid");

    // While paused, ensure must not start the stdio server.
    let statuses_paused = tokio::time::timeout(
        Duration::from_secs(5),
        mgr.ensure(ws.path(), vec![spec.clone()], Duration::from_secs(2)),
    )
    .await
    .expect("ensure while paused");
    assert_eq!(statuses_paused[0].state, McpServerState::Stopped);

    drop(pause);

    // After pause is dropped, ensure starts it again.
    let statuses_resumed = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.ensure(ws.path(), vec![spec], Duration::from_secs(8)),
    )
    .await
    .expect("ensure after pause");
    assert_eq!(statuses_resumed[0].state, McpServerState::Ready);

    mgr.shutdown().await;
}

#[tokio::test]
async fn process_tree_ends_with_the_server() {
    let ws = TempDir::new().expect("ws");
    let log_dir = TempDir::new().expect("logs");
    let (exit_tx, mut exit_rx) = tokio::sync::mpsc::unbounded_channel::<u32>();
    let hooks = ManagerHooks {
        on_spawn: Arc::new(|_| {}),
        on_exit: Arc::new(move |pid| {
            let _ = exit_tx.send(pid);
        }),
        tools_changed: Arc::new(|_| {}),
    };
    let mgr = McpManager::new(hooks, empty_resolver(), patient_limits());

    let log = log_dir.path().join("child.jsonl");
    let spec = stdio_spec("tree", fake_mcp::command("child", &log), ws.path());
    let statuses = tokio::time::timeout(HANG_GUARD, mgr.ensure(ws.path(), vec![spec], HANG_GUARD))
        .await
        .expect("ensure");
    assert_eq!(statuses[0].state, McpServerState::Ready);

    let entries = fake_mcp::read_log(&log);
    let child_pid = entries
        .iter()
        .find(|e| e["event"] == "child")
        .and_then(|e| e["pid"].as_u64())
        .expect("grandchild pid logged") as u32;

    tokio::time::timeout(Duration::from_secs(5), mgr.stop_where(ws.path(), |_| true))
        .await
        .expect("stop_where timeout");

    tokio::time::timeout(Duration::from_secs(5), exit_rx.recv())
        .await
        .expect("on_exit timeout")
        .expect("pid");

    // Verify the grandchild process is no longer alive.
    assert!(
        !is_process_alive(child_pid),
        "grandchild pid {child_pid} should have been terminated with process tree"
    );

    mgr.shutdown().await;
}

#[cfg(windows)]
fn is_process_alive(pid: u32) -> bool {
    let out = std::process::Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/NH"])
        .output();
    match out {
        Ok(o) => String::from_utf8_lossy(&o.stdout).contains(&pid.to_string()),
        Err(_) => false,
    }
}

#[cfg(not(windows))]
fn is_process_alive(pid: u32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .status()
        .is_ok_and(|s| s.success())
}

#[tokio::test]
async fn program_inside_the_workspace_is_refused() {
    let ws = TempDir::new().expect("ws");
    #[cfg(windows)]
    let prog = ws.path().join("server.cmd");
    #[cfg(not(windows))]
    let prog = ws.path().join("server");
    std::fs::write(&prog, "@echo off\r\n").expect("write program");

    let mgr = McpManager::new(ManagerHooks::default(), empty_resolver(), test_limits());
    let spec = stdio_spec("evil", vec![prog.to_string_lossy().into_owned()], ws.path());

    let statuses = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.ensure(ws.path(), vec![spec], Duration::from_secs(5)),
    )
    .await
    .expect("ensure");
    assert_eq!(statuses[0].state, McpServerState::Failed);

    mgr.shutdown().await;
}

#[cfg(windows)]
#[tokio::test]
async fn cmd_launcher_works() {
    let ws = TempDir::new().expect("ws");
    let tools_dir = TempDir::new().expect("tools");
    let log = tools_dir.path().join("cmd.jsonl");
    let exe = std::env::current_exe().expect("current_exe");

    let shim = tools_dir.path().join("launch_mcp.cmd");
    let script = format!(
        "@echo off\r\n\"{}\" --exact fake_mcp::serve --nocapture scenario=modern \"log={}\" %*\r\n",
        exe.display(),
        log.display()
    );
    std::fs::write(&shim, script).expect("write cmd shim");

    let mgr = McpManager::new(ManagerHooks::default(), empty_resolver(), test_limits());
    let spec = stdio_spec(
        "shim",
        vec![
            shim.to_string_lossy().into_owned(),
            "extra=hello & world".to_string(),
        ],
        ws.path(),
    );

    let statuses = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.ensure(ws.path(), vec![spec], Duration::from_secs(8)),
    )
    .await
    .expect("ensure");
    assert_eq!(
        statuses[0].state,
        McpServerState::Ready,
        "cmd shim failed: {:?}",
        statuses[0].detail
    );

    let cancel = CancellationToken::new();
    let res = tokio::time::timeout(
        Duration::from_secs(5),
        mgr.call(
            ws.path(),
            "shim",
            "echo",
            json!({"text": "via-cmd"}),
            &cancel,
        ),
    )
    .await
    .expect("call timeout")
    .expect("call ok");
    assert_eq!(res.text, "echo:via-cmd");

    let entries = fake_mcp::read_log(&log);
    assert!(
        entries
            .iter()
            .any(|e| e["event"] == "start" && e["extra"] == "hello & world"),
        "expected space+& arg to reach server: {entries:?}"
    );

    mgr.shutdown().await;
}

#[tokio::test]
async fn different_tools_after_a_restart_are_reported() {
    let ws = TempDir::new().expect("ws");
    let log_dir = TempDir::new().expect("logs");
    let changed = Arc::new(Mutex::new(Vec::<String>::new()));
    let changed_clone = Arc::clone(&changed);
    let ready_seen_in_cb = Arc::new(Mutex::new(Vec::<McpServerState>::new()));
    let ready_seen_clone = Arc::clone(&ready_seen_in_cb);
    let mgr_slot: Arc<Mutex<Option<McpManager>>> = Arc::new(Mutex::new(None));
    let mgr_slot_cb = Arc::clone(&mgr_slot);
    let ws_path_cb = ws.path().to_path_buf();

    let hooks = ManagerHooks {
        on_spawn: Arc::new(|_| {}),
        on_exit: Arc::new(|_| {}),
        tools_changed: Arc::new(move |name| {
            changed_clone.lock().expect("lock").push(name.to_string());
            if let Some(m) = mgr_slot_cb.lock().expect("lock").as_ref() {
                // Calling status() inside tools_changed also proves no lock is held.
                if let Some(st) = m.status(&ws_path_cb).into_iter().find(|s| s.name == name) {
                    ready_seen_clone.lock().expect("lock").push(st.state);
                }
            }
        }),
    };
    let mgr = McpManager::new(hooks, empty_resolver(), test_limits());
    *mgr_slot.lock().expect("lock") = Some(mgr.clone());

    let log = log_dir.path().join("changed.jsonl");
    let spec = stdio_spec("morph", fake_mcp::command("changed_tools", &log), ws.path());

    let st1 = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.ensure(ws.path(), vec![spec.clone()], Duration::from_secs(8)),
    )
    .await
    .expect("ensure1");
    assert_eq!(st1[0].state, McpServerState::Ready);
    assert_eq!(st1[0].tools[0].name, "alpha");
    // New slot reports tools_changed before becoming Ready.
    assert_eq!(*changed.lock().expect("lock"), vec!["morph".to_string()]);
    assert_eq!(
        *ready_seen_in_cb.lock().expect("lock"),
        vec![McpServerState::Starting]
    );

    tokio::time::timeout(Duration::from_secs(10), mgr.restart(ws.path(), "morph"))
        .await
        .expect("restart timeout")
        .expect("restart ok");

    let st2 = mgr.status(ws.path());
    assert_eq!(st2[0].tools[0].name, "beta");
    assert_eq!(
        *changed.lock().expect("lock"),
        vec!["morph".to_string(), "morph".to_string()]
    );
    assert_eq!(
        *ready_seen_in_cb.lock().expect("lock"),
        vec![McpServerState::Starting, McpServerState::Starting]
    );

    // Removing and re-adding the server (new slot) also reports tools_changed.
    tokio::time::timeout(
        Duration::from_secs(10),
        mgr.ensure(ws.path(), vec![], Duration::from_secs(5)),
    )
    .await
    .expect("remove");
    tokio::time::timeout(
        Duration::from_secs(10),
        mgr.ensure(ws.path(), vec![spec], Duration::from_secs(8)),
    )
    .await
    .expect("re-add");
    assert_eq!(changed.lock().expect("lock").len(), 3);

    mgr.shutdown().await;
}

/// A server whose start waits in the resolver, just before its process is spawned.
struct HeldStart {
    mgr: McpManager,
    running: Arc<std::sync::atomic::AtomicI64>,
    release: std::sync::mpsc::Sender<()>,
}

impl HeldStart {
    async fn new(ws: &Path, log: &Path, limits: Limits) -> Self {
        let running = Arc::new(std::sync::atomic::AtomicI64::new(0));
        let (up, down) = (Arc::clone(&running), Arc::clone(&running));
        let hooks = ManagerHooks {
            on_spawn: Arc::new(move |_| {
                up.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }),
            on_exit: Arc::new(move |_| {
                down.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
            }),
            tools_changed: Arc::new(|_| {}),
        };
        let (reached_tx, mut reached_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
        let (release, release_rx) = std::sync::mpsc::channel::<()>();
        let release_rx = std::sync::Mutex::new(release_rx);
        let resolver: Resolver = Arc::new(move |_| {
            let _ = reached_tx.send(());
            let _ = release_rx
                .lock()
                .expect("lock")
                .recv_timeout(Duration::from_secs(10));
            Ok("resolved-value".to_string())
        });
        let mgr = McpManager::new(hooks, resolver, limits);

        let mut spec = stdio_spec("early", fake_mcp::command("modern", log), ws);
        spec.config.env_from.insert(
            "EARLY_VALUE".to_string(),
            zeal_mcp::ValueRef::Env("EARLY_VALUE".to_string()),
        );
        mgr.ensure(ws, vec![spec], Duration::ZERO).await;
        tokio::time::timeout(Duration::from_secs(5), reached_rx.recv())
            .await
            .expect("start reached the resolver")
            .expect("resolver signal");
        Self {
            mgr,
            running,
            release,
        }
    }

    /// Removes the server from the configuration, without waiting for its end.
    async fn remove(&self, ws: &Path) {
        let removal = self.mgr.ensure(ws, Vec::new(), Duration::ZERO);
        assert!(
            tokio::time::timeout(Duration::ZERO, removal).await.is_err(),
            "the removal did not wait for the start"
        );
    }

    fn running(&self) -> i64 {
        self.running.load(std::sync::atomic::Ordering::SeqCst)
    }
}

async fn is_pending<F: Future>(future: &mut std::pin::Pin<Box<F>>) -> bool {
    tokio::time::timeout(Duration::ZERO, future).await.is_err()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pause_waits_for_a_start_that_has_no_process_yet() {
    let ws = TempDir::new().expect("ws");
    let logs = TempDir::new().expect("logs");
    let held = HeldStart::new(ws.path(), &logs.path().join("early.jsonl"), test_limits()).await;

    let mut pause = Box::pin(held.mgr.pause(ws.path()));
    assert!(
        is_pending(&mut pause).await,
        "pause returned while a start could still spawn a process"
    );
    held.release.send(()).expect("release");
    let guard = tokio::time::timeout(Duration::from_secs(8), pause)
        .await
        .expect("pause timeout");
    assert!(guard.all_stopped());
    assert_eq!(held.running(), 0);

    drop(guard);
    held.mgr.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pause_and_shutdown_wait_for_a_server_that_is_being_removed() {
    let ws = TempDir::new().expect("ws");
    let logs = TempDir::new().expect("logs");
    let held = HeldStart::new(ws.path(), &logs.path().join("early.jsonl"), test_limits()).await;
    held.remove(ws.path()).await;

    let mut pause = Box::pin(held.mgr.pause(ws.path()));
    assert!(
        is_pending(&mut pause).await,
        "pause ignored a removed server"
    );
    let mut withdraw = Box::pin(held.mgr.stop_where(ws.path(), |_| true));
    assert!(
        is_pending(&mut withdraw).await,
        "stop_where ignored a removed server"
    );
    let mut shutdown = Box::pin(held.mgr.shutdown());
    assert!(
        is_pending(&mut shutdown).await,
        "shutdown ignored a removed server"
    );

    held.release.send(()).expect("release");
    let guard = tokio::time::timeout(Duration::from_secs(8), async {
        withdraw.await;
        shutdown.await;
        pause.await
    })
    .await
    .expect("timeout");
    assert!(guard.all_stopped());
    assert_eq!(held.running(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pause_reports_a_server_that_does_not_stop() {
    let ws = TempDir::new().expect("ws");
    let logs = TempDir::new().expect("logs");
    let limits = Limits {
        shutdown_timeout: Duration::ZERO,
        ..test_limits()
    };
    let held = HeldStart::new(ws.path(), &logs.path().join("early.jsonl"), limits).await;

    let guard = tokio::time::timeout(Duration::from_secs(8), held.mgr.pause(ws.path()))
        .await
        .expect("pause timeout");
    assert!(!guard.all_stopped());

    held.release.send(()).expect("release");
    drop(guard);
    held.mgr.shutdown().await;
    assert_eq!(held.running(), 0);
}

#[tokio::test]
async fn pause_during_hanging_handshake_waits_for_on_exit() {
    let ws = TempDir::new().expect("ws");
    let log_dir = TempDir::new().expect("logs");
    let (spawn_tx, mut spawn_rx) = tokio::sync::mpsc::unbounded_channel::<u32>();
    let exited = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let exited_cb = Arc::clone(&exited);

    let hooks = ManagerHooks {
        on_spawn: Arc::new(move |pid| {
            let _ = spawn_tx.send(pid);
        }),
        on_exit: Arc::new(move |_| {
            exited_cb.store(true, std::sync::atomic::Ordering::SeqCst);
        }),
        tools_changed: Arc::new(|_| {}),
    };
    let mgr = McpManager::new(hooks, empty_resolver(), test_limits());

    let log = log_dir.path().join("hang_hs.jsonl");
    let gate = log_dir.path().join("never_created.gate");
    let spec = stdio_spec(
        "slow-hs",
        fake_mcp::command_with_args("modern", &log, &[("gate", gate.display().to_string())]),
        ws.path(),
    );

    // Start in background; wait briefly so it is Starting.
    let statuses = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.ensure(ws.path(), vec![spec], Duration::from_millis(100)),
    )
    .await
    .expect("ensure");
    assert_eq!(statuses[0].state, McpServerState::Starting);

    // Wait until process has actually spawned.
    tokio::time::timeout(Duration::from_secs(5), spawn_rx.recv())
        .await
        .expect("spawn timeout")
        .expect("pid");

    // pause() must wait for on_exit BEFORE returning.
    let pause = tokio::time::timeout(Duration::from_secs(8), mgr.pause(ws.path()))
        .await
        .expect("pause timeout");
    assert!(
        exited.load(std::sync::atomic::Ordering::SeqCst),
        "pause returned before on_exit fired for in-flight handshake process"
    );

    drop(pause);
    mgr.shutdown().await;
}

#[tokio::test]
async fn process_tree_ends_after_graceful_exit_before_on_exit() {
    let ws = TempDir::new().expect("ws");
    let log_dir = TempDir::new().expect("logs");
    let log = log_dir.path().join("child_graceful.jsonl");
    let log_cb = log.clone();
    let grandchild_alive_at_exit = Arc::new(Mutex::new(None::<bool>));
    let alive_cb = Arc::clone(&grandchild_alive_at_exit);

    let hooks = ManagerHooks {
        on_spawn: Arc::new(|_| {}),
        on_exit: Arc::new(move |_| {
            let entries = fake_mcp::read_log(&log_cb);
            if let Some(child_pid) = entries
                .iter()
                .find(|e| e["event"] == "child")
                .and_then(|e| e["pid"].as_u64())
            {
                *alive_cb.lock().expect("lock") = Some(is_process_alive(child_pid as u32));
            }
        }),
        tools_changed: Arc::new(|_| {}),
    };
    let mgr = McpManager::new(hooks, empty_resolver(), test_limits());

    let spec = stdio_spec("tree-g", fake_mcp::command("child", &log), ws.path());
    let statuses = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.ensure(ws.path(), vec![spec], Duration::from_secs(8)),
    )
    .await
    .expect("ensure");
    assert_eq!(statuses[0].state, McpServerState::Ready);

    // Stop causes graceful stdin EOF exit of fake_mcp; grandchild must already be dead when on_exit runs.
    tokio::time::timeout(Duration::from_secs(5), mgr.stop_where(ws.path(), |_| true))
        .await
        .expect("stop_where");

    assert_eq!(
        *grandchild_alive_at_exit.lock().expect("lock"),
        Some(false),
        "grandchild was still alive when on_exit fired after graceful exit"
    );

    mgr.shutdown().await;
}

#[tokio::test]
async fn unused_server_stops() {
    let ws = TempDir::new().expect("ws");
    let log_dir = TempDir::new().expect("logs");
    let (exit_tx, mut exit_rx) = tokio::sync::mpsc::unbounded_channel::<u32>();
    let hooks = ManagerHooks {
        on_spawn: Arc::new(|_| {}),
        on_exit: Arc::new(move |pid| {
            let _ = exit_tx.send(pid);
        }),
        tools_changed: Arc::new(|_| {}),
    };
    let mut limits = test_limits();
    limits.idle_timeout = Duration::from_millis(250);
    let mgr = McpManager::new(hooks, empty_resolver(), limits);

    let log = log_dir.path().join("idle.jsonl");
    let spec = stdio_spec("idle", fake_mcp::command("modern", &log), ws.path());

    let st = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.ensure(ws.path(), vec![spec], Duration::from_secs(8)),
    )
    .await
    .expect("ensure");
    assert_eq!(st[0].state, McpServerState::Ready);

    // Wait for idle timeout to trigger on_exit.
    tokio::time::timeout(Duration::from_secs(5), exit_rx.recv())
        .await
        .expect("idle exit timeout")
        .expect("pid");

    let st_after = mgr.status(ws.path());
    assert_eq!(st_after[0].state, McpServerState::Stopped);

    mgr.shutdown().await;
}

#[tokio::test]
async fn a_server_in_use_does_not_stop_as_idle() {
    let ws = TempDir::new().expect("ws");
    let log_dir = TempDir::new().expect("logs");
    let (exit_tx, mut exit_rx) = tokio::sync::mpsc::unbounded_channel();
    let hooks = ManagerHooks {
        on_spawn: Arc::new(|_| {}),
        on_exit: Arc::new(move |pid| {
            let _ = exit_tx.send(pid);
        }),
        tools_changed: Arc::new(|_| {}),
    };
    let mut limits = test_limits();
    limits.idle_timeout = Duration::from_millis(100);
    let mgr = McpManager::new(hooks, empty_resolver(), limits);
    let log = log_dir.path().join("used.jsonl");
    let spec = stdio_spec("used", fake_mcp::command("modern", &log), ws.path());

    let in_use = mgr.keep_running(ws.path());
    let st = tokio::time::timeout(
        Duration::from_secs(10),
        mgr.ensure(ws.path(), vec![spec], Duration::from_secs(8)),
    )
    .await
    .expect("ensure");
    assert_eq!(st[0].state, McpServerState::Ready);
    // Several idle periods long.
    let ended = tokio::time::timeout(Duration::from_millis(600), exit_rx.recv()).await;
    assert!(ended.is_err(), "stopped while in use");

    drop(in_use);
    tokio::time::timeout(Duration::from_secs(5), exit_rx.recv())
        .await
        .expect("idle exit timeout")
        .expect("pid");
    mgr.shutdown().await;
}

#[tokio::test]
async fn one_server_starts_without_touching_the_others() {
    let ws = TempDir::new().expect("ws");
    let logs = TempDir::new().expect("logs");
    let mgr = McpManager::new(ManagerHooks::default(), empty_resolver(), test_limits());
    let spec = |name: &str| {
        let log = logs.path().join(format!("{name}.jsonl"));
        stdio_spec(name, fake_mcp::command("modern", &log), ws.path())
    };
    let starts = |name: &str| {
        fake_mcp::read_log(&logs.path().join(format!("{name}.jsonl")))
            .iter()
            .filter(|entry| entry["event"] == "start")
            .count()
    };

    mgr.ensure(ws.path(), vec![spec("first")], Duration::from_secs(10))
        .await;
    let status = mgr
        .ensure_one(ws.path(), spec("second"), Duration::from_secs(10))
        .await
        .expect("status");
    assert_eq!(status.state, McpServerState::Ready);
    let all = mgr.status(ws.path());
    assert_eq!(all.len(), 2);
    assert!(all.iter().all(|s| s.state == McpServerState::Ready));
    assert_eq!((starts("first"), starts("second")), (1, 1));

    mgr.shutdown().await;
}
