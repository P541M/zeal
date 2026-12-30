//! The release workflow and the installer script, read as text: CI cannot run them.

use std::path::Path;

fn read(path: &str) -> String {
    let file = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(path);
    std::fs::read_to_string(&file)
        .unwrap_or_else(|err| panic!("{}: {err}", file.display()))
        .replace("\r\n", "\n")
}

fn workflow() -> String {
    read(".github/workflows/release.yml")
}

/// The lines of the workflow without comments and empty lines.
fn code_lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines()
        .filter(|line| !line.trim().is_empty() && !line.trim_start().starts_with('#'))
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

/// The line `header` and everything indented below it.
fn block(text: &str, header: &str) -> String {
    let mut lines = code_lines(text).skip_while(|line| *line != header);
    let first = lines.next().unwrap_or_else(|| panic!("no {header:?}"));
    let mut out = vec![first];
    out.extend(lines.take_while(|line| indent(line) > indent(first)));
    out.join("\n")
}

#[test]
fn the_workflow_triggers_are_restricted() {
    let text = workflow();
    let on_block = block(&text, "on:");
    assert!(on_block.contains("workflow_run:"), "{on_block}");
    assert!(on_block.contains("workflows: ['CI']"), "{on_block}");
    assert!(on_block.contains("tags: ['v*']"), "{on_block}");
    assert!(on_block.contains("workflow_dispatch:"), "{on_block}");
    assert!(
        !text.contains("pull_request"),
        "pull_request must not trigger releases"
    );
    assert!(
        !text.contains("schedule:"),
        "schedule must not trigger releases"
    );
    let concurrency = block(&text, "concurrency:");
    assert!(
        concurrency.contains("cancel-in-progress: false"),
        "{concurrency}"
    );
    // A stable run waiting for approval must not hold back nightlies.
    assert!(
        concurrency.contains("'nightly'") && concurrency.contains("'stable'"),
        "{concurrency}"
    );
}

#[test]
fn build_and_nightly_jobs_have_no_secrets() {
    let text = workflow();
    assert_eq!(
        block(&text, "permissions:"),
        "permissions:\n  contents: read"
    );
    for job in [
        "  plan:",
        "  build-windows-nightly:",
        "  build-linux-nightly:",
        "  build-macos-nightly:",
        "  publish-nightly:",
        "  build:",
        "  build-linux-stable:",
        "  build-macos-stable:",
    ] {
        let body = block(&text, job);
        assert!(!body.contains("secrets."), "{job} must not access secrets");
        assert!(
            !body.contains("environment: release"),
            "{job} must not enter the release environment"
        );
    }
    for build_job in [
        "  build:",
        "  build-windows-nightly:",
        "  build-linux-nightly:",
        "  build-linux-stable:",
        "  build-macos-nightly:",
        "  build-macos-stable:",
    ] {
        let body = block(&text, build_job);
        assert!(
            !body.contains("contents: write"),
            "{build_job} must not have contents: write"
        );
    }
    let nightly_pub = block(&text, "  publish-nightly:");
    assert!(nightly_pub.contains("--prerelease"), "{nightly_pub}");
    assert!(nightly_pub.contains("--latest=false"), "{nightly_pub}");
    assert!(!nightly_pub.contains("release.json"), "{nightly_pub}");
    assert!(text.find("  build:") < text.find("  sign:"));
}

