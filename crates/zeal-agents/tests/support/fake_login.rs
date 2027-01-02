//! Fake Codex / Claude login CLI for integration tests.
//!
//! Invoked by spawning the current test executable with `--exact fake_login::serve --nocapture`.

use serde_json::{Value, json};
use std::fs::OpenOptions;
use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use zeal_agents::login::CliProgram;

#[allow(dead_code)]
pub const FAKE_CODEX_AUTH_URL: &str = "https://auth.example.test/oauth?token=fake-codex-secret";
#[allow(dead_code)]
pub const FAKE_CODEX_DEVICE_URL: &str = "https://auth.example.test/device";
#[allow(dead_code)]
pub const FAKE_CODEX_USER_CODE: &str = "FAKE-7742";
#[allow(dead_code)]
pub const FAKE_CLAUDE_AUTH_URL: &str =
    "https://claude.example.test/oauth?secret=fake-claude-secret";
#[allow(dead_code)]
pub const FAKE_EMAIL: &str = "tester@example.test";

#[allow(dead_code)]
pub fn codex_program(scenario: &str, log: &Path, extra: &[(&str, String)]) -> CliProgram {
    let exe = std::env::current_exe().expect("current test executable");
    let mut extra_args = vec![
        "--exact".to_string(),
        "fake_login::serve".to_string(),
        "--nocapture".to_string(),
        format!("scenario={scenario}"),
        format!("log={}", log.display()),
    ];
    for (k, v) in extra {
        extra_args.push(format!("{k}={v}"));
    }
    CliProgram {
        binary: exe,
        extra_args,
    }
}

#[allow(dead_code)]
pub fn claude_program(scenario: &str, log: &Path, extra: &[(&str, String)]) -> CliProgram {
    let exe = std::env::current_exe().expect("current test executable");
    let mut extra_args = vec![
        "--exact".to_string(),
        "fake_login::serve".to_string(),
        "--nocapture".to_string(),
        format!("scenario={scenario}"),
        format!("log={}", log.display()),
    ];
    for (k, v) in extra {
        extra_args.push(format!("{k}={v}"));
    }
    // Stop libtest option parsing before Claude's `--claudeai` / `--json` flags.
    extra_args.push("--".to_string());
    CliProgram {
        binary: exe,
        extra_args,
    }
}

/// How long the fake waits for a test to release it. Only ends an orphaned process: a
/// shorter limit lets a slow test miss what the fake does after it.
const HELD: Duration = Duration::from_secs(120);

#[allow(dead_code)]
pub fn read_log(log: &Path) -> Vec<Value> {
    let Ok(text) = std::fs::read_to_string(log) else {
        return Vec::new();
    };
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .collect()
}

fn append_log(log_path: &str, entry: &Value) {
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(log_path) {
        // One write per line: several fake processes append to the same log.
        let _ = file.write_all(format!("{entry}\n").as_bytes());
    }
}

fn write_json(stdout: &mut io::StdoutLock<'_>, msg: &Value) {
    let _ = writeln!(stdout, "{msg}");
    let _ = stdout.flush();
}

