//! Tests that change file permissions or start a container, all below temporary directories.

use std::ffi::OsString;
use std::future::Future;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW, GetNamedSecurityInfoW, SDDL_REVISION_1,
    SE_FILE_OBJECT, SetNamedSecurityInfoW,
};
use windows_sys::Win32::Security::{
    ACL, DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
};
use zeal_protocol::SandboxMode;
use zeal_sandbox::{
    Dialer, GrantLedger, GrantRight, NetDefault, NetPolicy, NetProxy, ProxyEndpoint, ProxyStream,
    SandboxPolicy, SandboxRunner, SandboxedChild, attach_pid_to_sandbox_job, check_container,
    register_launcher,
};

/// Only guards against hanging.
const WAIT: Duration = Duration::from_secs(120);

pub const TESTS: &[(&str, fn())] = &[
    (
        "default_windows_policies_are_not_wrapped",
        default_windows_policies_are_not_wrapped,
    ),
    (
        "the_ledger_is_written_before_the_change",
        the_ledger_is_written_before_the_change,
    ),
    (
        "revoke_removes_only_recorded_entries",
        revoke_removes_only_recorded_entries,
    ),
    (
        "an_entry_that_was_already_there_is_not_taken_over",
        an_entry_that_was_already_there_is_not_taken_over,
    ),
    (
        "a_folder_that_was_replaced_is_not_touched",
        a_folder_that_was_replaced_is_not_touched,
    ),
    ("a_link_is_not_granted", a_link_is_not_granted),
    (
        "entries_of_folders_that_are_gone_are_dropped",
        entries_of_folders_that_are_gone_are_dropped,
    ),
    (
        "a_container_policy_without_support_is_refused",
        a_container_policy_without_support_is_refused,
    ),
    (
        "a_process_outside_a_container_is_not_accepted_for_a_container_policy",
        a_process_outside_a_container_is_not_accepted_for_a_container_policy,
    ),
    (
        "the_launcher_refuses_what_is_not_a_container_of_zeal",
        the_launcher_refuses_what_is_not_a_container_of_zeal,
    ),
    (
        "a_wrapped_command_runs_in_a_container_or_not_at_all",
        a_wrapped_command_runs_in_a_container_or_not_at_all,
    ),
    (
        "a_container_writes_only_to_granted_folders",
        a_container_writes_only_to_granted_folders,
    ),
    (
        "a_container_gets_arguments_stdio_and_exit_codes_as_they_are",
        a_container_gets_arguments_stdio_and_exit_codes_as_they_are,
    ),
    (
        "a_program_outside_the_granted_folders_names_the_setting",
        a_program_outside_the_granted_folders_names_the_setting,
    ),
    (
        "a_container_has_no_direct_network",
        a_container_has_no_direct_network,
    ),
    (
        "a_container_reaches_a_listed_host_through_the_pipe",
        a_container_reaches_a_listed_host_through_the_pipe,
    ),
    (
        "another_container_cannot_open_the_pipe",
        another_container_cannot_open_the_pipe,
    ),
    (
        "the_profile_is_deleted_after_the_run",
        the_profile_is_deleted_after_the_run,
    ),
    (
        "the_job_ends_everything_in_the_container",
        the_job_ends_everything_in_the_container,
    ),
    (
        "grant_and_revoke_handle_spaces_unicode_and_long_paths",
        grant_and_revoke_handle_spaces_unicode_and_long_paths,
    ),
    (
        "appcontainer_run_cleans_up_profile_and_revokes_all_granted_permissions",
        appcontainer_run_cleans_up_profile_and_revokes_all_granted_permissions,
    ),
];

static LAUNCHER: OnceLock<PathBuf> = OnceLock::new();

/// Copies this binary into a temporary directory and registers it as the launcher.
pub fn install_launcher() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    let copy = dir.path().join("launcher.exe");
    std::fs::copy(std::env::current_exe().expect("test binary"), &copy).expect("copy");
    register_launcher(copy.clone());
    LAUNCHER.set(copy).expect("once");
    dir
}

fn launcher_copy() -> &'static Path {
    LAUNCHER.get().expect("installed")
}

// ---------------------------------------------------------------------------
// The program in the container
// ---------------------------------------------------------------------------

