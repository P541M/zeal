use std::env;

fn main() {
    println!("cargo:rerun-if-env-changed=ZEAL_BUILD_CHANNEL");
    println!("cargo:rerun-if-env-changed=ZEAL_BUILD_COMMIT");
    println!("cargo:rerun-if-env-changed=ZEAL_BUILD_DATE");

    embed_windows_icon();

    let pkg_version = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".to_string());
    let channel_raw = env::var("ZEAL_BUILD_CHANNEL").unwrap_or_default();
    let channel = channel_raw.trim().to_ascii_lowercase();

    let version_string = match channel.as_str() {
        "" | "stable" => {
            println!("cargo:rustc-env=ZEAL_BUILD_CHANNEL=stable");
            pkg_version
        }
        "nightly" => {
            println!("cargo:rustc-env=ZEAL_BUILD_CHANNEL=nightly");
            let commit = sanitize_token(&env::var("ZEAL_BUILD_COMMIT").unwrap_or_default())
                .unwrap_or_else(|| "unknown".to_string());
            let date = sanitize_token(&env::var("ZEAL_BUILD_DATE").unwrap_or_default())
                .unwrap_or_else(|| "unknown".to_string());
            format!("{pkg_version} (nightly {commit} {date})")
        }
        other => {
            panic!("invalid ZEAL_BUILD_CHANNEL={other:?}; expected 'stable' or 'nightly'");
        }
    };

    println!("cargo:rustc-env=ZEAL_VERSION_STRING={version_string}");
}

fn embed_windows_icon() {
    println!("cargo:rerun-if-changed=zeal.rc");
    println!("cargo:rerun-if-changed=../../assets/brand/zeal.ico");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    if let Err(err) = embed_resource::compile("zeal.rc", embed_resource::NONE).manifest_required() {
        panic!("failed to embed the Windows icon: {err}");
    }
}

fn sanitize_token(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect();
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}
