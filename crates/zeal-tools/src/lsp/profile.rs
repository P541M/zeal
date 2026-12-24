//! Language server profiles and static-mode safety blockers.

use crate::lsp::diagnostics::strip_verbatim_prefix;
use serde_json::{Value, json};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// Links and missing directories followed to find the target of a write.
const MAX_LINK_DEPTH: usize = 64;

/// Returns `initializationOptions` for `rust-analyzer`, and the options that replace
/// them once it has loaded the project.
///
/// In the static profile (`run_project_code == false`), build scripts, proc macros,
/// and `checkOnSave` are disabled, `cargo.targetDir` is omitted,
/// and `linkedProjects` pins only the workspace root's `Cargo.toml`.
/// `cargo.autoreload` is on only while the project loads: without it, errors in files
/// opened before that are never reported; later it would run `cargo` again after
/// changes on disk, with whatever the repository then configures.
/// `diagnostics.experimental.enable` is intentionally left unset in both profiles.
pub(crate) fn rust_analyzer_options(run_project_code: bool, root: &Path) -> (Value, Option<Value>) {
    if run_project_code {
        let options = json!({
            "cargo": {
                "buildScripts": { "enable": true },
                "autoreload": true,
                "targetDir": true
            },
            "procMacro": { "enable": true },
            "checkOnSave": true
        });
        (options, None)
    } else {
        let manifest = strip_verbatim_prefix(root)
            .join("Cargo.toml")
            .to_string_lossy()
            .into_owned();
        let options = |autoreload: bool| {
            json!({
                "cargo": {
                    "buildScripts": { "enable": false },
                    "autoreload": autoreload
                },
                "procMacro": { "enable": false },
                "checkOnSave": false,
                "linkedProjects": [manifest]
            })
        };
        (options(true), Some(options(false)))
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

/// Returns `true` if writing to `path` can create or change a static-profile
/// blocker, by its own name or through links.
pub(crate) fn is_blocker_name(path: &Path) -> bool {
    has_blocker_name(path)
        || write_target(path, MAX_LINK_DEPTH).is_none_or(|target| has_blocker_name(&target))
}

fn has_blocker_name(path: &Path) -> bool {
    let name_of = |path: &Path| path.file_name().map(plain_name).unwrap_or_default();
    match name_of(path).as_str() {
        "rust-analyzer.toml" | ".rust-analyzer.toml" | "rust-toolchain" | "rust-toolchain.toml" => {
            true
        }
        "config" | "config.toml" => path.parent().is_some_and(|dir| name_of(dir) == ".cargo"),
        _ => false,
    }
}

/// The file a write to `path` reaches. It may not exist yet, also at the end of a
/// link. `None` if the links do not end.
fn write_target(path: &Path, depth: usize) -> Option<PathBuf> {
    if let Ok(real) = std::fs::canonicalize(path) {
        return Some(real);
    }
    let depth = depth.checked_sub(1)?;
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return Some(path.to_path_buf());
    };
    match std::fs::read_link(path) {
        Ok(target) => write_target(&dir.join(target), depth),
        Err(_) => Some(write_target(dir, depth)?.join(name)),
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

        let (static_opts, after_load) = rust_analyzer_options(false, root);
        let expected = |autoreload: bool| {
            json!({
                "cargo": {
                    "buildScripts": { "enable": false },
                    "autoreload": autoreload
                },
                "procMacro": { "enable": false },
                "checkOnSave": false,
                "linkedProjects": [expected_manifest]
            })
        };
        assert_eq!(static_opts, expected(true));
        assert_eq!(after_load, Some(expected(false)));
        assert!(static_opts.get("diagnostics").is_none());
        assert!(static_opts["cargo"].get("targetDir").is_none());

        let (full_opts, after_load) = rust_analyzer_options(true, root);
        assert_eq!(after_load, None);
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

    fn link_file(target: &str, link: &Path) -> std::io::Result<()> {
        #[cfg(windows)]
        return std::os::windows::fs::symlink_file(target, link);
        #[cfg(unix)]
        return std::os::unix::fs::symlink(target, link);
    }

    #[test]
    fn a_link_to_a_missing_blocker_is_recognized() {
        let dir = TempDir::new().expect("tempdir");
        let at = |name: &str| dir.path().join(name);
        if link_file("rust-analyzer.toml", &at("notes.txt")).is_err() && cfg!(windows) {
            return; // Creating links needs a privilege on Windows.
        }
        link_file("notes.txt", &at("second.txt")).expect("link");
        link_file("loop.txt", &at("loop.txt")).expect("link");
        link_file("other.txt", &at("harmless.txt")).expect("link");
        assert!(is_blocker_name(&at("notes.txt")));
        assert!(is_blocker_name(&at("second.txt")));
        assert!(is_blocker_name(&at("loop.txt")), "unresolvable");
        assert!(!is_blocker_name(&at("harmless.txt")));
        assert!(!is_blocker_name(&at("new.txt")));
    }
}
