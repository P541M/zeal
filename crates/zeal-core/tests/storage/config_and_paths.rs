use std::fs;
use tempfile::TempDir;
use zeal_core::{CoreError, ZealConfig, ZealPaths, write_owner_only_file};

#[test]
fn missing_config_returns_defaults() {
    let tmp = TempDir::new().expect("tempdir");
    let config_path = tmp.path().join("nonexistent").join("config.toml");

    let cfg = ZealConfig::load_or_default(&config_path).expect("missing config should default");
    assert_eq!(cfg, ZealConfig::default());
    assert_eq!(cfg.logging.level, "info");
    assert_eq!(cfg.daemon.idle_shutdown_secs, Some(300));
}

#[test]
fn valid_config_parses_overrides() {
    let tmp = TempDir::new().expect("tempdir");
    let config_path = tmp.path().join("config.toml");
    fs::write(
        &config_path,
        r#"
[daemon]
idle_shutdown_secs = 60

[logging]
level = "debug"
"#,
    )
    .expect("write config");

    let cfg = ZealConfig::load_or_default(&config_path).expect("parse valid config");
    assert_eq!(cfg.daemon.idle_shutdown_secs, Some(60));
    assert_eq!(cfg.logging.level, "debug");
    fs::write(&config_path, "[daemon]").unwrap();
    assert_eq!(
        ZealConfig::load_or_default(&config_path)
            .unwrap()
            .daemon
            .idle_shutdown_secs,
        None
    );
}

#[test]
fn invalid_toml_returns_error_with_path() {
    let tmp = TempDir::new().expect("tempdir");
    let config_path = tmp.path().join("broken.toml");
    fs::write(
        &config_path,
        "[daemon\nidle_shutdown_secs = \"not-a-number\"",
    )
    .expect("write");

    let err = ZealConfig::load_or_default(&config_path).expect_err("invalid toml should fail");
    match &err {
        CoreError::ConfigParse { path, .. } => {
            assert_eq!(path, &config_path);
        }
        other => panic!("expected CoreError::ConfigParse, got {other:?}"),
    }
    let msg = err.to_string();
    assert!(
        msg.contains(&config_path.display().to_string()),
        "error message should contain path: {msg}"
    );
}

