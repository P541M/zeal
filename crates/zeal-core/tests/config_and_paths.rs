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
