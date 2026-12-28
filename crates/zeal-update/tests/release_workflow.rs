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
fn the_workflow_runs_only_on_tags_and_by_hand() {
    let text = workflow();
    assert_eq!(
        block(&text, "on:"),
        "on:\n  push:\n    tags: ['v*']\n  workflow_dispatch:"
    );
    for trigger in ["pull_request", "schedule:", "branches:"] {
        assert!(!text.contains(trigger), "{trigger}");
    }
}

#[test]
fn the_build_job_has_no_secrets() {
    let text = workflow();
    assert_eq!(
        block(&text, "permissions:"),
        "permissions:\n  contents: read"
    );
    let build = block(&text, "  build:");
    assert!(!build.contains("secrets."));
    assert!(!build.contains("contents: write"));
    assert!(text.find("  build:") < text.find("  sign:"));
}

#[test]
fn a_release_is_only_a_draft() {
    let text = workflow();
    let creates: Vec<&str> = code_lines(&text)
        .filter(|line| line.contains("gh release create"))
        .collect();
    assert!(!creates.is_empty());
    for create in creates {
        assert!(create.contains(" --draft "), "{create}");
        assert!(create.contains("Microsoft Defender"), "{create}");
        assert!(create.contains(" --verify-tag "), "{create}");
    }
    assert!(!text.contains("gh release edit"));
    assert!(!text.contains("--draft=false"));
    let sign = block(&text, "  sign:");
    assert!(sign.contains("environment: release"));
    assert!(
        sign.contains(
            "    if: github.event_name == 'push' && startsWith(github.ref, 'refs/tags/v')"
        )
    );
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
        .filter(|at| lines[*at].starts_with("./packaging/windows/build.ps1"))
        .collect();
    assert_eq!(calls.len(), 2);
    for at in calls {
        assert!(
            lines[at + 1].starts_with("if ($LASTEXITCODE -ne 0) { throw"),
            "{}",
            lines[at]
        );
    }
}