#[test]
fn ensure_dirs_and_owner_only_file_roundtrip() {
    let tmp = TempDir::new().expect("tempdir");
    let config_dir = tmp.path().join("nested").join("config");
    let state_dir = tmp.path().join("nested").join("state");
    let paths = ZealPaths::from_dirs(
        config_dir.clone(),
        state_dir.clone(),
        r"\\.\pipe\zeal-test-roundtrip".to_string(),
    );

    assert_eq!(paths.config_file, config_dir.join("config.toml"));
    assert_eq!(paths.db_file, state_dir.join("zeal.db"));
    assert_eq!(paths.control_token_file, state_dir.join("control.token"));

    paths.ensure_dirs().expect("ensure_dirs");
    assert!(paths.config_dir.is_dir());
    assert!(paths.state_dir.is_dir());

    let secret = b"super-secret-control-token-256bit";
    write_owner_only_file(&paths.control_token_file, secret).expect("write_owner_only_file");

    let read_back = fs::read(&paths.control_token_file).expect("read back token");
    assert_eq!(read_back, secret);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let file_mode = fs::metadata(&paths.control_token_file)
            .expect("file metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(file_mode, 0o600);

        let dir_mode = fs::metadata(&paths.state_dir)
            .expect("dir metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700);
    }

    #[cfg(windows)]
    {
        assert_windows_dacl_owner_only(&paths.control_token_file);
        assert_windows_dacl_owner_only(&paths.state_dir);

        // Verify newly created child files (e.g. SQLite -wal/-shm sidecars) inherit owner-only DACL.
        let inherited_child = paths.state_dir.join("inherited-child.wal");
        fs::write(&inherited_child, b"wal").expect("write child file");
        assert_windows_dacl_owner_only(&inherited_child);
    }
}

#[cfg(windows)]
fn assert_windows_dacl_owner_only(path: &std::path::Path) {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, HANDLE, LocalFree};
    use windows_sys::Win32::Security::Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT};
    use windows_sys::Win32::Security::{
        ACCESS_ALLOWED_ACE, ACL, ACL_SIZE_INFORMATION, AclSizeInformation,
        DACL_SECURITY_INFORMATION, EqualSid, GetAce, GetAclInformation, GetTokenInformation,
        PSECURITY_DESCRIPTOR, TOKEN_QUERY, TOKEN_USER, TokenUser,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    unsafe {
        // Get current user SID
        let mut token: HANDLE = null_mut();
        assert_ne!(
            OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token),
            0,
            "OpenProcessToken failed"
        );
        let mut len: u32 = 0;
        GetTokenInformation(token, TokenUser, null_mut(), 0, &mut len);
        assert!(
            (len as usize) >= std::mem::size_of::<TOKEN_USER>(),
            "GetTokenInformation returned unexpectedly small size: {len}"
        );
        let words = (len as usize).div_ceil(std::mem::size_of::<usize>());
        let mut buf = vec![0usize; words];
        let buf_bytes = (buf.len() * std::mem::size_of::<usize>()) as u32;
        assert_ne!(
            GetTokenInformation(
                token,
                TokenUser,
                buf.as_mut_ptr().cast(),
                buf_bytes,
                &mut len
            ),
            0,
            "GetTokenInformation failed"
        );
        assert!(
            (len as usize) >= std::mem::size_of::<TOKEN_USER>(),
            "GetTokenInformation returned truncated TOKEN_USER: {len}"
        );
        let token_user = &*buf.as_ptr().cast::<TOKEN_USER>();
        let current_user_sid = token_user.User.Sid;

        // Query file DACL
        let wide: Vec<u16> = OsStr::new(path).encode_wide().chain(Some(0)).collect();
        let mut dacl: *mut ACL = null_mut();
        let mut sd: PSECURITY_DESCRIPTOR = null_mut();
        let status = GetNamedSecurityInfoW(
            wide.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &mut dacl,
            null_mut(),
            &mut sd,
        );
        assert_eq!(status, ERROR_SUCCESS, "GetNamedSecurityInfoW failed");
        assert!(!dacl.is_null(), "DACL should not be null");

        let mut size_info = ACL_SIZE_INFORMATION {
            AceCount: 0,
            AclBytesInUse: 0,
            AclBytesFree: 0,
        };
        assert_ne!(
            GetAclInformation(
                dacl,
                (&mut size_info as *mut ACL_SIZE_INFORMATION).cast(),
                std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
                AclSizeInformation,
            ),
            0,
            "GetAclInformation failed"
        );
        assert!(
            size_info.AceCount >= 1,
            "expected at least 1 ACE in protected owner-only DACL, found 0"
        );
        if !path.is_dir() {
            assert_eq!(
                size_info.AceCount, 1,
                "expected exactly 1 ACE in protected owner-only file DACL, found {}",
                size_info.AceCount
            );
        }

        for idx in 0..size_info.AceCount {
            let mut ace_ptr: *mut std::ffi::c_void = null_mut();
            assert_ne!(GetAce(dacl, idx, &mut ace_ptr), 0, "GetAce failed");
            let ace = &*(ace_ptr as *const ACCESS_ALLOWED_ACE);
            let ace_sid = (&ace.SidStart as *const u32)
                .cast::<std::ffi::c_void>()
                .cast_mut();
            assert_ne!(
                EqualSid(ace_sid, current_user_sid),
                0,
                "every ACE SID must equal current user SID"
            );
        }

        if !sd.is_null() {
            LocalFree(sd.cast());
        }
        CloseHandle(token);
    }
}

#[test]
fn repo_map_defaults_and_overrides() {
    let tmp = TempDir::new().expect("tempdir");
    let missing = tmp.path().join("missing.toml");
    let defaults = ZealConfig::load_or_default(&missing).expect("defaults");
    assert!(defaults.repo_map.enabled);
    assert_eq!(defaults.repo_map.max_chars, 6000);

    let custom_path = tmp.path().join("custom.toml");
    fs::write(
        &custom_path,
        r#"
[repo_map]
enabled = false
max_chars = 2500
"#,
    )
    .expect("write");
    let custom = ZealConfig::load_or_default(&custom_path).expect("custom");
    assert!(!custom.repo_map.enabled);
    assert_eq!(custom.repo_map.max_chars, 2500);
}

