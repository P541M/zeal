mod support;

use std::env::consts::EXE_SUFFIX;

use semver::Version;
use support::{TestKeyPair, sample_manifest_bytes, sha256_hex};
use zeal_update::{Decision, ReleaseKey, TARGET, UpdateError, decide, verify_manifest};

#[test]
fn a_signed_manifest_is_accepted() {
    let kp = TestKeyPair::generate();
    let hash = sha256_hex(b"zeal-binary");
    let file = format!("zeal-0.2.0-{TARGET}{EXE_SUFFIX}");
    let bytes = sample_manifest_bytes("0.2.0", TARGET, &file, 11, &hash);
    let sig = kp.sign_base64(&bytes);

    let manifest = verify_manifest(&bytes, &sig, &kp.release_key()).expect("manifest accepted");
    assert_eq!(manifest.schema, 1);
    assert_eq!(manifest.version, Version::new(0, 2, 0));
    assert_eq!(manifest.artifacts.len(), 1);
    assert_eq!(manifest.artifacts[0].file, file);

    let decision = decide(&manifest, &Version::new(0, 1, 0), TARGET).expect("decide");
    match decision {
        Decision::Newer { version, artifact } => {
            assert_eq!(version, Version::new(0, 2, 0));
            assert_eq!(artifact.sha256, hash);
        }
        Decision::UpToDate => panic!("expected newer"),
    }
}

#[test]
fn one_changed_byte_is_refused() {
    let kp = TestKeyPair::generate();
    let hash = sha256_hex(b"zeal-binary");
    let file = format!("zeal-0.2.0-{TARGET}{EXE_SUFFIX}");
    let mut bytes = sample_manifest_bytes("0.2.0", TARGET, &file, 11, &hash);
    let sig = kp.sign_base64(&bytes);

    // Flip one byte in the manifest.
    let last = bytes.len() - 1;
    bytes[last] ^= 0x01;

    let err = verify_manifest(&bytes, &sig, &kp.release_key()).unwrap_err();
    assert!(matches!(err, UpdateError::BadSignature), "got {err:?}");
}

#[test]
fn the_signature_is_checked_before_parsing() {
    let kp = TestKeyPair::generate();
    let garbage = b"not valid json at all {{{";
    let bad_sig =
        "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==";

    let err = verify_manifest(garbage, bad_sig, &kp.release_key()).unwrap_err();
    assert!(matches!(err, UpdateError::BadSignature), "got {err:?}");
}

#[test]
fn an_unknown_schema_is_refused() {
    let kp = TestKeyPair::generate();
    let hash = sha256_hex(b"zeal-binary");
    let bytes = serde_json::to_vec(&serde_json::json!({
        "schema": 99,
        "version": "0.2.0",
        "published": "2027-01-15",
        "artifacts": [{
            "target": TARGET,
            "file": format!("zeal-0.2.0-{TARGET}{EXE_SUFFIX}"),
            "size": 11,
            "sha256": hash,
        }]
    }))
    .unwrap();
    let sig = kp.sign_base64(&bytes);

    let err = verify_manifest(&bytes, &sig, &kp.release_key()).unwrap_err();
    assert!(matches!(err, UpdateError::BadManifest(_)), "got {err:?}");
}

#[test]
fn equal_older_and_prerelease_versions_are_not_updates() {
    let kp = TestKeyPair::generate();
    let hash = sha256_hex(b"zeal-binary");
    let current = Version::new(0, 2, 0);

    for ver in [
        "0.2.0",
        "0.1.9",
        "0.3.0-rc.1",
        "0.3.0-nightly.1",
        "0.3.0-nightly.20261229.abc1234",
    ] {
        let file = format!("zeal-{ver}-{TARGET}{EXE_SUFFIX}");
        let bytes = sample_manifest_bytes(ver, TARGET, &file, 11, &hash);
        let sig = kp.sign_base64(&bytes);
        let manifest = verify_manifest(&bytes, &sig, &kp.release_key()).expect("valid manifest");
        let decision = decide(&manifest, &current, TARGET).expect("decide");
        assert!(
            matches!(decision, Decision::UpToDate),
            "version {ver} should not be an update over {current}"
        );
    }
}

#[test]
fn file_names_must_match_exactly() {
    let kp = TestKeyPair::generate();
    let hash = sha256_hex(b"zeal-binary");
    let bad_names = [
        "../zeal.exe".to_string(),
        r"C:\zeal.exe".to_string(),
        format!("zeal-0.1.0-{TARGET}{EXE_SUFFIX}"),
        format!("ZEAL-0.2.0-{TARGET}.EXE"),
    ];

    for bad_name in bad_names {
        let bytes = sample_manifest_bytes("0.2.0", TARGET, &bad_name, 11, &hash);
        let sig = kp.sign_base64(&bytes);
        let err = verify_manifest(&bytes, &sig, &kp.release_key()).unwrap_err();
        assert!(
            matches!(err, UpdateError::BadManifest(_)),
            "name {bad_name:?} should fail, got {err:?}"
        );
    }
}

