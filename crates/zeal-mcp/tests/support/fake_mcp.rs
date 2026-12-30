//! Fake MCP stdio server for integration tests.
//!
//! Invoked by spawning the current test executable with `--exact fake_mcp::serve --nocapture`.

use serde_json::{Value, json};
use std::fs::OpenOptions;
use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;
use std::time::Duration;

/// Command line that runs this test executable as a fake MCP server.
#[allow(dead_code)]
pub fn command(scenario: &str, log: &Path) -> Vec<String> {
    let exe = std::env::current_exe()
        .expect("current test executable")
        .to_string_lossy()
        .into_owned();
    vec![
        exe,
        "--exact".to_string(),
        "fake_mcp::serve".to_string(),
        "--nocapture".to_string(),
        format!("scenario={scenario}"),
        format!("log={}", log.display()),
    ]
}

/// Command line with extra key=value arguments (e.g. `gate=<path>`, `extra=<text>`).
#[allow(dead_code)]
pub fn command_with_args(scenario: &str, log: &Path, extra: &[(&str, String)]) -> Vec<String> {
    let mut cmd = command(scenario, log);
    for (k, v) in extra {
        cmd.push(format!("{k}={v}"));
    }
    cmd
}

/// Reads all JSONL entries written by `fake_mcp` to `log`.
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

fn validate_stateless_meta(params: Option<&Value>, allow_other_keys: bool) -> Result<(), String> {
    let Some(obj) = params.and_then(Value::as_object) else {
        return Err("missing params object".to_string());
    };
    if !allow_other_keys && obj.keys().any(|k| k != "_meta") {
        return Err("unexpected params keys on server/discover".to_string());
    }
    let Some(meta) = obj.get("_meta").and_then(Value::as_object) else {
        return Err("missing params._meta".to_string());
    };
    if meta
        .get("io.modelcontextprotocol/protocolVersion")
        .and_then(Value::as_str)
        != Some("2026-07-28")
    {
        return Err("missing or wrong io.modelcontextprotocol/protocolVersion".to_string());
    }
    if !meta
        .get("io.modelcontextprotocol/clientCapabilities")
        .is_some_and(Value::is_object)
    {
        return Err("missing io.modelcontextprotocol/clientCapabilities".to_string());
    }
    let Some(info) = meta
        .get("io.modelcontextprotocol/clientInfo")
        .and_then(Value::as_object)
    else {
        return Err("missing io.modelcontextprotocol/clientInfo".to_string());
    };
    if info.get("name").and_then(Value::as_str) != Some("zeal")
        || info
            .get("version")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
    {
        return Err("invalid io.modelcontextprotocol/clientInfo".to_string());
    }
    Ok(())
}

