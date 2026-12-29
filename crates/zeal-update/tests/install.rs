mod support;

#[cfg(windows)]
use std::process::Command;
use std::time::{Duration, SystemTime};

use semver::Version;
use zeal_update::{UpdateError, UpdateLock, remove_old_programs, replace_program, verify_program};

#[test]
fn the_program_is_replaced_and_the_old_one_is_kept_aside() {
    let dir = tempfile::tempdir().expect("tempdir");
    let exe = dir.path().join("zeal.exe");
    let new = dir.path().join(".zeal-update-0.2.0.tmp");
    std::fs::write(&exe, b"old-binary").unwrap();
    std::fs::write(&new, b"new-binary").unwrap();

    replace_program(&new, &exe).expect("replace_program");

    assert_eq!(std::fs::read(&exe).unwrap(), b"new-binary");
    assert!(!new.exists());
    #[cfg(windows)]
    {
        let old_count = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with("zeal.exe.old-"))
            .count();
        assert_eq!(old_count, 1);
    }
}

#[test]
fn a_failed_second_rename_restores_the_old_program() {
    let dir = tempfile::tempdir().expect("tempdir");
    let exe = dir.path().join("zeal.exe");
    let missing_new = dir.path().join(".zeal-update-0.2.0.tmp");
    std::fs::write(&exe, b"old-binary").unwrap();

    let err = replace_program(&missing_new, &exe).unwrap_err();
    assert!(
        matches!(err, UpdateError::RolledBack(_) | UpdateError::Install(_)),
        "got {err:?}"
    );
    assert_eq!(std::fs::read(&exe).unwrap(), b"old-binary");
}

