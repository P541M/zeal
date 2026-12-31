//! Integration tests for `zeal-browser::host`.
//!
//! Uses `harness = false` so this test binary can re-execute itself both as
//! `zeal browser-host` (when `args[1] == "browser-host"`) and as the fake
//! Chromium browser (when `--remote-debugging-pipe` is passed).

use serde_json::{Value, json};
use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;
use tempfile::TempDir;
use tokio::time::timeout;
use zeal_browser::cdp::CdpClient;
use zeal_browser::host::{HOST_SUBCOMMAND, ProcessCallbacks, run_host, spawn_browser};
use zeal_browser::launch::LaunchSpec;

const TEST_TIMEOUT: Duration = Duration::from_secs(10);

fn main() {
    let args: Vec<OsString> = std::env::args_os().collect();
    if args.get(1).and_then(|s| s.to_str()) == Some(HOST_SUBCOMMAND) {
        std::process::exit(run_host(args.into_iter().skip(2)));
    }
    if args
        .iter()
        .any(|a| a.to_str() == Some("--remote-debugging-pipe"))
    {
        std::process::exit(run_fake_browser(&args));
    }

    let filter: Option<String> = args
        .iter()
        .skip(1)
        .find(|a| !a.to_string_lossy().starts_with('-'))
        .map(|a| a.to_string_lossy().into_owned());
    let list_only = args.iter().any(|a| a.to_string_lossy() == "--list");

    let tests: Vec<(&str, fn())> = vec![
        (
            "the_fake_browser_answers_through_the_helper",
            the_fake_browser_answers_through_the_helper,
        ),
        (
            "killing_the_helper_ends_the_browser",
            killing_the_helper_ends_the_browser,
        ),
        (
            "closing_the_pipes_ends_the_browser",
            closing_the_pipes_ends_the_browser,
        ),
        #[cfg(windows)]
        (
            "only_the_two_pipes_are_inherited",
            only_the_two_pipes_are_inherited,
        ),
        (
            "zeal_variables_do_not_reach_the_browser",
            zeal_variables_do_not_reach_the_browser,
        ),
    ];

    if list_only {
        for (name, _) in &tests {
            println!("{name}: test");
        }
        return;
    }

    let mut passed = 0usize;
    let mut filtered_out = 0usize;
    for (name, func) in tests {
        if let Some(ref f) = filter
            && !name.contains(f.as_str())
        {
            filtered_out += 1;
            continue;
        }
        print!("test {name} ... ");
        let _ = std::io::stdout().flush();
        func();
        println!("ok");
        passed += 1;
    }
    println!(
        "\ntest result: ok. {passed} passed; 0 failed; 0 ignored; 0 measured; {filtered_out} filtered out"
    );
}

fn run_async<F: std::future::Future<Output = ()>>(fut: F) {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    rt.block_on(fut);
}

fn self_exe() -> PathBuf {
    std::env::current_exe().expect("current_exe")
}

fn noop_callbacks() -> (ProcessCallbacks, Arc<AtomicU32>, Arc<AtomicU32>) {
    let spawned = Arc::new(AtomicU32::new(0));
    let exited = Arc::new(AtomicU32::new(0));
    let s = spawned.clone();
    let e = exited.clone();
    let cb = ProcessCallbacks {
        on_spawn: Arc::new(move |pid| {
            s.store(pid, Ordering::SeqCst);
        }),
        on_exit: Arc::new(move |pid| {
            e.store(pid, Ordering::SeqCst);
        }),
    };
    (cb, spawned, exited)
}

fn base_spec(profile_dir: &Path) -> LaunchSpec {
    LaunchSpec {
        executable: self_exe(),
        profile_dir: profile_dir.to_path_buf(),
        proxy_port: 12345,
        headless: true,
    }
}