#[test]
fn a_missing_target_is_no_package() {
    let kp = TestKeyPair::generate();
    let hash = sha256_hex(b"zeal-binary");
    let bytes = sample_manifest_bytes(
        "0.2.0",
        "x86_64-pc-windows-msvc",
        "zeal-0.2.0-x86_64-pc-windows-msvc.exe",
        11,
        &hash,
    );
    let sig = kp.sign_base64(&bytes);
    let manifest = verify_manifest(&bytes, &sig, &kp.release_key()).unwrap();

    let err = decide(&manifest, &Version::new(0, 1, 0), "aarch64-apple-darwin").unwrap_err();
    assert!(matches!(err, UpdateError::NoPackage), "got {err:?}");
}

#[test]
fn linux_x86_64_target_uses_no_exe_suffix() {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    assert_eq!(TARGET, "x86_64-unknown-linux-gnu");

    let kp = TestKeyPair::generate();
    let hash = sha256_hex(b"zeal-linux-binary");
    let target = "x86_64-unknown-linux-gnu";
    let file = format!("zeal-0.2.0-{target}");
    let bytes = sample_manifest_bytes("0.2.0", target, &file, 17, &hash);
    let sig = kp.sign_base64(&bytes);

    let manifest = verify_manifest(&bytes, &sig, &kp.release_key()).expect("manifest accepted");
    match decide(&manifest, &Version::new(0, 1, 0), target).expect("decide") {
        Decision::Newer { version, artifact } => {
            assert_eq!(version, Version::new(0, 2, 0));
            assert_eq!(artifact.file, file);
            assert!(!artifact.file.ends_with(".exe"));
            assert_eq!(artifact.sha256, hash);
        }
        Decision::UpToDate => panic!("expected newer"),
    }

    let bad_bytes = sample_manifest_bytes("0.2.0", target, &format!("{file}.exe"), 17, &hash);
    let bad_sig = kp.sign_base64(&bad_bytes);
    let err = verify_manifest(&bad_bytes, &bad_sig, &kp.release_key()).unwrap_err();
    assert!(matches!(err, UpdateError::BadManifest(_)), "got {err:?}");
}

#[test]
fn macos_aarch64_manifest_uses_no_exe_suffix() {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    assert_eq!(TARGET, "aarch64-apple-darwin");

    let kp = TestKeyPair::generate();
    let hash = sha256_hex(b"zeal-macos-binary");
    let target = "aarch64-apple-darwin";
    let file = format!("zeal-0.2.0-{target}");
    let bytes = sample_manifest_bytes("0.2.0", target, &file, 17, &hash);
    let sig = kp.sign_base64(&bytes);

    let manifest = verify_manifest(&bytes, &sig, &kp.release_key()).expect("manifest accepted");
    let decision = decide(&manifest, &Version::new(0, 1, 0), target).expect("decide");
    match decision {
        Decision::Newer { version, artifact } => {
            assert_eq!(version, Version::new(0, 2, 0));
            assert_eq!(artifact.file, file);
            assert!(!artifact.file.ends_with(".exe"));
            assert_eq!(artifact.sha256, hash);
        }
        Decision::UpToDate => panic!("expected newer"),
    }

    let bad_file = format!("zeal-0.2.0-{target}.exe");
    let bad_bytes = sample_manifest_bytes("0.2.0", target, &bad_file, 17, &hash);
    let bad_sig = kp.sign_base64(&bad_bytes);
    let err = verify_manifest(&bad_bytes, &bad_sig, &kp.release_key()).unwrap_err();
    assert!(matches!(err, UpdateError::BadManifest(_)), "got {err:?}");
}

#[test]
fn keys_that_are_missing_or_malformed_give_no_key() {
    // In a normal test build without ZEAL_UPDATE_PUBLIC_KEY, embedded() returns NoKey.
    if option_env!("ZEAL_UPDATE_PUBLIC_KEY").is_none() {
        assert!(matches!(ReleaseKey::embedded(), Err(UpdateError::NoKey)));
    }
    for bad in ["", "   ", "not-valid-base64!!!", "AAAA"] {
        let err = ReleaseKey::from_base64(bad).unwrap_err();
        assert!(
            matches!(err, UpdateError::NoKey),
            "key {bad:?} should give NoKey, got {err:?}"
        );
    }
}
