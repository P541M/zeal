//! The AppContainer: its rules, the record of the file permissions that it changes, and runs
//! in a real container.
//!
//! This test binary is also the launcher and the program in the container, so it has its own
//! `main` in place of the standard test harness. Permissions are only ever changed below
//! temporary directories of the tests; the program that runs in a container is a copy of this
//! binary in one of them.

use std::ffi::OsString;
use std::path::PathBuf;

use zeal_protocol::SandboxMode;
use zeal_sandbox::{
    EXEC_SUBCOMMAND, GrantRight, SandboxPolicy, capability_name, plan_grants, run_exec,
};

fn main() {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    match args.first().and_then(|arg| arg.to_str()) {
        Some(EXEC_SUBCOMMAND) => std::process::exit(run_exec(args.into_iter().skip(1))),
        #[cfg(windows)]
        Some("program") => std::process::exit(container::program(&args[1..])),
        _ => run_tests(&args),
    }
}

type Test = (&'static str, fn());

const PURE: &[Test] = &[
    (
        "capability_names_do_not_depend_on_case_or_prefix",
        capability_names_do_not_depend_on_case_or_prefix,
    ),
    (
        "an_ordinary_policy_grants_its_folders_and_the_launcher",
        an_ordinary_policy_grants_its_folders_and_the_launcher,
    ),
    (
        "grants_for_dangerous_roots_are_refused",
        grants_for_dangerous_roots_are_refused,
    ),
];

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
    #[cfg(windows)]
    let all: Vec<Test> = PURE.iter().chain(container::TESTS).copied().collect();
    #[cfg(not(windows))]
    let all: Vec<Test> = PURE.to_vec();
    // There are no ignored tests here.
    let selected: Vec<_> = all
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

    // The launcher is a copy, so that no permission changes outside temporary directories.
    #[cfg(windows)]
    let launcher = (!selected.is_empty()).then(container::install_launcher);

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
        all.len() - selected.len(),
    );
    // `exit` would leave the directory behind.
    #[cfg(windows)]
    drop(launcher);
    if failed > 0 {
        std::process::exit(101);
    }
}

// ---------------------------------------------------------------------------
// The rules, on every system
// ---------------------------------------------------------------------------

fn capability_names_do_not_depend_on_case_or_prefix() {
    let name = capability_name(&PathBuf::from(r"C:\Work\Repo"), GrantRight::ReadWrite);
    let rest = name.strip_prefix("zeal.fs.rw.").expect("prefix");
    assert_eq!(rest.len(), 32);
    assert!(rest.bytes().all(|b| b.is_ascii_hexdigit()));
    for same in [
        r"c:\work\repo",
        r"\\?\C:\Work\Repo",
        r"C:\Work\Repo\",
        "c:/work/repo",
    ] {
        assert_eq!(
            capability_name(&PathBuf::from(same), GrantRight::ReadWrite),
            name,
            "{same}"
        );
    }
    assert_eq!(
        capability_name(
            &PathBuf::from(r"\\?\UNC\server\share\a"),
            GrantRight::ReadOnly
        ),
        capability_name(&PathBuf::from(r"\\Server\Share\a"), GrantRight::ReadOnly),
    );
    assert_ne!(
        capability_name(&PathBuf::from(r"C:\Work\Repo2"), GrantRight::ReadWrite),
        name
    );
    let read = capability_name(&PathBuf::from(r"C:\Work\Repo"), GrantRight::ReadOnly);
    assert_eq!(read, name.replace(".rw.", ".ro."));
}

const HOME: &str = r"C:\Users\me";
const WINDIR: &str = r"C:\Windows";
const STATE: &str = r"C:\Users\me\.local\state\zeal";
const LAUNCHER: &str = r"C:\Apps\zeal\zeal.exe";

fn contained_policy(workspace: &str) -> SandboxPolicy {
    let mut policy = SandboxPolicy::for_workspace(
        SandboxMode::WorkspaceWrite,
        PathBuf::from(workspace),
        PathBuf::from(r"C:\Users\me\.local\state\zeal-sandbox-tmp\s1"),
    );
    policy.app_container = true;
    policy.state_dir = Some(PathBuf::from(STATE));
    policy.denied_read_paths = [
        STATE,
        r"C:\Users\me\.local\state\zeal-sandbox-tmp",
        r"C:\Users\me\.ssh",
    ]
    .map(PathBuf::from)
    .into();
    policy
}