#[test]
fn serve() {
    let args: Vec<String> = std::env::args().collect();
    let mut scenario: Option<String> = None;
    let mut log_path: Option<String> = None;
    let mut state_path: Option<String> = None;
    let mut gate_path: Option<String> = None;
    let mut ready_path: Option<String> = None;
    let mut models_path: Option<String> = None;

    for arg in &args {
        if let Some(v) = arg.strip_prefix("scenario=") {
            scenario = Some(v.to_string());
        } else if let Some(v) = arg.strip_prefix("log=") {
            log_path = Some(v.to_string());
        } else if let Some(v) = arg.strip_prefix("state=") {
            state_path = Some(v.to_string());
        } else if let Some(v) = arg.strip_prefix("gate=") {
            gate_path = Some(v.to_string());
        } else if let Some(v) = arg.strip_prefix("ready=") {
            ready_path = Some(v.to_string());
        } else if let Some(v) = arg.strip_prefix("models=") {
            models_path = Some(v.to_string());
        }
    }

    let Some(scenario) = scenario else {
        return;
    };
    // Stands in for a browser that keeps the CLI's output pipes open.
    if scenario == "hold_output" {
        let release = gate_path.expect("release file");
        let start = Instant::now();
        while start.elapsed() < HELD && Path::new(&release).exists() {
            std::thread::sleep(Duration::from_millis(20));
        }
        std::process::exit(0);
    }
    // Answered before the `started` log line, so that log-based assertions
    // count only the probes and flows.
    if args.iter().any(|a| a == "--version") {
        if args.iter().any(|a| a == "version=fail") {
            std::process::exit(1);
        }
        if scenario.starts_with("codex_old") {
            println!("codex-cli 0.40.0");
        } else if scenario == "codex_bad_config" {
            println!("codex-cli 0.180.0");
        } else {
            println!("\n2.1.358 (Claude Code)");
        }
        std::process::exit(0);
    }
    let log_path = log_path.unwrap_or_default();
    if scenario.starts_with("installer_") {
        run_fake_installer(&scenario, &log_path, gate_path.as_deref(), &args);
    }
    // With one test thread (as in CI) libtest prints `test <name> ... ` without
    // a newline, which would otherwise prefix the first reply.
    println!();

    let is_codex = args.iter().any(|a| a == "app-server");
    let is_claude_status = args.iter().any(|a| a == "auth") && args.iter().any(|a| a == "status");
    let is_claude_login = args.iter().any(|a| a == "auth") && args.iter().any(|a| a == "login");
    let is_claude_logout = args.iter().any(|a| a == "auth") && args.iter().any(|a| a == "logout");
    let is_claude_models = args.iter().any(|a| a == "--input-format");

    let has_zeal_env = std::env::vars_os().any(|(k, _)| {
        k.to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("ZEAL_")
    });
    let claude_config_dir = std::env::var("CLAUDE_CONFIG_DIR").ok();
    let codex_home = std::env::var("CODEX_HOME").ok();
    let mut cred_var_names: Vec<String> = std::env::vars_os()
        .filter_map(|(k, _)| {
            let name = k.to_string_lossy().to_ascii_uppercase();
            let interesting = matches!(
                name.as_str(),
                "ANTHROPIC_API_KEY"
                    | "ANTHROPIC_AUTH_TOKEN"
                    | "CLAUDE_CODE_OAUTH_TOKEN"
                    | "CLAUDE_CODE_OAUTH_REFRESH_TOKEN"
                    | "ANTHROPIC_PROFILE"
                    | "ANTHROPIC_FEDERATION_RULE_ID"
                    | "OPENAI_API_KEY"
                    | "AZURE_OPENAI_API_KEY"
                    | "CODEX_API_KEY"
                    | "CODEX_ACCESS_TOKEN"
                    | "CODEX_SQLITE_HOME"
            ) || name.starts_with("CLAUDE_CODE_USE_");
            interesting.then_some(name)
        })
        .collect();
    cred_var_names.sort();

    // Per-account folder overrides when CLAUDE_CONFIG_DIR or CODEX_HOME is set.
    let account_dir = if is_codex {
        codex_home.as_deref()
    } else {
        claude_config_dir.as_deref()
    };
    if let Some(dir) = account_dir {
        let dir_path = Path::new(dir);
        state_path = Some(dir_path.join("fake_state.txt").display().to_string());
        let dir_models = dir_path.join("fake_models.json");
        if dir_models.exists() {
            models_path = Some(dir_models.display().to_string());
        }
        let dir_gate = dir_path.join("fake_gate");
        if dir_gate.exists() {
            gate_path = Some(dir_gate.display().to_string());
        }
        let dir_ready_flag = dir_path.join("fake_ready_enabled");
        if dir_ready_flag.exists() {
            ready_path = Some(dir_path.join("fake_ready").display().to_string());
        }
    }

    if !log_path.is_empty() {
        append_log(
            &log_path,
            &json!({
                "event": "started",
                "scenario": scenario,
                "pid": std::process::id(),
                "has_zeal_env": has_zeal_env,
                "claude_config_dir": claude_config_dir,
                "codex_home": codex_home,
                "cred_var_names": cred_var_names,
                "is_codex": is_codex,
                "is_claude_status": is_claude_status,
                "is_claude_login": is_claude_login,
                "is_claude_logout": is_claude_logout,
                "is_claude_models": is_claude_models,
                "codex_args": args.iter().skip_while(|a| *a != "app-server").skip(1).collect::<Vec<_>>(),
                "safe_mode": args.iter().any(|a| a == "--safe-mode"),
            }),
        );
    }

    // Releases from before these commands existed.
    if scenario == "codex_old" {
        eprintln!("error: unrecognized subcommand 'app-server'");
        std::process::exit(2);
    }
    // Takes `app-server` as a prompt: general help, and no JSON-RPC answer.
    if scenario == "codex_old_prompt" {
        println!("Usage: codex [OPTIONS] [PROMPT]");
        std::process::exit(0);
    }
    if scenario == "codex_bad_config" {
        if args.iter().any(|a| a == "--help") {
            println!("Usage: codex app-server [OPTIONS] [COMMAND]");
            std::process::exit(0);
        }
        eprintln!("Error loading config.toml");
        std::process::exit(1);
    }
    if scenario == "claude_no_auth" {
        eprintln!("error: unknown command 'auth'");
        std::process::exit(1);
    }

    if is_codex {
        run_fake_codex(
            &scenario,
            &log_path,
            state_path.as_deref(),
            gate_path.as_deref(),
            ready_path.as_deref(),
            models_path.as_deref(),
        );
    } else if is_claude_status {
        run_fake_claude_status(&scenario, state_path.as_deref(), models_path.as_deref());
    } else if is_claude_models {
        run_fake_claude_models(&scenario, models_path.as_deref());
    } else if is_claude_login {
        run_fake_claude_login(
            &scenario,
            &log_path,
            state_path.as_deref(),
            gate_path.as_deref(),
            ready_path.as_deref(),
        );
    } else if is_claude_logout {
        if let Some(sp) = state_path.as_deref() {
            let _ = std::fs::write(sp, "signed_out");
        }
        std::process::exit(0);
    } else {
        std::process::exit(2);
    }
}