pub fn program(args: &[OsString]) -> i32 {
    let text = |index: usize| args[index].to_string_lossy().into_owned();
    let port = |index: usize| -> u16 { text(index).parse().expect("port") };
    match args.first().and_then(|arg| arg.to_str()) {
        // fs <workspace> <sibling> <user folder>
        Some("fs") => {
            let write = |dir: &str| std::fs::write(Path::new(dir).join("made"), b"x").is_ok();
            println!("workspace={}", write(&text(1)));
            println!("sibling={}", write(&text(2)));
            println!("sibling-read={}", std::fs::read_dir(text(2)).is_ok());
            // Only looked at: a failing limit must not leave a file there.
            println!("home-read={}", std::fs::read_dir(text(3)).is_ok());
            let temp = std::env::var("TEMP").unwrap_or_default();
            println!("temp={temp}");
            println!("temp-write={}", write(&temp));
            0
        }
        Some("echo") => {
            let mut input = String::new();
            io::stdin().read_to_string(&mut input).expect("stdin");
            println!("stdin={input}");
            for arg in &args[1..] {
                println!("arg={}", arg.to_string_lossy());
            }
            eprintln!("to stderr");
            7
        }
        // net <host IPv4 port> <host IPv6 port> <host UDP port>
        Some("net") => {
            let connect = |addr: SocketAddr| TcpStream::connect_timeout(&addr, WAIT / 4).is_ok();
            println!(
                "v4={}",
                connect(SocketAddr::from((Ipv4Addr::LOCALHOST, port(1))))
            );
            println!(
                "v6={}",
                connect(SocketAddr::from((Ipv6Addr::LOCALHOST, port(2))))
            );
            println!(
                "internet={}",
                connect(SocketAddr::from(([93, 184, 216, 34], 443)))
            );
            if let Ok(socket) = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)) {
                let _ = socket.send_to(b"ping", (Ipv4Addr::LOCALHOST, port(3)));
            }
            println!("done");
            0
        }
        // proxy <pass-through port>
        Some("proxy") => proxy_program(port(1)),
        // open-pipe <name>
        Some("open-pipe") => {
            let opened = std::fs::OpenOptions::new().read(true).open(text(1));
            println!("read={}", opened.map(drop).map_err(|e| e.kind()) == Ok(()));
            let opened = std::fs::OpenOptions::new().write(true).open(text(1));
            println!("write={}", opened.is_ok());
            0
        }
        Some("wait") => {
            println!("ready");
            let mut input = String::new();
            io::stdin().read_to_string(&mut input).expect("stdin");
            0
        }
        Some("tree") => {
            let child = std::process::Command::new(std::env::current_exe().expect("own path"))
                .args(["program", "sleeper"])
                // `Stdio::null` opens `NUL`, which a container cannot on every Windows.
                .stdin(Stdio::inherit())
                .spawn();
            println!("ready={}", child.is_ok());
            sleeper()
        }
        Some("sleeper") => sleeper(),
        _ => 99,
    }
}

/// Holds its standard output open until it is killed.
fn sleeper() -> i32 {
    let started = std::time::Instant::now();
    while started.elapsed() < WAIT * 3 {
        std::thread::park_timeout(WAIT);
    }
    98
}

fn proxy_program(passthrough: u16) -> i32 {
    let proxy = std::env::var("HTTP_PROXY").expect("HTTP_PROXY");
    let proxy: u16 = proxy
        .rsplit(':')
        .next()
        .expect("port")
        .parse()
        .expect("port");
    let connect = |port: u16| -> io::Result<TcpStream> {
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let stream = TcpStream::connect_timeout(&addr, WAIT / 4)?;
        stream.set_read_timeout(Some(WAIT / 4))?;
        Ok(stream)
    };
    let echo = |stream: &mut TcpStream| -> io::Result<()> {
        stream.write_all(b"ping")?;
        let mut back = [0; 4];
        stream.read_exact(&mut back)?;
        assert_eq!(&back, b"ping");
        Ok(())
    };
    for host in ["allowed.test", "other.test"] {
        let mut stream = connect(proxy).expect("proxy");
        write!(
            stream,
            "CONNECT {host}:443 HTTP/1.1\r\nHost: {host}:443\r\n\r\n"
        )
        .expect("request");
        let mut head = Vec::new();
        let mut byte = [0];
        while !head.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).expect("head");
            head.push(byte[0]);
        }
        let head = String::from_utf8_lossy(&head).into_owned();
        println!("{host}={}", head.split(' ').nth(1).unwrap_or_default());
        if host == "allowed.test" && head.contains(" 200 ") {
            echo(&mut stream).expect("echo");
            println!("echo=true");
        }
    }
    // A response without a length ends when the proxy closes the connection.
    let mut stream = connect(proxy).expect("proxy");
    stream
        .write_all(b"GET http://allowed.test/ HTTP/1.1\r\nHost: allowed.test\r\n\r\n")
        .expect("request");
    let mut response = String::new();
    let ended = stream.read_to_string(&mut response).is_ok();
    println!("closed={}", ended && response.ends_with("\r\n\r\nbody"));
    // A tunnel that the server closes first.
    let mut stream = connect(proxy).expect("proxy");
    stream
        .write_all(b"CONNECT allowed.test:80 HTTP/1.1\r\nHost: allowed.test:80\r\n\r\n")
        .expect("request");
    stream
        .write_all(b"GET / HTTP/1.1\r\n\r\n")
        .expect("request");
    let mut response = String::new();
    let ended = stream.read_to_string(&mut response).is_ok();
    println!(
        "tunnel-closed={}",
        ended && response.ends_with("\r\n\r\nbody")
    );
    // In a container, a pass-through port of the host is reached over IPv6 loopback.
    let through = TcpStream::connect_timeout(
        &SocketAddr::from((Ipv6Addr::LOCALHOST, passthrough)),
        WAIT / 4,
    )
    .and_then(|mut stream| {
        stream.set_read_timeout(Some(WAIT / 4))?;
        echo(&mut stream)
    });
    println!("passthrough={}", through.is_ok());
    0
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

