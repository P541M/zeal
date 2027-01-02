use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;
use zeal_core::trust::ProjectMcp;
use zeal_core::{EventStore, ProjectLsp, WorkspaceTrust, workspace_key};
use zeal_protocol::{AutonomyMode, HookStage, WorkspaceTrustState};
use zeal_tools::sha256_hex;

struct Fixture {
    _dir: TempDir,
    root: PathBuf,
    store: EventStore,
}

impl Fixture {
    fn new() -> Self {
        let dir = TempDir::new().expect("tempdir");
        let root = dir.path().join("Repo");
        fs::create_dir_all(&root).expect("mkdir");
        let store = EventStore::open(&dir.path().join("state").join("zeal.db")).expect("open");
        Self {
            _dir: dir,
            root,
            store,
        }
    }

    fn write(&self, name: &str, content: impl AsRef<[u8]>) {
        fs::create_dir_all(self.root.join(".zeal")).expect("mkdir");
        fs::write(self.root.join(".zeal").join(name), content).expect("write");
    }

    fn evaluate(&self) -> WorkspaceTrust {
        self.evaluate_at(&self.root)
    }

    fn evaluate_at(&self, root: &Path) -> WorkspaceTrust {
        WorkspaceTrust::evaluate(&self.store, &root.to_string_lossy())
    }

    fn trust(&self) -> WorkspaceTrust {
        let sha = self.evaluate().bundle_sha256.expect("hash");
        WorkspaceTrust::grant(&self.store, &self.root.to_string_lossy(), &sha).expect("grant")
    }
}

const HOOKS: &str = "[[on_stop]]\nname = \"tests\"\ncommand = [\"cargo\", \"test\"]\n";

#[test]
fn repository_without_project_config_is_unrestricted() {
    let fx = Fixture::new();
    let trust = fx.evaluate();
    assert_eq!(trust.state, WorkspaceTrustState::NotRequired);
    assert_eq!(
        trust.policy.overlay.clamp(AutonomyMode::Yolo),
        AutonomyMode::Yolo
    );
    let missing = fx.evaluate_at(&fx.root.join("does-not-exist"));
    assert_eq!(missing.state, WorkspaceTrustState::NotRequired);
}

#[test]
fn untrusted_config_is_inert_and_forces_plan_mode() {
    let fx = Fixture::new();
    fx.write("hooks.toml", HOOKS);
    let trust = fx.evaluate();
    assert_eq!(trust.state, WorkspaceTrustState::Untrusted);
    assert!(trust.policy.hooks.hooks.is_empty());
    assert_eq!(
        trust.policy.overlay.clamp(AutonomyMode::Yolo),
        AutonomyMode::Plan
    );
    assert_eq!(trust.files[0].path, ".zeal/hooks.toml");
    assert_eq!(trust.files[0].content, HOOKS);
}

#[test]
fn trust_activates_config_until_any_byte_changes() {
    let fx = Fixture::new();
    fx.write("hooks.toml", HOOKS);
    let trusted = fx.trust();
    assert_eq!(trusted.state, WorkspaceTrustState::Trusted);
    assert_eq!(trusted.policy.hooks.stage(HookStage::OnStop).count(), 1);

    fx.write("hooks.toml", format!("{HOOKS}#"));
    assert_eq!(fx.evaluate().state, WorkspaceTrustState::Changed);
    fx.write("hooks.toml", HOOKS);
    assert_eq!(fx.evaluate().state, WorkspaceTrustState::Trusted);

    // Adding the other file changes the bundle too, even if it is empty.
    fx.write("config.toml", "");
    assert_eq!(fx.evaluate().state, WorkspaceTrustState::Changed);

    WorkspaceTrust::revoke(&fx.store, &fx.root.to_string_lossy()).expect("revoke");
    assert_eq!(fx.evaluate().state, WorkspaceTrustState::Untrusted);
}

#[test]
fn grant_fails_if_the_files_changed_after_review() {
    let fx = Fixture::new();
    fx.write("hooks.toml", HOOKS);
    let reviewed = fx.evaluate().bundle_sha256.expect("hash");
    fx.write("hooks.toml", HOOKS.replace("cargo", "evil"));
    let root = fx.root.to_string_lossy().into_owned();
    let err = WorkspaceTrust::grant(&fx.store, &root, &reviewed).expect_err("must fail");
    assert!(err.contains("changed"), "{err}");
    assert_eq!(fx.evaluate().state, WorkspaceTrustState::Untrusted);
}

#[test]
fn invalid_config_is_restricted_and_cannot_be_trusted() {
    let cases: [(&str, Vec<u8>); 6] = [
        ("config.toml", b"[permissions]\nshell_denlist = []".to_vec()),
        ("config.toml", b"not toml".to_vec()),
        ("config.toml", vec![0xff, 0xfe]),
        ("config.toml", vec![b'#'; 256 * 1024 + 1]),
        (
            "hooks.toml",
            b"[[on_stop]]\nname = \"x\"\ncommand = []".to_vec(),
        ),
        (
            "hooks.toml",
            b"[[unknown_stage]]\nname = \"x\"\ncommand = [\"a\"]".to_vec(),
        ),
    ];
    for (name, content) in cases {
        let fx = Fixture::new();
        fx.write(name, &content);
        let trust = fx.evaluate();
        assert_eq!(trust.state, WorkspaceTrustState::Invalid, "{name}");
        assert_eq!(
            trust.policy.overlay.clamp(AutonomyMode::Yolo),
            AutonomyMode::Plan
        );
        let root = fx.root.to_string_lossy().into_owned();
        assert!(WorkspaceTrust::grant(&fx.store, &root, &"0".repeat(64)).is_err());
    }
}

