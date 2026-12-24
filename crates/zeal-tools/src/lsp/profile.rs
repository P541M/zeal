//! Language server profiles and static-mode safety blockers.

use crate::lsp::diagnostics::strip_verbatim_prefix;
use serde_json::{Value, json};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// Returns `initializationOptions` for `rust-analyzer`.
///
/// In the static profile (`run_project_code == false`), build scripts, proc macros,
/// `checkOnSave`, and `cargo.autoreload` are disabled, `cargo.targetDir` is omitted,
/// and `linkedProjects` pins only the workspace root's `Cargo.toml`.
/// `diagnostics.experimental.enable` is intentionally left unset in both profiles.
pub(crate) fn rust_analyzer_options(run_project_code: bool, root: &Path) -> Value {
    if run_project_code {
        json!({
            "cargo": {
                "buildScripts": { "enable": true },
                "autoreload": true,
                "targetDir": true
            },
            "procMacro": { "enable": true },
            "checkOnSave": true
        })
    } else {
        let manifest = strip_verbatim_prefix(root)
            .join("Cargo.toml")
            .to_string_lossy()
            .into_owned();
        json!({
            "cargo": {
                "buildScripts": { "enable": false },
                "autoreload": false
            },
            "procMacro": { "enable": false },
            "checkOnSave": false,
            "linkedProjects": [manifest]
        })
    }
}

/// Returns the first repository file between `root` and its enclosing Git root
/// (or only `root` if no Git root exists) that could make Rust tools run a program.
pub(crate) fn static_blocker(root: &Path) -> Option<String> {
    let dirs = dirs_up_to_git_root(root);

    for dir in &dirs {
        for rel in [
            ".cargo/config.toml",
            ".cargo/config",
            "rust-analyzer.toml",
            ".rust-analyzer.toml",
        ] {
            let candidate = dir.join(rel);
            if std::fs::symlink_metadata(&candidate).is_ok() {
                return Some(display_blocker(root, &candidate, rel));
            }
        }

        for rel in ["rust-toolchain.toml", "rust-toolchain"] {
            let candidate = dir.join(rel);
            if is_blocking_toolchain_file(&candidate) {
                return Some(display_blocker(root, &candidate, rel));
            }
        }
    }

    None
}

/// Returns `true` if `path` names a file that can act as a static-profile blocker.
pub(crate) fn is_blocker_name(path: &Path) -> bool {
    let file = path.file_name().map(plain_name).unwrap_or_default();
    match file.as_str() {
        "rust-analyzer.toml" | ".rust-analyzer.toml" | "rust-toolchain" | "rust-toolchain.toml" => {
            true
        }
        "config" | "config.toml" => path.parent().is_some_and(|dir| {
            let real = std::fs::canonicalize(dir);
            [Some(dir), real.as_deref().ok()]
                .into_iter()
                .flatten()
                .filter_map(Path::file_name)
                .any(|name| plain_name(name) == ".cargo")
        }),
        _ => false,
    }
}

/// Name of the file that is really opened: Windows ignores case, dots and spaces
/// at the end, and the name of a stream.
fn plain_name(name: &OsStr) -> String {
    let lower = name.to_string_lossy().to_ascii_lowercase();
    if cfg!(windows) {
        let file = lower.split(':').next().unwrap_or_default();
        file.trim_end_matches(['.', ' ']).to_string()
    } else {
        lower
    }
}

fn dirs_up_to_git_root(root: &Path) -> Vec<PathBuf> {
    let mut visited = Vec::new();
    let mut cur = Some(root);
    while let Some(dir) = cur {
        visited.push(dir.to_path_buf());
        if dir.join(".git").exists() {
            return visited;
        }
        cur = dir.parent();
    }
    // No enclosing Git root: check only `root`.
    vec![root.to_path_buf()]
}

fn is_blocking_toolchain_file(path: &Path) -> bool {
    if std::fs::symlink_metadata(path).is_err() {
        return false;
    }
    // Fail closed if the file exists but cannot be read.
    let Ok(content) = std::fs::read_to_string(path) else {
        return true;
    };
    if let Ok(value) = toml::from_str::<toml::Value>(&content) {
        return value.get("toolchain").and_then(|t| t.get("path")).is_some();
    }
    let trimmed = content.trim();
    trimmed.contains('/') || trimmed.contains('\\')
}

fn display_blocker(root: &Path, candidate: &Path, rel: &str) -> String {
    if candidate.parent() == Some(root) || candidate.parent().and_then(Path::parent) == Some(root) {
        rel.to_string()
    } else {
        strip_verbatim_prefix(candidate)
            .to_string_lossy()
            .replace('\\', "/")
    }
}