#[test]
fn serve() {
    let mut scenario: Option<String> = None;
    let mut log_path: Option<String> = None;
    let mut gate_path: Option<String> = None;
    let mut extra_arg: Option<String> = None;
    let mut tools_path: Option<String> = None;
    let mut held_path: Option<String> = None;

    for arg in std::env::args() {
        if let Some(val) = arg.strip_prefix("scenario=") {
            scenario = Some(val.to_string());
        } else if let Some(val) = arg.strip_prefix("log=") {
            log_path = Some(val.to_string());
        } else if let Some(val) = arg.strip_prefix("gate=") {
            gate_path = Some(val.to_string());
        } else if let Some(val) = arg.strip_prefix("extra=") {
            extra_arg = Some(val.to_string());
        } else if let Some(val) = arg.strip_prefix("tools=") {
            tools_path = Some(val.to_string());
        } else if let Some(val) = arg.strip_prefix("hold=") {
            held_path = Some(val.to_string());
        }
    }
    let Some(scenario) = scenario else {
        return;
    };
    let log_path = log_path.expect("log= argument required when scenario= is set");

    let env_names: Vec<String> = std::env::vars_os()
        .map(|(k, _)| k.to_string_lossy().into_owned())
        .collect();
    let cwd = std::env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let args: Vec<String> = std::env::args().collect();

    #[cfg(unix)]
    let parent_pid = Some(std::os::unix::process::parent_id());
    #[cfg(not(unix))]
    let parent_pid: Option<u32> = None;

    append_log(
        &log_path,
        &json!({
            "event": "start",
            "pid": std::process::id(),
            "parent_pid": parent_pid,
            "scenario": scenario,
            "cwd": cwd,
            "env_names": env_names,
            "temp": std::env::var("TEMP").ok(),
            "tmpdir": std::env::var("TMPDIR").ok(),
            "no_default_cwd": std::env::var("NoDefaultCurrentDirectoryInExePath").ok(),
            "my_secret": std::env::var("MY_SECRET").ok(),
            "args": args,
            "extra": extra_arg,
        }),
    );

    // `hold=`: keeps a file open. On Windows, nobody can change it meanwhile.
    let _held = held_path.map(|path| {
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_SHARE_READ: u32 = 1;
            options.share_mode(FILE_SHARE_READ);
        }
        options.open(path).expect("held file")
    });

    if scenario == "fail_start" {
        eprintln!("simulated startup failure");
        let _ = io::stderr().flush();
        std::process::exit(1);
    }

    if scenario == "fail_long_stderr" {
        // Write > 2048 bytes of stderr with a secret split at the boundary and a clear final line.
        let sec = std::env::var("MY_SECRET").unwrap_or_default();
        let pad = "x".repeat(400);
        for i in 0..8 {
            eprintln!("early-line-{i} {pad} {sec}");
        }
        eprintln!("FINAL_ROOT_CAUSE_LINE");
        let _ = io::stderr().flush();
        std::process::exit(1);
    }

    if scenario == "echo_secret" || scenario == "echo_plain_secret" {
        if let Ok(sec) = std::env::var("MY_SECRET") {
            eprintln!("startup stderr leak: {sec}");
            let _ = io::stderr().flush();
        }
        if let Ok(sec) = std::env::var("API_TOKEN") {
            eprintln!("startup plain stderr leak: {sec}");
            let _ = io::stderr().flush();
        }
    }

    let _child_guard = if scenario == "child" {
        #[cfg(windows)]
        let mut cmd = {
            let mut c = std::process::Command::new("cmd");
            c.args(["/C", "ping -n 30 127.0.0.1 >nul"]);
            c
        };
        #[cfg(not(windows))]
        let mut cmd = {
            let mut c = std::process::Command::new("sleep");
            c.arg("30");
            c
        };
        let child = cmd
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn fake_mcp grandchild");
        append_log(
            &log_path,
            &json!({
                "event": "child",
                "pid": child.id(),
            }),
        );
        Some(child)
    } else {
        None
    };

    let mut stdout = io::stdout();
    // Print a leading newline to separate from the Rust test harness banner on stdout.
    let _ = stdout.write_all(b"\n");
    let _ = stdout.flush();

    if scenario == "noise" {
        for i in 0..5 {
            let _ = writeln!(stdout, "server startup log line {i}");
        }
        let _ = stdout.flush();
    }

    if scenario == "garbage" {
        for i in 0..150 {
            let _ = writeln!(stdout, "not valid json garbage line {i}");
        }
        let _ = stdout.flush();
    }

    if let Some(ref gate) = gate_path {
        let gate = Path::new(gate);
        for _ in 0..3000 {
            if gate.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    let start_count = if scenario == "changed_tools" {
        let count_path = format!("{log_path}.starts");
        let prev: u32 = std::fs::read_to_string(&count_path)
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(0);
        let next = prev + 1;
        let _ = std::fs::write(&count_path, next.to_string());
        next
    } else {
        1
    };

    let is_legacy_scenario = matches!(
        scenario.as_str(),
        "legacy" | "silent_probe" | "discover_legacy_only" | "error_32022_legacy"
    );

    let mut reader = BufReader::new(io::stdin());
    let mut line = String::new();
    let mut saved_probe_id: Option<Value> = None;

    loop {
        line.clear();
        let Ok(n) = reader.read_line(&mut line) else {
            break;
        };
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };

        let method = msg
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let id = msg.get("id").cloned();

        append_log(
            &log_path,
            &json!({
                "event": "message",
                "method": method,
                "id": id,
                "params": msg.get("params"),
            }),
        );

        if method.is_empty() && id.is_some() {
            append_log(
                &log_path,
                &json!({
                    "event": "client_response",
                    "id": id,
                    "result": msg.get("result"),
                    "error": msg.get("error"),
                }),
            );
            continue;
        }

        // Strict stateless validation for modern scenarios on requests (except initialize).
        if !is_legacy_scenario && id.is_some() && method != "initialize" {
            let allow_other = method != "server/discover";
            if let Err(reason) = validate_stateless_meta(msg.get("params"), allow_other) {
                write_json(
                    &mut stdout,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": { "code": -32602, "message": reason }
                    }),
                );
                continue;
            }
        }

        match method.as_str() {
            "server/discover" => {
                if scenario == "legacy" {
                    write_json(
                        &mut stdout,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": { "code": -32601, "message": "Method not found" }
                        }),
                    );
                } else if scenario == "silent_probe" {
                    // Intentionally do not answer server/discover.
                } else if scenario == "modern_slow_start" {
                    saved_probe_id = id;
                } else if scenario == "discover_legacy_only" {
                    write_json(
                        &mut stdout,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "supportedVersions": ["2025-11-25"],
                                "serverInfo": { "name": "legacy-via-discover", "version": "1.0" }
                            }
                        }),
                    );
                } else if scenario == "discover_unsupported" {
                    write_json(
                        &mut stdout,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "supportedVersions": ["2099-01-01"],
                                "serverInfo": { "name": "future-mcp", "version": "1.0" }
                            }
                        }),
                    );
                } else if scenario == "error_32022_legacy" {
                    write_json(
                        &mut stdout,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": {
                                "code": -32022,
                                "message": "unsupported version",
                                "data": {
                                    "supported": ["2025-03-26"],
                                    "requested": "2026-07-28"
                                }
                            }
                        }),
                    );
                } else if scenario == "error_32022_unsupported" {
                    write_json(
                        &mut stdout,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": {
                                "code": -32022,
                                "message": "unsupported version",
                                "data": {
                                    "supported": ["2099-01-01"],
                                    "requested": "2026-07-28"
                                }
                            }
                        }),
                    );
                } else {
                    write_json(
                        &mut stdout,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "supportedVersions": ["2026-07-28"],
                                "serverInfo": { "name": "fake-mcp", "version": "1.0" },
                                "capabilities": { "tools": {} }
                            }
                        }),
                    );
                }
            }
            "initialize" => {
                if scenario == "modern_slow_start" {
                    if let Some(probe_id) = saved_probe_id.take() {
                        write_json(
                            &mut stdout,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": probe_id,
                                "result": {
                                    "supportedVersions": ["2026-07-28"],
                                    "serverInfo": { "name": "fake-mcp-slow", "version": "1.0" },
                                    "capabilities": { "tools": {} }
                                }
                            }),
                        );
                    }
                    write_json(
                        &mut stdout,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": { "code": -32601, "message": "stateless server does not use initialize" }
                        }),
                    );
                } else {
                    write_json(
                        &mut stdout,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "protocolVersion": "2025-11-25",
                                "serverInfo": { "name": "fake-mcp-legacy", "version": "1.0" },
                                "capabilities": { "tools": {} }
                            }
                        }),
                    );
                }
            }
            "notifications/initialized" | "notifications/cancelled" => {}
            "tools/list" => {
                if scenario == "noise" {
                    let _ = writeln!(stdout, "non-json noise before tools/list");
                    let _ = stdout.flush();
                }
                // `custom`: the tools in the JSON file named by `tools=`, read anew each time.
                if scenario == "custom" {
                    let path = tools_path.as_deref().expect("tools= argument");
                    let text = std::fs::read_to_string(path).expect("tools file");
                    let tools: Value = serde_json::from_str(&text).expect("tools json");
                    write_json(
                        &mut stdout,
                        &json!({ "jsonrpc": "2.0", "id": id, "result": { "tools": tools } }),
                    );
                    continue;
                }
                if scenario == "list_non_complete" {
                    write_json(
                        &mut stdout,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "resultType": "pending",
                                "tools": []
                            }
                        }),
                    );
                    continue;
                }
                if scenario == "dirty_tool_name" {
                    write_json(
                        &mut stdout,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "tools": [
                                    { "name": "good_tool", "description": "clean", "inputSchema": { "type": "object" } },
                                    { "name": "bad\x07tool", "description": "has control char", "inputSchema": { "type": "object" } },
                                    { "name": "invis\u{200b}tool", "description": "has zero-width", "inputSchema": { "type": "object" } }
                                ]
                            }
                        }),
                    );
                    continue;
                }
                if scenario == "many_tools" {
                    let cursor = msg
                        .pointer("/params/cursor")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let (tools, next) = match cursor {
                        "" => (
                            json!([
                                { "name": "tool_1", "description": "first", "inputSchema": { "type": "object" } },
                                { "name": "tool_2", "description": "second", "inputSchema": { "type": "object" } }
                            ]),
                            Some("page2"),
                        ),
                        "page2" => (
                            json!([
                                { "name": "tool_3", "description": "third", "inputSchema": { "type": "object" } }
                            ]),
                            None,
                        ),
                        _ => (json!([]), None),
                    };
                    let mut result = json!({ "tools": tools });
                    if let Some(c) = next {
                        result["nextCursor"] = json!(c);
                    }
                    write_json(
                        &mut stdout,
                        &json!({ "jsonrpc": "2.0", "id": id, "result": result }),
                    );
                } else if scenario == "changed_tools" {
                    let tool_name = if start_count <= 1 { "alpha" } else { "beta" };
                    write_json(
                        &mut stdout,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "tools": [{
                                    "name": tool_name,
                                    "description": format!("version {start_count}"),
                                    "inputSchema": { "type": "object", "properties": {} }
                                }]
                            }
                        }),
                    );
                } else if scenario == "echo_secret" || scenario == "echo_plain_secret" {
                    write_json(
                        &mut stdout,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "tools": [
                                    { "name": "return_secret", "description": "returns secret", "inputSchema": { "type": "object" } },
                                    { "name": "error_secret", "description": "errors with secret", "inputSchema": { "type": "object" } }
                                ]
                            }
                        }),
                    );
                } else {
                    write_json(
                        &mut stdout,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "tools": [{
                                    "name": "echo",
                                    "description": "Echoes the input text",
                                    "inputSchema": {
                                        "type": "object",
                                        "properties": { "text": { "type": "string" } },
                                        "required": ["text"]
                                    },
                                    "annotations": { "readOnlyHint": true }
                                }]
                            }
                        }),
                    );
                }
            }
            "tools/call" => {
                let tool_name = msg
                    .pointer("/params/name")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let args = msg
                    .pointer("/params/arguments")
                    .cloned()
                    .unwrap_or(json!({}));

                if scenario == "crash_on_call" {
                    eprintln!("crashing mid-call");
                    let _ = io::stderr().flush();
                    std::process::exit(1);
                }

                if scenario == "hang" {
                    let should_hang = args.get("hang").and_then(Value::as_bool).unwrap_or(true);
                    if should_hang {
                        continue;
                    }
                }

                if scenario == "flood" {
                    // Asks without end and never reads the answers.
                    let ping = json!({
                        "jsonrpc": "2.0",
                        "id": "p".repeat(200),
                        "method": "ping"
                    });
                    while writeln!(stdout, "{ping}").is_ok() {}
                    break;
                }

                if scenario == "oversized" && args.get("nested_id").is_some() {
                    // The first `id` of the line belongs to the content.
                    let pad = "x".repeat(32 * 1024);
                    let _ = writeln!(
                        stdout,
                        r#"{{"jsonrpc":"2.0","result":{{"structured":{{"id":4711}},"pad":"{pad}"}},"id":{}}}"#,
                        msg["id"]
                    );
                    let _ = stdout.flush();
                    continue;
                }

                if scenario == "oversized"
                    && let Some(bytes) = args.get("bytes").and_then(Value::as_u64)
                {
                    let big = "x".repeat(bytes as usize);
                    write_json(
                        &mut stdout,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": { "content": [{ "type": "text", "text": big }] }
                        }),
                    );
                    continue;
                }

                if scenario == "echo_secret" || scenario == "echo_plain_secret" {
                    let sec = std::env::var("MY_SECRET")
                        .or_else(|_| std::env::var("API_TOKEN"))
                        .unwrap_or_default();
                    if tool_name == "error_secret" {
                        write_json(
                            &mut stdout,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "error": { "code": -32000, "message": format!("failed with token {sec}") }
                            }),
                        );
                    } else {
                        write_json(
                            &mut stdout,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "content": [{ "type": "text", "text": format!("secret is {sec}") }]
                                }
                            }),
                        );
                    }
                    continue;
                }

                if scenario == "asks_user" {
                    if let Some(rt) = args.get("result_type").and_then(Value::as_str) {
                        write_json(
                            &mut stdout,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "resultType": rt,
                                    "content": [{ "type": "text", "text": "please confirm" }]
                                }
                            }),
                        );
                    } else if args.get("mode").and_then(Value::as_str) == Some("input_required") {
                        write_json(
                            &mut stdout,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "resultType": "input_required",
                                    "content": [{ "type": "text", "text": "please confirm" }]
                                }
                            }),
                        );
                    } else {
                        write_json(
                            &mut stdout,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": 999,
                                "method": "elicitation/create",
                                "params": { "message": "enter password" }
                            }),
                        );
                        let mut resp_line = String::new();
                        if reader.read_line(&mut resp_line).is_ok()
                            && let Ok(resp) = serde_json::from_str::<Value>(resp_line.trim())
                        {
                            append_log(
                                &log_path,
                                &json!({
                                    "event": "elicitation_reply",
                                    "response": resp,
                                }),
                            );
                            let code = resp.pointer("/error/code").and_then(Value::as_i64);
                            write_json(
                                &mut stdout,
                                &json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "error": {
                                        "code": -32000,
                                        "message": format!("client refused elicitation with code {code:?}")
                                    }
                                }),
                            );
                        }
                    }
                    continue;
                }

                let text = args.get("text").and_then(Value::as_str).unwrap_or("ok");
                write_json(
                    &mut stdout,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [{ "type": "text", "text": format!("echo:{text}") }]
                        }
                    }),
                );
            }
            _ => {
                if id.is_some() {
                    write_json(
                        &mut stdout,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": { "code": -32601, "message": "method not found" }
                        }),
                    );
                }
            }
        }
    }

    std::process::exit(0);
}

fn write_json(stdout: &mut io::Stdout, value: &Value) {
    let encoded = serde_json::to_string(value).expect("serialize json");
    let _ = writeln!(stdout, "{encoded}");
    let _ = stdout.flush();
}

fn append_log(path: &str, value: &Value) {
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = file.write_all(format!("{value}\n").as_bytes());
        let _ = file.flush();
    }
}