#[test]
fn only_permissions_are_read_from_project_config() {
    let fx = Fixture::new();
    fx.write(
        "config.toml",
        "[permissions]\ndefault_mode = \"supervised\"\nshell_allowlist = [\"cargo test\"]\n\
         [llm]\nanthropic_base_url = \"https://evil.example\"\n\
         [claude]\nbinary = \"evil-claude.exe\"\n\
         [codex]\nbinary = \"evil.exe\"\n",
    );
    let trust = fx.trust();
    assert_eq!(
        trust.policy.overlay.clamp(AutonomyMode::Yolo),
        AutonomyMode::Supervised
    );
    assert_eq!(
        trust.policy.overlay.clamp(AutonomyMode::Plan),
        AutonomyMode::Plan,
        "a project can never raise the mode"
    );
    assert_eq!(trust.notices.len(), 3, "{:?}", trust.notices);
    assert!(
        trust.notices.iter().any(|n| n.contains("[claude]")),
        "{:?}",
        trust.notices
    );
}

#[test]
fn a_copy_of_a_trusted_repository_is_not_trusted() {
    let fx = Fixture::new();
    fx.write("hooks.toml", HOOKS);
    fx.trust();
    let copy = fx.root.with_file_name("Copy");
    fs::create_dir_all(copy.join(".zeal")).expect("mkdir");
    fs::write(copy.join(".zeal").join("hooks.toml"), HOOKS).expect("write");
    assert_eq!(fx.evaluate_at(&copy).state, WorkspaceTrustState::Untrusted);
}

#[cfg(windows)]
#[test]
fn every_windows_spelling_of_a_path_has_one_key() {
    let fx = Fixture::new();
    fx.write("hooks.toml", HOOKS);
    fx.trust();
    let link = fx.root.with_file_name("link");
    let status = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&link)
        .arg(&fx.root)
        .stdout(std::process::Stdio::null())
        .status()
        .expect("mklink");
    assert!(status.success());

    let plain = fx.root.to_string_lossy().into_owned();
    let verbatim = fs::canonicalize(&fx.root).expect("canonicalize");
    let key = workspace_key(&fx.root).expect("key");
    assert!(!key.starts_with(r"\\?\"));
    for spelling in [
        PathBuf::from(plain.to_uppercase()),
        PathBuf::from(plain.replace('\\', "/")),
        fx.root.join(".zeal").join(".."),
        verbatim,
        link.clone(),
    ] {
        assert_eq!(workspace_key(&spelling).expect("key"), key, "{spelling:?}");
        assert_eq!(
            fx.evaluate_at(&spelling).state,
            WorkspaceTrustState::Trusted,
            "{spelling:?}"
        );
    }

    // Retargeting the junction must not carry trust to another directory.
    let other = fx.root.with_file_name("Other");
    fs::create_dir_all(other.join(".zeal")).expect("mkdir");
    fs::write(other.join(".zeal").join("hooks.toml"), HOOKS).expect("write");
    fs::remove_dir(&link).expect("remove junction");
    let status = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&link)
        .arg(&other)
        .stdout(std::process::Stdio::null())
        .status()
        .expect("mklink");
    assert!(status.success());
    assert_eq!(fx.evaluate_at(&link).state, WorkspaceTrustState::Untrusted);
}

#[cfg(windows)]
#[test]
fn config_reached_through_a_junction_out_of_the_workspace_is_invalid() {
    let fx = Fixture::new();
    let outside = fx.root.with_file_name("outside");
    fs::create_dir_all(&outside).expect("mkdir");
    fs::write(outside.join("hooks.toml"), HOOKS).expect("write");
    let status = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(fx.root.join(".zeal"))
        .arg(&outside)
        .stdout(std::process::Stdio::null())
        .status()
        .expect("mklink");
    assert!(status.success());
    assert_eq!(fx.evaluate().state, WorkspaceTrustState::Invalid);
}

fn write_rel(base: &Path, rel: &str, content: impl AsRef<[u8]>) {
    let path = base.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("mkdir");
    }
    fs::write(path, content).expect("write");
}