/// Stands in for winget, npm and brew. `installer_ok` "installs" by linking
/// this test executable to `target=`.
fn run_fake_installer(
    scenario: &str,
    log_path: &str,
    gate_path: Option<&str>,
    args: &[String],
) -> ! {
    // Text that must never reach an event or the database.
    println!("installer-secret-output");
    eprintln!("installer-secret-output");
    append_log(
        log_path,
        &json!({
            "event": "installer",
            "args": args.iter().skip_while(|a| *a != "--").skip(1).collect::<Vec<_>>(),
        }),
    );
    if let Some(gate) = gate_path {
        let start = Instant::now();
        while start.elapsed() < HELD && !Path::new(gate).exists() {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    if scenario == "installer_ok" {
        let target = args
            .iter()
            .find_map(|a| a.strip_prefix("target="))
            .expect("target path");
        let exe = std::env::current_exe().expect("current test executable");
        std::fs::create_dir_all(Path::new(target).parent().expect("parent")).expect("dirs");
        if std::fs::hard_link(&exe, target).is_err() {
            std::fs::copy(&exe, target).expect("copy");
        }
    }
    std::process::exit(i32::from(scenario == "installer_fail"));
}

fn read_state(state_path: Option<&str>, default: &str) -> String {
    state_path
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default.to_string())
}

fn run_fake_claude_status(
    scenario: &str,
    state_path: Option<&str>,
    models_path: Option<&str>,
) -> ! {
    let default_state = match scenario {
        "claude_signed_out" | "claude_fail" => "signed_out",
        "claude_api_key" => "api_key",
        "claude_unconfirmed" => "unknown",
        _ => "signed_in",
    };
    let state = read_state(state_path, default_state);
    let models_override = models_path
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|text| serde_json::from_str::<Value>(&text).ok());
    match state.as_str() {
        "signed_in" => {
            let email = models_override
                .as_ref()
                .and_then(|v| v.get("email"))
                .and_then(Value::as_str)
                .unwrap_or(FAKE_EMAIL);
            let mut body = json!({
                "loggedIn": true,
                "authMethod": "claude.ai",
                "email": email,
            });
            if let Some(expires) = models_override
                .as_ref()
                .and_then(|v| v.get("loginExpiresAt"))
                .cloned()
                && let Some(obj) = body.as_object_mut()
            {
                obj.insert("loginExpiresAt".to_string(), expires);
            }
            println!("{body}");
            std::process::exit(0);
        }
        "api_key" => {
            println!(
                "{}",
                json!({
                    "loggedIn": true,
                    "authMethod": "api_key",
                })
            );
            std::process::exit(0);
        }
        "signed_out" => {
            println!(
                "{}",
                json!({
                    "loggedIn": false,
                    "authMethod": "none",
                })
            );
            std::process::exit(1);
        }
        _ => {
            println!("not valid json");
            std::process::exit(1);
        }
    }
}

