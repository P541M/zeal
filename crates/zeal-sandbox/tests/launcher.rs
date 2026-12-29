//! The launcher `sandbox-exec`, its relay and the arguments that put it inside `bwrap` and
//! Seatbelt.
//!
//! This test binary is also the launcher and the program that it starts, so it has its own
//! `main` in place of the standard test harness.

use std::ffi::OsString;
use std::future::Future;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{Output, Stdio};
use std::sync::Arc;
use std::time::Duration;

use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use zeal_protocol::SandboxMode;
use zeal_sandbox::{
    Dialer, EXEC_SUBCOMMAND, ExecSpec, NetDefault, NetPolicy, NetProxy, ProxyEndpoint, ProxyStream,
    SandboxPolicy, SandboxRunner, build_bwrap_args, build_bwrap_launch_args, build_seatbelt_args,
    build_seatbelt_profile, exec_argv, launcher, proxy_env, register_launcher, relay, run_exec,
    serve_relay,
};

/// Only guards against hanging.
const WAIT: Duration = Duration::from_secs(60);

const PROXY_VARS: [&str; 7] = [
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "NO_PROXY",
];

// ---------------------------------------------------------------------------
// The test runner
// ---------------------------------------------------------------------------

/// In the order in which they run: the first one must see a process without a launcher.
const TESTS: &[(&str, fn())] = &[
    (
        "without_a_launcher_the_capabilities_are_false",
        without_a_launcher_the_capabilities_are_false,
    ),
    (
        "the_first_registration_of_a_launcher_wins",
        the_first_registration_of_a_launcher_wins,
    ),
    (
        "default_policies_give_the_same_arguments_as_before",
        default_policies_give_the_same_arguments_as_before,
    ),
    (
        "bwrap_with_a_proxy_unshares_the_network_and_binds_only_the_socket",
        bwrap_with_a_proxy_unshares_the_network_and_binds_only_the_socket,
    ),
    (
        "seatbelt_with_a_proxy_opens_two_loopback_ports_only",
        seatbelt_with_a_proxy_opens_two_loopback_ports_only,
    ),
    (
        "the_launcher_sets_proxy_variables_and_returns_the_exit_code",
        the_launcher_sets_proxy_variables_and_returns_the_exit_code,
    ),
    (
        "a_bad_spec_exits_2_and_starts_nothing",
        a_bad_spec_exits_2_and_starts_nothing,
    ),
    (
        "the_relay_connects_a_loopback_port_to_the_proxy",
        the_relay_connects_a_loopback_port_to_the_proxy,
    ),
    (
        "a_passthrough_port_sends_connect_first",
        a_passthrough_port_sends_connect_first,
    ),
    (
        "the_proxy_accepts_the_tunnel_of_the_relay",
        the_proxy_accepts_the_tunnel_of_the_relay,
    ),
    #[cfg(target_os = "linux")]
    (
        "a_direct_connection_fails_and_the_proxy_works",
        a_direct_connection_fails_and_the_proxy_works,
    ),
];

fn main() {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    match args.first().and_then(|arg| arg.to_str()) {
        Some(EXEC_SUBCOMMAND) => std::process::exit(run_exec(args.into_iter().skip(1))),
        Some("program") => std::process::exit(program(&args[1..])),
        _ => run_tests(&args),
    }
}

/// The part of the arguments of the standard harness that `cargo test` users need.
fn run_tests(args: &[OsString]) {
    let (mut filters, mut skips) = (Vec::new(), Vec::new());
    let (mut exact, mut list, mut ignored) = (false, false, false);
    let mut args = args.iter().map(|arg| arg.to_string_lossy().into_owned());
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--exact" => exact = true,
            "--list" => list = true,
            "--ignored" => ignored = true,
            "--skip" => skips.extend(args.next()),
            "--test-threads" | "--color" | "--format" | "--logfile" | "-Z" => {
                args.next();
            }
            other if other.starts_with('-') => {}
            other => filters.push(other.to_string()),
        }
    }
    let matches = |name: &str, filter: &String| {
        if exact {
            name == filter
        } else {
            name.contains(filter.as_str())
        }
    };
    // There are no ignored tests here.
    let selected: Vec<_> = TESTS
        .iter()
        .filter(|(name, _)| {
            !ignored && (filters.is_empty() || filters.iter().any(|f| matches(name, f)))
        })
        .filter(|(name, _)| !skips.iter().any(|f| matches(name, f)))
        .collect();
    if list {
        for (name, _) in selected {
            println!("{name}: test");
        }
        return;
    }

    println!("\nrunning {} tests", selected.len());
    let mut failed = 0;
    for (name, test) in &selected {
        let ok = std::panic::catch_unwind(test).is_ok();
        failed += usize::from(!ok);
        println!("test {name} ... {}", if ok { "ok" } else { "FAILED" });
    }
    let result = if failed == 0 { "ok" } else { "FAILED" };
    println!(
        "\ntest result: {result}. {} passed; {failed} failed; 0 ignored; 0 measured; {} filtered out\n",
        selected.len() - failed,
        TESTS.len() - selected.len(),
    );
    if failed > 0 {
        std::process::exit(101);
    }
}