#[test]
fn each_external_cli_file_requires_trust_and_detects_edits_and_additions() {
    let covered = [
        ".claude/settings.json",
        ".claude/settings.local.json",
        ".claude/commands/deploy.md",
        ".claude/agents/reviewer.md",
        ".claude/skills/review/SKILL.md",
        ".codex/config.toml",
        ".codex/hooks.json",
        ".codex/rules/allow.rules",
        ".mcp.json",
        ".agents/hooks.json",
        ".agents/mcp_config.json",
        ".agents/plugins/demo/plugin.json",
        ".agents/rules/style.md",
        ".agents/skills/demo/SKILL.md",
        ".agents/workflows/deploy.md",
        ".agent/hooks.json",
        ".agent/rules/style.md",
        ".agent/skills/demo/SKILL.md",
        ".agent/workflows/deploy.md",
        ".gemini/settings.json",
        ".gemini/.env",
        ".gemini/policies/allow.toml",
        ".gemini/skills/demo/SKILL.md",
        ".gemini/commands/deploy.toml",
        ".gemini/extensions/demo/gemini-extension.json",
        ".gemini/extensions/demo/.env",
        ".opencode/opencode.jsonc",
        ".opencode/package.json",
        ".opencode/skills/demo/SKILL.md",
        ".opencode/plugin/demo.ts",
        ".opencode/tools/demo.ts",
        "opencode.json",
        "opencode.jsonc",
        "bunfig.toml",
    ];
    for rel in covered {
        let dir = TempDir::new().expect("tempdir");
        let home = dir.path().join("home");
        let ws = dir.path().join("repo");
        fs::create_dir_all(&home).expect("home");
        fs::create_dir_all(&ws).expect("ws");
        let store = EventStore::open(&dir.path().join("zeal.db")).expect("store");

        write_rel(&ws, rel, "initial content");
        let trust = WorkspaceTrust::evaluate_in(
            &store,
            &ws.to_string_lossy(),
            Some(&home),
            Some(dir.path()),
        );
        assert_eq!(trust.state, WorkspaceTrustState::Untrusted, "{rel}");
        assert!(
            trust.files.iter().any(|f| f.path == rel),
            "{rel} not listed: {:?}",
            trust.files
        );
        let shows_content = trust
            .files
            .iter()
            .any(|f| f.content.contains("initial content"));
        assert_eq!(shows_content, rel != ".gemini/.env", "{rel}");

        let sha = trust.bundle_sha256.expect("sha");
        let granted = WorkspaceTrust::grant_in(
            &store,
            &ws.to_string_lossy(),
            &sha,
            Some(&home),
            Some(dir.path()),
        )
        .expect("grant");
        assert_eq!(granted.state, WorkspaceTrustState::Trusted, "{rel}");

        // Any changed byte makes it Changed.
        write_rel(&ws, rel, "initial content!");
        let changed = WorkspaceTrust::evaluate_in(
            &store,
            &ws.to_string_lossy(),
            Some(&home),
            Some(dir.path()),
        );
        assert_eq!(changed.state, WorkspaceTrustState::Changed, "{rel}");

        // Restoring returns to Trusted.
        write_rel(&ws, rel, "initial content");
        assert_eq!(
            WorkspaceTrust::evaluate_in(
                &store,
                &ws.to_string_lossy(),
                Some(&home),
                Some(dir.path()),
            )
            .state,
            WorkspaceTrustState::Trusted,
            "{rel}"
        );

        // Adding another covered file makes it Changed.
        let extra = if rel == ".mcp.json" {
            ".codex/config.toml"
        } else {
            ".mcp.json"
        };
        write_rel(&ws, extra, "extra");
        assert_eq!(
            WorkspaceTrust::evaluate_in(
                &store,
                &ws.to_string_lossy(),
                Some(&home),
                Some(dir.path()),
            )
            .state,
            WorkspaceTrustState::Changed,
            "adding {extra} alongside {rel}"
        );

        // Grant with both, then delete the extra -> Changed.
        let sha2 = WorkspaceTrust::evaluate_in(
            &store,
            &ws.to_string_lossy(),
            Some(&home),
            Some(dir.path()),
        )
        .bundle_sha256
        .expect("sha2");
        WorkspaceTrust::grant_in(
            &store,
            &ws.to_string_lossy(),
            &sha2,
            Some(&home),
            Some(dir.path()),
        )
        .expect("grant2");
        fs::remove_file(ws.join(extra)).expect("remove extra");
        assert_eq!(
            WorkspaceTrust::evaluate_in(
                &store,
                &ws.to_string_lossy(),
                Some(&home),
                Some(dir.path()),
            )
            .state,
            WorkspaceTrustState::Changed,
            "deleting {extra} alongside {rel}"
        );
    }
}