struct Setup {
    dir: TempDir,
    /// The real path of `dir`, which may be given by a short name.
    base: PathBuf,
    workspace: PathBuf,
    policy: SandboxPolicy,
}

impl Setup {
    fn new() -> Self {
        let dir = TempDir::new().expect("tempdir");
        let base = std::fs::canonicalize(dir.path()).expect("base");
        let (workspace, state) = (base.join("ws"), base.join("state"));
        std::fs::create_dir(&workspace).expect("workspace");
        std::fs::create_dir(&state).expect("state");
        let mut policy = SandboxPolicy::for_workspace(
            SandboxMode::WorkspaceWrite,
            workspace.clone(),
            base.join("tmp"),
        );
        policy.app_container = true;
        policy.denied_read_paths = vec![state.clone()];
        policy.state_dir = Some(state);
        Self {
            dir,
            base,
            workspace,
            policy,
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.base.join(name)
    }
}

fn block_on<T>(future: impl Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(async { tokio::time::timeout(WAIT, future).await.expect("in time") })
}

/// Starts the copy of this binary as `program <args…>` in the sandbox of `policy`.
fn start(policy: &SandboxPolicy, args: &[&str]) -> SandboxedChild {
    start_program(policy, launcher_copy(), args)
}

fn start_program(policy: &SandboxPolicy, program: &Path, args: &[&str]) -> SandboxedChild {
    let mut command = Command::new(program);
    command
        .arg("program")
        .args(args)
        .current_dir(&policy.workspace_root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    SandboxRunner::spawn(&mut command, policy).expect("spawn")
}

struct Ran {
    code: Option<i32>,
    out: String,
    err: String,
}

async fn finish(mut child: SandboxedChild, input: &str) -> Ran {
    let mut stdin = child.child_mut().stdin.take().expect("stdin");
    // A program that did not start may be gone already.
    let _ = stdin.write_all(input.as_bytes()).await;
    drop(stdin);
    let mut stdout = child.child_mut().stdout.take().expect("stdout");
    let mut stderr = child.child_mut().stderr.take().expect("stderr");
    let (mut out, mut err) = (String::new(), String::new());
    let (status, read_out, read_err) = tokio::join!(
        child.wait(),
        stdout.read_to_string(&mut out),
        stderr.read_to_string(&mut err)
    );
    read_out.expect("stdout");
    read_err.expect("stderr");
    Ran {
        code: status.expect("status").code(),
        out: out.replace('\r', ""),
        err,
    }
}

fn run(policy: &SandboxPolicy, args: &[&str]) -> Ran {
    block_on(async { finish(start(policy, args), "").await })
}

/// Whether this system can run containers. Where it cannot, the strict setting is refused,
/// which is asserted here, so no test passes without an assertion.
fn containers_work() -> bool {
    let check = check_container();
    if check.available {
        eprintln!("container available, NUL device: {}", check.nul_device);
        assert!(SandboxRunner::capabilities().app_container);
        return true;
    }
    assert!(!SandboxRunner::capabilities().app_container);
    let setup = Setup::new();
    let error = SandboxRunner::validate_policy(&setup.policy).expect_err("refused");
    assert!(error.to_string().contains("'app_container'"), "{error}");
    eprintln!("this system cannot create a container");
    false
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

/// The access list of `path` as SDDL.
fn sddl(path: &Path) -> String {
    let path = wide(path);
    let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    let mut text: *mut u16 = std::ptr::null_mut();
    let mut len = 0;
    // SAFETY: the path ends in zero, the out pointers are valid, and both buffers are freed
    // once after the text was copied.
    unsafe {
        let code = GetNamedSecurityInfoW(
            path.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut descriptor,
        );
        assert_eq!(code, 0, "read the access list");
        let ok = ConvertSecurityDescriptorToStringSecurityDescriptorW(
            descriptor,
            SDDL_REVISION_1,
            DACL_SECURITY_INFORMATION,
            &mut text,
            &mut len,
        );
        assert_ne!(ok, 0);
        let slice = std::slice::from_raw_parts(text, len as usize);
        let result = String::from_utf16_lossy(slice)
            .trim_end_matches('\0')
            .to_string();
        LocalFree(text.cast());
        LocalFree(descriptor);
        result
    }
}

/// Stops `path` from inheriting, and keeps a copy of what it inherited.
fn protect(path: &Path) {
    let path = wide(path);
    let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    let mut dacl: *mut ACL = std::ptr::null_mut();
    // SAFETY: as above; `dacl` points into `descriptor`, which lives until the end.
    unsafe {
        let code = GetNamedSecurityInfoW(
            path.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut dacl,
            std::ptr::null_mut(),
            &mut descriptor,
        );
        assert_eq!(code, 0);
        let code = SetNamedSecurityInfoW(
            path.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            dacl,
            std::ptr::null(),
        );
        assert_eq!(code, 0);
        LocalFree(descriptor);
    }
}

fn ledger_entries(dir: &Path) -> usize {
    std::fs::read_to_string(dir.join("acl_grants.json"))
        .map(|text| {
            let value: serde_json::Value = serde_json::from_str(&text).expect("json");
            value["entries"].as_array().expect("entries").len()
        })
        .unwrap_or(0)
}

fn make_junction(target: &Path, link: &Path) {
    let clean = |path: &Path| path.to_string_lossy().replace(r"\\?\", "");
    let linked = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(clean(link))
        .arg(clean(target))
        .output()
        .is_ok_and(|out| out.status.success());
    assert!(linked, "failed to create a junction");
}

/// The folder that Windows keeps for the profile `name`.
fn profile_folder(name: &str) -> PathBuf {
    PathBuf::from(std::env::var_os("LOCALAPPDATA").expect("LOCALAPPDATA"))
        .join("Packages")
        .join(name)
}

/// Answers every name with one public address. A connection to port 80 gets one response
/// that ends with the connection, any other an echo.
struct EchoDialer;

impl Dialer for EchoDialer {
    fn resolve<'a>(
        &'a self,
        host: &'a str,
        port: u16,
    ) -> Pin<Box<dyn Future<Output = io::Result<Vec<SocketAddr>>> + Send + 'a>> {
        let ip = host.parse().unwrap_or_else(|_| [93, 184, 216, 34].into());
        Box::pin(async move { Ok(vec![SocketAddr::new(ip, port)]) })
    }

    fn connect<'a>(
        &'a self,
        addr: SocketAddr,
    ) -> Pin<Box<dyn Future<Output = io::Result<Box<dyn ProxyStream>>> + Send + 'a>> {
        Box::pin(async move {
            let (near, mut far) = tokio::io::duplex(1024);
            tokio::spawn(async move {
                if addr.port() == 80 {
                    let mut head = Vec::new();
                    while !head.ends_with(b"\r\n\r\n") {
                        match far.read_u8().await {
                            Ok(byte) => head.push(byte),
                            Err(_) => return,
                        }
                    }
                    let _ = far.write_all(b"HTTP/1.1 200 OK\r\n\r\nbody").await;
                    return;
                }
                let (mut read, mut write) = tokio::io::split(far);
                let _ = tokio::io::copy(&mut read, &mut write).await;
            });
            Ok(Box::new(near) as Box<dyn ProxyStream>)
        })
    }
}