#[cfg(windows)]
#[test]
fn a_running_program_can_be_replaced() {
    use std::io::{Read, Write};
    use std::process::Stdio;

    if std::env::var_os("ZEAL_UPDATE_TEST_WAIT_STDIN").is_some() {
        let _ = std::io::stdout().write_all(b"\nZEAL_READY\n");
        let _ = std::io::stdout().flush();
        let mut buf = [0u8; 16];
        let _ = std::io::stdin().read(&mut buf);
        return;
    }

    let dir = tempfile::tempdir().expect("tempdir");
    let running_exe = dir.path().join("zeal.exe");
    let new_exe = dir.path().join(".zeal-update-0.2.0.tmp");
    let current_exe = std::env::current_exe().expect("current_exe");
    std::fs::copy(&current_exe, &running_exe).expect("copy exe");
    std::fs::write(&new_exe, b"new-program-bytes").expect("write new");

    let mut child = Command::new(&running_exe)
        .env("ZEAL_UPDATE_TEST_WAIT_STDIN", "1")
        .args([
            "--exact",
            "a_running_program_can_be_replaced",
            "--nocapture",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn running copy");

    // Wait for child to signal readiness via stdout.
    let stdout = child.stdout.take().expect("stdout");
    let mut reader = std::io::BufReader::new(stdout);
    let mut line = String::new();
    let mut ready = false;
    loop {
        line.clear();
        let n = std::io::BufRead::read_line(&mut reader, &mut line).expect("read stdout");
        if n == 0 {
            break;
        }
        if line.trim() == "ZEAL_READY" {
            ready = true;
            break;
        }
    }
    assert!(ready, "child never signaled ZEAL_READY");

    // Replace the running executable while the child is still alive.
    replace_program(&new_exe, &running_exe).expect("replace while running");
    assert_eq!(std::fs::read(&running_exe).unwrap(), b"new-program-bytes");

    // Let child exit cleanly.
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(b"bye\n");
    }
    let status = child.wait().expect("wait child");
    assert!(status.success());
}

#[test]
fn old_programs_are_removed_by_exact_name_only() {
    let dir = tempfile::tempdir().expect("tempdir");
    let exe = dir.path().join("zeal.exe");
    std::fs::write(&exe, b"current").unwrap();
    std::fs::write(dir.path().join("zeal.exe.old-12"), b"old1").unwrap();
    std::fs::write(dir.path().join("zeal.exe.old-999"), b"old2").unwrap();
    std::fs::write(dir.path().join("zeal.exe.old-a"), b"keep1").unwrap();
    std::fs::write(dir.path().join("zeal.exe.older"), b"keep2").unwrap();
    std::fs::write(dir.path().join("zeal.exe.old-"), b"keep3").unwrap();
    std::fs::write(dir.path().join("other.exe.old-12"), b"keep4").unwrap();

    let removed = remove_old_programs(&exe);
    assert_eq!(removed, 2);
    assert!(!dir.path().join("zeal.exe.old-12").exists());
    assert!(!dir.path().join("zeal.exe.old-999").exists());
    assert!(dir.path().join("zeal.exe.old-a").exists());
    assert!(dir.path().join("zeal.exe.older").exists());
    assert!(dir.path().join("zeal.exe.old-").exists());
    assert!(dir.path().join("other.exe.old-12").exists());
}

#[test]
fn a_second_update_is_refused_and_an_old_lock_is_taken_over() {
    let dir = tempfile::tempdir().expect("tempdir");
    let lock1 = UpdateLock::acquire(dir.path()).expect("first lock");
    let err = UpdateLock::acquire(dir.path()).unwrap_err();
    assert!(matches!(err, UpdateError::Busy), "got {err:?}");
    drop(lock1);

    // After drop, acquiring succeeds again.
    let lock2 = UpdateLock::acquire(dir.path()).expect("re-acquire");
    drop(lock2);

    // Create a stale lock file older than 1 hour.
    let lock_path = dir.path().join("zeal-update.lock");
    let file = std::fs::File::create(&lock_path).unwrap();
    let old_time = SystemTime::now() - Duration::from_secs(7200);
    file.set_modified(old_time).unwrap();
    drop(file);

    let lock3 = UpdateLock::acquire(dir.path()).expect("take over stale lock");
    drop(lock3);
    assert!(!lock_path.exists());
}

#[tokio::test]
async fn a_program_with_another_version_is_refused() {
    let dir = tempfile::tempdir().expect("tempdir");
    #[cfg(windows)]
    let script = {
        let p = dir.path().join("fake-zeal.cmd");
        std::fs::write(&p, "@echo zeal 0.1.0\r\n").unwrap();
        p
    };
    #[cfg(not(windows))]
    let script = {
        use std::os::unix::fs::PermissionsExt;
        let p = dir.path().join("fake-zeal.sh");
        std::fs::write(&p, "#!/bin/sh\necho 'zeal 0.1.0'\n").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    };

    // Matching version succeeds.
    verify_program(&script, &Version::new(0, 1, 0))
        .await
        .expect("matching version accepted");

    // Different version is refused.
    let err = verify_program(&script, &Version::new(0, 2, 0))
        .await
        .unwrap_err();
    assert!(matches!(err, UpdateError::Install(_)), "got {err:?}");

    // Nightly metadata suffix still matches the base semver version.
    #[cfg(windows)]
    let nightly_script = {
        let p = dir.path().join("fake-zeal-nightly.cmd");
        std::fs::write(&p, "@echo zeal 0.2.0 (nightly abc1234 2026-12-29)\r\n").unwrap();
        p
    };
    #[cfg(not(windows))]
    let nightly_script = {
        use std::os::unix::fs::PermissionsExt;
        let p = dir.path().join("fake-zeal-nightly.sh");
        std::fs::write(
            &p,
            "#!/bin/sh\necho 'zeal 0.2.0 (nightly abc1234 2026-12-29)'\n",
        )
        .unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    };
    verify_program(&nightly_script, &Version::new(0, 2, 0))
        .await
        .expect("nightly version string accepted");
    let err = verify_program(&nightly_script, &Version::new(0, 1, 0))
        .await
        .unwrap_err();
    assert!(matches!(err, UpdateError::Install(_)), "got {err:?}");
}

#[test]
fn release_tool_round_trip() {
    let dir = tempfile::tempdir().expect("tempdir");
    let key_file = dir.path().join("signing.key");
    let manifest_file = dir.path().join("release.json");
    let sig_file = dir.path().join("release.json.sig");
    let bin_file = dir.path().join("zeal-0.2.0-x86_64-pc-windows-msvc.exe");
    std::fs::write(&bin_file, b"fake release binary").unwrap();

    // 1. keygen
    let mut out = Vec::new();
    zeal_update::tool::run(
        &[
            "keygen".to_string(),
            key_file.to_string_lossy().into_owned(),
        ],
        None,
        &mut out,
    )
    .expect("keygen");
    let pub_key = String::from_utf8(out).unwrap().trim().to_string();
    let priv_key = std::fs::read_to_string(&key_file)
        .unwrap()
        .trim()
        .to_string();
    assert!(!pub_key.is_empty());
    assert!(!priv_key.is_empty());
    assert!(!pub_key.contains(&priv_key));

    // keygen refuses existing file
    let mut out2 = Vec::new();
    let err = zeal_update::tool::run(
        &[
            "keygen".to_string(),
            key_file.to_string_lossy().into_owned(),
        ],
        None,
        &mut out2,
    )
    .unwrap_err();
    assert!(!err.contains(&priv_key));

    // 2. manifest
    let mut out = Vec::new();
    zeal_update::tool::run(
        &[
            "manifest".to_string(),
            "0.2.0".to_string(),
            "2027-01-15".to_string(),
            bin_file.to_string_lossy().into_owned(),
        ],
        None,
        &mut out,
    )
    .expect("manifest");
    assert!(!String::from_utf8_lossy(&out).contains(&priv_key));
    std::fs::write(&manifest_file, &out).unwrap();

    // 3. sign
    let mut out = Vec::new();
    zeal_update::tool::run(
        &[
            "sign".to_string(),
            manifest_file.to_string_lossy().into_owned(),
        ],
        Some(&priv_key),
        &mut out,
    )
    .expect("sign");
    let sig = String::from_utf8(out).unwrap().trim().to_string();
    assert!(!sig.contains(&priv_key));
    std::fs::write(&sig_file, &sig).unwrap();

    // 4. verify
    let mut out = Vec::new();
    zeal_update::tool::run(
        &[
            "verify".to_string(),
            manifest_file.to_string_lossy().into_owned(),
            sig_file.to_string_lossy().into_owned(),
            pub_key,
        ],
        None,
        &mut out,
    )
    .expect("verify");
    assert!(!String::from_utf8_lossy(&out).contains(&priv_key));
}
