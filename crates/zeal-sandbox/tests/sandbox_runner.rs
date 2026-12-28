use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio::process::Command;
use zeal_protocol::SandboxMode;
use zeal_sandbox::{SandboxError, SandboxPolicy, SandboxRunner};

#[test]
fn rejects_empty_or_nonexistent_workspace_policy_fail_closed() {
    let tmp = TempDir::new().expect("tempdir");

    // Off mode accepts empty policy.
    assert!(SandboxRunner::validate_policy(&SandboxPolicy::off()).is_ok());

    // Empty workspace_root fails closed.
    let empty_ws = SandboxPolicy::for_workspace(
        SandboxMode::WorkspaceWrite,
        PathBuf::new(),
        tmp.path().to_path_buf(),
    );
    assert!(matches!(
        SandboxRunner::validate_policy(&empty_ws),
        Err(SandboxError::InvalidPolicy(_))
    ));

    // Nonexistent workspace_root fails closed.
    let missing_ws = SandboxPolicy::for_workspace(
        SandboxMode::WorkspaceWrite,
        tmp.path().join("does-not-exist"),
        tmp.path().join("sbx-tmp"),
    );
    assert!(matches!(
        SandboxRunner::validate_policy(&missing_ws),
        Err(SandboxError::InvalidPolicy(_))
    ));

    // File instead of directory fails closed.
    let file_path = tmp.path().join("not-a-dir.txt");
    std::fs::write(&file_path, b"hi").expect("write file");
    let file_ws =
        SandboxPolicy::for_workspace(SandboxMode::ReadOnly, file_path, tmp.path().join("sbx-tmp"));
    assert!(matches!(
        SandboxRunner::validate_policy(&file_ws),
        Err(SandboxError::InvalidPolicy(_))
    ));

    // Empty temp_dir fails closed when mode != Off.
    let empty_tmp = SandboxPolicy::for_workspace(
        SandboxMode::WorkspaceWrite,
        tmp.path().to_path_buf(),
        PathBuf::new(),
    );
    assert!(matches!(
        SandboxRunner::validate_policy(&empty_tmp),
        Err(SandboxError::InvalidPolicy(_))
    ));

    // Zero quotas fail closed.
    let mut zero_mem = SandboxPolicy::for_workspace(
        SandboxMode::WorkspaceWrite,
        tmp.path().to_path_buf(),
        tmp.path().join("sbx-tmp"),
    );
    zero_mem.max_memory_bytes = Some(0);
    assert!(matches!(
        SandboxRunner::validate_policy(&zero_mem),
        Err(SandboxError::InvalidPolicy(_))
    ));

    let mut zero_procs = SandboxPolicy::for_workspace(
        SandboxMode::WorkspaceWrite,
        tmp.path().to_path_buf(),
        tmp.path().join("sbx-tmp"),
    );
    zero_procs.max_processes = Some(0);
    assert!(matches!(
        SandboxRunner::validate_policy(&zero_procs),
        Err(SandboxError::InvalidPolicy(_))
    ));

    // Newline in path rejected to guard Seatbelt/bwrap profiles.
    let mut bad_extra = SandboxPolicy::for_workspace(
        SandboxMode::WorkspaceWrite,
        tmp.path().to_path_buf(),
        tmp.path().join("sbx-tmp"),
    );
    bad_extra
        .extra_writable_roots
        .push(PathBuf::from("/tmp/evil\n(allow default)"));
    assert!(matches!(
        SandboxRunner::validate_policy(&bad_extra),
        Err(SandboxError::InvalidPolicy(_))
    ));

    let mut bad_always = SandboxPolicy::for_workspace(
        SandboxMode::WorkspaceWrite,
        tmp.path().to_path_buf(),
        tmp.path().join("sbx-tmp"),
    );
    bad_always
        .always_writable_roots
        .push(PathBuf::from("/tmp/evil\n(allow default)"));
    assert!(matches!(
        SandboxRunner::validate_policy(&bad_always),
        Err(SandboxError::InvalidPolicy(_))
    ));
}