fn pipe_name() -> String {
    format!(r"\\.\pipe\zeal-net-test-{}", uuid::Uuid::new_v4().simple())
}

fn start_proxy(pipe: &str, passthrough: u16) -> NetProxy {
    let policy = NetPolicy {
        default: NetDefault::Deny,
        allow: vec!["allowed.test".parse().expect("host")],
        block: Vec::new(),
        internal_allow: vec![passthrough],
        internal_deny: Vec::new(),
    };
    let proxy = NetProxy::start_with(policy, Arc::new(EchoDialer)).expect("proxy");
    proxy.listen_pipe(pipe).expect("pipe");
    proxy
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

fn default_windows_policies_are_not_wrapped() {
    let setup = Setup::new();
    let mut policy = setup.policy.clone();
    policy.app_container = false;
    let args = ["/C".to_string()];
    assert_eq!(
        SandboxRunner::wrap_command_argv(&policy, "cmd.exe", &args),
        None
    );
    assert_eq!(
        SandboxRunner::wrap_command_argv(&SandboxPolicy::off(), "cmd.exe", &args),
        None
    );
}

fn the_ledger_is_written_before_the_change() {
    let setup = Setup::new();
    let folder = setup.workspace.clone();
    let state = setup.path("state").join("sandbox");
    let mut ledger = GrantLedger::open(&state).expect("ledger");
    let before = sddl(&folder);

    // A folder in place of the file, so that it cannot be written.
    std::fs::create_dir_all(state.join("acl_grants.json").join("x")).expect("block");
    assert!(ledger.grant(&folder, GrantRight::ReadWrite).is_err());
    assert_eq!(sddl(&folder), before);

    std::fs::remove_dir_all(state.join("acl_grants.json")).expect("unblock");
    ledger.grant(&folder, GrantRight::ReadWrite).expect("grant");
    assert_eq!(ledger_entries(&state), 1);
    let granted = sddl(&folder);
    assert_ne!(granted, before);
    // A second grant changes nothing.
    ledger.grant(&folder, GrantRight::ReadWrite).expect("grant");
    assert_eq!(ledger_entries(&state), 1);
    assert_eq!(sddl(&folder), granted);

    for (path, result) in ledger.revoke_all() {
        result.unwrap_or_else(|err| panic!("{}: {err}", path.display()));
    }
    // Writing a list also marks it as one that inherits (`AI`). Its entries are the same.
    assert_eq!(
        sddl(&folder).replace("D:AI", "D:"),
        before.replace("D:AI", "D:")
    );
}

fn revoke_removes_only_recorded_entries() {
    let setup = Setup::new();
    let folder = setup.workspace.clone();
    let child = folder.join("file.txt");
    std::fs::write(&child, b"x").expect("file");
    let protected = folder.join("own");
    std::fs::create_dir(&protected).expect("dir");
    protect(&protected);
    let single = setup.path("single.txt");
    std::fs::write(&single, b"x").expect("file");

    // Entries that someone else made, and that stay.
    let mut other = GrantLedger::open(&setup.path("other")).expect("ledger");
    other.grant(&folder, GrantRight::ReadOnly).expect("grant");
    other.grant(&single, GrantRight::ReadOnly).expect("grant");

    let paths = [
        setup.dir.path().to_path_buf(),
        folder.clone(),
        child.clone(),
        protected.clone(),
        single.clone(),
    ];
    let before: Vec<String> = paths.iter().map(|path| sddl(path)).collect();

    let state = setup.path("state");
    let mut ledger = GrantLedger::open(&state).expect("ledger");
    for (path, right) in [
        (&folder, GrantRight::ReadWrite),
        (&protected, GrantRight::ReadOnly),
        (&single, GrantRight::ReadWrite),
    ] {
        ledger.grant(path, right).expect("grant");
    }
    assert_ne!(sddl(&child), before[2], "the entry is inherited");

    // A new process reads the same record.
    let mut ledger = GrantLedger::open(&state).expect("ledger");
    let revoked = ledger.revoke_all();
    assert_eq!(revoked.len(), 3);
    for (path, result) in revoked {
        result.unwrap_or_else(|err| panic!("{}: {err}", path.display()));
    }
    assert_eq!(ledger_entries(&state), 0);
    let after: Vec<String> = paths.iter().map(|path| sddl(path)).collect();
    assert_eq!(after, before);
}

fn an_entry_that_was_already_there_is_not_taken_over() {
    let setup = Setup::new();
    let folder = setup.workspace.clone();
    let mut first = GrantLedger::open(&setup.path("first")).expect("ledger");
    first.grant(&folder, GrantRight::ReadWrite).expect("grant");
    let granted = sddl(&folder);

    let mut second = GrantLedger::open(&setup.path("second")).expect("ledger");
    second.grant(&folder, GrantRight::ReadWrite).expect("grant");
    assert!(second.revoke_all().is_empty());
    assert_eq!(sddl(&folder), granted);
}

fn a_folder_that_was_replaced_is_not_touched() {
    let setup = Setup::new();
    let state = setup.path("state");
    let (replaced, linked) = (setup.path("replaced"), setup.path("linked"));
    let elsewhere = setup.path("elsewhere");
    for dir in [&replaced, &linked, &elsewhere] {
        std::fs::create_dir(dir).expect("dir");
    }
    let mut ledger = GrantLedger::open(&state).expect("ledger");
    let canon = |path: &Path| std::fs::canonicalize(path).expect("canonical");
    ledger
        .grant(&canon(&replaced), GrantRight::ReadWrite)
        .expect("grant");
    ledger
        .grant(&canon(&linked), GrantRight::ReadWrite)
        .expect("grant");

    // Another folder under the same name, and a junction under the other one.
    std::fs::rename(&replaced, setup.path("moved")).expect("rename");
    std::fs::create_dir(&replaced).expect("dir");
    std::fs::rename(&linked, setup.path("moved-too")).expect("rename");
    // The junction leads to a folder that has the same entry.
    let mut other = GrantLedger::open(&setup.path("other")).expect("ledger");
    other
        .grant(&canon(&elsewhere), GrantRight::ReadWrite)
        .expect("grant");
    make_junction(&elsewhere, &linked);
    let before = [sddl(&replaced), sddl(&elsewhere)];

    let revoked = ledger.revoke_all();
    assert_eq!(revoked.len(), 2);
    assert!(
        revoked.iter().all(|(_, result)| result.is_err()),
        "{revoked:?}"
    );
    assert_eq!([sddl(&replaced), sddl(&elsewhere)], before);

    // Said once. Nothing can ever be done about them, so the next run has no failure.
    assert_eq!(ledger_entries(&state), 0);
    assert!(ledger.revoke_all().is_empty());
}

fn entries_of_folders_that_are_gone_are_dropped() {
    let setup = Setup::new();
    let state = setup.path("state");
    let mut ledger = GrantLedger::open(&state).expect("ledger");
    let session = setup.path("session");
    std::fs::create_dir(&session).expect("dir");
    let session = std::fs::canonicalize(&session).expect("canonical");
    ledger
        .grant(&session, GrantRight::ReadWrite)
        .expect("grant");
    assert_eq!(ledger_entries(&state), 1);

    // The next grant takes out the folder of a session that ended.
    std::fs::remove_dir(&session).expect("remove");
    ledger
        .grant(&setup.workspace, GrantRight::ReadWrite)
        .expect("grant");
    assert_eq!(ledger_entries(&state), 1);

    // A folder that is gone has nothing left to remove.
    std::fs::remove_dir(&setup.workspace).expect("remove");
    let revoked = ledger.revoke_all();
    assert!(
        matches!(revoked.as_slice(), [(path, Ok(()))] if *path == setup.workspace),
        "{revoked:?}"
    );
    assert_eq!(ledger_entries(&state), 0);
}

fn a_link_is_not_granted() {
    let setup = Setup::new();
    let target = setup.path("target");
    std::fs::create_dir_all(target.join("inner")).expect("dir");
    let link = setup.path("link");
    make_junction(&target, &link);
    let mut ledger = GrantLedger::open(&setup.path("state")).expect("ledger");
    let before = [sddl(&target), sddl(&target.join("inner"))];
    let base = std::fs::canonicalize(setup.dir.path()).expect("base");
    for path in [base.join("link"), base.join("link").join("inner")] {
        assert!(ledger.grant(&path, GrantRight::ReadWrite).is_err());
    }
    assert_eq!([sddl(&target), sddl(&target.join("inner"))], before);
}

fn a_container_policy_without_support_is_refused() {
    let setup = Setup::new();
    let mut policy = setup.policy.clone();
    // Without a state directory there is no place for the record.
    policy.state_dir = None;
    let mut command = Command::new(launcher_copy());
    command.args(["program", "wait"]).stdin(Stdio::null());
    let result = block_on(async { SandboxRunner::spawn(&mut command, &policy).map(drop) });
    assert!(result.is_err());

    // A folder that holds a denied path stops the start, and nothing is changed.
    let secret = setup.workspace.join("secret");
    std::fs::create_dir(&secret).expect("dir");
    let mut policy = setup.policy.clone();
    policy.denied_read_paths.push(secret);
    let before = sddl(&setup.workspace);
    let result = block_on(async { SandboxRunner::spawn(&mut command, &policy).map(drop) });
    assert!(result.is_err());
    assert_eq!(sddl(&setup.workspace), before);

    // The same through a junction.
    let link = setup.path("link");
    make_junction(&setup.workspace, &link);
    policy.workspace_root = link;
    let result = block_on(async { SandboxRunner::spawn(&mut command, &policy).map(drop) });
    assert!(result.is_err());
    assert_eq!(sddl(&setup.workspace), before);
}

fn a_process_outside_a_container_is_not_accepted_for_a_container_policy() {
    let setup = Setup::new();
    block_on(async {
        let mut child = Command::new(std::env::var_os("COMSPEC").expect("COMSPEC"))
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .expect("cmd");
        let pid = child.id().expect("pid");
        assert!(attach_pid_to_sandbox_job(pid, &setup.policy).is_err());
        let mut plain = setup.policy.clone();
        plain.app_container = false;
        let job = attach_pid_to_sandbox_job(pid, &plain).expect("job");
        drop(job);
        child.wait().await.expect("ended");
    });
}

fn the_launcher_refuses_what_is_not_a_container_of_zeal() {
    for (name, capability) in [
        ("Microsoft.Something_8wekyb3d8bbwe", "zeal.net"),
        ("zeal.0123456789abcde", "zeal.net"),
        ("zeal.0123456789abcdef", "internetClient"),
    ] {
        let spec = format!(
            r#"{{"proxy":null,"syscall_filter":false,"no_unix_sockets":false,"container":{{"name":"{name}","capabilities":["{capability}"],"inner":false}}}}"#
        );
        let mut command = std::process::Command::new(launcher_copy());
        command
            .args(["sandbox-exec", "--spec", &spec, "--"])
            .arg(launcher_copy())
            .args(["program", "echo"])
            .stdin(Stdio::null());
        let output = command.output().expect("launcher");
        assert_eq!(output.status.code(), Some(2), "{name} {capability}");
        assert!(output.stdout.is_empty());
    }
}

/// What a terminal does: it starts the command itself and puts it in the job.
fn a_wrapped_command_runs_in_a_container_or_not_at_all() {
    if !containers_work() {
        return;
    }
    let setup = Setup::new();
    let program = launcher_copy().to_string_lossy().into_owned();
    let args = ["program", "echo"].map(str::to_string);
    let run = |policy: &SandboxPolicy| {
        let (launcher, argv) =
            SandboxRunner::wrap_command_argv(policy, &program, &args).expect("wrapped");
        block_on(async {
            let mut command = Command::new(&launcher);
            command
                .args(&argv)
                .current_dir(&setup.workspace)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            let child = command.spawn().expect("launcher");
            let pid = child.id().expect("pid");
            let _job = attach_pid_to_sandbox_job(pid, policy).expect("job");
            let output = child.wait_with_output().await.expect("wait");
            (launcher, output)
        })
    };

    let (launcher, output) = run(&setup.policy);
    assert_eq!(Path::new(&launcher), launcher_copy());
    assert_eq!(output.status.code(), Some(7), "{output:?}");

    let mut refused = setup.policy.clone();
    refused
        .denied_read_paths
        .push(setup.workspace.join("secret"));
    let (launcher, output) = run(&refused);
    assert_eq!(Path::new(&launcher), launcher_copy());
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(output.stdout.is_empty());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("secret"), "{error}");
}