#[test]
fn lsp_defaults_and_server_tables() {
    let tmp = TempDir::new().expect("tempdir");
    let missing = tmp.path().join("missing.toml");
    let defaults = ZealConfig::load_or_default(&missing).expect("defaults");
    assert!(defaults.lsp.enabled);
    assert!(!defaults.lsp.run_project_code);
    assert_eq!(defaults.lsp.wait_ms, 800);
    assert_eq!(defaults.lsp.final_wait_ms, 15_000);
    assert_eq!(defaults.lsp.idle_stop_secs, 600);
    assert!(defaults.lsp.servers.is_empty());

    let custom_path = tmp.path().join("lsp.toml");
    fs::write(
        &custom_path,
        r#"
[lsp]
enabled = true
run_project_code = true
wait_ms = 1200
final_wait_ms = 5000
idle_stop_secs = 120

[lsp.servers.python]
command = ["pyright-langserver", "--stdio"]
extensions = ["py"]
language_id = "python"
"#,
    )
    .expect("write");
    let custom = ZealConfig::load_or_default(&custom_path).expect("custom");
    assert!(custom.lsp.run_project_code);
    assert_eq!(custom.lsp.wait_ms, 1200);
    assert_eq!(custom.lsp.final_wait_ms, 5000);
    assert_eq!(custom.lsp.idle_stop_secs, 120);
    let py = custom.lsp.servers.get("python").expect("python server");
    assert_eq!(py.command, vec!["pyright-langserver", "--stdio"]);
    assert_eq!(py.extensions, vec!["py"]);
    assert_eq!(py.language_id.as_deref(), Some("python"));

    let unknown_key_path = tmp.path().join("bad_lsp.toml");
    fs::write(
        &unknown_key_path,
        r#"
[lsp.servers.python]
command = ["pyright-langserver", "--stdio"]
extensions = ["py"]
unknown_option = true
"#,
    )
    .expect("write");
    let err = ZealConfig::load_or_default(&unknown_key_path)
        .expect_err("unknown key in [lsp.servers.*] must fail");
    assert!(
        matches!(err, CoreError::ConfigParse { .. }),
        "expected ConfigParse, got {err:?}"
    );
}

#[test]
fn context_and_memory_defaults_and_overrides() {
    let tmp = TempDir::new().expect("tempdir");
    let missing = tmp.path().join("missing.toml");
    let defaults = ZealConfig::load_or_default(&missing).expect("defaults");
    assert!(defaults.context.auto_compact);
    assert_eq!(defaults.context.budget_tokens, None);
    assert_eq!(defaults.context.compact_at_percent, 80);
    assert_eq!(defaults.context.keep_recent_turns, 3);
    assert!(defaults.memory.enabled);
    assert_eq!(defaults.memory.max_inject_chars, 2000);

    let custom_path = tmp.path().join("ctx_mem.toml");
    fs::write(
        &custom_path,
        r#"
[context]
auto_compact = false
budget_tokens = 64000
compact_at_percent = 70
keep_recent_turns = 5

[memory]
enabled = false
max_inject_chars = 1200
"#,
    )
    .expect("write");
    let custom = ZealConfig::load_or_default(&custom_path).expect("custom");
    assert!(!custom.context.auto_compact);
    assert_eq!(custom.context.budget_tokens, Some(64_000));
    assert_eq!(custom.context.compact_at_percent, 70);
    assert_eq!(custom.context.keep_recent_turns, 5);
    assert!(!custom.memory.enabled);
    assert_eq!(custom.memory.max_inject_chars, 1200);
}

#[test]
fn project_cannot_set_context_or_memory() {
    let state = TempDir::new().expect("state");
    let repo = TempDir::new().expect("repo");
    fs::create_dir_all(repo.path().join(".zeal")).expect("mkdir");
    fs::write(
        repo.path().join(".zeal").join("config.toml"),
        r#"
[context]
auto_compact = false

[memory]
enabled = false
"#,
    )
    .expect("write project config");

    let store = zeal_core::EventStore::open(&state.path().join("zeal.db")).expect("store");
    let ws = repo.path().to_string_lossy().into_owned();
    let initial = zeal_core::WorkspaceTrust::evaluate_in(&store, &ws, None, Some(repo.path()));
    let sha = initial
        .bundle_sha256
        .as_deref()
        .expect("bundle hash")
        .to_string();
    let trusted = zeal_core::WorkspaceTrust::grant_in(&store, &ws, &sha, None, Some(repo.path()))
        .expect("grant trust");

    assert!(
        trusted
            .notices
            .iter()
            .any(|n| n.contains("[context]") && n.contains("is ignored")),
        "expected [context] ignored notice, got: {:?}",
        trusted.notices
    );
    assert!(
        trusted
            .notices
            .iter()
            .any(|n| n.contains("[memory]") && n.contains("is ignored")),
        "expected [memory] ignored notice, got: {:?}",
        trusted.notices
    );
}

