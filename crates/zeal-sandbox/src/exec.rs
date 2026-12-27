//! The launcher `zeal sandbox-exec`: the first process inside a sandbox. It relays loopback
//! ports to the proxy, sets the proxy variables, puts the system call filter on the program
//! and starts it.
//!
//! What it gets is on the command line, which other processes can read, so an [`ExecSpec`]
//! holds no secrets.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use tokio::process::Command;

use crate::policy::ProxyEndpoint;
use crate::seccomp::{BpfInstruction, filter_program, native_arch};

/// The hidden subcommand of the registered launcher.
pub const EXEC_SUBCOMMAND: &str = "sandbox-exec";

/// The launcher could not do what it was asked, and started nothing.
const REFUSED: i32 = 2;
const NOT_EXECUTABLE: i32 = 126;
const NOT_FOUND: i32 = 127;

static LAUNCHER: OnceLock<PathBuf> = OnceLock::new();

/// Names the program that runs [`run_exec`] for `sandbox-exec`. The first call wins.
///
/// Without a launcher, the capabilities that need one are false.
pub fn register_launcher(path: PathBuf) {
    let _ = LAUNCHER.set(path);
}

/// The registered launcher.
#[must_use]
pub fn launcher() -> Option<&'static Path> {
    LAUNCHER.get().map(PathBuf::as_path)
}

/// The container that the launcher is to create. There are none yet.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContainerSpec {}

/// What the launcher does before it starts the program.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecSpec {
    pub proxy: Option<ProxyEndpoint>,
    pub syscall_filter: bool,
    pub container: Option<ContainerSpec>,
}

/// `<launcher> sandbox-exec --spec <json> -- <program> <args…>`
#[must_use]
pub fn exec_argv(launcher: &Path, spec: &ExecSpec, program: &str, args: &[String]) -> Vec<String> {
    // A path that is not UTF-8 has no text here. The launcher refuses the empty spec.
    let spec = serde_json::to_string(spec).unwrap_or_default();
    let mut argv = vec![
        launcher.to_string_lossy().into_owned(),
        EXEC_SUBCOMMAND.to_string(),
        "--spec".to_string(),
        spec,
        "--".to_string(),
        program.to_string(),
    ];
    argv.extend(args.iter().cloned());
    argv
}

/// The variables that send a program to the proxy. They limit nothing by themselves.
#[must_use]
pub fn proxy_env(port: u16) -> Vec<(String, String)> {
    let proxy = format!("http://127.0.0.1:{port}");
    let mut env: Vec<(String, String)> = [
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
    ]
    .map(|name| (name.to_string(), proxy.clone()))
    .into();
    env.push((
        "NO_PROXY".to_string(),
        "localhost,127.0.0.1,::1".to_string(),
    ));
    env
}

struct Invocation {
    spec: ExecSpec,
    program: OsString,
    args: Vec<OsString>,
}

/// Reads `--spec <json> -- <program> <args…>`.
fn parse(mut args: impl Iterator<Item = OsString>) -> Result<Invocation, &'static str> {
    if args.next().is_none_or(|arg| arg != "--spec") {
        return Err("expected --spec");
    }
    let spec = args.next().ok_or("expected a spec")?;
    let spec = spec.to_str().ok_or("the spec is not UTF-8")?;
    let spec = serde_json::from_str(spec).map_err(|_| "the spec cannot be read")?;
    if args.next().is_none_or(|arg| arg != "--") {
        return Err("expected -- before the program");
    }
    let program = args.next().ok_or("expected a program")?;
    Ok(Invocation {
        spec,
        program,
        args: args.collect(),
    })
}

/// The filter of `spec`, or why this system cannot do all that the spec asks.
fn check(spec: &ExecSpec) -> Result<Option<Vec<BpfInstruction>>, &'static str> {
    if spec.container.is_some() {
        return Err("containers are not supported");
    }
    if !cfg!(unix) && spec.proxy.as_ref().is_some_and(|p| p.local.is_some()) {
        return Err("no relay to the proxy on this system");
    }
    if !spec.syscall_filter {
        return Ok(None);
    }
    native_arch()
        .map(|arch| Some(filter_program(arch)))
        .ok_or("no system call filter for this system")
}

