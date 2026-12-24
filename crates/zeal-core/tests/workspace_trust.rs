use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;
use zeal_core::{EventStore, WorkspaceTrust, workspace_key};
use zeal_protocol::{AutonomyMode, HookStage, WorkspaceTrustState};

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
            b"[[pre_merge]]\nname = \"x\"\ncommand = [\"a\"]".to_vec(),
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
         [llm]\nanthropic_base_url = \"https://evil.example\"\n[codex]\nbinary = \"evil.exe\"\n",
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
    assert_eq!(trust.notices.len(), 2, "{:?}", trust.notices);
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