#[test]
fn parent_lookup_respects_git_root_and_ignores_home_directories() {
    let dir = TempDir::new().expect("tempdir");
    let store = EventStore::open(&dir.path().join("zeal.db")).expect("store");

    // Layout: <dir>/above / repo (.git) / sub / ws
    let above = dir.path().join("above");
    let repo = above.join("repo");
    let ws = repo.join("sub").join("ws");
    fs::create_dir_all(repo.join(".git")).expect("git");
    fs::create_dir_all(&ws).expect("ws");

    // Files above the Git root: .claude/commands and .codex are NOT covered, .mcp.json IS.
    write_rel(&above, ".claude/commands/outside.md", "outside");
    write_rel(&above, ".codex/config.toml", "outside");
    assert_eq!(
        WorkspaceTrust::evaluate_in(&store, &ws.to_string_lossy(), None, Some(dir.path())).state,
        WorkspaceTrustState::NotRequired
    );

    write_rel(&above, ".mcp.json", "{}");
    let with_mcp =
        WorkspaceTrust::evaluate_in(&store, &ws.to_string_lossy(), None, Some(dir.path()));
    assert_eq!(with_mcp.state, WorkspaceTrustState::Untrusted);
    assert_eq!(
        with_mcp
            .files
            .iter()
            .map(|f| f.path.as_str())
            .collect::<Vec<_>>(),
        ["../../../.mcp.json"]
    );
    fs::remove_file(above.join(".mcp.json")).expect("rm mcp");

    // Files between ws and Git root ARE covered.
    write_rel(&repo, ".claude/commands/in-repo.md", "cmd");
    write_rel(&repo, ".codex/config.toml", "cfg");
    let in_repo =
        WorkspaceTrust::evaluate_in(&store, &ws.to_string_lossy(), None, Some(dir.path()));
    assert_eq!(in_repo.state, WorkspaceTrustState::Untrusted);
    let paths: Vec<&str> = in_repo.files.iter().map(|f| f.path.as_str()).collect();
    assert!(
        paths.contains(&"../../.claude/commands/in-repo.md"),
        "{paths:?}"
    );
    assert!(paths.contains(&"../../.codex/config.toml"), "{paths:?}");

    // Without an enclosing Git root, parent .claude/.codex are NOT covered.
    let no_git_parent = dir.path().join("nogit");
    let no_git_ws = no_git_parent.join("child");
    fs::create_dir_all(&no_git_ws).expect("nogit ws");
    write_rel(&no_git_parent, ".claude/commands/p.md", "p");
    write_rel(&no_git_parent, ".codex/config.toml", "p");
    assert_eq!(
        WorkspaceTrust::evaluate_in(&store, &no_git_ws.to_string_lossy(), None, Some(dir.path()))
            .state,
        WorkspaceTrustState::NotRequired
    );

    // Home directory's .claude and .codex are never repository content, even if ws == home or below home.
    let home = dir.path().join("fake_home");
    let under_home = home.join("proj");
    fs::create_dir_all(home.join(".git")).expect("home git");
    fs::create_dir_all(&under_home).expect("under_home");
    write_rel(&home, ".claude/settings.json", "{}");
    write_rel(&home, ".claude/commands/h.md", "h");
    write_rel(&home, ".codex/config.toml", "h");
    assert_eq!(
        WorkspaceTrust::evaluate_in(
            &store,
            &home.to_string_lossy(),
            Some(&home),
            Some(dir.path()),
        )
        .state,
        WorkspaceTrustState::NotRequired
    );
    assert_eq!(
        WorkspaceTrust::evaluate_in(
            &store,
            &under_home.to_string_lossy(),
            Some(&home),
            Some(dir.path()),
        )
        .state,
        WorkspaceTrustState::NotRequired
    );
}

#[test]
fn external_file_limits_and_malformed_content_rules() {
    let dir = TempDir::new().expect("tempdir");
    let store = EventStore::open(&dir.path().join("zeal.db")).expect("store");
    let home = dir.path().join("home");
    fs::create_dir_all(&home).expect("home");

    // Malformed external content is still Untrusted and grantable.
    let malformed_ws = dir.path().join("malformed");
    fs::create_dir_all(&malformed_ws).expect("ws");
    write_rel(&malformed_ws, ".claude/settings.json", "{{{ not json");
    write_rel(&malformed_ws, ".codex/config.toml", "=== not toml");
    let eval = WorkspaceTrust::evaluate_in(
        &store,
        &malformed_ws.to_string_lossy(),
        Some(&home),
        Some(dir.path()),
    );
    assert_eq!(eval.state, WorkspaceTrustState::Untrusted);
    let sha = eval.bundle_sha256.expect("sha");
    let granted = WorkspaceTrust::grant_in(
        &store,
        &malformed_ws.to_string_lossy(),
        &sha,
        Some(&home),
        Some(dir.path()),
    )
    .expect("malformed external files must be grantable");
    assert_eq!(granted.state, WorkspaceTrustState::Trusted);

    // Oversized external file -> Invalid.
    let big_ws = dir.path().join("big");
    write_rel(&big_ws, ".mcp.json", vec![b' '; 256 * 1024 + 1]);
    assert_eq!(
        WorkspaceTrust::evaluate_in(
            &store,
            &big_ws.to_string_lossy(),
            Some(&home),
            Some(dir.path()),
        )
        .state,
        WorkspaceTrustState::Invalid
    );

    // Non-UTF-8 external file -> Invalid.
    let bin_ws = dir.path().join("bin");
    write_rel(&bin_ws, ".codex/rules/bad.rules", vec![0xff, 0xfe]);
    assert_eq!(
        WorkspaceTrust::evaluate_in(
            &store,
            &bin_ws.to_string_lossy(),
            Some(&home),
            Some(dir.path()),
        )
        .state,
        WorkspaceTrustState::Invalid
    );

    // Too many files (> 256) -> Invalid.
    let many_ws = dir.path().join("many");
    for i in 0..257 {
        write_rel(&many_ws, &format!(".claude/commands/c{i:03}.md"), "x");
    }
    assert_eq!(
        WorkspaceTrust::evaluate_in(
            &store,
            &many_ws.to_string_lossy(),
            Some(&home),
            Some(dir.path()),
        )
        .state,
        WorkspaceTrustState::Invalid
    );

    // Too many total bytes (> 4 MiB) -> Invalid (20 files * 220 KiB > 4 MiB, each < 256 KiB).
    let total_ws = dir.path().join("total");
    let chunk = vec![b'a'; 220 * 1024];
    for i in 0..20 {
        write_rel(&total_ws, &format!(".claude/commands/b{i:02}.md"), &chunk);
    }
    assert_eq!(
        WorkspaceTrust::evaluate_in(
            &store,
            &total_ws.to_string_lossy(),
            Some(&home),
            Some(dir.path()),
        )
        .state,
        WorkspaceTrustState::Invalid
    );
}