fn a_container_writes_only_to_granted_folders() {
    if !containers_work() {
        return;
    }
    let setup = Setup::new();
    let sibling = setup.path("sibling");
    std::fs::create_dir(&sibling).expect("sibling");
    let home = std::env::var("USERPROFILE").expect("USERPROFILE");
    let workspace = setup.workspace.to_string_lossy().into_owned();
    let ran = run(
        &setup.policy,
        &["fs", &workspace, &sibling.to_string_lossy(), &home],
    );
    assert_eq!(ran.code, Some(0), "{}{}", ran.out, ran.err);
    for line in [
        "workspace=true",
        "sibling=false",
        "sibling-read=false",
        "home-read=false",
        "temp-write=true",
    ] {
        assert!(ran.out.contains(line), "{line}: {}", ran.out);
    }
    // The temporary directory is that of the policy.
    let temp = ran
        .out
        .lines()
        .find_map(|line| line.strip_prefix("temp="))
        .expect("temp");
    assert_eq!(
        std::fs::canonicalize(temp).expect("temp"),
        std::fs::canonicalize(&setup.policy.temp_dir).expect("temp")
    );
    assert!(setup.workspace.join("made").exists());
    assert!(!sibling.join("made").exists());
}

fn a_container_gets_arguments_stdio_and_exit_codes_as_they_are() {
    if !containers_work() {
        return;
    }
    let setup = Setup::new();
    let odd = [
        "plain",
        "with space",
        "say \"hi\"",
        r"trailing\",
        r"two trailing\\",
        r#"a\"b"#,
        "",
        "a&b|c>d^%PATH%",
    ];
    let mut args = vec!["echo"];
    args.extend(odd);
    let ran = block_on(async { finish(start(&setup.policy, &args), "hello").await });
    assert_eq!(ran.code, Some(7), "{}{}", ran.out, ran.err);
    assert!(ran.err.contains("to stderr"), "{}", ran.err);
    let expected: String = std::iter::once("stdin=hello\n".to_string())
        .chain(odd.iter().map(|arg| format!("arg={arg}\n")))
        .collect();
    assert_eq!(ran.out, expected);

    // A batch file is started by the standard library, which quotes for `cmd.exe`.
    let script = setup.workspace.join("say it.cmd");
    std::fs::write(&script, "@echo off\r\necho got %1\r\nexit /b 5\r\n").expect("script");
    let mut command = Command::new(&script);
    command
        .arg("a & echo injected")
        .current_dir(&setup.workspace)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let ran = block_on(async {
        let child = SandboxRunner::spawn(&mut command, &setup.policy).expect("spawn");
        finish(child, "").await
    });
    assert_eq!(ran.code, Some(5), "{}{}", ran.out, ran.err);
    assert_eq!(ran.out, "got \"a & echo injected\"\n");
}