fn the_fake_browser_answers_through_the_helper() {
    run_async(async {
        let dir = TempDir::new().expect("tempdir");
        let (cb, spawned, _exited) = noop_callbacks();
        let spec = base_spec(dir.path());
        let (mut proc, stdin, stdout) =
            spawn_browser(&self_exe(), &spec, &cb).expect("spawn_browser");
        assert_ne!(spawned.load(Ordering::SeqCst), 0);

        let (client, _events) = CdpClient::start(stdout, stdin);
        let version = timeout(
            TEST_TIMEOUT,
            client.call(None, "Browser.getVersion", json!({})),
        )
        .await
        .expect("timeout")
        .expect("getVersion");
        assert_eq!(version["product"], "FakeChromium/1.0");

        proc.kill_tree();
        timeout(TEST_TIMEOUT, proc.wait()).await.expect("wait");
    });
}

fn killing_the_helper_ends_the_browser() {
    run_async(async {
        let dir = TempDir::new().expect("tempdir");
        let (cb, _spawned, _exited) = noop_callbacks();
        let spec = base_spec(dir.path());
        let (mut proc, stdin, stdout) =
            spawn_browser(&self_exe(), &spec, &cb).expect("spawn_browser");

        let (client, _events) = CdpClient::start(stdout, stdin);
        let version = timeout(
            TEST_TIMEOUT,
            client.call(None, "Browser.getVersion", json!({})),
        )
        .await
        .expect("timeout")
        .expect("getVersion");
        let browser_pid = version["pid"].as_u64().expect("pid") as u32;
        assert_ne!(browser_pid, 0);

        proc.kill_tree();
        timeout(TEST_TIMEOUT, proc.wait()).await.expect("wait");
        timeout(TEST_TIMEOUT, wait_for_pid_exit(browser_pid))
            .await
            .expect("browser process did not exit after killing helper");
    });
}

fn closing_the_pipes_ends_the_browser() {
    run_async(async {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

        let dir = TempDir::new().expect("tempdir");
        let (cb, _, _) = noop_callbacks();
        let spec = base_spec(dir.path());
        let (mut proc, mut stdin, stdout) =
            spawn_browser(&self_exe(), &spec, &cb).expect("spawn_browser");

        stdin
            .write_all(b"{\"id\":1,\"method\":\"Browser.getVersion\",\"params\":{}}\0")
            .await
            .expect("write");
        stdin.flush().await.expect("flush");
        let mut br = tokio::io::BufReader::new(stdout);
        let mut buf = Vec::new();
        timeout(TEST_TIMEOUT, br.read_until(0, &mut buf))
            .await
            .expect("read timeout")
            .expect("read");
        if buf.last() == Some(&0) {
            buf.pop();
        }
        let v: Value = serde_json::from_slice(&buf).expect("json");
        let browser_pid = v["result"]["pid"].as_u64().expect("pid") as u32;
        assert_ne!(browser_pid, 0);

        // Close both pipes without killing the helper.
        drop(stdin);
        drop(br);

        timeout(TEST_TIMEOUT, wait_for_pid_exit(browser_pid))
            .await
            .expect("browser process did not exit after closing pipes");
        timeout(TEST_TIMEOUT, proc.wait())
            .await
            .expect("helper did not exit after browser exited");
    });
}

/// Whether `handle` is one of this process for the event `name`. The number alone says
/// nothing: another object of this process can have the same.
#[cfg(windows)]
fn is_event(handle: usize, name: &str) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, CompareObjectHandles};
    use windows_sys::Win32::System::Threading::{EVENT_ALL_ACCESS, OpenEventW};

    let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
    // SAFETY: the name ends in zero.
    let event = unsafe { OpenEventW(EVENT_ALL_ACCESS, 0, name.as_ptr()) };
    assert!(!event.is_null(), "the event does not exist");
    // `event` can get the number `handle` only if that number was free, so then nothing
    // was inherited.
    // SAFETY: `event` is open, and an invalid `handle` only makes the call fail.
    let same = event as usize != handle
        && unsafe { CompareObjectHandles(handle as *mut std::ffi::c_void, event) } != 0;
    // SAFETY: closes the handle that was opened above.
    unsafe { CloseHandle(event) };
    same
}

