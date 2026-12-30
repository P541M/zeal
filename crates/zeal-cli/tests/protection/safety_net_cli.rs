//! The `zeal` binary with workspace trust, checkpoints, and hooks enabled.

use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use tempfile::TempDir;
use uuid::Uuid;
use zeal_protocol::{EventEnvelope, ServerEvent};

struct Env {
    dir: TempDir,
    endpoint: String,
}

impl Env {
    fn new() -> Self {
        let dir = TempDir::new().expect("tempdir");
        fs::create_dir_all(dir.path().join("ws")).expect("ws");
        fs::create_dir_all(dir.path().join("config")).expect("config");
        let id = Uuid::new_v4();
        let endpoint = if cfg!(windows) {
            format!(r"\\.\pipe\zeal-cli-safety-{id}")
        } else {
            let socket = dir.path().join("d.sock");
            socket.to_string_lossy().into_owned()
        };
        Self { dir, endpoint }
    }

    fn ws(&self) -> PathBuf {
        self.dir.path().join("ws")
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_zeal"));
        cmd.args(args)
            .current_dir(self.ws())
            .env("ZEAL_STATE_DIR", self.dir.path().join("state"))
            .env("ZEAL_CONFIG_DIR", self.dir.path().join("config"))
            .env("ZEAL_IPC_ENDPOINT", &self.endpoint)
            .stdin(Stdio::null());
        cmd
    }

    fn zeal(&self, args: &[&str]) -> Output {
        self.command(args).output().expect("run zeal")
    }

    /// Starts a daemon and waits until it accepts connections.
    fn daemon(&self) -> Daemon {
        let mut child = self
            .command(&["daemon"])
            .env("RUST_LOG", "info")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn daemon");
        let mut stderr = BufReader::new(child.stderr.take().expect("stderr"));
        let mut line = String::new();
        while !line.contains("starting zeal daemon") {
            line.clear();
            let read = stderr.read_line(&mut line).expect("daemon log");
            assert!(read > 0, "daemon exited before it was ready");
        }
        // Keep draining, so the daemon never blocks on a full pipe.
        std::thread::spawn(move || std::io::copy(&mut stderr, &mut std::io::sink()));
        Daemon(child)
    }
}

struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn write_project_config(ws: &Path) {
    fs::create_dir_all(ws.join(".zeal")).expect("mkdir");
    fs::write(ws.join(".zeal").join("config.toml"), "[permissions]\n").expect("write");
}