fn a_program_outside_the_granted_folders_names_the_setting() {
    if !containers_work() {
        return;
    }
    let setup = Setup::new();
    let tools = setup.path("tools");
    std::fs::create_dir(&tools).expect("tools");
    let tool = tools.join("tool.exe");
    std::fs::copy(launcher_copy(), &tool).expect("copy");
    let ran = block_on(async { finish(start_program(&setup.policy, &tool, &["echo"]), "").await });
    assert!(
        matches!(ran.code, Some(126 | 127)),
        "{:?}{}",
        ran.code,
        ran.err
    );
    assert!(ran.err.contains("app_container_read_roots"), "{}", ran.err);

    let mut policy = setup.policy.clone();
    policy.app_container_read_roots = vec![tools];
    let ran = block_on(async { finish(start_program(&policy, &tool, &["echo"]), "").await });
    assert_eq!(ran.code, Some(7), "{}", ran.err);
}

fn a_container_has_no_direct_network() {
    if !containers_work() {
        return;
    }
    let setup = Setup::new();
    let v4 = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
    let v6 = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).expect("bind");
    let udp = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
    let ports = [
        v4.local_addr().expect("addr").port(),
        v6.local_addr().expect("addr").port(),
        udp.local_addr().expect("addr").port(),
    ]
    .map(|port| port.to_string());
    let ran = run(&setup.policy, &["net", &ports[0], &ports[1], &ports[2]]);
    assert_eq!(ran.code, Some(0), "{}{}", ran.out, ran.err);
    assert_eq!(ran.out, "v4=false\nv6=false\ninternet=false\ndone\n");
    for listener in [v4, v6] {
        listener.set_nonblocking(true).expect("nonblocking");
        assert!(listener.accept().is_err(), "a connection arrived");
    }
    udp.set_nonblocking(true).expect("nonblocking");
    assert!(udp.recv_from(&mut [0; 8]).is_err(), "a datagram arrived");
}