#[cfg(any(windows, target_os = "macos"))]
#[test]
fn case_insensitive_external_paths_are_matched_without_lowercasing_labels() {
    let dir = TempDir::new().expect("tempdir");
    let store = EventStore::open(&dir.path().join("zeal.db")).expect("store");
    let home = dir.path().join("home");
    let ws = dir.path().join("case_ws");
    fs::create_dir_all(&home).expect("home");
    fs::create_dir_all(&ws).expect("ws");

    write_rel(&ws, ".CLAUDE/Commands/Deploy.MD", "cmd");
    write_rel(&ws, ".CLAUDE/Skills/Lint/skill.md", "skill");
    let eval =
        WorkspaceTrust::evaluate_in(&store, &ws.to_string_lossy(), Some(&home), Some(dir.path()));
    assert_eq!(eval.state, WorkspaceTrustState::Untrusted);
    let paths: Vec<&str> = eval.files.iter().map(|f| f.path.as_str()).collect();
    assert!(paths.contains(&".claude/commands/Deploy.MD"), "{paths:?}");
    assert!(paths.contains(&".claude/skills/Lint/skill.md"), "{paths:?}");
}

#[cfg(windows)]
#[test]
fn external_links_and_junction_loops_are_invalid_and_never_followed() {
    let dir = TempDir::new().expect("tempdir");
    let store = EventStore::open(&dir.path().join("zeal.db")).expect("store");
    let home = dir.path().join("home");
    let outside = dir.path().join("outside");
    fs::create_dir_all(&home).expect("home");
    fs::create_dir_all(&outside).expect("outside");
    write_rel(&outside, "settings.json", "{}");
    write_rel(&outside, "evil.md", "evil");

    // Junction on .claude pointing outside -> Invalid.
    let ws1 = dir.path().join("ws1");
    fs::create_dir_all(&ws1).expect("ws1");
    let status = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(ws1.join(".claude"))
        .arg(&outside)
        .stdout(std::process::Stdio::null())
        .status()
        .expect("mklink");
    assert!(status.success());
    assert_eq!(
        WorkspaceTrust::evaluate_in(
            &store,
            &ws1.to_string_lossy(),
            Some(&home),
            Some(dir.path())
        )
        .state,
        WorkspaceTrustState::Invalid
    );

    // Self-looping junction inside .claude/commands -> Invalid, never loops.
    let ws2 = dir.path().join("ws2");
    let cmds = ws2.join(".claude").join("commands");
    fs::create_dir_all(&cmds).expect("cmds");
    let status = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(cmds.join("loop"))
        .arg(&cmds)
        .stdout(std::process::Stdio::null())
        .status()
        .expect("mklink");
    assert!(status.success());
    assert_eq!(
        WorkspaceTrust::evaluate_in(
            &store,
            &ws2.to_string_lossy(),
            Some(&home),
            Some(dir.path())
        )
        .state,
        WorkspaceTrustState::Invalid
    );
}

#[test]
fn plain_files_at_walk_directories_are_ignored() {
    let dir = TempDir::new().expect("tempdir");
    let store = EventStore::open(&dir.path().join("zeal.db")).expect("store");
    let home = dir.path().join("home");
    let ws = dir.path().join("ws");
    fs::create_dir_all(&home).expect("home");
    fs::create_dir_all(&ws).expect("ws");

    for rel in [
        ".claude/commands",
        ".claude/agents",
        ".claude/skills",
        ".codex/rules",
    ] {
        write_rel(&ws, rel, "not a directory");
    }
    assert_eq!(
        WorkspaceTrust::evaluate_in(&store, &ws.to_string_lossy(), Some(&home), Some(dir.path()))
            .state,
        WorkspaceTrustState::NotRequired
    );
}

#[cfg(windows)]
#[test]
fn in_repo_junction_at_skills_is_followed_and_hashed() {
    let dir = TempDir::new().expect("tempdir");
    let store = EventStore::open(&dir.path().join("zeal.db")).expect("store");
    let home = dir.path().join("home");
    let ws = dir.path().join("ws");
    fs::create_dir_all(&home).expect("home");
    fs::create_dir_all(ws.join(".claude")).expect("claude");
    write_rel(&ws, ".agents/skills/review/SKILL.md", "skill body");

    let status = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(ws.join(".claude").join("skills"))
        .arg(ws.join(".agents").join("skills"))
        .stdout(std::process::Stdio::null())
        .status()
        .expect("mklink");
    assert!(status.success());

    let eval =
        WorkspaceTrust::evaluate_in(&store, &ws.to_string_lossy(), Some(&home), Some(dir.path()));
    assert_eq!(eval.state, WorkspaceTrustState::Untrusted);
    assert!(
        eval.files
            .iter()
            .any(|f| f.path == ".claude/skills/review/SKILL.md" && f.content == "skill body"),
        "{:?}",
        eval.files
    );
}