#[cfg(windows)]
fn only_the_two_pipes_are_inherited() {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::System::Threading::CreateEventW;

    run_async(async {
        let dir = TempDir::new().expect("tempdir");
        let sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: std::ptr::null_mut(),
            bInheritHandle: 1,
        };
        let name = format!("zeal-test-{}", std::process::id());
        let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
        // SAFETY: Creating a manual-reset event with valid security attributes and name.
        let event_handle = unsafe { CreateEventW(&sa, 1, 0, wide.as_ptr()) };
        assert!(!event_handle.is_null(), "CreateEventW failed");

        let handle_num = event_handle as usize;
        assert!(is_event(handle_num, &name));
        fs::write(
            dir.path().join("fake_config.json"),
            json!({ "check_handle": handle_num, "event": name }).to_string(),
        )
        .expect("write fake_config.json");

        let (cb, _, _) = noop_callbacks();
        let spec = base_spec(dir.path());
        let (mut proc, stdin, stdout) =
            spawn_browser(&self_exe(), &spec, &cb).expect("spawn_browser");

        let (client, _events) = CdpClient::start(stdout, stdin);
        let version = timeout(
            TEST_TIMEOUT,
            client.call(None, "Browser.getVersion", json!({})),
        )
        .await
        .expect("timeout")
        .expect("getVersion");

        proc.kill_tree();
        timeout(TEST_TIMEOUT, proc.wait()).await.expect("wait");
        // SAFETY: `event_handle` is a valid handle returned by `CreateEventW`.
        unsafe {
            CloseHandle(event_handle);
        }

        assert_eq!(
            version["handleInherited"],
            json!(false),
            "extra inheritable handle must not be inherited by browser: {version}"
        );
    });
}

fn zeal_variables_do_not_reach_the_browser() {
    run_async(async {
        let dir = TempDir::new().expect("tempdir");
        // SAFETY: Tests in this binary run sequentially on the main thread.
        unsafe {
            std::env::set_var("ZEAL_CONTROL_TOKEN_TEST", "super-secret-token");
            std::env::set_var("ZEAL_STATE_DIR_TEST", "secret-path");
        }
        let (cb, _, _) = noop_callbacks();
        let spec = base_spec(dir.path());
        let (mut proc, stdin, stdout) =
            spawn_browser(&self_exe(), &spec, &cb).expect("spawn_browser");

        let (client, _events) = CdpClient::start(stdout, stdin);
        let version = timeout(
            TEST_TIMEOUT,
            client.call(None, "Browser.getVersion", json!({})),
        )
        .await
        .expect("timeout")
        .expect("getVersion");

        proc.kill_tree();
        timeout(TEST_TIMEOUT, proc.wait()).await.expect("wait");
        // SAFETY: Tests in this binary run sequentially on the main thread.
        unsafe {
            std::env::remove_var("ZEAL_CONTROL_TOKEN_TEST");
            std::env::remove_var("ZEAL_STATE_DIR_TEST");
        }

        let zeal_vars = version["zealEnvVars"]
            .as_array()
            .expect("zealEnvVars array");
        assert!(
            zeal_vars.is_empty(),
            "ZEAL_* variables leaked into browser: {zeal_vars:?}"
        );
    });
}