#[test]
fn stable_release_is_draft_until_auto_publish_is_enabled() {
    let text = workflow();
    let sign_macos = block(&text, "  sign-macos:");
    assert!(sign_macos.contains("environment: release"), "{sign_macos}");
    assert!(sign_macos.contains("contents: read"), "{sign_macos}");
    assert!(!sign_macos.contains("contents: write"), "{sign_macos}");
    let sign_macos_job_env = block(&sign_macos, "    env:");
    assert!(
        !sign_macos_job_env.contains("APPLE_"),
        "APPLE_* secrets must be step-scoped, not job-scoped:\n{sign_macos_job_env}"
    );

    let sign = block(&text, "  sign:");
    assert!(sign.contains("environment: release"), "{sign}");
    assert!(sign.contains("sign-macos"), "{sign}");
    assert!(sign.contains("--macos-signed"), "{sign}");
    assert!(sign.contains("--draft"), "{sign}");
    assert!(sign.contains("--verify-tag"), "{sign}");
    assert!(sign.contains("defender-scan.ps1"), "{sign}");
    assert!(
        sign.contains("ZEAL_UPDATE_SIGNING_KEY") && sign.contains("ZEAL_UPDATE_PUBLIC_KEY"),
        "{sign}"
    );
    assert!(
        sign.contains("WINDOWS_CERTIFICATE") && sign.contains("WINDOWS_CERTIFICATE_PASSWORD"),
        "{sign}"
    );

    let promote = block(&text, "  promote-stable:");
    assert!(promote.contains("environment: release"), "{promote}");
    assert!(
        promote.contains("vars.ZEAL_AUTO_PUBLISH_STABLE == 'true'"),
        "{promote}"
    );
    assert!(
        promote.contains("needs.plan.outputs.paused != 'true'"),
        "{promote}"
    );
    assert!(promote.contains("--draft=false --latest"), "{promote}");
    assert!(text.find("  sign:") < text.find("  promote-stable:"));
}

#[test]
fn values_reach_scripts_only_through_the_environment() {
    let text = workflow();
    let mut script_indent = None;
    let mut scripts = 0;
    for line in code_lines(&text) {
        if script_indent.is_some_and(|run| indent(line) > run) {
            assert!(!line.contains("${{"), "{line}");
            continue;
        }
        script_indent = None;
        let key = line.trim_start().trim_start_matches("- ");
        if let Some(command) = key.strip_prefix("run:") {
            scripts += 1;
            assert!(!command.contains("${{"), "{line}");
            script_indent = Some(line.len() - key.len());
        }
    }
    assert!(scripts > 0);
}

#[test]
fn actions_are_pinned() {
    let text = workflow();
    let mut used = 0;
    for line in code_lines(&text) {
        let Some((_, action)) = line.split_once("uses:") else {
            continue;
        };
        if action.trim().starts_with("./") {
            continue;
        }
        used += 1;
        let (name, version) = action
            .split_once('#')
            .unwrap_or_else(|| panic!("no version comment: {line}"));
        let (_, hash) = name
            .trim()
            .split_once('@')
            .unwrap_or_else(|| panic!("no hash: {line}"));
        assert!(
            hash.len() == 40 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
            "{line}"
        );
        let version = version.trim();
        assert!(
            version.starts_with('v') && version[1..].starts_with(|c: char| c.is_ascii_digit()),
            "{line}"
        );
    }
    assert!(used > 0);
}

#[test]
fn the_installer_needs_no_administrator() {
    let script = read("packaging/windows/zeal.iss");
    let setting = |name: &str| {
        script
            .lines()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix('='))
            .unwrap_or_else(|| panic!("no {name}"))
    };
    assert_eq!(setting("PrivilegesRequired"), "lowest");
    assert!(!script.contains("PrivilegesRequiredOverridesAllowed"));
    // Changing it would install a second copy beside the old one.
    assert_eq!(setting("AppId"), "{{8E1C4B57-3A6F-4D2B-9C1E-5F7A0D4B2E96}");
    assert_eq!(setting("DefaultDirName"), r"{localappdata}\Programs\Zeal");
    assert!(script.contains("daemon stop"));
}

/// `exit 1` in a called script does not stop the caller, which would go on with old files.
#[test]
fn a_failed_packaging_step_stops_the_workflow() {
    let text = workflow();
    let lines: Vec<&str> = code_lines(&text).map(str::trim).collect();
    let calls: Vec<usize> = (0..lines.len())
        .filter(|at| {
            lines[*at].starts_with("./packaging/windows/build.ps1")
                || lines[*at].starts_with("./packaging/windows/defender-scan.ps1")
        })
        .collect();
    assert!(
        calls.len() >= 6,
        "expected build and scan calls, got {}",
        calls.len()
    );
    for at in calls {
        assert!(
            lines[at + 1].starts_with("if ($LASTEXITCODE -ne 0) { throw"),
            "{}",
            lines[at]
        );
    }
}