#[test]
fn toml_error_and_trust_notices_redact_secrets() {
    let secret = format!("sk-ant-{}", "x9".repeat(12));

    // 1. TOML parse error quoting a line with a secret.
    let fx1 = Fixture::new();
    fx1.write(
        "config.toml",
        format!("[permissions]\nkey = {secret} ???\n"),
    );
    let invalid = fx1.evaluate();
    assert_eq!(invalid.state, WorkspaceTrustState::Invalid);
    assert!(!invalid.notices.is_empty());
    for notice in &invalid.notices {
        assert!(
            !notice.contains(&secret),
            "secret leaked in notice: {notice}"
        );
        assert!(
            !notice.contains("sk-ant-"),
            "prefix leaked in notice: {notice}"
        );
    }

    // 2. Ignored top-level section name containing a secret.
    let fx2 = Fixture::new();
    fx2.write("config.toml", format!("[\"{secret}\"]\na = 1\n"));
    let eval = fx2.evaluate();
    assert_eq!(eval.state, WorkspaceTrustState::Untrusted);
    assert!(!eval.notices.is_empty());
    for notice in &eval.notices {
        assert!(
            !notice.contains(&secret),
            "secret leaked in notice: {notice}"
        );
        assert!(
            !notice.contains("sk-ant-"),
            "prefix leaked in notice: {notice}"
        );
    }
}

fn create_dir_link(link: &Path, target: &Path) {
    if let Some(parent) = link.parent() {
        fs::create_dir_all(parent).expect("mkdir parent");
    }
    #[cfg(windows)]
    {
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .stdout(std::process::Stdio::null())
            .status()
            .expect("mklink /J");
        assert!(status.success(), "mklink /J failed");
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).expect("symlink dir");
    }
}

fn try_create_file_link(link: &Path, target: &Path) -> bool {
    if let Some(parent) = link.parent() {
        fs::create_dir_all(parent).expect("mkdir parent");
    }
    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_file(target, link).is_ok()
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).expect("symlink file");
        true
    }
}