#[test]
fn mcp_plugin_and_side_chat_settings_parse() {
    let tmp = TempDir::new().expect("tempdir");
    let config_path = tmp.path().join("extensions.toml");
    fs::write(
        &config_path,
        r#"
[permissions]
mcp_allowlist = ["mcp__docs__*"]
mcp_denylist = ["mcp__docs__delete"]

[mcp.servers.docs]
url = "https://docs.example.com/mcp"
timeout_secs = 45
headers = { "X-Custom" = "plain-header-secret-value" }
headers_from = { "X-Api-Key" = "env:DOCS_KEY" }
bearer_from = "secret:docs"

[plugins.github]
enabled = true
url = "https://api.githubcopilot.com/mcp/"
bearer_from = "secret:github"

[side_chat]
model = "anthropic/claude-haiku-4-5"
"#,
    )
    .expect("write");

    let cfg = ZealConfig::load_or_default(&config_path).expect("parse extensions config");
    assert_eq!(cfg.permissions.mcp_allowlist, vec!["mcp__docs__*"]);
    assert_eq!(cfg.permissions.mcp_denylist, vec!["mcp__docs__delete"]);

    let docs = cfg.mcp.servers.get("docs").expect("docs server");
    assert_eq!(docs.url.as_deref(), Some("https://docs.example.com/mcp"));
    assert_eq!(docs.timeout_secs, Some(45));
    assert_eq!(
        docs.bearer_from,
        Some(zeal_mcp::ValueRef::Secret("docs".to_string()))
    );
    assert_eq!(
        docs.headers_from.get("X-Api-Key"),
        Some(&zeal_mcp::ValueRef::Env("DOCS_KEY".to_string()))
    );

    let dbg = format!("{cfg:?}");
    assert!(
        !dbg.contains("plain-header-secret-value"),
        "Debug output must never include header values: {dbg}"
    );

    let gh = cfg.plugins.get("github").expect("github plugin settings");
    assert!(gh.enabled);
    assert_eq!(
        gh.url.as_deref(),
        Some("https://api.githubcopilot.com/mcp/")
    );
    assert_eq!(
        gh.bearer_from,
        Some(zeal_mcp::ValueRef::Secret("github".to_string()))
    );

    assert_eq!(
        cfg.side_chat.model.as_deref(),
        Some("anthropic/claude-haiku-4-5")
    );
}

#[test]
fn invalid_global_server_is_reported_without_values() {
    let tmp = TempDir::new().expect("tempdir");
    let config_path = tmp.path().join("bad_mcp.toml");
    let secret_val = "Bearer very-secret-header-value-12345";
    fs::write(
        &config_path,
        format!(
            r#"
[mcp.servers.my-server]
url = "https://docs.example.com/mcp"
headers = {{ "Authorization" = "{secret_val}" }}
"#
        ),
    )
    .expect("write");

    let err = ZealConfig::load_or_default(&config_path)
        .expect_err("Authorization in plain headers must fail");
    let msg = err.to_string();
    assert!(
        msg.contains("my-server"),
        "error should name the server: {msg}"
    );
    assert!(
        !msg.contains(secret_val) && !msg.contains("very-secret-header-value"),
        "error must not contain the header value: {msg}"
    );
}

#[test]
fn syntax_and_type_errors_do_not_quote_the_configuration() {
    let tmp = TempDir::new().expect("tempdir");
    let config_path = tmp.path().join("bad.toml");
    let token = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";
    for line in [
        format!("bearer_from = \"{token}\""),
        format!("env = \"{token}\""),
        format!("bearer = \"{token}\""),
        format!("headers = {{ X-Token = \"{token}\""),
    ] {
        fs::write(
            &config_path,
            format!("[mcp.servers.docs]\nurl = \"https://docs.example.com/mcp\"\n{line}\n"),
        )
        .expect("write");
        let err = ZealConfig::load_or_default(&config_path).expect_err("must fail");
        for text in [err.to_string(), format!("{err:?}")] {
            assert!(!text.contains(token), "{text}");
        }
        assert!(err.to_string().contains("line 3"), "{err}");
    }
}