// ---------------------------------------------------------------------------
// The program that the launcher starts
// ---------------------------------------------------------------------------

fn program(args: &[OsString]) -> i32 {
    let mode = args.first().and_then(|arg| arg.to_str());
    match mode {
        Some("report") => {
            let mut input = String::new();
            io::stdin().read_to_string(&mut input).expect("stdin");
            let mut out = io::stdout();
            writeln!(out, "stdin={input}").expect("stdout");
            for name in PROXY_VARS {
                let value = std::env::var(name).unwrap_or_default();
                writeln!(out, "{name}={value}").expect("stdout");
            }
            writeln!(io::stderr(), "to stderr").expect("stderr");
            7
        }
        Some("touch") => {
            std::fs::write(&args[1], b"started").expect("marker");
            0
        }
        #[cfg(target_os = "linux")]
        Some("net") => net_program(&args[1..]),
        _ => 99,
    }
}

/// Runs inside the sandbox:
/// `net <host port without a way in> <pass-through port> <socket of a service>`.
#[cfg(target_os = "linux")]
fn net_program(args: &[OsString]) -> i32 {
    use std::net::TcpStream;

    let port = |index: usize| -> u16 { args[index].to_str().expect("port").parse().expect("port") };
    let connect = |port: u16| -> io::Result<TcpStream> {
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let stream = TcpStream::connect_timeout(&addr, WAIT)?;
        stream.set_read_timeout(Some(WAIT))?;
        Ok(stream)
    };
    let echo = |stream: &mut TcpStream| {
        stream.write_all(b"ping").expect("write");
        let mut back = [0; 4];
        stream.read_exact(&mut back).expect("echo");
        assert_eq!(&back, b"ping");
    };
    let head = |stream: &mut TcpStream| {
        let mut head = Vec::new();
        let mut byte = [0];
        while !head.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).expect("head");
            head.push(byte[0]);
        }
        String::from_utf8_lossy(&head).into_owned()
    };

    let status = std::fs::read_to_string("/proc/self/status").expect("status");
    assert!(status.contains("Seccomp:\t2"), "no filter: {status}");

    assert!(connect(port(0)).is_err(), "a direct connection went out");
    let service = std::os::unix::net::UnixStream::connect(&args[2]);
    let error = service.expect_err("a socket of the host was reached");
    assert_eq!(error.raw_os_error(), Some(libc::EAFNOSUPPORT), "{error}");
    let outside = SocketAddr::from(([93, 184, 216, 34], 443));
    assert!(TcpStream::connect_timeout(&outside, WAIT).is_err());

    let proxy = std::env::var("HTTP_PROXY").expect("HTTP_PROXY");
    let proxy: u16 = proxy
        .rsplit(':')
        .next()
        .expect("port")
        .parse()
        .expect("port");
    for (host, expected) in [("allowed.test", "200"), ("other.test", "403")] {
        let mut stream = connect(proxy).expect("proxy");
        write!(
            stream,
            "CONNECT {host}:443 HTTP/1.1\r\nHost: {host}:443\r\n\r\n"
        )
        .expect("request");
        let answer = head(&mut stream);
        assert!(answer.contains(expected), "{host}: {answer}");
        if expected == "200" {
            echo(&mut stream);
        }
    }

    echo(&mut connect(port(1)).expect("pass-through port"));
    println!("network checks passed");
    0
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn block_on<T>(future: impl Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(async { tokio::time::timeout(WAIT, future).await.expect("in time") })
}

fn own_path() -> PathBuf {
    std::env::current_exe().expect("test binary")
}