fn run_fake_claude_models(scenario: &str, models_path: Option<&str>) -> ! {
    if scenario == "claude_old" {
        eprintln!("error: unknown option '--safe-mode'");
        let _ = io::stderr().flush();
        std::process::exit(1);
    }
    let stdin = io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    let mut line = String::new();
    let _ = reader.read_line(&mut line);
    let request_id = serde_json::from_str::<Value>(&line)
        .ok()
        .and_then(|v| {
            v.get("request_id")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| "zeal-models".to_string());
    let models = models_path
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|v| v.get("models").cloned())
        .unwrap_or_else(|| json!([]));
    let stdout = io::stdout();
    let mut out = stdout.lock();
    write_json(
        &mut out,
        &json!({
            "type": "control_response",
            "response": {
                "subtype": "success",
                "request_id": request_id,
                "response": {
                    "models": models,
                }
            }
        }),
    );
    std::process::exit(0);
}

fn run_fake_claude_login(
    scenario: &str,
    log_path: &str,
    state_path: Option<&str>,
    gate_path: Option<&str>,
    ready_path: Option<&str>,
) -> ! {
    // Emit sensitive-looking text to stdout and stderr to prove Zeal drains it safely.
    println!("Open this URL to continue: {FAKE_CLAUDE_AUTH_URL} ({FAKE_EMAIL})");
    eprintln!("stderr secret: {FAKE_CLAUDE_AUTH_URL}");
    let _ = io::stdout().flush();
    let _ = io::stderr().flush();

    if scenario == "claude_holds_output" {
        let release = std::env::args()
            .find_map(|a| a.strip_prefix("release=").map(str::to_string))
            .expect("release file");
        // It outlives this process on purpose.
        #[allow(clippy::zombie_processes)]
        let _holder =
            std::process::Command::new(std::env::current_exe().expect("current test executable"))
                .args(["--exact", "fake_login::serve", "--nocapture"])
                .args(["scenario=hold_output", &format!("gate={release}")])
                .spawn()
                .expect("start output holder");
    }

    if let Some(rp) = ready_path {
        let _ = std::fs::write(rp, std::process::id().to_string());
    }
    if let Some(gp) = gate_path {
        let gate = Path::new(gp);
        let start = Instant::now();
        while start.elapsed() < HELD && !gate.exists() {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    if !log_path.is_empty() {
        append_log(log_path, &json!({ "event": "claude_login_finishing" }));
    }
    match scenario {
        "claude_fail" => std::process::exit(1),
        "claude_unconfirmed" => {
            if let Some(sp) = state_path {
                let _ = std::fs::write(sp, "unknown");
            }
            std::process::exit(0);
        }
        "claude_api_key" => {
            if let Some(sp) = state_path {
                let _ = std::fs::write(sp, "api_key");
            }
            std::process::exit(0);
        }
        _ => {
            if let Some(sp) = state_path {
                let _ = std::fs::write(sp, "signed_in");
            }
            std::process::exit(0);
        }
    }
}

fn run_fake_codex(
    scenario: &str,
    log_path: &str,
    state_path: Option<&str>,
    gate_path: Option<&str>,
    ready_path: Option<&str>,
    models_path: Option<&str>,
) -> ! {
    let (tx, rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        let stdin = io::stdin();
        let reader = BufReader::new(stdin.lock());
        for line in reader.lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });

    let stdout = io::stdout();
    let mut out = stdout.lock();

    while let Ok(line) = rx.recv() {
        let Ok(msg) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let id = msg.get("id").cloned();

        match method {
            "initialize" => {
                if let Some(id) = id {
                    write_json(
                        &mut out,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "userAgent": "zeal/0.180.0 (Linux 6.0; x86_64) unknown (zeal; 0.1.0)",
                                "codexHome": "/home/example/.codex",
                                "platformFamily": "unix",
                                "platformOs": "linux"
                            }
                        }),
                    );
                }
            }
            "initialized" => {}
            "account/read" => {
                let default_state = match scenario {
                    "codex_signed_out" | "codex_fail" => "signed_out",
                    "codex_api_key" => "api_key",
                    "codex_unknown" => "unknown",
                    _ => "signed_in",
                };
                let state = read_state(state_path, default_state);
                let models_override = models_path
                    .and_then(|p| std::fs::read_to_string(p).ok())
                    .and_then(|text| serde_json::from_str::<Value>(&text).ok());
                let result = match state.as_str() {
                    "signed_in" => {
                        let account = models_override
                            .as_ref()
                            .and_then(|v| v.get("account"))
                            .cloned()
                            .unwrap_or_else(|| json!({ "type": "chatgpt", "email": FAKE_EMAIL }));
                        json!({
                            "account": account,
                            "requiresOpenaiAuth": true
                        })
                    }
                    "api_key" => json!({
                        "account": { "type": "apiKey" },
                        "requiresOpenaiAuth": true
                    }),
                    "signed_out" => json!({
                        "account": null,
                        "requiresOpenaiAuth": true
                    }),
                    _ => json!({
                        "account": null,
                        "requiresOpenaiAuth": false
                    }),
                };
                if let Some(id) = id {
                    write_json(
                        &mut out,
                        &json!({ "jsonrpc": "2.0", "id": id, "result": result }),
                    );
                }
            }
            "model/list" => {
                if let Some(id) = id {
                    let models_override = models_path
                        .and_then(|p| std::fs::read_to_string(p).ok())
                        .and_then(|text| serde_json::from_str::<Value>(&text).ok());
                    // Optional per-account gate so tests can hold model discovery in flight
                    // while keeping the already-read models_override payload for the old probe.
                    if let Ok(home) = std::env::var("CODEX_HOME") {
                        let hold = Path::new(&home).join("fake_models_hold");
                        if hold.exists() {
                            let _ = std::fs::write(
                                Path::new(&home).join("fake_models_ready"),
                                std::process::id().to_string(),
                            );
                            let start = Instant::now();
                            while start.elapsed() < HELD && hold.exists() {
                                std::thread::sleep(Duration::from_millis(20));
                            }
                        }
                    }
                    let reply = match models_override {
                        Some(ref v) if v.get("error").is_some() => json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": v["error"]
                        }),
                        Some(ref v) if v.get("result").is_some() => json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": v["result"]
                        }),
                        _ => json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": { "data": [], "nextCursor": null }
                        }),
                    };
                    write_json(&mut out, &reply);
                }
            }
            "account/rateLimits/read" => {
                if let Some(id) = id {
                    let models_override = models_path
                        .and_then(|p| std::fs::read_to_string(p).ok())
                        .and_then(|text| serde_json::from_str::<Value>(&text).ok());
                    let reply = match models_override {
                        Some(ref v) if v.get("rateLimitsError").is_some() => json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": v["rateLimitsError"]
                        }),
                        Some(ref v) if v.get("rateLimits").is_some() => json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": { "rateLimits": v["rateLimits"] }
                        }),
                        _ => json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": { "code": -32601, "message": "method not found" }
                        }),
                    };
                    write_json(&mut out, &reply);
                }
            }
            "account/logout" => {
                if let Some(sp) = state_path {
                    let _ = std::fs::write(sp, "signed_out");
                }
                if let Some(id) = id {
                    write_json(
                        &mut out,
                        &json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
                    );
                }
            }
            "account/login/start" => {
                if scenario == "codex_unsupported" {
                    if let Some(id) = id {
                        write_json(
                            &mut out,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "error": { "code": -32601, "message": "method not found" }
                            }),
                        );
                    }
                    std::process::exit(0);
                }

                let login_type = msg
                    .get("params")
                    .and_then(|p| p.get("type"))
                    .and_then(Value::as_str)
                    .unwrap_or("chatgpt");
                let cli_login_id = "fake-cli-login-id-99";
                let result = if login_type == "chatgptDeviceCode" {
                    json!({
                        "loginId": cli_login_id,
                        "verificationUrl": FAKE_CODEX_DEVICE_URL,
                        "userCode": FAKE_CODEX_USER_CODE
                    })
                } else {
                    json!({
                        "loginId": cli_login_id,
                        "authUrl": FAKE_CODEX_AUTH_URL
                    })
                };
                if let Some(id) = id {
                    write_json(
                        &mut out,
                        &json!({ "jsonrpc": "2.0", "id": id, "result": result }),
                    );
                }

                if let Some(rp) = ready_path {
                    let _ = std::fs::write(rp, std::process::id().to_string());
                }

                if let Some(gp) = gate_path {
                    let gate = Path::new(gp);
                    let start = Instant::now();
                    while start.elapsed() < HELD {
                        if gate.exists() {
                            break;
                        }
                        if let Ok(next_line) = rx.recv_timeout(Duration::from_millis(20))
                            && let Ok(next_msg) = serde_json::from_str::<Value>(&next_line)
                            && next_msg.get("method").and_then(Value::as_str)
                                == Some("account/login/cancel")
                        {
                            if !log_path.is_empty() {
                                append_log(log_path, &json!({ "event": "codex_cancelled" }));
                            }
                            if let Some(cid) = next_msg.get("id") {
                                write_json(
                                    &mut out,
                                    &json!({ "jsonrpc": "2.0", "id": cid, "result": {} }),
                                );
                            }
                            std::process::exit(0);
                        }
                    }
                }

                let success = scenario != "codex_fail";
                if success && let Some(sp) = state_path {
                    let _ = std::fs::write(sp, "signed_in");
                }
                write_json(
                    &mut out,
                    &json!({
                        "jsonrpc": "2.0",
                        "method": "account/login/completed",
                        "params": {
                            "loginId": cli_login_id,
                            "success": success,
                            "error": if success { Value::Null } else { json!("secret cli error text") }
                        }
                    }),
                );
                std::process::exit(0);
            }
            _ => {}
        }
    }
    std::process::exit(0);
}