#[test]
fn build_env_scrubs_zeal_vars_and_isolates_temp_dir() {
    let tmp = TempDir::new().expect("tempdir");
    let sbx_tmp = tmp.path().join("sandbox-tmp");
    let policy = SandboxPolicy::for_workspace(
        SandboxMode::WorkspaceWrite,
        tmp.path().to_path_buf(),
        sbx_tmp.clone(),
    );

    // A value that is not Unicode, which every platform allows in its own way.
    #[cfg(unix)]
    let not_unicode: OsString = std::os::unix::ffi::OsStringExt::from_vec(vec![0xff]);
    #[cfg(windows)]
    let not_unicode: OsString = std::os::windows::ffi::OsStringExt::from_wide(&[0xd800]);

    let mut base: Vec<(OsString, OsString)> = [
        ("PATH", "/usr/bin"),
        ("ZEAL_CONTROL_TOKEN", "super-secret"),
        ("zeal_state_dir", "/home/u/.local/state/zeal"),
        ("TEMP", "/orig/tmp"),
        ("TMP", "/orig/tmp"),
        ("TMPDIR", "/orig/tmp"),
        ("KEEP_ME", "yes"),
    ]
    .map(|(name, value)| (name.into(), value.into()))
    .into();
    base.push(("BAD".into(), not_unicode.clone()));

    let env = SandboxRunner::build_env(&policy, base);
    assert!(env.contains(&("BAD".into(), not_unicode)));
    let get = |name: &str| {
        env.iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .and_then(|(_, v)| v.to_str())
    };

    assert_eq!(get("KEEP_ME"), Some("yes"));
    assert_eq!(get("PATH"), Some("/usr/bin"));
    assert!(
        env.iter().all(|(k, _)| !k
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("ZEAL_")),
        "ZEAL_* leaked in env: {env:?}"
    );
    let expected_tmp = sbx_tmp.to_string_lossy();
    let expected_clean = expected_tmp
        .strip_prefix(r"\\?\")
        .unwrap_or(expected_tmp.as_ref());
    assert_eq!(get("TEMP"), Some(expected_clean));
    assert_eq!(get("TMP"), Some(expected_clean));
    assert_eq!(get("TMPDIR"), Some(expected_clean));
    assert!(
        get("TEMP").is_some_and(|v| !v.starts_with(r"\\?\")),
        "TEMP must not contain Windows verbatim prefix"
    );
}

#[test]
fn a_denied_path_around_the_workspace_stays_hidden() {
    let mut policy = SandboxPolicy::for_workspace(
        SandboxMode::WorkspaceWrite,
        PathBuf::from("/state/trees/one"),
        PathBuf::from("/tmp/one"),
    );
    policy.denied_read_paths = vec![
        PathBuf::from("/state/trees/one/secret"),
        PathBuf::from("/state"),
    ];

    let bwrap = SandboxRunner::build_bwrap_args(&policy, "/bin/sh", &[]);
    let at = |args: &[&str]| {
        bwrap
            .windows(args.len())
            .position(|w| w == args)
            .unwrap_or_else(|| panic!("{args:?} missing in {bwrap:?}"))
    };
    let workspace = at(&["--bind", "/state/trees/one", "/state/trees/one"]);
    assert!(at(&["--tmpfs", "/state"]) < workspace);
    assert!(workspace < at(&["--tmpfs", "/state/trees/one/secret"]));

    let seatbelt = SandboxRunner::build_seatbelt_profile(&policy);
    let at = |rule: &str| {
        seatbelt
            .find(rule)
            .unwrap_or_else(|| panic!("{rule} missing in {seatbelt}"))
    };
    let workspace = at(r#"(allow file-read* (subpath "/state/trees/one"))"#);
    assert!(at(r#"(deny file-read* (subpath "/state"))"#) < workspace);
    assert!(workspace < at(r#"(deny file-read* (subpath "/state/trees/one/secret"))"#));
    assert!(seatbelt.contains(r#"(allow file-read-metadata (literal "/state"))"#));
    assert!(!seatbelt.contains(r#"(allow file-read-metadata (literal "/"))"#));
}

#[test]
fn a_session_reaches_only_its_own_folder_below_a_denied_one() {
    let mut policy = SandboxPolicy::for_workspace(
        SandboxMode::WorkspaceWrite,
        PathBuf::from("/work/repo"),
        PathBuf::from("/data/zeal-tmp/one"),
    );
    policy.denied_read_paths = vec![
        PathBuf::from("/data/zeal-tmp"),
        PathBuf::from("/data/state"),
    ];
    // A root around a denied path does not open it, and neither does one inside.
    policy.extra_writable_roots =
        vec![PathBuf::from("/data"), PathBuf::from("/data/state/plugins")];

    let bwrap = SandboxRunner::build_bwrap_args(&policy, "/bin/sh", &[]);
    let at = |args: &[&str]| {
        bwrap
            .windows(args.len())
            .position(|w| w == args)
            .unwrap_or_else(|| panic!("{args:?} missing in {bwrap:?}"))
    };
    let data = at(&["--bind", "/data", "/data"]);
    let temp_root = at(&["--tmpfs", "/data/zeal-tmp"]);
    assert!(data < temp_root);
    assert!(data < at(&["--tmpfs", "/data/state"]));
    assert!(temp_root < at(&["--bind", "/data/zeal-tmp/one", "/data/zeal-tmp/one"]));
    assert!(!bwrap.iter().any(|arg| arg == "/data/state/plugins"));

    let seatbelt = SandboxRunner::build_seatbelt_profile(&policy);
    let at = |rule: &str| {
        seatbelt
            .find(rule)
            .unwrap_or_else(|| panic!("{rule} missing in {seatbelt}"))
    };
    let data = at(r#"(allow file-write* (subpath "/data"))"#);
    let temp_root = at(r#"(deny file-read* (subpath "/data/zeal-tmp"))"#);
    assert!(data < temp_root);
    assert!(data < at(r#"(deny file-write* (subpath "/data/state"))"#));
    assert!(temp_root < at(r#"(allow file-read* (subpath "/data/zeal-tmp/one"))"#));
    assert!(temp_root < at(r#"(allow file-write* (subpath "/data/zeal-tmp/one"))"#));
    assert!(!seatbelt.contains("/data/state/plugins"));
}

#[test]
fn seatbelt_folders_that_rules_depend_on_cannot_be_moved() {
    let mut policy = SandboxPolicy::for_workspace(
        SandboxMode::WorkspaceWrite,
        PathBuf::from("/work/repo"),
        PathBuf::from("/tmp/one"),
    );
    policy.denied_read_paths = vec![PathBuf::from("/work/repo/a/secret")];
    let seatbelt = SandboxRunner::build_seatbelt_profile(&policy);
    let last_allow = seatbelt.rfind("(allow file-write*").expect("allow");
    for path in ["/work/repo", "/work/repo/a", "/tmp/one"] {
        let rule = format!(r#"(deny file-write-unlink (literal "{path}"))"#);
        let at = seatbelt.find(&rule).unwrap_or_else(|| panic!("{rule}"));
        assert!(last_allow < at);
    }
}

#[test]
fn seatbelt_lets_a_writable_file_be_replaced_but_not_by_a_link() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let file = dir.path().join("state.json");
    std::fs::write(&file, "{}").expect("write");
    let mut policy = SandboxPolicy::for_workspace(
        SandboxMode::WorkspaceWrite,
        PathBuf::from("/work/repo"),
        PathBuf::from("/tmp/one"),
    );
    policy.always_writable_roots = vec![file.clone()];
    let seatbelt = SandboxRunner::build_seatbelt_profile(&policy);
    let path = file.to_string_lossy().replace('\\', "\\\\");
    let rule = format!(
        r#"(deny file-write-create (require-all (literal "{path}") (vnode-type SYMLINK)))"#
    );
    let at = seatbelt.find(&rule).unwrap_or_else(|| panic!("{rule}"));
    assert!(seatbelt.rfind("(allow file-write*").expect("allow") < at);
    assert!(!seatbelt.contains(&format!(r#"(deny file-write-unlink (literal "{path}"))"#)));
}

#[test]
fn seatbelt_and_bwrap_generators_scope_writes_and_deny_secret_paths() {
    let ws = PathBuf::from("/work/repo");
    let tmp = PathBuf::from("/work/tmp");
    let extra = PathBuf::from("/work/cache");
    let ssh = PathBuf::from("/home/alice/.ssh");
    let state = PathBuf::from("/home/alice/.local/state/zeal");

    let mut policy = SandboxPolicy::for_workspace(SandboxMode::WorkspaceWrite, ws, tmp);
    policy.extra_writable_roots.push(extra);
    policy.denied_read_paths.push(ssh.clone());
    policy.denied_read_paths.push(state.clone());
    policy.allow_network = false;

    let seatbelt = SandboxRunner::build_seatbelt_profile(&policy);
    assert!(seatbelt.contains("(version 1)"));
    assert!(seatbelt.contains("(deny file-write*)"));
    assert!(seatbelt.contains(r#"(subpath "/work/repo")"#));
    assert!(seatbelt.contains(r#"(subpath "/work/tmp")"#));
    assert!(seatbelt.contains(r#"(subpath "/work/cache")"#));
    assert!(seatbelt.contains(r#"(deny file-read* (subpath "/home/alice/.ssh"))"#));
    assert!(seatbelt.contains(r#"(deny file-read* (subpath "/home/alice/.local/state/zeal"))"#));
    assert!(seatbelt.contains("(deny network*)"));

    let args = vec!["-c".to_string(), "echo hi".to_string()];
    let bwrap = SandboxRunner::build_bwrap_args(&policy, "/bin/sh", &args);
    assert!(bwrap.contains(&"--die-with-parent".to_string()));
    assert!(
        bwrap
            .windows(3)
            .any(|w| w == ["--bind", "/work/repo", "/work/repo"])
    );
    assert!(
        bwrap
            .windows(3)
            .any(|w| w == ["--bind", "/work/tmp", "/work/tmp"])
    );
    assert!(
        bwrap
            .windows(3)
            .any(|w| w == ["--bind", "/work/cache", "/work/cache"])
    );
    assert!(
        bwrap
            .windows(2)
            .any(|w| w == ["--tmpfs", "/home/alice/.ssh"])
    );
    assert!(
        bwrap
            .windows(2)
            .any(|w| w == ["--tmpfs", "/home/alice/.local/state/zeal"])
    );
    assert!(bwrap.contains(&"--unshare-net".to_string()));
    assert!(bwrap.ends_with(&[
        "--".to_string(),
        "/bin/sh".to_string(),
        "-c".to_string(),
        "echo hi".to_string()
    ]));

    // ReadOnly mode must bind workspace read-only and omit workspace from seatbelt file-write*.
    policy.mode = SandboxMode::ReadOnly;
    policy.allow_network = true;
    let ro_seatbelt = SandboxRunner::build_seatbelt_profile(&policy);
    assert!(!ro_seatbelt.contains(r#"(subpath "/work/repo")"#));
    assert!(!ro_seatbelt.contains("(deny network*)"));
    let ro_bwrap = SandboxRunner::build_bwrap_args(&policy, "/bin/sh", &[]);
    let ro_ws_idx = ro_bwrap
        .windows(3)
        .position(|w| w == ["--ro-bind", "/work/repo", "/work/repo"])
        .expect("workspace bound read-only");
    let tmp_bind_idx = ro_bwrap
        .windows(3)
        .position(|w| w == ["--bind", "/work/tmp", "/work/tmp"])
        .expect("temp_dir bound rw");
    assert!(
        tmp_bind_idx > ro_ws_idx,
        "temp_dir bind must come after workspace_root bind so nested temp dirs stay writable: {ro_bwrap:?}"
    );
    assert!(!ro_bwrap.contains(&"--unshare-net".to_string()));
}

#[test]
fn always_writable_roots_stay_writable_in_read_only_except_as_denied() {
    let mut policy = SandboxPolicy::for_workspace(
        SandboxMode::ReadOnly,
        PathBuf::from("/work/repo"),
        PathBuf::from("/work/tmp"),
    );
    policy
        .extra_writable_roots
        .push(PathBuf::from("/home/alice/.cache"));
    policy
        .always_writable_roots
        .push(PathBuf::from("/home/alice/.claude"));
    policy
        .denied_read_paths
        .push(PathBuf::from("/home/alice/.claude/denied"));
    policy
        .denied_read_paths
        .push(PathBuf::from("/home/alice/.ssh"));

    let bwrap = SandboxRunner::build_bwrap_args(&policy, "/bin/sh", &[]);
    let at = |args: &[&str]| {
        bwrap
            .windows(args.len())
            .position(|w| w == args)
            .unwrap_or_else(|| panic!("{args:?} missing in {bwrap:?}"))
    };
    let ws = at(&["--ro-bind", "/work/repo", "/work/repo"]);
    let always = at(&["--bind", "/home/alice/.claude", "/home/alice/.claude"]);
    let denied_inside = at(&["--tmpfs", "/home/alice/.claude/denied"]);
    assert!(ws < always);
    assert!(always < denied_inside);
    assert!(
        !bwrap
            .windows(3)
            .any(|w| w == ["--bind", "/home/alice/.cache", "/home/alice/.cache"]),
        "extra_writable_roots must not be writable in ReadOnly mode: {bwrap:?}"
    );

    let seatbelt = SandboxRunner::build_seatbelt_profile(&policy);
    let at = |rule: &str| {
        seatbelt
            .find(rule)
            .unwrap_or_else(|| panic!("{rule} missing in {seatbelt}"))
    };
    let allow_write = at("(allow file-write*");
    assert!(seatbelt.contains(r#"(subpath "/home/alice/.claude")"#));
    assert!(
        !seatbelt.contains(r#"(subpath "/home/alice/.cache")"#),
        "extra_writable_roots must not be writable in ReadOnly mode: {seatbelt}"
    );
    let deny_read_inside = at(r#"(deny file-read* (subpath "/home/alice/.claude/denied"))"#);
    let deny_write_inside = at(r#"(deny file-write* (subpath "/home/alice/.claude/denied"))"#);
    assert!(allow_write < deny_read_inside);
    assert!(allow_write < deny_write_inside);
}

#[tokio::test]
async fn spawn_enforces_job_object_quotas_and_kills_process_tree_on_drop() {
    let dir = TempDir::new().expect("tempdir");
    let ws = dir.path().join("ws");
    let sbx_tmp = dir.path().join("sbx-tmp");
    std::fs::create_dir_all(&ws).expect("create ws");

    let mut policy =
        SandboxPolicy::for_workspace(SandboxMode::WorkspaceWrite, ws.clone(), sbx_tmp.clone());
    policy.max_memory_bytes = Some(512 * 1024 * 1024);
    policy.max_processes = Some(16);

    // 1. Failing closed when spawning with invalid workspace_root.
    let bad_policy = SandboxPolicy::for_workspace(
        SandboxMode::WorkspaceWrite,
        dir.path().join("missing-ws"),
        sbx_tmp.clone(),
    );
    let mut bad_cmd = Command::new(if cfg!(windows) { "cmd.exe" } else { "sh" });
    let bad_res = SandboxRunner::spawn(&mut bad_cmd, &bad_policy);
    assert!(
        matches!(bad_res, Err(SandboxError::InvalidPolicy(_))),
        "expected fail-closed InvalidPolicy"
    );

    // 2. Verify live execution sees scrubbed ZEAL_* and isolated TEMP inside workspace.
    #[cfg(windows)]
    let mut check_cmd = {
        let mut c = Command::new("cmd.exe");
        c.args([
            "/D",
            "/C",
            "if defined ZEAL_TEST_LEAK (echo LEAKED) else (echo CLEAN) & echo TEMP=%TEMP%",
        ]);
        c
    };
    #[cfg(not(windows))]
    let mut check_cmd = {
        let mut c = Command::new("sh");
        c.args([
            "-c",
            "[ -z \"$ZEAL_TEST_LEAK\" ] && echo CLEAN || echo LEAKED; echo TEMP=$TEMP",
        ]);
        c
    };
    check_cmd
        .current_dir(&ws)
        .env("ZEAL_TEST_LEAK", "secret-token-value")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = SandboxRunner::spawn(&mut check_cmd, &policy).expect("spawn sandboxed check");
    assert!(child.id().is_some());
    let mut stdout_pipe = child.child_mut().stdout.take().expect("stdout pipe");
    let status = child.wait().await.expect("wait check");
    assert!(status.success(), "sandboxed check exited {status:?}");
    let mut out = String::new();
    tokio::io::AsyncReadExt::read_to_string(&mut stdout_pipe, &mut out)
        .await
        .expect("read stdout");
    assert!(out.contains("CLEAN"), "expected CLEAN in stdout: {out:?}");
    assert!(!out.contains("LEAKED"), "ZEAL_* leaked in stdout: {out:?}");
    let clean_tmp = sbx_tmp.to_string_lossy();
    let expected_tmp = clean_tmp.strip_prefix(r"\\?\").unwrap_or(&clean_tmp);
    assert!(
        out.contains(expected_tmp),
        "expected TEMP={expected_tmp} in stdout: {out:?}"
    );

    // 3. Verify dropping SandboxedChild terminates a long-running child promptly.
    #[cfg(windows)]
    let mut sleep_cmd = {
        let mut c = Command::new("powershell");
        c.args(["-NoProfile", "-Command", "Start-Sleep -Seconds 30"]);
        c
    };
    #[cfg(not(windows))]
    let mut sleep_cmd = {
        let mut c = Command::new("sh");
        c.args(["-c", "sleep 30"]);
        c
    };
    sleep_cmd
        .current_dir(&ws)
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    let sleep_child = SandboxRunner::spawn(&mut sleep_cmd, &policy).expect("spawn sleep");
    let pid = sleep_child.id().expect("sleep pid");
    let start = Instant::now();
    drop(sleep_child);

    // Poll briefly to verify process is no longer alive (killed by Job Object / SIGKILL).
    let deadline = start + Duration::from_secs(5);
    while Instant::now() < deadline {
        if !process_is_alive(pid) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        !process_is_alive(pid),
        "sandboxed child pid={pid} still alive after drop"
    );

    // Verify capabilities reports honest flags.
    let caps = SandboxRunner::capabilities();
    assert!(caps.process_tree_kill);
    #[cfg(windows)]
    {
        assert!(caps.resource_quotas);
        assert!(!caps.restricted_token);
        assert!(!caps.fs_write_isolation);
        assert!(!caps.network_block);
        assert!(!caps.network_allowlist);
        assert!(!caps.syscall_filter);
        assert!(!caps.app_container);
    }
}

#[cfg(windows)]
fn process_is_alive(pid: u32) -> bool {
    use std::process::Command as StdCommand;
    let out = StdCommand::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/NH"])
        .output();
    match out {
        Ok(o) => String::from_utf8_lossy(&o.stdout).contains(&pid.to_string()),
        Err(_) => false,
    }
}

#[cfg(not(windows))]
fn process_is_alive(pid: u32) -> bool {
    let Ok(p) = i32::try_from(pid) else {
        return false;
    };
    // SAFETY: kill(pid, 0) checks process existence without sending a signal.
    unsafe { libc::kill(p, 0) == 0 }
}