fn plan(policy: &SandboxPolicy) -> Result<Vec<(PathBuf, GrantRight)>, String> {
    plan_grants(
        policy,
        &PathBuf::from(LAUNCHER),
        &PathBuf::from(HOME),
        &PathBuf::from(WINDIR),
    )
    .map_err(|err| err.to_string())
}

fn an_ordinary_policy_grants_its_folders_and_the_launcher() {
    let mut policy = contained_policy(r"C:\work\repo");
    policy.extra_writable_roots = [
        r"C:\Users\me\.cargo\registry",
        // Below a denied path, so it stays closed.
        r"C:\Users\me\.ssh\keys",
    ]
    .map(PathBuf::from)
    .into();
    policy.always_writable_roots = vec![PathBuf::from(r"C:\Users\me\.claude")];
    policy.app_container_read_roots = vec![
        PathBuf::from(r"C:\tools\node"),
        // Already writable.
        PathBuf::from(r"c:\WORK\repo"),
    ];
    let (rw, ro) = (GrantRight::ReadWrite, GrantRight::ReadOnly);
    let expected: Vec<(PathBuf, GrantRight)> = [
        (r"C:\work\repo", rw),
        (r"C:\Users\me\.local\state\zeal-sandbox-tmp\s1", rw),
        (r"C:\Users\me\.cargo\registry", rw),
        (r"C:\Users\me\.claude", rw),
        (r"C:\tools\node", ro),
        (LAUNCHER, ro),
    ]
    .map(|(path, right)| (PathBuf::from(path), right))
    .into();
    assert_eq!(plan(&policy), Ok(expected));

    // In read-only mode nothing but the temporary directory and agent state is writable.
    policy.mode = SandboxMode::ReadOnly;
    let grants = plan(&policy).expect("plan");
    assert!(grants.contains(&(PathBuf::from(r"C:\work\repo"), ro)));
    assert!(!grants.iter().any(|(p, _)| p.ends_with("registry")));
}

fn grants_for_dangerous_roots_are_refused() {
    let dangerous = [
        "",
        r"C:\",
        "C:",
        r"\\?\D:\",
        r"\\server\share",
        r"\\?\UNC\server\share",
        HOME,
        r"c:\users\ME\",
        r"C:\Users",
        r"C:\Windows",
        r"\\?\c:\windows",
        r"C:\Windows\System32",
        STATE,
        r"C:\Users\me\.local\state\zeal\worktrees\w1",
        // Each of these holds a denied path.
        r"C:\Users\me\.local\state",
        r"C:\Users\me\.local",
    ];
    for root in dangerous {
        let as_workspace = contained_policy(root);
        assert!(plan(&as_workspace).is_err(), "workspace {root}");
        if root.is_empty() {
            continue;
        }
        let mut extra = contained_policy(r"C:\work\repo");
        extra.extra_writable_roots = vec![PathBuf::from(root)];
        let mut always = contained_policy(r"C:\work\repo");
        always.always_writable_roots = vec![PathBuf::from(root)];
        let mut read = contained_policy(r"C:\work\repo");
        read.app_container_read_roots = vec![PathBuf::from(root)];
        for (kind, policy) in [("extra", extra), ("always", always), ("read", read)] {
            // A root below a denied path is left closed instead.
            match plan(&policy) {
                Err(_) => {}
                Ok(grants) => panic!("{kind} root {root}: {grants:?}"),
            }
        }
    }

    // A denied path below a root that is otherwise harmless.
    let mut policy = contained_policy(r"C:\work\repo");
    policy
        .denied_read_paths
        .push(PathBuf::from(r"C:\WORK\repo\secrets"));
    let error = plan(&policy).expect_err("refused");
    assert!(error.contains("secrets"), "{error}");

    let mut without_state = contained_policy(r"C:\work\repo");
    without_state.state_dir = None;
    assert!(plan(&without_state).is_err());
}

// ---------------------------------------------------------------------------
// Real folders and containers
// ---------------------------------------------------------------------------

#[cfg(windows)]
#[path = "appcontainer_windows/mod.rs"]
mod container;