/// Runs this binary as the launcher with `args` after the subcommand.
fn run_launcher(args: &[String], input: &str) -> Output {
    block_on(async {
        let mut child = tokio::process::Command::new(own_path())
            .arg(EXEC_SUBCOMMAND)
            .args(args)
            // The launcher replaces what it inherits.
            .env("HTTP_PROXY", "http://inherited.invalid:1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("launcher");
        let mut stdin = child.stdin.take().expect("stdin");
        // A launcher that refuses its spec may be gone already.
        let _ = stdin.write_all(input.as_bytes()).await;
        drop(stdin);
        child.wait_with_output().await.expect("wait")
    })
}

fn program_args(args: &[&str]) -> Vec<String> {
    std::iter::once("program")
        .chain(args.iter().copied())
        .map(str::to_string)
        .collect()
}

fn endpoint(port: u16, local: Option<&str>, passthrough: &[u16]) -> ProxyEndpoint {
    ProxyEndpoint {
        port,
        local: local.map(PathBuf::from),
        passthrough: passthrough.to_vec(),
    }
}

fn example_policy(mode: SandboxMode) -> SandboxPolicy {
    let mut policy = SandboxPolicy::for_workspace(
        mode,
        PathBuf::from("/work/repo"),
        PathBuf::from("/data/tmp/one"),
    );
    policy.extra_writable_roots = vec![PathBuf::from("/work/cache")];
    policy.denied_read_paths = vec![PathBuf::from("/data")];
    policy
}

fn has(args: &[String], part: &[&str]) -> Option<usize> {
    args.windows(part.len()).position(|window| window == part)
}

/// Answers every name with one public address and every connection with an echo.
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
        _addr: SocketAddr,
    ) -> Pin<Box<dyn Future<Output = io::Result<Box<dyn ProxyStream>>> + Send + 'a>> {
        Box::pin(async move {
            let (near, far) = tokio::io::duplex(1024);
            tokio::spawn(async move {
                let (mut read, mut write) = tokio::io::split(far);
                let _ = tokio::io::copy(&mut read, &mut write).await;
            });
            Ok(Box::new(near) as Box<dyn ProxyStream>)
        })
    }
}