#[test]
fn the_binary_takes_checkpoints() {
    let env = Env::new();
    let out = env.zeal(&["run", "--no-daemon", "--backend", "echo", "--json", "hi"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let created = text(&out.stdout).lines().any(|line| {
        let env: EventEnvelope = serde_json::from_str(line).expect("NDJSON");
        matches!(env.event, ServerEvent::CheckpointCreated { .. })
    });
    assert!(created, "{}", text(&out.stdout));
}

#[test]
fn the_binary_loads_global_hooks_and_fails_closed_on_invalid_ones() {
    let env = Env::new();
    fs::write(
        env.dir.path().join("config").join("hooks.toml"),
        "[[pre_tol]]\nname = \"guard\"\n",
    )
    .expect("write");
    let out = env.zeal(&["run", "--no-daemon", "--backend", "echo", "hi"]);
    assert!(!out.status.success());
    assert!(
        text(&out.stderr).contains("hooks.toml"),
        "{}",
        text(&out.stderr)
    );
}

#[test]
fn headless_run_refuses_untrusted_config_unless_plan_mode_is_explicit() {
    let env = Env::new();
    write_project_config(&env.ws());
    let run = |extra: &[&str]| {
        let mut args = vec!["run", "--no-daemon", "--backend", "echo", "--json"];
        args.extend(extra);
        args.push("hi");
        env.zeal(&args)
    };
    let out = run(&[]);
    assert!(!out.status.success());
    assert!(out.stdout.is_empty(), "{}", text(&out.stdout));
    assert!(text(&out.stderr).contains("zeal trust status"));

    let out = run(&["--mode", "plan"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
}

#[test]
fn trust_is_granted_through_the_daemon_for_the_reviewed_hash_only() {
    let env = Env::new();
    write_project_config(&env.ws());
    let hash = |out: &Output| {
        text(&out.stdout)
            .lines()
            .find_map(|line| line.strip_prefix("To trust it: zeal trust grant --sha256 "))
            .map(str::to_string)
    };
    let status = env.zeal(&["trust", "status", "--no-daemon"]);
    assert!(status.status.success(), "{}", text(&status.stderr));
    assert!(text(&status.stdout).contains("[permissions]"));
    let sha256 = hash(&status).expect("hash");

    let in_process = env.zeal(&["trust", "grant", "--no-daemon", "--sha256", &sha256]);
    assert!(!in_process.status.success());

    let _daemon = env.daemon();
    let wrong = env.zeal(&["trust", "grant", "--sha256", &"0".repeat(64)]);
    assert!(!wrong.status.success());
    let granted = env.zeal(&["trust", "grant", "--sha256", &sha256]);
    assert!(granted.status.success(), "{}", text(&granted.stderr));
    let run = env.zeal(&["run", "--backend", "echo", "hi"]);
    assert!(run.status.success(), "{}", text(&run.stderr));
    assert!(text(&run.stdout).contains("echo: hi"));

    let revoked = env.zeal(&["trust", "revoke"]);
    assert!(text(&revoked.stdout).contains("untrusted"));
    assert!(
        !env.zeal(&["run", "--backend", "echo", "hi"])
            .status
            .success()
    );
}

/// `zeal health` runs a container on Windows, which can take a while. Only guards against
/// hanging.
fn health(env: &Env, args: &[&str]) -> String {
    // Dead loopback ports, so no models are listed from a real provider, even with a
    // key in the developer's keychain.
    let path = env.dir.path().join("config").join("config.toml");
    let mut config = fs::read_to_string(&path).unwrap_or_default();
    if !config.contains("[llm]") {
        config.push_str("[llm]\nanthropic_base_url = \"http://127.0.0.1:1\"\nopenai_base_url = \"http://127.0.0.1:1\"\ngemini_base_url = \"http://127.0.0.1:1\"\n");
        fs::write(&path, config).expect("write");
    }
    let mut command = env.command(&["health", "--no-daemon"]);
    command.args(args);
    for key in ["ANTHROPIC_API_KEY", "OPENAI_API_KEY", "GEMINI_API_KEY"] {
        command.env_remove(key);
    }
    let (done, finished) = std::sync::mpsc::channel();
    std::thread::spawn(move || done.send(command.output()));
    let out = finished
        .recv_timeout(std::time::Duration::from_secs(120))
        .expect("in time")
        .expect("run zeal");
    assert!(out.status.success(), "{}", text(&out.stderr));
    text(&out.stdout)
}

#[test]
fn health_json_lists_network_and_filter_capabilities() {
    let env = Env::new();
    let report: serde_json::Value = serde_json::from_str(&health(&env, &["--json"])).expect("JSON");
    let capabilities = &report["sandbox"]["capabilities"];
    for key in [
        "network_block",
        "network_allowlist",
        "syscall_filter",
        "app_container",
    ] {
        assert!(capabilities[key].is_boolean(), "{key}: {capabilities}");
    }
    assert_eq!(
        capabilities["nul_device"].is_boolean(),
        cfg!(windows),
        "{capabilities}"
    );
    assert_eq!(report["sandbox"]["not_enforceable"], serde_json::json!([]));
}

#[test]
fn health_says_when_a_configured_limit_is_not_enforceable() {
    let env = Env::new();
    fs::write(
        env.dir.path().join("config").join("config.toml"),
        "[sandbox]\nnetwork_allowlist = [\"a.test\"]\n",
    )
    .expect("write");
    let report: serde_json::Value = serde_json::from_str(&health(&env, &["--json"])).expect("JSON");
    let enforced = report["sandbox"]["capabilities"]["network_allowlist"] == true;
    // By default Windows cannot, with or without containers on the machine.
    assert!(!(cfg!(windows) && enforced));

    let shown = health(&env, &[]);
    let warned = shown
        .lines()
        .any(|line| line.contains("network_allowlist") && line.contains("cannot be enforced"));
    assert_eq!(warned, !enforced, "{shown}");
}