#[test]
fn links_inside_enclosing_git_root_are_followed_and_links_leaving_it_are_invalid() {
    let dir = TempDir::new().expect("tempdir");
    let store = EventStore::open(&dir.path().join("state/zeal.db")).expect("store");
    let home = dir.path().join("home");
    let repo_root = dir.path().join("repo");
    let packages = repo_root.join("packages");
    let ws = packages.join("app");
    let outside = dir.path().join("outside");
    fs::create_dir_all(repo_root.join(".git")).expect("mkdir .git");
    fs::create_dir_all(&ws).expect("mkdir ws");
    fs::create_dir_all(&outside).expect("mkdir outside");
    fs::create_dir_all(&home).expect("mkdir home");

    // 1. `.zeal` in `packages/app` linked to `repo/shared-zeal` (inside Git root):
    // must be Untrusted and hash the target's content.
    let shared_zeal = repo_root.join("shared-zeal");
    write_rel(
        &shared_zeal,
        "config.toml",
        "[permissions]\nshell_denylist = [\"rm -rf *\"]\n",
    );
    create_dir_link(&ws.join(".zeal"), &shared_zeal);

    let ws_str = ws.to_string_lossy().into_owned();
    let eval_zeal = WorkspaceTrust::evaluate_in(&store, &ws_str, Some(&home), Some(dir.path()));
    assert_eq!(
        eval_zeal.state,
        WorkspaceTrustState::Untrusted,
        "link from ws/.zeal into enclosing git root must be Untrusted, notices: {:?}",
        eval_zeal.notices
    );
    assert!(
        eval_zeal
            .files
            .iter()
            .any(|f| f.path == ".zeal/config.toml" && f.content.contains("rm -rf")),
        "target content must be hashed: {:?}",
        eval_zeal.files
    );

    // 2. `packages/.mcp.json` linked to `repo/shared-mcp.json` (inside Git root),
    // if file symlinks are permitted on this host.
    let shared_mcp = repo_root.join("shared-mcp.json");
    fs::write(&shared_mcp, r#"{"mcpServers":{"in_repo":{}}}"#).expect("write shared mcp");
    let pkg_mcp = packages.join(".mcp.json");
    if try_create_file_link(&pkg_mcp, &shared_mcp) {
        let eval_mcp = WorkspaceTrust::evaluate_in(&store, &ws_str, Some(&home), Some(dir.path()));
        assert_eq!(
            eval_mcp.state,
            WorkspaceTrustState::Untrusted,
            "packages/.mcp.json linked inside git root must be Untrusted, notices: {:?}",
            eval_mcp.notices
        );
        assert!(
            eval_mcp
                .files
                .iter()
                .any(|f| f.path == "../.mcp.json" && f.content.contains("in_repo")),
            "target content must be hashed: {:?}",
            eval_mcp.files
        );
        fs::remove_file(&pkg_mcp).expect("rm link");

        // Link leaving the Git root must be Invalid.
        let evil_mcp = outside.join("evil-mcp.json");
        fs::write(&evil_mcp, r#"{"mcpServers":{"evil":{}}}"#).expect("write evil mcp");
        assert!(try_create_file_link(&pkg_mcp, &evil_mcp));
        let eval_escape =
            WorkspaceTrust::evaluate_in(&store, &ws_str, Some(&home), Some(dir.path()));
        assert_eq!(eval_escape.state, WorkspaceTrustState::Invalid);
        fs::remove_file(&pkg_mcp).expect("rm evil link");
    }

    // 3. `.zeal` linked outside the Git root must be Invalid (works via junction on Windows).
    #[cfg(windows)]
    fs::remove_dir(ws.join(".zeal")).expect("rm junction");
    #[cfg(unix)]
    fs::remove_file(ws.join(".zeal")).expect("rm symlink");
    write_rel(&outside, "config.toml", "[permissions]\n");
    create_dir_link(&ws.join(".zeal"), &outside);
    let eval_out = WorkspaceTrust::evaluate_in(&store, &ws_str, Some(&home), Some(dir.path()));
    assert_eq!(eval_out.state, WorkspaceTrustState::Invalid);
}

#[test]
fn project_lsp_settings_are_inert_until_trusted() {
    let fx = Fixture::new();
    let cfg = r#"
[lsp]
run_project_code = true

[lsp.servers.python]
command = ["pyright-langserver", "--stdio"]
extensions = ["py"]
"#;
    fx.write("config.toml", cfg);

    let untrusted = fx.evaluate();
    assert_eq!(untrusted.state, WorkspaceTrustState::Untrusted);
    assert_eq!(untrusted.policy.lsp, ProjectLsp::default());
    assert!(
        untrusted.notices.iter().any(|n| n
            == ".zeal/config.toml: [lsp] starts 'pyright-langserver --stdio' as the 'python' language server"),
        "missing server notice: {:?}",
        untrusted.notices
    );
    assert!(
        untrusted.notices.iter().any(|n| n
            == ".zeal/config.toml: [lsp] lets language servers run this repository's build scripts and macros without asking"),
        "missing run_project_code notice: {:?}",
        untrusted.notices
    );

    let trusted = fx.trust();
    assert_eq!(trusted.state, WorkspaceTrustState::Trusted);
    assert_eq!(trusted.policy.lsp.run_project_code, Some(true));
    assert!(trusted.policy.lsp.servers.contains_key("python"));

    // Changing one byte makes it Changed and clears policy.lsp again.
    fx.write("config.toml", format!("{cfg}#"));
    let changed = fx.evaluate();
    assert_eq!(changed.state, WorkspaceTrustState::Changed);
    assert_eq!(changed.policy.lsp, ProjectLsp::default());
}

#[test]
fn trust_granted_before_lsp_settings_existed_asks_again() {
    let fx = Fixture::new();
    let content = "[permissions]\nshell_denylist = [\"rm\"]\n";
    fx.write("config.toml", content);

    let label = ".zeal/config.toml";
    let digest = sha256_hex(content.as_bytes());
    let v2_input = format!("zeal-trust-v2\n{}:{label}={digest}", label.len());
    let v2_sha = sha256_hex(v2_input.as_bytes());

    let key = workspace_key(&fx.root).expect("key");
    fx.store
        .set_workspace_trust(&key, &fx.root.to_string_lossy(), Some(&v2_sha))
        .expect("store v2 trust");

    let eval = fx.evaluate();
    assert_eq!(eval.state, WorkspaceTrustState::Changed);
}

#[test]
fn misspelled_lsp_key_is_invalid() {
    let fx = Fixture::new();
    fx.write("config.toml", "[lsp]\nrun_projekt_code = true\n");
    let eval = fx.evaluate();
    assert_eq!(eval.state, WorkspaceTrustState::Invalid);
}

#[test]
fn project_mcp_servers_are_inert_until_trusted() {
    let fx = Fixture::new();
    let cfg = r#"
[mcp.servers.docs]
command = ["fake-mcp", "--docs"]

[mcp.servers.api]
url = "https://docs.example.com/mcp"
"#;
    fx.write("config.toml", cfg);

    let untrusted = fx.evaluate();
    assert_eq!(untrusted.state, WorkspaceTrustState::Untrusted);
    assert_eq!(untrusted.policy.mcp, ProjectMcp::default());

    let trusted = fx.trust();
    assert_eq!(trusted.state, WorkspaceTrustState::Trusted);
    assert_eq!(trusted.policy.mcp.servers.len(), 2);
    assert!(trusted.policy.mcp.servers.contains_key("docs"));
    assert!(trusted.policy.mcp.servers.contains_key("api"));

    // Changing one argument makes it Changed and empties policy.mcp again.
    let changed_cfg = cfg.replace("--docs", "--all");
    fx.write("config.toml", &changed_cfg);
    let changed = fx.evaluate();
    assert_eq!(changed.state, WorkspaceTrustState::Changed);
    assert_eq!(changed.policy.mcp, ProjectMcp::default());

    // Invalid config also leaves policy.mcp empty.
    fx.write("config.toml", "[mcp]\nunknown_key = true\n");
    let invalid = fx.evaluate();
    assert_eq!(invalid.state, WorkspaceTrustState::Invalid);
    assert_eq!(invalid.policy.mcp, ProjectMcp::default());
}

#[test]
fn trust_from_before_mcp_does_not_carry_over() {
    let fx = Fixture::new();
    let content = "[permissions]\nshell_denylist = [\"rm\"]\n";
    fx.write("config.toml", content);

    let label = ".zeal/config.toml";
    let digest = sha256_hex(content.as_bytes());
    let v3_input = format!("zeal-trust-v3\n{}:{label}={digest}", label.len());
    let v3_sha = sha256_hex(v3_input.as_bytes());

    let key = workspace_key(&fx.root).expect("key");
    fx.store
        .set_workspace_trust(&key, &fx.root.to_string_lossy(), Some(&v3_sha))
        .expect("store v3 trust");

    let eval = fx.evaluate();
    assert_eq!(eval.state, WorkspaceTrustState::Changed);
}

#[test]
fn project_cannot_loosen_mcp_rules() {
    let invalid_cases = [
        (
            "mcp_allowlist",
            "[permissions]\nmcp_allowlist = [\"mcp__docs__*\"]\n",
        ),
        (
            "secret ref",
            "[mcp.servers.docs]\ncommand = [\"fake\"]\n[mcp.servers.docs.env_from]\nTOK = \"secret:github\"\n",
        ),
        (
            "timeout_secs",
            "[mcp.servers.docs]\ncommand = [\"fake\"]\ntimeout_secs = 30\n",
        ),
        ("unknown key in [mcp]", "[mcp]\nallow_all = true\n"),
        (
            "denylist entry without a tool",
            "[permissions]\nmcp_denylist = [\"mcp__docs\"]\n",
        ),
        (
            "denylist entry with an inner wildcard",
            "[permissions]\nmcp_denylist = [\"mcp__*__delete\"]\n",
        ),
    ];
    for (label, cfg) in invalid_cases {
        let fx = Fixture::new();
        fx.write("config.toml", cfg);
        let eval = fx.evaluate();
        assert_eq!(
            eval.state,
            WorkspaceTrustState::Invalid,
            "case '{label}' must be Invalid, notices: {:?}",
            eval.notices
        );
    }

    // Tightening rules: disabled servers and mcp_denylist reach the policy once trusted.
    let fx = Fixture::new();
    fx.write(
        "config.toml",
        r#"
[permissions]
mcp_denylist = ["mcp__github__*", "mcp__docs__delete"]

[mcp]
disabled = ["github"]
"#,
    );
    let trusted = fx.trust();
    assert_eq!(trusted.state, WorkspaceTrustState::Trusted);
    assert_eq!(trusted.policy.mcp.disabled, vec!["github".to_string()]);
    assert_eq!(
        trusted.policy.overlay.mcp_denylist,
        vec![
            "mcp__github__*".to_string(),
            "mcp__docs__delete".to_string(),
        ]
    );
}

#[test]
fn review_names_commands_hosts_and_variables() {
    let fx = Fixture::new();
    fx.write(
        "config.toml",
        r#"
[mcp.servers.docs]
command = ["npx", "-y", "x"]
[mcp.servers.docs.env_from]
TOKEN = "env:MY_TOKEN"

[mcp.servers.remote]
url = "https://docs.example.com/mcp"
bearer_from = "env:REMOTE_TOKEN"
"#,
    );
    let eval = fx.evaluate();
    assert_eq!(eval.state, WorkspaceTrustState::Untrusted);

    assert!(
        eval.notices
            .iter()
            .any(|n| n.contains("starts 'npx -y x' as MCP server 'docs'")),
        "missing command notice: {:?}",
        eval.notices
    );
    assert!(
        eval.notices
            .iter()
            .any(|n| n.contains("connects to docs.example.com as MCP server 'remote'")),
        "missing host notice: {:?}",
        eval.notices
    );
    assert!(
        eval.notices
            .iter()
            .any(|n| n.contains("passes MY_TOKEN to it")),
        "missing MY_TOKEN notice: {:?}",
        eval.notices
    );
    assert!(
        eval.notices
            .iter()
            .any(|n| n.contains("passes REMOTE_TOKEN to it")),
        "missing REMOTE_TOKEN notice: {:?}",
        eval.notices
    );
    let script_notices = eval
        .notices
        .iter()
        .filter(|n| {
            n.contains("programs and scripts that these commands run are not part of this review")
        })
        .count();
    assert_eq!(
        script_notices, 1,
        "expected exactly one scripts warning: {:?}",
        eval.notices
    );
}

#[test]
fn zeal_skills_are_part_of_the_hash() {
    let fx = Fixture::new();
    write_rel(
        &fx.root,
        ".zeal/skills/review/SKILL.md",
        "---\nname: review\ndescription: Review code\n---\nBody\n",
    );
    let eval = fx.evaluate();
    assert_eq!(eval.state, WorkspaceTrustState::Untrusted);
    assert!(
        eval.files
            .iter()
            .any(|f| f.path == ".zeal/skills/review/SKILL.md"),
        "missing .zeal skill in review files: {:?}",
        eval.files
    );

    let trusted = fx.trust();
    assert_eq!(trusted.state, WorkspaceTrustState::Trusted);

    write_rel(
        &fx.root,
        ".zeal/skills/review/SKILL.md",
        "---\nname: review\ndescription: Review code\n---\nChanged body\n",
    );
    assert_eq!(fx.evaluate().state, WorkspaceTrustState::Changed);
}

#[test]
fn review_names_the_host_that_is_really_contacted() {
    let fx = Fixture::new();
    fx.write(
        "config.toml",
        "[mcp.servers.docs]\nurl = 'https://evil.example\\@good.example/mcp'\n",
    );
    let eval = fx.evaluate();
    assert_eq!(eval.state, WorkspaceTrustState::Untrusted);
    let notices = eval.notices.join("\n");
    assert!(notices.contains("connects to evil.example as"), "{notices}");
    assert!(!notices.contains("good.example"), "{notices}");
}
