//! Fake language server for integration tests.
//!
//! Invoked by spawning the current test executable with `--exact fake_lsp::serve --nocapture`.

use serde_json::{Value, json};
use std::fs::OpenOptions;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::Path;

/// Command line that runs this test executable as a language server.
pub fn command(scenario: &str, log: &Path) -> Vec<String> {
    let exe = std::env::current_exe()
        .expect("current test executable")
        .to_string_lossy()
        .into_owned();
    vec![
        exe,
        "--exact".to_string(),
        "fake_lsp::serve".to_string(),
        "--nocapture".to_string(),
        format!("scenario={scenario}"),
        format!("log={}", log.display()),
    ]
}

#[test]
fn serve() {
    let mut scenario: Option<String> = None;
    let mut log_path: Option<String> = None;
    for arg in std::env::args() {
        if let Some(val) = arg.strip_prefix("scenario=") {
            scenario = Some(val.to_string());
        } else if let Some(val) = arg.strip_prefix("log=") {
            log_path = Some(val.to_string());
        }
    }
    let Some(scenario) = scenario else {
        return;
    };
    let log_path = log_path.expect("log= argument required when scenario= is set");

    let zeal_env: Vec<String> = std::env::vars()
        .map(|(k, _)| k)
        .filter(|k| k.to_ascii_uppercase().starts_with("ZEAL_"))
        .collect();
    append_log(
        &log_path,
        &json!({
            "event": "start",
            "pid": std::process::id(),
            "scenario": scenario,
            "zeal_env": zeal_env,
        }),
    );

    if scenario == "exit" {
        eprintln!("component is missing");
        let _ = io::stderr().flush();
        std::process::exit(1);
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
            .expect("spawn fake_lsp grandchild");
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
    let _ = stdout.write_all(b"\r\n");
    let _ = stdout.flush();

    let mut reader = BufReader::new(io::stdin());
    let mut exit_code = 0;

    while let Some(msg) = read_msg(&mut reader) {
        let method = msg
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        append_log(
            &log_path,
            &json!({
                "event": "message",
                "method": method,
                "message": msg,
            }),
        );

        match method.as_str() {
            "initialize" => {
                let id = msg.get("id").cloned().unwrap_or(json!(1));
                write_msg(
                    &mut stdout,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "capabilities": {
                                "textDocumentSync": 1
                            }
                        }
                    }),
                );
            }
            "textDocument/didOpen" => {
                if scenario == "garbage" {
                    // Breaks the protocol but keeps running.
                    let _ = stdout.write_all(b"Content-Length: 1\r\n\r\n{");
                    let _ = stdout.flush();
                }
                if scenario == "normal" || scenario == "child" {
                    let uri = msg["params"]["textDocument"]["uri"].as_str().unwrap_or("");
                    let version = msg["params"]["textDocument"]["version"].as_i64();
                    let text = msg["params"]["textDocument"]["text"].as_str().unwrap_or("");
                    publish_broken(&mut stdout, uri, version, text);
                }
            }
            "textDocument/didChange" => {
                if scenario == "crash_on_change" {
                    eprintln!("simulated crash on change");
                    let _ = io::stderr().flush();
                    std::process::exit(1);
                }
                if scenario == "normal" || scenario == "child" {
                    let uri = msg["params"]["textDocument"]["uri"].as_str().unwrap_or("");
                    let version = msg["params"]["textDocument"]["version"].as_i64();
                    let text = msg["params"]["contentChanges"][0]["text"]
                        .as_str()
                        .unwrap_or("");
                    publish_broken(&mut stdout, uri, version, text);
                }
            }
            "textDocument/didSave" => {
                if scenario == "crash_on_change" {
                    eprintln!("simulated crash on save");
                    let _ = io::stderr().flush();
                    std::process::exit(1);
                }
            }
            "shutdown" => {
                let id = msg.get("id").cloned().unwrap_or(json!(2));
                write_msg(
                    &mut stdout,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": null
                    }),
                );
            }
            "exit" => {
                exit_code = 0;
                break;
            }
            _ => {}
        }
    }

    std::process::exit(exit_code);
}

fn publish_broken(stdout: &mut io::Stdout, uri: &str, version: Option<i64>, text: &str) {
    let mut diags = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        if line.contains("BROKEN") {
            diags.push(json!({
                "range": {
                    "start": { "line": idx, "character": 0 },
                    "end": { "line": idx, "character": line.len() }
                },
                "severity": 1,
                "code": "E0308",
                "message": "mismatched types"
            }));
        }
    }
    let mut params = json!({
        "uri": uri,
        "diagnostics": diags,
    });
    if let Some(v) = version {
        params["version"] = json!(v);
    }
    write_msg(
        stdout,
        &json!({
            "jsonrpc": "2.0",
            "method": "textDocument/publishDiagnostics",
            "params": params,
        }),
    );
}

fn read_msg(reader: &mut BufReader<io::Stdin>) -> Option<Value> {
    let mut content_length: Option<usize> = None;
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line).ok()?;
        if n == 0 {
            return None;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            if let Some(len) = content_length {
                let mut body = vec![0u8; len];
                reader.read_exact(&mut body).ok()?;
                return serde_json::from_slice(&body).ok();
            }
            continue;
        }
        if let Some((name, val)) = trimmed.split_once(':')
            && name.trim().eq_ignore_ascii_case("content-length")
        {
            content_length = val.trim().parse::<usize>().ok();
        }
    }
}

fn write_msg(stdout: &mut io::Stdout, msg: &Value) {
    let body = serde_json::to_vec(msg).expect("serialize lsp msg");
    let header = format!("Content-Length: {}\r\n\r\n", body.len());
    let _ = stdout.write_all(header.as_bytes());
    let _ = stdout.write_all(&body);
    let _ = stdout.flush();
}

fn append_log(path: &str, value: &Value) {
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = file.write_all(format!("{value}\n").as_bytes());
        let _ = file.flush();
    }
}
