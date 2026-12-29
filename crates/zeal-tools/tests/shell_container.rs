//! The shell tool with `app_container`: the shell is in the container from its first moment,
//! or it does not start.
//!
//! This test binary is also the launcher, so it has its own `main` in place of the standard
//! test harness. Permissions are only ever changed below temporary directories of the tests.

use std::ffi::OsString;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use zeal_protocol::SandboxMode;
use zeal_sandbox::{EXEC_SUBCOMMAND, SandboxPolicy, run_exec};
use zeal_tools::shell::{RunShellArgs, ShellOutput, run_shell_sandboxed};

fn main() {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    if args.first().is_some_and(|arg| arg == EXEC_SUBCOMMAND) {
        std::process::exit(run_exec(args.into_iter().skip(1)));
    }
    // There is one scenario, which `--list` and filters of `cargo test` can skip.
    let names: Vec<String> = args
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    const NAME: &str = "the_shell_never_runs_outside_its_container";
    if names.iter().any(|arg| arg == "--list") {
        println!("{NAME}: test");
        return;
    }
    if names.iter().any(|arg| arg == "--ignored")
        || names
            .iter()
            .any(|arg| !arg.starts_with('-') && !NAME.contains(arg.as_str()))
    {
        return;
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(scenario());
    println!("test {NAME} ... ok");
}

struct Folders {
    dir: TempDir,
}

impl Folders {
    fn new() -> Self {
        let dir = TempDir::new().expect("tempdir");
        for name in ["ws", "state", "bin"] {
            std::fs::create_dir(dir.path().join(name)).expect("folder");
        }
        Self { dir }
    }

    fn path(&self, name: &str) -> std::path::PathBuf {
        self.dir.path().join(name)
    }

    fn policy(&self) -> SandboxPolicy {
        let mut policy = SandboxPolicy::for_workspace(
            SandboxMode::WorkspaceWrite,
            self.path("ws"),
            self.path("tmp"),
        );
        policy.app_container = true;
        policy.state_dir = Some(self.path("state"));
        policy
    }
}

/// The result, and whether a process was reported as started.
async fn run(
    workspace: &Path,
    command: &str,
    policy: &SandboxPolicy,
) -> (Result<ShellOutput, String>, bool) {
    let started = Arc::new(AtomicBool::new(false));
    let hook = {
        let started = Arc::clone(&started);
        Arc::new(move |_| started.store(true, Ordering::SeqCst))
    };
    let args = RunShellArgs {
        command: command.to_string(),
        cwd: None,
        // Only guards against hanging.
        timeout_secs: Some(120),
    };
    let result = run_shell_sandboxed(
        workspace,
        &args,
        Some(policy),
        None,
        Some(hook),
        CancellationToken::new(),
    )
    .await
    .map_err(|err| err.to_string());
    (result, started.load(Ordering::SeqCst))
}

async fn refused_before_anything_starts(folders: &Folders) {
    let (result, started) = run(
        &folders.path("ws"),
        "echo ran> marker.txt",
        &folders.policy(),
    )
    .await;
    let err = result.expect_err("there is no container");
    assert!(err.contains("app_container"), "{err}");
    assert!(!started);
    assert!(!folders.path("ws").join("marker.txt").exists());
}

async fn scenario() {
    let folders = Folders::new();
    // Without a launcher there are no containers.
    refused_before_anything_starts(&folders).await;

    let launcher = folders.path("bin").join("launcher.exe");
    std::fs::copy(std::env::current_exe().expect("own path"), &launcher).expect("copy");
    zeal_sandbox::register_launcher(launcher);
    if !cfg!(windows) || !zeal_sandbox::check_container().available {
        refused_before_anything_starts(&folders).await;
        return;
    }

    // A container that cannot be prepared: nothing starts, and the reason is given.
    let without_state = SandboxPolicy {
        state_dir: None,
        ..folders.policy()
    };
    let (result, started) = run(&folders.path("ws"), "echo ran> marker.txt", &without_state).await;
    let err = result.expect_err("no container");
    assert!(err.contains("state directory"), "{err}");
    assert!(!started);
    assert!(!folders.path("ws").join("marker.txt").exists());

    // In the container the workspace can be written and the folder beside it cannot, and the
    // output arrives over the pseudo console.
    let (result, started) = run(
        &folders.path("ws"),
        "echo from-the-container\r\necho in> inside.txt\r\necho out> ..\\outside.txt\r\nexit /b 7",
        &folders.policy(),
    )
    .await;
    let output = result.expect("run");
    assert!(started);
    assert!(!output.timed_out, "{}", output.output);
    assert!(
        output.output.contains("from-the-container"),
        "{}",
        output.output
    );
    assert_eq!(output.exit_code, Some(7), "{}", output.output);
    assert!(folders.path("ws").join("inside.txt").is_file());
    assert!(!folders.path("outside.txt").exists(), "{}", output.output);

    #[cfg(windows)]
    {
        let mut ledger = zeal_sandbox::GrantLedger::open(&folders.path("state").join("sandbox"))
            .expect("open grant ledger");
        let revoked = ledger.revoke_all();
        assert!(
            !revoked.is_empty(),
            "expected recorded container grants in ledger"
        );
        for (path, result) in revoked {
            result.unwrap_or_else(|err| panic!("revoke {}: {err}", path.display()));
        }
    }
}