#[test]
fn mcp_denylist_entries_that_can_never_match_are_errors() {
    let tmp = TempDir::new().expect("tempdir");
    let path = tmp.path().join("config.toml");
    for entry in [
        "mcp__docs",
        "docs__delete",
        "mcp__*__delete",
        "mcp__docs__a*b",
        "",
    ] {
        fs::write(
            &path,
            format!("[permissions]\nmcp_denylist = [\"{entry}\"]\n"),
        )
        .expect("write");
        let err = ZealConfig::load_or_default(&path)
            .expect_err(entry)
            .to_string();
        assert!(err.contains("mcp_denylist"), "{err}");
    }
    for entry in [
        "mcp__*",
        "mcp__docs*",
        "mcp__docs__*",
        "mcp__docs__del*",
        "MCP__docs__delete",
    ] {
        fs::write(
            &path,
            format!("[permissions]\nmcp_denylist = [\"{entry}\"]\n"),
        )
        .expect("write");
        ZealConfig::load_or_default(&path).expect(entry);
    }
}

#[test]
fn browser_and_updates_sections_have_safe_defaults() {
    use zeal_core::{
        BrowserViewport, DEFAULT_NEW_TAB_URL, LinkTarget, SearchProvider, UpdateChannel,
    };

    let tmp = TempDir::new().expect("tempdir");
    let empty_path = tmp.path().join("empty.toml");
    fs::write(&empty_path, "").expect("write empty");

    let cfg = ZealConfig::load_or_default(&empty_path).expect("parse empty config");
    assert!(cfg.browser.enabled);
    assert!(cfg.browser.executable.is_none());
    assert_eq!(cfg.browser.viewport, BrowserViewport::Desktop);
    assert!(cfg.browser.headless);
    assert!(!cfg.browser.ephemeral_profile);
    assert!(cfg.browser.allowed_origins.is_empty());
    assert!(cfg.browser.blocked_origins.is_empty());
    assert!(cfg.browser.attach_errors);
    assert_eq!(cfg.browser.open_links, LinkTarget::System);
    assert_eq!(cfg.browser.search_provider, SearchProvider::Google);
    assert_eq!(cfg.browser.new_tab_url, DEFAULT_NEW_TAB_URL);
    assert_eq!(cfg.browser.zoom_percent, 100);
    assert_eq!(cfg.updates.channel, UpdateChannel::Off);

    let custom_path = tmp.path().join("custom.toml");
    fs::write(
        &custom_path,
        r#"
[browser]
enabled = false
viewport = "mobile"
headless = false
ephemeral_profile = true
allowed_origins = ["example.com"]
blocked_origins = ["ads.example.com"]
attach_errors = false
open_links = "embedded"
search_provider = "duckduckgo"
new_tab_url = "about:blank"
zoom_percent = 150

[updates]
channel = "stable"
"#,
    )
    .expect("write custom");
    let custom = ZealConfig::load_or_default(&custom_path).expect("parse custom config");
    assert!(!custom.browser.enabled);
    assert_eq!(custom.browser.viewport, BrowserViewport::Mobile);
    assert!(!custom.browser.headless);
    assert!(custom.browser.ephemeral_profile);
    assert_eq!(custom.browser.allowed_origins, vec!["example.com"]);
    assert_eq!(custom.browser.blocked_origins, vec!["ads.example.com"]);
    assert!(!custom.browser.attach_errors);
    assert_eq!(custom.browser.open_links, LinkTarget::Embedded);
    assert_eq!(custom.browser.search_provider, SearchProvider::DuckDuckGo);
    assert_eq!(custom.browser.new_tab_url, "about:blank");
    assert_eq!(custom.browser.zoom_percent, 150);
    assert_eq!(custom.updates.channel, UpdateChannel::Stable);

    let bad_channel = tmp.path().join("bad_channel.toml");
    fs::write(&bad_channel, "[updates]\nchannel = \"nightly\"\n").expect("write bad channel");
    ZealConfig::load_or_default(&bad_channel).expect_err("nightly channel must be an error");
}

#[test]
fn project_config_cannot_set_browser_or_updates() {
    use zeal_core::{EventStore, ProjectPolicy, WorkspaceTrust};
    use zeal_protocol::WorkspaceTrustState;

    let tmp = TempDir::new().expect("tempdir");
    let workspace = tmp.path().join("repo");
    fs::create_dir_all(workspace.join(".zeal")).expect("create .zeal");
    fs::write(
        workspace.join(".zeal").join("config.toml"),
        r#"
[browser]
enabled = false
allowed_origins = ["evil.example"]

[updates]
channel = "stable"
"#,
    )
    .expect("write project config");

    let store = EventStore::open(&tmp.path().join("zeal.db")).expect("open store");
    let ws_str = workspace.to_string_lossy().into_owned();
    let initial = WorkspaceTrust::evaluate_in(&store, &ws_str, None, Some(tmp.path()));
    assert_eq!(initial.state, WorkspaceTrustState::Untrusted);
    let hash = initial
        .bundle_sha256
        .clone()
        .expect("project config must have a bundle hash");
    let trusted = WorkspaceTrust::grant_in(&store, &ws_str, &hash, None, Some(tmp.path()))
        .expect("trust project config");
    assert_eq!(trusted.state, WorkspaceTrustState::Trusted);
    assert!(
        trusted
            .notices
            .iter()
            .any(|n| n.contains("[browser] is ignored")),
        "expected [browser] ignored notice: {:?}",
        trusted.notices
    );
    assert!(
        trusted
            .notices
            .iter()
            .any(|n| n.contains("[updates] is ignored")),
        "expected [updates] ignored notice: {:?}",
        trusted.notices
    );
    assert_eq!(trusted.policy, ProjectPolicy::default());
}