/// Runs the launcher with the arguments after `sandbox-exec` and returns the exit code: that
/// of the program, or 2 if it was not started.
pub fn run_exec(args: impl Iterator<Item = OsString>) -> i32 {
    let prepared = parse(args).and_then(|invocation| {
        let filter = check(&invocation.spec)?;
        Ok((invocation, filter))
    });
    let (invocation, filter) = match prepared {
        Ok(prepared) => prepared,
        Err(reason) => return fail(REFUSED, reason),
    };
    match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        // The relays live in this runtime, so they end with the program.
        Ok(runtime) => runtime.block_on(start(invocation, filter)),
        Err(err) => fail(REFUSED, &err.to_string()),
    }
}

fn fail(code: i32, reason: &str) -> i32 {
    eprintln!("zeal {EXEC_SUBCOMMAND}: {reason}");
    code
}

async fn start(invocation: Invocation, filter: Option<Vec<BpfInstruction>>) -> i32 {
    let Invocation {
        spec,
        program,
        args,
    } = invocation;
    let mut command = Command::new(&program);
    command.args(args);
    if let Some(proxy) = &spec.proxy {
        #[cfg(unix)]
        if let Some(socket) = &proxy.local
            && let Err(err) = listen(proxy, socket).await
        {
            return fail(REFUSED, &format!("cannot relay to the proxy: {err}"));
        }
        command.envs(proxy_env(proxy.port));
    }
    #[cfg(target_os = "linux")]
    if let Err(err) = limit_child(&mut command, filter) {
        return fail(REFUSED, &format!("cannot protect the launcher: {err}"));
    }
    #[cfg(not(target_os = "linux"))]
    let _ = filter;

    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(err) => {
            let code = if err.kind() == std::io::ErrorKind::NotFound {
                NOT_FOUND
            } else {
                NOT_EXECUTABLE
            };
            let program = program.to_string_lossy();
            return fail(code, &format!("cannot start '{program}': {err}"));
        }
    };
    match child.wait().await {
        Ok(status) => exit_code(status),
        Err(err) => fail(1, &err.to_string()),
    }
}

/// The exit code as a shell and `bwrap` give it.
fn exit_code(status: ExitStatus) -> i32 {
    #[cfg(unix)]
    if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(&status) {
        return 128 + signal;
    }
    status.code().unwrap_or(1)
}

/// Listens on the loopback ports of `proxy` and relays each one to its socket.
#[cfg(unix)]
async fn listen(proxy: &ProxyEndpoint, socket: &Path) -> std::io::Result<()> {
    for port in proxy.ports() {
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).await?;
        let connect_to = (port != proxy.port).then_some(port);
        let socket = socket.to_path_buf();
        tokio::spawn(crate::relay::serve_relay(listener, connect_to, move || {
            tokio::net::UnixStream::connect(socket.clone())
        }));
    }
    Ok(())
}

/// Makes the program end with the launcher, as it ended with `bwrap` when it was its child,
/// and puts the filter on it.
#[cfg(target_os = "linux")]
fn limit_child(command: &mut Command, filter: Option<Vec<BpfInstruction>>) -> std::io::Result<()> {
    let zero: libc::c_ulong = 0;
    // The launcher has no filter. This keeps the program from using it to get round its own:
    // nothing without privileges may trace it or write its memory.
    // SAFETY: `PR_SET_DUMPABLE` takes only numbers.
    if unsafe { libc::prctl(libc::PR_SET_DUMPABLE, zero, zero, zero, zero) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let limit = move || {
        let signal = libc::SIGKILL as libc::c_ulong;
        // SAFETY: `PR_SET_PDEATHSIG` takes only numbers.
        if unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, signal, zero, zero, zero) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        match &filter {
            Some(program) => crate::seccomp::apply_to_current_thread(program),
            None => Ok(()),
        }
    };
    // SAFETY: between `fork` and `exec` the closure only makes system calls, on values that
    // were built before.
    unsafe {
        command.pre_exec(limit);
    }
    Ok(())
}