fn net_policy(allow: &[&str], internal_allow: &[u16]) -> NetPolicy {
    NetPolicy {
        default: NetDefault::Deny,
        allow: allow
            .iter()
            .map(|host| host.parse().expect("host"))
            .collect(),
        block: Vec::new(),
        internal_allow: internal_allow.to_vec(),
        internal_deny: Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

fn without_a_launcher_the_capabilities_are_false() {
    assert_eq!(launcher(), None);
    let capabilities = SandboxRunner::capabilities();
    assert!(!capabilities.syscall_filter);
    assert!(!capabilities.app_container);
    // macOS needs no launcher.
    if !cfg!(target_os = "macos") {
        assert!(!capabilities.network_allowlist);
    }

    let dir = TempDir::new().expect("tempdir");
    let mut policy = SandboxPolicy::for_workspace(
        SandboxMode::WorkspaceWrite,
        dir.path().to_path_buf(),
        dir.path().join("tmp"),
    );
    policy.syscall_filter = Some(true);
    let error = SandboxRunner::validate_policy(&policy).expect_err("refused");
    let message = error.to_string();
    let prefix = "sandbox setup failed: sandbox setting 'syscall_filter' cannot be enforced on this system; ";
    assert!(
        message.starts_with(prefix) && message.len() > prefix.len(),
        "expected prefix + actionable hint, got {message:?}"
    );
}

fn the_first_registration_of_a_launcher_wins() {
    register_launcher(own_path());
    register_launcher(PathBuf::from("/somewhere/else"));
    assert_eq!(launcher(), Some(own_path().as_path()));

    let capabilities = SandboxRunner::capabilities();
    if cfg!(target_os = "linux") {
        assert_eq!(capabilities.network_allowlist, capabilities.network_block);
        assert_eq!(capabilities.syscall_filter, capabilities.network_block);
    } else {
        assert!(!capabilities.syscall_filter);
    }
}

/// The expected text was recorded before the sandbox knew about proxies and filters.
fn default_policies_give_the_same_arguments_as_before() {
    let args = ["-c".to_string()];
    let common = [
        "--die-with-parent",
        "--ro-bind",
        "/",
        "/",
        "--dev",
        "/dev",
        "--proc",
        "/proc",
        "--tmpfs",
        "/data",
    ];

    let write = example_policy(SandboxMode::WorkspaceWrite);
    let mut expected = common.to_vec();
    expected.extend([
        "--bind",
        "/work/cache",
        "/work/cache",
        "--bind",
        "/work/repo",
        "/work/repo",
        "--bind",
        "/data/tmp/one",
        "/data/tmp/one",
        "--",
        "/bin/sh",
        "-c",
    ]);
    assert_eq!(build_bwrap_args(&write, "/bin/sh", &args), expected);
    let profile = r#"(version 1)
(allow default)
(deny file-write*)
(allow file-write* (literal "/dev/null") (literal "/dev/tty") (literal "/dev/ptmx"))
(deny file-read* (subpath "/data"))
(deny file-write* (subpath "/data"))
(allow file-write* (subpath "/work/cache"))
(allow file-write* (subpath "/work/repo"))
(allow file-read* (subpath "/data/tmp/one"))
(allow file-read-metadata (literal "/data/tmp"))
(allow file-read-metadata (literal "/data"))
(allow file-write* (subpath "/data/tmp/one"))
(deny file-write-unlink (literal "/data/tmp/one"))
(deny file-write-unlink (literal "/work/cache"))
(deny file-write-unlink (literal "/work/repo"))"#;
    assert_eq!(build_seatbelt_profile(&write), profile);
    assert_eq!(
        build_seatbelt_args(&write, "/bin/sh", &args),
        ["-p", profile, "/bin/sh", "-c"]
    );

    let mut read = example_policy(SandboxMode::ReadOnly);
    read.allow_network = false;
    let mut expected = common.to_vec();
    expected.extend([
        "--ro-bind",
        "/work/repo",
        "/work/repo",
        "--bind",
        "/data/tmp/one",
        "/data/tmp/one",
        "--unshare-net",
        "--",
        "/bin/sh",
        "-c",
    ]);
    assert_eq!(build_bwrap_args(&read, "/bin/sh", &args), expected);
    assert_eq!(
        build_seatbelt_profile(&read),
        r#"(version 1)
(allow default)
(deny file-write*)
(allow file-write* (literal "/dev/null") (literal "/dev/tty") (literal "/dev/ptmx"))
(deny file-read* (subpath "/data"))
(deny file-write* (subpath "/data"))
(allow file-read* (subpath "/data/tmp/one"))
(allow file-read-metadata (literal "/data/tmp"))
(allow file-read-metadata (literal "/data"))
(allow file-write* (subpath "/data/tmp/one"))
(deny file-write-unlink (literal "/data/tmp/one"))
(deny network*)
(deny lsopen)
(deny appleevent-send)
(deny job-creation)
(deny mach-lookup (global-name "com.apple.coreservices.launchservicesd") (global-name "com.apple.lsd.open"))"#
    );

    // With the whole network and without the filter there is no launcher.
    let launcher = Path::new("/opt/zeal/zeal");
    assert_eq!(
        build_bwrap_launch_args(&write, launcher, false, "/bin/sh", &args),
        build_bwrap_args(&write, "/bin/sh", &args)
    );
}

/// The command after the `--` of `bwrap`, with the spec taken apart.
fn launched(argv: &[String]) -> (&str, ExecSpec, &[String]) {
    let start = argv.iter().position(|arg| arg == "--").expect("--") + 1;
    let command = &argv[start..];
    assert_eq!(command[1..3], ["sandbox-exec", "--spec"]);
    assert_eq!(command[4], "--");
    let spec = serde_json::from_str(&command[3]).expect("spec");
    (&command[0], spec, &command[5..])
}

fn bwrap_with_a_proxy_unshares_the_network_and_binds_only_the_socket() {
    let socket = "/data/state/sandbox/net.sock";
    let args = ["-c".to_string()];
    let base = example_policy(SandboxMode::WorkspaceWrite);
    let mut policy = base.clone();
    policy.proxy = Some(endpoint(4100, Some(socket), &[4200]));
    let outside = Path::new("/opt/zeal/zeal");

    let argv = build_bwrap_launch_args(&policy, outside, true, "/bin/sh", &args);
    let mounts = argv.iter().position(|arg| arg == "--").expect("--");
    let unshare = has(&argv, &["--unshare-net"]).expect("--unshare-net");
    let bind = has(&argv, &["--bind", socket, socket]).expect("socket");
    assert!(bind < mounts && unshare < mounts);
    // Apart from the socket, the mounts are those of the same policy without a proxy.
    let mut without = argv[..mounts].to_vec();
    without.drain(bind..bind + 3);
    without.retain(|arg| arg != "--unshare-net");
    let plain = build_bwrap_args(&base, "/bin/sh", &args);
    assert_eq!(without, plain[..plain.len() - 3]);

    let (program, spec, rest) = launched(&argv);
    assert_eq!(program, "/opt/zeal/zeal");
    assert_eq!(rest, ["/bin/sh", "-c"]);
    assert_eq!(
        spec,
        ExecSpec {
            proxy: policy.proxy.clone(),
            syscall_filter: true,
            no_unix_sockets: true,
            container: None,
        }
    );

    // A launcher below a masked folder is bound again, after the mask.
    let masked = build_bwrap_launch_args(
        &policy,
        Path::new("/data/bin/zeal"),
        false,
        "/bin/sh",
        &args,
    );
    let mask = has(&masked, &["--tmpfs", "/data"]).expect("mask");
    let again = has(&masked, &["--ro-bind", "/data/bin/zeal", "/data/bin/zeal"]).expect("bound");
    assert!(mask < again && again < masked.iter().position(|a| a == "--").expect("--"));
    assert!(has(&argv, &["--ro-bind", "/opt/zeal/zeal", "/opt/zeal/zeal"]).is_none());

    // The filter alone keeps the network of the host.
    let filtered = build_bwrap_launch_args(&base, outside, true, "/bin/sh", &args);
    assert!(has(&filtered, &["--unshare-net"]).is_none());
    assert_eq!(launched(&filtered).1.proxy, None);
    assert!(!launched(&filtered).1.no_unix_sockets);

    // `allow_network = false` wins over the list: no way out at all.
    policy.allow_network = false;
    let closed = build_bwrap_launch_args(&policy, outside, true, "/bin/sh", &args);
    assert!(has(&closed, &["--unshare-net"]).is_some());
    assert!(!closed[..closed.iter().position(|a| a == "--").expect("--")].contains(&socket.into()));
    assert_eq!(launched(&closed).1.proxy, None);

    // Without the deny list, Unix sockets stay refused: they lead out of the namespace.
    policy.proxy = None;
    for filter in [true, false] {
        let argv = build_bwrap_launch_args(&policy, outside, filter, "/bin/sh", &args);
        assert!(has(&argv, &["--unshare-net"]).is_some());
        let spec = launched(&argv).1;
        assert_eq!((spec.syscall_filter, spec.no_unix_sockets), (filter, true));
    }
}

fn seatbelt_with_a_proxy_opens_two_loopback_ports_only() {
    let base = example_policy(SandboxMode::WorkspaceWrite);
    let mut policy = base.clone();
    policy.proxy = Some(endpoint(4100, None, &[4200]));

    // `open` and `launchctl` would have another program make the connection.
    let helpers = "(deny lsopen)\n(deny appleevent-send)\n(deny job-creation)\n\
                   (deny mach-lookup \
                   (global-name \"com.apple.coreservices.launchservicesd\") \
                   (global-name \"com.apple.lsd.open\"))";
    let profile = build_seatbelt_profile(&policy);
    assert_eq!(
        profile,
        format!(
            "{}\n(deny network*)\n{helpers}\n\
             (allow network-outbound (remote ip \"localhost:4100\"))\n\
             (allow network-outbound (remote ip \"localhost:4200\"))",
            build_seatbelt_profile(&base)
        )
    );

    let args = build_seatbelt_args(&policy, "/bin/sh", &["-c".to_string()]);
    let mut expected = vec!["-p".to_string(), profile, "/usr/bin/env".to_string()];
    expected.extend(
        proxy_env(4100)
            .into_iter()
            .map(|(name, value)| format!("{name}={value}")),
    );
    expected.extend(["/bin/sh".to_string(), "-c".to_string()]);
    assert_eq!(args, expected);

    // `env` would read a program name with `=` as a variable.
    let odd = build_seatbelt_args(&policy, "/x/a=b", &["c".to_string()]);
    assert_eq!(
        odd[odd.len() - 5..],
        ["/bin/sh", "-c", r#"exec "$0" "$@""#, "/x/a=b", "c"]
    );

    policy.allow_network = false;
    let closed = build_seatbelt_profile(&policy);
    assert!(closed.ends_with(&format!("(deny network*)\n{helpers}")));
    assert!(!closed.contains("network-outbound"));
    assert_eq!(
        build_seatbelt_args(&policy, "/bin/sh", &[]),
        ["-p", closed.as_str(), "/bin/sh"]
    );
}

fn the_launcher_sets_proxy_variables_and_returns_the_exit_code() {
    let spec = ExecSpec {
        proxy: Some(endpoint(4567, None, &[])),
        syscall_filter: false,
        no_unix_sockets: false,
        container: None,
    };
    let own = own_path();
    let argv = exec_argv(
        &own,
        &spec,
        &own.to_string_lossy(),
        &program_args(&["report"]),
    );
    assert_eq!(argv[0], own.to_string_lossy());
    assert_eq!(argv[1], EXEC_SUBCOMMAND);

    let output = run_launcher(&argv[2..], "hello");
    let out = String::from_utf8_lossy(&output.stdout);
    let err = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(7), "{out}{err}");
    assert!(out.contains("stdin=hello\n"), "{out}");
    assert!(err.contains("to stderr"), "{err}");
    for name in &PROXY_VARS[..6] {
        assert!(
            out.contains(&format!("{name}=http://127.0.0.1:4567\n")),
            "{name}: {out}"
        );
    }
    assert!(out.contains("NO_PROXY=localhost,127.0.0.1,::1\n"), "{out}");
    assert_eq!(
        proxy_env(4567)
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>(),
        PROXY_VARS
    );
}

fn a_bad_spec_exits_2_and_starts_nothing() {
    let dir = TempDir::new().expect("tempdir");
    let marker = dir.path().join("started").to_string_lossy().into_owned();
    let own = own_path().to_string_lossy().into_owned();
    let program = |spec: &str| -> Vec<String> {
        let mut args = vec!["--spec".to_string(), spec.to_string(), "--".to_string()];
        args.push(own.clone());
        args.extend(program_args(&["touch", &marker]));
        args
    };
    let good = r#"{"proxy":null,"syscall_filter":false,"no_unix_sockets":false,"container":null}"#;

    let mut no_separator = program(good);
    no_separator.remove(2);
    let mut other_option = program(good);
    other_option[0] = "--other".to_string();
    let mut bad = vec![
        Vec::new(),
        no_separator,
        other_option,
        program(good)[..3].to_vec(),
        program("not json"),
        program("{}"),
        program(
            r#"{"proxy":null,"syscall_filter":false,"no_unix_sockets":false,"container":null,"extra":1}"#,
        ),
        // Containers are not there yet.
        program(r#"{"proxy":null,"syscall_filter":false,"no_unix_sockets":false,"container":{}}"#),
    ];
    if !cfg!(target_os = "linux") {
        for limits in [
            r#""syscall_filter":true,"no_unix_sockets":false"#,
            r#""syscall_filter":false,"no_unix_sockets":true"#,
        ] {
            bad.push(program(&format!(
                r#"{{"proxy":null,{limits},"container":null}}"#
            )));
        }
    }
    if !cfg!(unix) {
        bad.push(program(
            r#"{"proxy":{"port":4567,"local":"x","passthrough":[]},"syscall_filter":false,"no_unix_sockets":false,"container":null}"#,
        ));
    }
    for args in bad {
        let output = run_launcher(&args, "");
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(!Path::new(&marker).exists(), "{args:?}");
    }

    // The same program does start with a good spec.
    assert_eq!(run_launcher(&program(good), "").status.code(), Some(0));
    assert!(Path::new(&marker).exists());
}

fn the_relay_connects_a_loopback_port_to_the_proxy() {
    block_on(async {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("address");
        let (ends, mut proxy_ends) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(serve_relay(listener, None, move || {
            let ends = ends.clone();
            async move {
                let (near, far) = tokio::io::duplex(64);
                ends.send(far).map_err(|_| io::Error::other("test ended"))?;
                Ok(near)
            }
        }));

        for text in [b"first", b"again"] {
            let mut client = TcpStream::connect(addr).await.expect("connect");
            let mut proxy = proxy_ends.recv().await.expect("upstream");
            client.write_all(text).await.expect("write");
            let mut read = [0; 5];
            proxy.read_exact(&mut read).await.expect("to the proxy");
            assert_eq!(&read, text);
            proxy.write_all(b"reply").await.expect("write");
            client.read_exact(&mut read).await.expect("to the client");
            assert_eq!(&read, b"reply");
            drop(proxy);
            assert_eq!(client.read(&mut read).await.expect("end"), 0);
        }
    });
}

fn a_passthrough_port_sends_connect_first() {
    let request = b"CONNECT 127.0.0.1:4200 HTTP/1.1\r\nHost: 127.0.0.1:4200\r\n\r\n";
    for (answer, accepted) in [
        (
            &b"HTTP/1.1 200 Connection Established\r\n\r\nbanner"[..],
            true,
        ),
        (&b"HTTP/1.1 403 Forbidden\r\n\r\nbanner"[..], false),
    ] {
        block_on(async {
            let (mut client, inside) = tokio::io::duplex(256);
            let (upstream, mut proxy) = tokio::io::duplex(256);
            let relayed = tokio::spawn(relay(inside, upstream, Some(4200)));
            // What the client sends early must not arrive before the request.
            client.write_all(b"early").await.expect("write");

            let mut read = vec![0; request.len()];
            proxy.read_exact(&mut read).await.expect("request");
            assert_eq!(read, request);
            proxy.write_all(answer).await.expect("answer");

            let mut received = Vec::new();
            if accepted {
                let mut read = [0; 5];
                proxy.read_exact(&mut read).await.expect("early");
                assert_eq!(&read, b"early");
                drop(proxy);
                client.read_to_end(&mut received).await.expect("read");
                // The head of the answer stays with the relay.
                assert_eq!(received, b"banner");
                drop(client);
                relayed.await.expect("join").expect("relay");
            } else {
                assert!(relayed.await.expect("join").is_err());
                client.read_to_end(&mut received).await.expect("closed");
                assert!(received.is_empty());
            }
        });
    }
}

fn the_proxy_accepts_the_tunnel_of_the_relay() {
    block_on(async {
        let proxy =
            NetProxy::start_with(net_policy(&[], &[4200]), Arc::new(EchoDialer)).expect("proxy");
        let upstream = TcpStream::connect((Ipv4Addr::LOCALHOST, proxy.port()))
            .await
            .expect("connect");
        let (mut client, inside) = tokio::io::duplex(64);
        tokio::spawn(relay(inside, upstream, Some(4200)));
        client.write_all(b"ping").await.expect("write");
        let mut back = [0; 4];
        client.read_exact(&mut back).await.expect("echo");
        assert_eq!(&back, b"ping");
    });
}

#[cfg(target_os = "linux")]
fn a_direct_connection_fails_and_the_proxy_works() {
    register_launcher(own_path());
    if !SandboxRunner::capabilities().network_block {
        eprintln!("skipped: bwrap is not installed");
        return;
    }
    let dir = TempDir::new().expect("tempdir");
    let workspace = dir.path().join("ws");
    let state = dir.path().join("state");
    std::fs::create_dir(&workspace).expect("workspace");
    std::fs::create_dir(&state).expect("state");
    let socket = state.join("net.sock");

    // Ports of the host that nothing inside the sandbox may reach directly.
    let direct = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
    let direct = direct.local_addr().expect("address").port();
    let bridge = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
    let bridge_port = bridge.local_addr().expect("address").port();

    block_on(async {
        let proxy = NetProxy::start_with(
            net_policy(&["allowed.test"], &[bridge_port]),
            Arc::new(EchoDialer),
        )
        .expect("proxy");
        proxy.listen_unix(&socket).expect("socket");

        let mut policy = SandboxPolicy::for_workspace(
            SandboxMode::WorkspaceWrite,
            workspace.clone(),
            dir.path().join("tmp"),
        );
        // Stands for a service of the user, such as D-Bus or Docker.
        let service = workspace.join("service.sock");
        let _service = std::os::unix::net::UnixListener::bind(&service).expect("service");
        // The socket stays reachable inside a denied folder.
        policy.denied_read_paths = vec![state.clone()];
        policy.proxy = Some(ProxyEndpoint {
            port: proxy.port(),
            local: Some(socket.clone()),
            passthrough: vec![bridge_port],
        });

        let mut command = tokio::process::Command::new(own_path());
        command
            .args(program_args(&[
                "net",
                &direct.to_string(),
                &bridge_port.to_string(),
                &service.to_string_lossy(),
            ]))
            .current_dir(&workspace);
        let mut child = SandboxRunner::spawn(&mut command, &policy).expect("spawn");
        drop(child.child_mut().stdin.take());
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
        assert!(status.expect("status").success(), "{out}{err}");
        assert!(out.contains("network checks passed"), "{out}{err}");
    });
}