#[cfg(test)]
mod tests {
    use super::{is_blocker_name, rust_analyzer_options, static_blocker};
    use serde_json::json;
    use std::fs;
    use std::path::Path;
    use tempfile::TempDir;

    #[test]
    fn static_options_switch_off_everything_that_runs_repository_code() {
        let dir = TempDir::new().expect("tempdir");
        let root = dir.path();
        let expected_manifest = root.join("Cargo.toml").to_string_lossy().into_owned();

        let static_opts = rust_analyzer_options(false, root);
        assert_eq!(
            static_opts,
            json!({
                "cargo": {
                    "buildScripts": { "enable": false },
                    "autoreload": false
                },
                "procMacro": { "enable": false },
                "checkOnSave": false,
                "linkedProjects": [expected_manifest]
            })
        );
        assert!(static_opts.get("diagnostics").is_none());
        assert!(static_opts["cargo"].get("targetDir").is_none());

        let full_opts = rust_analyzer_options(true, root);
        assert_eq!(
            full_opts,
            json!({
                "cargo": {
                    "buildScripts": { "enable": true },
                    "autoreload": true,
                    "targetDir": true
                },
                "procMacro": { "enable": true },
                "checkOnSave": true
            })
        );
        assert!(full_opts.get("diagnostics").is_none());
        assert!(full_opts.get("linkedProjects").is_none());
    }

    #[test]
    fn static_blockers_are_found_up_to_the_git_root() {
        let base = TempDir::new().expect("tempdir");
        // Layout: base/ (above git root) -> repo/ (.git) -> sub/ -> ws/
        let repo = base.path().join("repo");
        let sub = repo.join("sub");
        let ws = sub.join("ws");
        fs::create_dir_all(repo.join(".git")).expect("git dir");
        fs::create_dir_all(&ws).expect("ws dir");

        // Blocker above the Git root must NOT block.
        fs::write(base.path().join("rust-analyzer.toml"), "").expect("write above git");
        assert_eq!(static_blocker(&ws), None);

        // Each blocker name in the workspace root blocks.
        for rel in [
            ".cargo/config.toml",
            ".cargo/config",
            "rust-analyzer.toml",
            ".rust-analyzer.toml",
        ] {
            let p = ws.join(rel);
            fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
            fs::write(&p, "").expect("write blocker");
            assert!(
                static_blocker(&ws).is_some(),
                "expected {rel} in ws to block"
            );
            assert!(is_blocker_name(&p), "expected is_blocker_name({rel})");
            fs::remove_file(&p).expect("remove blocker");
        }

        // Blocker in parent below Git root blocks.
        let parent_ra = sub.join("rust-analyzer.toml");
        fs::write(&parent_ra, "").expect("write parent blocker");
        assert!(static_blocker(&ws).is_some());
        fs::remove_file(&parent_ra).expect("remove parent blocker");

        // rust-toolchain.toml with channel = "stable" does NOT block.
        let tc = ws.join("rust-toolchain.toml");
        fs::write(&tc, "[toolchain]\nchannel = \"stable\"\n").expect("write stable tc");
        assert_eq!(static_blocker(&ws), None);

        // rust-toolchain.toml with path = "x" DOES block.
        fs::write(&tc, "[toolchain]\npath = \"x\"\n").expect("write path tc");
        assert!(static_blocker(&ws).is_some());
        fs::remove_file(&tc).expect("remove tc");

        // Old one-line rust-toolchain with a slash blocks; without slash does not.
        let old_tc = ws.join("rust-toolchain");
        fs::write(&old_tc, "stable\n").expect("write old stable");
        assert_eq!(static_blocker(&ws), None);
        fs::write(&old_tc, "./custom-toolchain\n").expect("write old path");
        assert!(static_blocker(&ws).is_some());
        fs::remove_file(&old_tc).expect("remove old tc");

        assert!(!is_blocker_name(Path::new("src/lib.rs")));
    }

    #[test]
    fn other_spellings_of_a_blocker_are_recognized() {
        let dir = TempDir::new().expect("tempdir");
        fs::create_dir(dir.path().join(".cargo")).expect("mkdir");
        assert!(is_blocker_name(&dir.path().join(".cargo/../.cargo/config")));
        #[cfg(windows)]
        for name in [
            "rust-analyzer.toml.",
            "Rust-Analyzer.toml ",
            "rust-toolchain::$DATA",
            ".cargo./config.toml",
            ".cargo/config.toml. .",
        ] {
            assert!(is_blocker_name(&dir.path().join(name)), "{name}");
        }
    }
}
