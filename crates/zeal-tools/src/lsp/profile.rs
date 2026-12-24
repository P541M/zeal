//! Language server profiles and static-mode safety blockers.

use crate::lsp::diagnostics::strip_verbatim_prefix;
use serde_json::{Value, json};
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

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

/// Returns the first file that could make Rust tools run a program chosen by the
/// repository. Cargo and rustup look in the directory of the workspace and in all of
/// its parents, also above a Git root.
pub(crate) fn static_blocker(root: &Path) -> Option<String> {
    static_blocker_with(root, &user_cargo_dirs())
}

/// Cargo's directories of the user: `CARGO_HOME` and its default.
fn user_cargo_dirs() -> Vec<PathBuf> {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
    std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .into_iter()
        .chain(home.map(|home| Path::new(&home).join(".cargo")))
        .filter(|dir| dir.is_absolute())
        .collect()
}

fn static_blocker_with(root: &Path, user_cargo_dirs: &[PathBuf]) -> Option<String> {
    let real = |path: &Path| std::fs::canonicalize(path).ok();
    let exists = |path: &Path| std::fs::symlink_metadata(path).is_ok();
    let real_root = real(root).unwrap_or_else(|| root.to_path_buf());
    let (inside, outside): (Vec<PathBuf>, Vec<PathBuf>) = user_cargo_dirs
        .iter()
        .filter_map(|dir| real(dir))
        .partition(|dir| dir.starts_with(&real_root));

    for dir in root.ancestors() {
        let cargo_dir = dir.join(".cargo");
        let is_users_own = real(&cargo_dir).is_some_and(|dir| outside.contains(&dir));
        let cargo_files: &[&str] = if is_users_own {
            &[]
        } else {
            &[".cargo/config.toml", ".cargo/config"]
        };
        for rel in cargo_files
            .iter()
            .chain(&["rust-analyzer.toml", ".rust-analyzer.toml"])
        {
            let candidate = dir.join(rel);
            if exists(&candidate) {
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

    // The user's directory is trusted, but not if the repository provides it.
    for dir in inside {
        for name in ["config.toml", "config"] {
            let candidate = dir.join(name);
            if exists(&candidate) {
                return Some(display_blocker(root, &candidate, name));
            }
        }
    }

    redirected_manifest(&real_root)
}

/// Returns why a manifest that cargo reads makes it work in a directory that is
/// neither `real_root` nor one of its parents, where other settings would apply.
/// Cargo reads the manifests of `real_root` and, to find its workspace, of all parents.
fn redirected_manifest(real_root: &Path) -> Option<String> {
    real_root.ancestors().find_map(|dir| {
        let reason = manifest_redirect(dir, real_root)?;
        let manifest = strip_verbatim_prefix(&dir.join("Cargo.toml"));
        Some(if dir == real_root {
            format!("Cargo.toml, {reason}")
        } else {
            format!("{}, {reason}", manifest.display())
        })
    })
}

fn manifest_redirect(dir: &Path, real_root: &Path) -> Option<&'static str> {
    let manifest = dir.join("Cargo.toml");
    if std::fs::symlink_metadata(&manifest).is_err() {
        return None;
    }
    let target = std::fs::canonicalize(&manifest).ok();
    if target.as_deref().and_then(Path::parent) != Some(dir) {
        return Some("a link to another directory");
    }
    // Fail closed: cargo might understand what cannot be read here.
    let value = std::fs::read_to_string(&manifest)
        .ok()
        .and_then(|text| toml::from_str::<toml::Value>(&text).ok());
    let Some(value) = value else {
        return Some("which cannot be read");
    };
    // `project` is the old name of `package`.
    let is_redirected = ["package", "project"]
        .iter()
        .filter_map(|table| value.get(table)?.get("workspace"))
        .any(|workspace| {
            !workspace
                .as_str()
                .is_some_and(|path| is_checked_dir(dir, path, real_root))
        });
    is_redirected.then_some("which names another workspace")
}

/// Returns `true` if `path`, relative to `dir`, is `real_root` or one of its parents.
/// Compared as text, because cargo looks for its settings in the parents of the path
/// as it is written, also if a link leads somewhere else.
fn is_checked_dir(dir: &Path, path: &str, real_root: &Path) -> bool {
    let path = Path::new(path);
    let has_prefix = matches!(path.components().next(), Some(Component::Prefix(_)));
    if has_prefix && !path.is_absolute() {
        return false; // Relative to the current directory of a drive.
    }
    let mut full = strip_verbatim_prefix(dir);
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                full.pop();
            }
            part => full.push(part),
        }
    }
    real_root
        .ancestors()
        .any(|dir| same_path(&strip_verbatim_prefix(dir), &full))
}

/// Compares paths as the system does, without a detour through lossy text.
fn same_path(a: &Path, b: &Path) -> bool {
    if cfg!(windows) {
        let same = |(a, b): (Component<'_>, Component<'_>)| {
            a.as_os_str().eq_ignore_ascii_case(b.as_os_str())
        };
        a.components().count() == b.components().count()
            && a.components().zip(b.components()).all(same)
    } else {
        a == b
    }
}

/// Returns `true` if writing to `path` can create or change a static-profile
/// blocker, by its own name or through links.
pub(crate) fn is_blocker_name(path: &Path) -> bool {
    has_blocker_name(path)
        || write_target(path, MAX_LINK_DEPTH).is_none_or(|target| has_blocker_name(&target))
}