fn a_container_reaches_a_listed_host_through_the_pipe() {
    if !containers_work() {
        return;
    }
    let setup = Setup::new();
    block_on(async {
        // A port of the host that stays reachable, like that of the bridge.
        let bridge = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .expect("bind");
        let bridge_port = bridge.local_addr().expect("addr").port();
        let pipe = pipe_name();
        let proxy = start_proxy(&pipe, bridge_port);
        let mut policy = setup.policy.clone();
        policy.proxy = Some(ProxyEndpoint {
            port: proxy.port(),
            local: Some(PathBuf::from(&pipe)),
            passthrough: vec![bridge_port],
        });
        // What listens on the pass-through port of the host.
        tokio::spawn(async move {
            while let Ok((stream, _)) = bridge.accept().await {
                tokio::spawn(async move {
                    let (mut read, mut write) = stream.into_split();
                    let _ = tokio::io::copy(&mut read, &mut write).await;
                });
            }
        });
        let child = start(&policy, &["proxy", &bridge_port.to_string()]);
        let ran = finish(child, "").await;
        assert_eq!(ran.code, Some(0), "{}{}", ran.out, ran.err);
        assert_eq!(
            ran.out,
            "allowed.test=200\necho=true\nother.test=403\nclosed=true\ntunnel-closed=true\npassthrough=true\n",
            "{}",
            ran.err
        );
        assert_eq!(proxy.refusals(), ["other.test:443"]);
    });
}