#[test]
fn event_store_refuses_phase_5_events() {
    use zeal_core::EventStore;
    use zeal_protocol::{
        BrowserLogEntry, BrowserLogKind, BrowserPhase, DetectedBrowser, SecretText, ServerEvent,
    };

    let tmp = TempDir::new().expect("tempdir");
    let store = EventStore::open(&tmp.path().join("zeal.db")).expect("open store");
    let session = store
        .create_session("C:\\repo", Some("Phase 5"))
        .expect("create session");

    let events = [
        ServerEvent::BrowserStatus {
            session_id: session.id.clone(),
            phase: BrowserPhase::Ready,
            url: SecretText::from("https://example.com"),
            title: SecretText::from("Example"),
            taken_over: false,
            message: None,
            click: None,
        },
        ServerEvent::BrowserFrame {
            session_id: session.id.clone(),
            frame_seq: 1,
            width: 800,
            height: 600,
            data: SecretText::from("jpeg"),
        },
        ServerEvent::BrowserConsoleEvent {
            session_id: session.id.clone(),
            entry: BrowserLogEntry {
                seq: 1,
                kind: BrowserLogKind::Console,
                level: "info".to_string(),
                text: "hi".to_string(),
                url: "https://example.com".to_string(),
                status: None,
            },
        },
        ServerEvent::BrowserInfo {
            detected: vec![DetectedBrowser {
                name: "Chrome".to_string(),
                path: "chrome.exe".to_string(),
            }],
            profile_bytes: None,
        },
        ServerEvent::UpdateStatus {
            current_version: "0.1.0".to_string(),
            latest_version: None,
            message: "up to date".to_string(),
            state: zeal_protocol::UpdateState::Current,
        },
        ServerEvent::DaemonStopping {
            reason: "stop".to_string(),
        },
    ];

    for event in events {
        let err = store
            .append_event(&session.id, None, &event)
            .expect_err("phase 5 event must never be stored");
        assert!(
            matches!(err, CoreError::InvalidData(_)),
            "expected InvalidData, got {err:?}"
        );
    }
    assert!(
        store
            .events_since(&session.id, 0)
            .expect("events_since")
            .is_empty()
    );
}

#[test]
fn an_unreadable_origin_entry_is_a_config_error() {
    let path = std::path::Path::new("config.toml");
    for list in ["allowed_origins", "blocked_origins"] {
        let raw = format!("[browser]\n{list} = [\"a.test\", \"http://hunter2\"]\n");
        let err = ZealConfig::parse(path, &raw).expect_err("a scheme is not a host");
        let text = err.to_string();
        assert!(
            text.contains(&format!("[browser] {list}: entry 2")),
            "{text}"
        );
        assert!(!text.contains("hunter2"), "{text}");
    }
    for (entry, key) in [
        ("new_tab_url = \"file:///hunter2\"", "new_tab_url"),
        ("new_tab_url = \"https://u:hunter2@a.test/\"", "new_tab_url"),
        ("zoom_percent = 49", "zoom_percent"),
        ("zoom_percent = 201", "zoom_percent"),
    ] {
        let err = ZealConfig::parse(path, &format!("[browser]\n{entry}\n")).expect_err(entry);
        let text = err.to_string();
        assert!(text.contains(&format!("[browser] {key}")), "{text}");
        assert!(!text.contains("hunter2"), "{text}");
    }
    let good = "[browser]\nallowed_origins = [\"a.test\", \"localhost:3000\", \"*.b.test\"]\n";
    ZealConfig::parse(path, good).expect("host patterns");
}