async fn wait_for_pid_exit(pid: u32) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows_sys::Win32::System::Threading::{
            INFINITE, OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
        };
        tokio::task::spawn_blocking(move || {
            // SAFETY: Opening a process handle for SYNCHRONIZE only.
            let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
            if handle.is_null() {
                // Already exited.
                return;
            }
            // SAFETY: `handle` is a valid process handle.
            let res = unsafe { WaitForSingleObject(handle, INFINITE) };
            // SAFETY: Closing our owned handle.
            unsafe {
                CloseHandle(handle);
            }
            assert_eq!(res, WAIT_OBJECT_0);
        })
        .await
        .expect("spawn_blocking");
    }
    #[cfg(unix)]
    {
        loop {
            // SAFETY: kill(pid, 0) checks process existence without sending a signal.
            let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
            if rc != 0 {
                break;
            }
            tokio::task::yield_now().await;
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

/// Fake Chromium process: speaks NUL-delimited CDP over its inherited pipe handles/fds.
fn run_fake_browser(args: &[OsString]) -> i32 {
    let profile_dir = args.iter().find_map(|a| {
        let s = a.to_string_lossy();
        s.strip_prefix("--user-data-dir=").map(PathBuf::from)
    });

    let check_handle: Option<(usize, String)> = profile_dir.as_ref().and_then(|dir| {
        let text = fs::read_to_string(dir.join("fake_config.json")).ok()?;
        let v: Value = serde_json::from_str(&text).ok()?;
        let handle = v.get("check_handle")?.as_u64()?;
        Some((handle as usize, v.get("event")?.as_str()?.to_string()))
    });

    #[cfg(windows)]
    let (read_file, mut write_file) = {
        use std::os::windows::io::FromRawHandle;
        let pipes = args
            .iter()
            .find_map(|a| {
                let s = a.to_string_lossy();
                s.strip_prefix("--remote-debugging-io-pipes=")
                    .map(String::from)
            })
            .expect("missing --remote-debugging-io-pipes");
        let (r_str, w_str) = pipes.split_once(',').expect("r,w");
        let r_num: usize = r_str.parse().expect("parse r");
        let w_num: usize = w_str.parse().expect("parse w");
        // SAFETY: Inherited pipe handles passed by `zeal browser-host`.
        unsafe {
            (
                fs::File::from_raw_handle(r_num as *mut std::ffi::c_void),
                fs::File::from_raw_handle(w_num as *mut std::ffi::c_void),
            )
        }
    };

    #[cfg(unix)]
    let (read_file, mut write_file) = {
        use std::os::unix::io::FromRawFd;
        // SAFETY: Inherited fds 3 and 4 passed by `zeal browser-host`.
        unsafe { (fs::File::from_raw_fd(3), fs::File::from_raw_fd(4)) }
    };

    let handle_inherited = check_handle.map(|(handle, event)| {
        #[cfg(windows)]
        {
            is_event(handle, &event)
        }
        #[cfg(not(windows))]
        {
            let _ = (handle, event);
            false
        }
    });

    let zeal_env_vars: Vec<String> = std::env::vars_os()
        .filter_map(|(k, _)| {
            let s = k.to_string_lossy().into_owned();
            if s.to_ascii_uppercase().starts_with("ZEAL_") {
                Some(s)
            } else {
                None
            }
        })
        .collect();

    let mut reader = BufReader::new(read_file);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match reader.read_until(0, &mut buf) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                if buf.last() == Some(&0) {
                    buf.pop();
                }
                let Ok(msg) = serde_json::from_slice::<Value>(&buf) else {
                    break;
                };
                let id = msg.get("id").and_then(Value::as_u64).unwrap_or(0);
                let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
                let reply = match method {
                    "Browser.getVersion" => json!({
                        "id": id,
                        "result": {
                            "product": "FakeChromium/1.0",
                            "pid": std::process::id(),
                            "handleInherited": handle_inherited.unwrap_or(false),
                            "zealEnvVars": zeal_env_vars,
                        }
                    }),
                    "Browser.close" => {
                        let r = json!({ "id": id, "result": {} });
                        let _ = write_reply(&mut write_file, &r);
                        break;
                    }
                    _ => json!({ "id": id, "result": {} }),
                };
                if write_reply(&mut write_file, &reply).is_err() {
                    break;
                }
            }
        }
    }
    0
}

fn write_reply(w: &mut fs::File, val: &Value) -> std::io::Result<()> {
    let mut bytes = serde_json::to_vec(val)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    bytes.push(0);
    w.write_all(&bytes)?;
    w.flush()
}