/// Returns `true` if writing to `path` can change a `Cargo.toml`.
pub(crate) fn is_manifest_name(path: &Path) -> bool {
    let is_manifest = |path: &Path| {
        path.file_name()
            .is_some_and(|name| plain_name(name) == "cargo.toml")
    };
    is_manifest(path) || write_target(path, MAX_LINK_DEPTH).is_none_or(|t| is_manifest(&t))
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
    use super::{
        is_blocker_name, rust_analyzer_options, same_path, static_blocker, static_blocker_with,
        strip_verbatim_prefix,
    };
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
    fn cargo_settings_that_cargo_finds_elsewhere_block() {
        let base = TempDir::new().expect("tempdir");
        let root = fs::canonicalize(base.path()).expect("canonical").join("ws");
        fs::create_dir_all(root.join(".git")).expect("mkdir");
        let manifest = |text: &str| fs::write(root.join("Cargo.toml"), text).expect("write");
        manifest("[package]\nname = \"a\"\n");
        assert_eq!(static_blocker(&root), None);

        // A manifest can move the directory in which cargo looks for its settings.
        manifest("[package]\nname = \"a\"\nworkspace = \"evil\"\n");
        assert!(static_blocker(&root).is_some(), "redirected");
        manifest("[package]\nname = \"a\"\nworkspace = \"..\"\n");
        assert_eq!(static_blocker(&root), None, "parents are checked");
        manifest("[package\n");
        assert!(static_blocker(&root).is_some(), "unreadable");
        manifest("[package]\nname = \"a\"\n");

        // Settings above a nested repository apply too, except the user's own.
        let above = base.path().join(".cargo");
        fs::create_dir(&above).expect("mkdir");
        fs::write(above.join("config.toml"), "").expect("write");
        assert!(static_blocker(&root).is_some(), "parent");
        assert_eq!(
            static_blocker_with(&root, std::slice::from_ref(&above)),
            None
        );

        // The user's own directory inside the workspace holds repository content.
        fs::remove_dir_all(&above).expect("remove");
        let inside = root.join("cache");
        fs::create_dir(&inside).expect("mkdir");
        fs::write(inside.join("config.toml"), "").expect("write");
        assert!(static_blocker_with(&root, &[inside]).is_some());
    }

    #[test]
    fn every_manifest_that_can_redirect_cargo_is_checked() {
        let base = TempDir::new().expect("tempdir");
        let repo = fs::canonicalize(base.path())
            .expect("canonical")
            .join("repo");
        let root = repo.join("ws");
        fs::create_dir_all(root.join("evil")).expect("mkdir");
        fs::create_dir_all(repo.join("evil")).expect("mkdir");
        let write = |dir: &Path, text: &str| {
            fs::write(dir.join("Cargo.toml"), text).expect("write");
        };
        let harmless = "[package]\nname = \"a\"\n";
        for table in ["package", "project"] {
            let redirect = format!("[{table}]\nname = \"a\"\nworkspace = \"evil\"\n");
            write(&repo, harmless);
            write(&root, &redirect);
            assert!(static_blocker(&root).is_some(), "{table} in the root");
            write(&repo, &redirect);
            write(&root, harmless);
            assert!(static_blocker(&root).is_some(), "{table} in a parent");
        }
        // Ordinary members of a larger workspace are accepted.
        write(&repo, "[workspace]\nmembers = [\"ws\"]\n");
        write(&root, "[package]\nname = \"a\"\nworkspace = \"..\"\n");
        assert_eq!(static_blocker(&root), None);
    }

    fn link_dir(target: &Path, link: &Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).expect("link");
        #[cfg(windows)]
        {
            // A junction needs no privilege.
            let status = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(strip_verbatim_prefix(link))
                .arg(strip_verbatim_prefix(target))
                .stdout(std::process::Stdio::null())
                .status();
            assert!(status.expect("mklink").success());
        }
    }

    #[test]
    fn a_workspace_behind_a_link_is_not_accepted() {
        let base = TempDir::new().expect("tempdir");
        let repo = fs::canonicalize(base.path()).expect("canonical");
        let root = repo.join("ws");
        fs::create_dir_all(root.join("a")).expect("mkdir");
        link_dir(&repo, &root.join("a").join("link"));
        let blocked = |workspace: &str| {
            let text = format!("[package]\nname = \"a\"\nworkspace = '{workspace}'\n");
            fs::write(root.join("Cargo.toml"), text).expect("write");
            static_blocker(&root).is_some()
        };
        // Cargo reads the settings in `a`, although the link leads to a parent.
        assert!(blocked("a/link"));
        assert!(blocked("a/link/.."));
        #[cfg(windows)]
        assert!(blocked("C:dir"), "relative to the directory of a drive");
        assert!(!blocked("a/.."));
        assert!(!blocked(".."));
        let absolute = strip_verbatim_prefix(&repo);
        assert!(!blocked(&absolute.to_string_lossy()));
    }

    #[test]
    fn a_backslash_separates_directories_only_on_windows() {
        let same = same_path(Path::new("/a\\b"), Path::new("/a/b"));
        assert_eq!(same, cfg!(windows));
        assert_eq!(same_path(Path::new("/a"), Path::new("/A")), cfg!(windows));
        assert!(!same_path(Path::new("/a"), Path::new("/a/b")));
    }

    #[test]
    fn static_blockers_are_found_in_every_parent() {
        let base = TempDir::new().expect("tempdir");
        // Layout: base/ (above git root) -> repo/ (.git) -> sub/ -> ws/
        let repo = base.path().join("repo");
        let sub = repo.join("sub");
        let ws = sub.join("ws");
        fs::create_dir_all(repo.join(".git")).expect("git dir");
        fs::create_dir_all(&ws).expect("ws dir");

        // Cargo and rustup do not stop at the Git root.
        let above = base.path().join("rust-analyzer.toml");
        fs::write(&above, "").expect("write above git");
        assert!(static_blocker(&ws).is_some());
        fs::remove_file(&above).expect("remove above git");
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