fn another_container_cannot_open_the_pipe() {
    if !containers_work() {
        return;
    }
    let setup = Setup::new();
    block_on(async {
        let pipe = pipe_name();
        let _proxy = start_proxy(&pipe, 1);
        // Without a proxy, the container does not get the capability.
        let ran = finish(start(&setup.policy, &["open-pipe", &pipe]), "").await;
        assert_eq!(ran.code, Some(0), "{}{}", ran.out, ran.err);
        assert_eq!(ran.out, "read=false\nwrite=false\n");
    });
}

fn the_profile_is_deleted_after_the_run() {
    if !containers_work() {
        return;
    }
    let setup = Setup::new();
    block_on(async {
        let mut child = start(&setup.policy, &["wait"]);
        let name = child.container_name().expect("container").to_string();
        let stdin = child.child_mut().stdin.take().expect("stdin");
        let mut stdout = BufReader::new(child.child_mut().stdout.take().expect("stdout"));
        let mut line = String::new();
        stdout.read_line(&mut line).await.expect("ready");
        assert_eq!(line.trim(), "ready");
        assert!(profile_folder(&name).is_dir());

        drop(stdin);
        assert!(child.wait().await.expect("wait").success());
        // The launcher did it, not the drop of the child, which has not happened yet.
        assert!(!profile_folder(&name).exists());
    });
}

fn the_job_ends_everything_in_the_container() {
    if !containers_work() {
        return;
    }
    let setup = Setup::new();
    block_on(async {
        let mut child = start(&setup.policy, &["tree"]);
        let name = child.container_name().expect("container").to_string();
        let mut stdout = BufReader::new(child.child_mut().stdout.take().expect("stdout"));
        let mut line = String::new();
        stdout.read_line(&mut line).await.expect("ready");
        assert_eq!(line.trim(), "ready=true");

        drop(child);
        // The end comes only when every process that holds the pipe has ended.
        let mut rest = String::new();
        stdout.read_to_string(&mut rest).await.expect("ended");
        assert!(!profile_folder(&name).exists());
    });
}

fn grant_and_revoke_handle_spaces_unicode_and_long_paths() {
    let setup = Setup::new();
    let state = setup.path("state").join("sandbox");
    let seg = "R & D café_日本語_1234567890_abcdefghij";
    let mut nested = setup.workspace.clone();
    for _ in 0..6 {
        nested.push(seg);
    }
    let nested_str = nested.to_string_lossy();
    let long_dir = if nested_str.starts_with(r"\\?\") {
        nested
    } else {
        PathBuf::from(format!(r"\\?\{nested_str}"))
    };
    assert!(
        long_dir.as_os_str().to_string_lossy().len() > 260,
        "test path must exceed 260 chars: {}",
        long_dir.display()
    );
    std::fs::create_dir_all(&long_dir).expect("mkdir long_dir");

    let before = sddl(&long_dir);
    let mut ledger = GrantLedger::open(&state).expect("ledger");
    ledger
        .grant(&long_dir, GrantRight::ReadWrite)
        .expect("grant long unicode path");
    assert_eq!(ledger_entries(&state), 1);
    assert_ne!(sddl(&long_dir), before);

    for (path, result) in ledger.revoke_all() {
        result.unwrap_or_else(|err| panic!("revoke {}: {err}", path.display()));
    }
    assert_eq!(ledger_entries(&state), 0);
    assert_eq!(
        sddl(&long_dir).replace("D:AI", "D:"),
        before.replace("D:AI", "D:")
    );
}

fn appcontainer_run_cleans_up_profile_and_revokes_all_granted_permissions() {
    if !containers_work() {
        return;
    }
    let setup = Setup::new();
    let before_ws = sddl(&setup.workspace);
    let state = setup.path("state").join("sandbox");

    block_on(async {
        let child = start(&setup.policy, &["echo"]);
        let name = child.container_name().expect("container").to_string();
        let ran = finish(child, "hello").await;
        assert_eq!(ran.code, Some(7), "{}{}", ran.out, ran.err);
        assert!(!profile_folder(&name).exists());
    });

    assert!(
        ledger_entries(&state) > 0,
        "expected container run to record ACL grants"
    );
    let mut ledger = GrantLedger::open(&state).expect("ledger");
    for (path, result) in ledger.revoke_all() {
        result.unwrap_or_else(|err| panic!("revoke {}: {err}", path.display()));
    }
    assert_eq!(ledger_entries(&state), 0);
    assert_eq!(
        sddl(&setup.workspace).replace("D:AI", "D:"),
        before_ws.replace("D:AI", "D:")
    );
}