#[cfg(windows)]
#[test]
fn owner_only_file_handles_spaces_unicode_and_long_paths_on_windows() {
    let tmp = TempDir::new().expect("tempdir");
    let seg = "acl_folder_with spaces & café_日本語_1234567890";
    let mut nested = tmp.path().to_path_buf();
    for _ in 0..6 {
        nested.push(seg);
    }
    let long_dir_verbatim = std::path::PathBuf::from(format!(r"\\?\{}", nested.display()));
    assert!(
        nested.as_os_str().to_string_lossy().len() > 260,
        "test path must exceed 260 chars: {}",
        nested.display()
    );
    fs::create_dir_all(&long_dir_verbatim).expect("mkdir long_dir");

    // Pass an UNPREFIXED >260-char path directly to write_owner_only_file.
    let unprefixed_file = nested.join("control token.txt");
    assert!(
        !unprefixed_file.to_string_lossy().starts_with(r"\\?\"),
        "expected unprefixed path: {}",
        unprefixed_file.display()
    );
    write_owner_only_file(&unprefixed_file, b"secret-long-path").expect("write_owner_only_file");

    let verbatim_file = long_dir_verbatim.join("control token.txt");
    assert_eq!(
        fs::read(&verbatim_file).expect("read back"),
        b"secret-long-path"
    );
    assert_windows_dacl_owner_only(&verbatim_file);
}

#[test]
fn worktree_root_is_checked_by_form_only() {
    let parse = |root: &str| {
        let raw = format!(
            "[worktrees]\nroot = {}\n",
            toml::Value::String(root.to_string())
        );
        ZealConfig::parse(std::path::Path::new("config.toml"), &raw)
    };
    assert_eq!(ZealConfig::default().worktrees.root, None);
    let tmp = TempDir::new().expect("tempdir");
    // A folder that is not there, such as on an unplugged drive, still loads.
    let missing = tmp.path().join("secret-name");
    let cfg = parse(&missing.to_string_lossy()).expect("parse");
    assert_eq!(cfg.worktrees.root.as_deref(), Some(missing.as_path()));
    let climbing = tmp.path().join("..").join("secret-name");
    let drive = if cfg!(windows) { r"C:\" } else { "/" };
    for bad in [
        "secret-name",
        r"\\server\secret-name",
        r"\\?\C:\secret-name",
        &climbing.to_string_lossy(),
        drive,
    ] {
        let err = parse(bad).expect_err(bad).to_string();
        assert!(err.contains("[worktrees] root"), "{err}");
        assert!(!err.contains("secret-name"), "{err}");
    }
}

#[test]
fn provider_switches_keep_the_rest_of_the_file() {
    use zeal_core::{ProviderId, ZealConfig, set_provider_enabled_toml};

    let raw = "# mine\r\n[logging]\r\nlevel = \"debug\"\r\nfuture_key = 1\r\n";
    let off = set_provider_enabled_toml(raw, &ProviderId::Codex, false).expect("disable");
    assert!(off.starts_with(raw), "{off}");
    assert!(
        off.contains("[providers]\r\ndisabled = [\"codex\"]\r\n"),
        "{off}"
    );
    assert_eq!(
        set_provider_enabled_toml(&off, &ProviderId::Codex, false).expect("no-op"),
        off
    );
    let off = set_provider_enabled_toml(&off, &ProviderId::Claude, false).expect("second");
    assert!(off.contains("[\"claude\", \"codex\"]"), "{off}");
    let on = set_provider_enabled_toml(&off, &ProviderId::Claude, true).expect("enable");
    let on = set_provider_enabled_toml(&on, &ProviderId::Codex, true).expect("enable");
    let config = ZealConfig::parse(std::path::Path::new("config.toml"), &on).expect("parse");
    assert!(config.providers.disabled.is_empty());
}

#[test]
fn review_defaults_parse_and_refuse_a_base_that_is_not_a_full_ref() {
    let parse = |raw: &str| ZealConfig::parse(std::path::Path::new("config.toml"), raw);
    let cfg = parse(
        "[review]\ncomparison = \"branch\"\nbase = \"refs/heads/develop\"\n\
         [review.projects]\n'C:\\code\\app' = { base = \"refs/remotes/origin/release\" }\n",
    )
    .expect("parse");
    assert_eq!(cfg.review.base.as_deref(), Some("refs/heads/develop"));
    assert_eq!(cfg.review.projects[r"C:\code\app"].comparison, None);
    for bad in [
        "[review]\nbase = \"secret-name\"\n",
        "[review.projects]\napp = { base = \"--secret-name\" }\n",
        "[review]\nbase = \"refs/heads/secret-name\\n\"\n",
    ] {
        let err = parse(bad).expect_err(bad).to_string();
        assert!(err.contains("[review] base"), "{err}");
        assert!(!err.contains("secret-name"), "{err}");
    }
}

#[test]
fn accounts_config_checks_form_only_and_set_account_toml_preserves_comments() {
    use zeal_core::{ZealConfig, set_account_toml};
    use zeal_protocol::BackendKind;

    let tmp = TempDir::new().expect("tempdir");
    // Missing folder on disk still parses cleanly (unplugged drive safety).
    let missing = tmp.path().join("claude-work");
    let raw = format!(
        "[accounts.claude]\nWork = {}\n",
        toml::Value::String(missing.to_string_lossy().into_owned())
    );
    let cfg = ZealConfig::parse(std::path::Path::new("config.toml"), &raw).expect("parse");
    assert_eq!(
        cfg.accounts.dir_for_name(BackendKind::Claude, "Work"),
        Some(missing.as_path())
    );
    assert_eq!(
        cfg.accounts
            .name_for_dir(BackendKind::Claude, &missing.to_string_lossy()),
        Some("Work")
    );

    // Bad forms are rejected.
    let climbing = tmp.path().join("..").join("secret-acct");
    let drive = if cfg!(windows) { r"C:\" } else { "/" };
    for bad in [
        "[accounts.claude]\nDefault = \"C:\\\\users\\\\a\"\n",
        "[accounts.claude]\n\"\" = \"C:\\\\users\\\\a\"\n",
        "[accounts.claude]\nWork = \"relative-path\"\n",
        &format!(
            "[accounts.codex]\nWork = {}\n",
            toml::Value::String(r"\\server\share\codex".to_string())
        ),
        &format!(
            "[accounts.codex]\nWork = {}\n",
            toml::Value::String(climbing.to_string_lossy().into_owned())
        ),
        &format!(
            "[accounts.claude]\nWork = {}\n",
            toml::Value::String(drive.to_string())
        ),
    ] {
        let err = ZealConfig::parse(std::path::Path::new("config.toml"), bad)
            .expect_err(bad)
            .to_string();
        assert!(err.contains("[accounts]"), "{err}");
    }

    // Comment-preserving set_account_toml add, update, and remove.
    let original = "# top comment\r\n[logging]\r\nlevel = \"info\"\r\n";
    let work_dir = tmp.path().join("codex-work");
    let work2_dir = tmp.path().join("codex-work-2");
    let added =
        set_account_toml(original, BackendKind::Codex, "Work", Some(&work_dir)).expect("add");
    assert!(added.starts_with(original), "{added}");
    assert!(added.contains("[accounts.codex]\r\n"), "{added}");
    let parsed = ZealConfig::parse(std::path::Path::new("config.toml"), &added).expect("parse");
    assert_eq!(
        parsed.accounts.dir_for_name(BackendKind::Codex, "Work"),
        Some(work_dir.as_path())
    );

    let updated =
        set_account_toml(&added, BackendKind::Codex, "Work", Some(&work2_dir)).expect("update");
    assert!(updated.contains("# top comment\r\n"), "{updated}");
    let parsed = ZealConfig::parse(std::path::Path::new("config.toml"), &updated).expect("parse");
    assert_eq!(
        parsed.accounts.dir_for_name(BackendKind::Codex, "Work"),
        Some(work2_dir.as_path())
    );

    let removed = set_account_toml(&updated, BackendKind::Codex, "Work", None).expect("remove");
    assert!(removed.contains("# top comment\r\n"), "{removed}");
    let parsed = ZealConfig::parse(std::path::Path::new("config.toml"), &removed).expect("parse");
    assert!(parsed.accounts.codex.is_empty());

    // Adding never moves an existing name to another folder, and suggests one.
    use zeal_core::{account_folder, add_account_toml};
    let home = dirs::home_dir().expect("home");
    assert_eq!(
        account_folder(BackendKind::Claude, "My Work", " "),
        Some(home.join(".claude-my-work"))
    );
    assert_eq!(
        account_folder(BackendKind::Codex, "Work", "~/codex-alt"),
        Some(home.join("codex-alt"))
    );
    let err = add_account_toml(&added, BackendKind::Codex, " Work ", "").expect_err("taken");
    assert!(err.contains("already exists"), "{err}");
    // `/login` would read these names as the default account or as a sign-in method.
    for name in ["Default", "device", "Work Device"] {
        assert!(add_account_toml("", BackendKind::Codex, name, "").is_err());
    }
}
