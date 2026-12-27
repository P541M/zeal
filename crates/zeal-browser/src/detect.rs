//! Installed Chromium browser discovery.

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::PathBuf;

/// Target operating system for candidate path generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    Windows,
    MacOs,
    Linux,
}

/// An installed browser executable discovered on this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    pub name: &'static str,
    pub path: PathBuf,
}

/// Returns candidate `(browser_name, executable_path)` pairs in priority order
/// (Chrome, Edge, Brave, Chromium) for the given OS and environment.
#[must_use]
pub fn candidates(os: Os, env: &dyn Fn(&str) -> Option<OsString>) -> Vec<(&'static str, PathBuf)> {
    let mut out = Vec::new();
    match os {
        Os::Windows => {
            let roots: Vec<PathBuf> = ["PROGRAMFILES", "PROGRAMFILES(X86)", "LOCALAPPDATA"]
                .into_iter()
                .filter_map(env)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .collect();
            let browsers: [(&str, &[&str]); 4] = [
                ("Chrome", &["Google", "Chrome", "Application", "chrome.exe"]),
                ("Edge", &["Microsoft", "Edge", "Application", "msedge.exe"]),
                (
                    "Brave",
                    &["BraveSoftware", "Brave-Browser", "Application", "brave.exe"],
                ),
                ("Chromium", &["Chromium", "Application", "chrome.exe"]),
            ];
            for (name, rel) in browsers {
                for root in &roots {
                    let mut p = root.clone();
                    for part in rel {
                        p.push(part);
                    }
                    out.push((name, p));
                }
            }
        }
        Os::MacOs => {
            let browsers = [
                (
                    "Chrome",
                    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
                ),
                (
                    "Edge",
                    "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
                ),
                (
                    "Brave",
                    "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
                ),
                (
                    "Chromium",
                    "/Applications/Chromium.app/Contents/MacOS/Chromium",
                ),
            ];
            for (name, path) in browsers {
                out.push((name, PathBuf::from(path)));
            }
        }
        Os::Linux => {
            let path_var = env("PATH").unwrap_or_default();
            let dirs: Vec<PathBuf> = std::env::split_paths(&path_var)
                .filter(|d| d.is_absolute())
                .collect();
            let browsers: [(&str, &[&str]); 4] = [
                ("Chrome", &["google-chrome", "google-chrome-stable"]),
                ("Edge", &["microsoft-edge", "microsoft-edge-stable"]),
                ("Brave", &["brave-browser", "brave"]),
                ("Chromium", &["chromium", "chromium-browser"]),
            ];
            for (name, bins) in browsers {
                for bin in bins {
                    for dir in &dirs {
                        out.push((name, dir.join(bin)));
                    }
                }
            }
        }
    }
    out
}

const fn current_os() -> Os {
    if cfg!(windows) {
        Os::Windows
    } else if cfg!(target_os = "macos") {
        Os::MacOs
    } else {
        Os::Linux
    }
}

/// Detects installed Chromium-based browsers in priority order: Chrome, Edge, Brave, Chromium.
#[must_use]
pub fn detect() -> Vec<Installed> {
    let mut seen = HashSet::new();
    let mut found = Vec::new();
    for (name, path) in candidates(current_os(), &|key| std::env::var_os(key)) {
        if !seen.contains(name) && path.is_file() {
            seen.insert(name);
            found.push(Installed { name, path });
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidates_for_each_system() {
        let win_env = |key: &str| match key {
            "PROGRAMFILES" => Some(OsString::from(r"C:\Program Files")),
            "PROGRAMFILES(X86)" => Some(OsString::from(r"C:\Program Files (x86)")),
            "LOCALAPPDATA" => Some(OsString::from(r"C:\Users\alice\AppData\Local")),
            _ => None,
        };
        let win = candidates(Os::Windows, &win_env);
        assert_eq!(
            win[0],
            (
                "Chrome",
                PathBuf::from(r"C:\Program Files")
                    .join("Google")
                    .join("Chrome")
                    .join("Application")
                    .join("chrome.exe")
            )
        );
        assert_eq!(
            win[3],
            (
                "Edge",
                PathBuf::from(r"C:\Program Files")
                    .join("Microsoft")
                    .join("Edge")
                    .join("Application")
                    .join("msedge.exe")
            )
        );
        assert_eq!(
            win[6],
            (
                "Brave",
                PathBuf::from(r"C:\Program Files")
                    .join("BraveSoftware")
                    .join("Brave-Browser")
                    .join("Application")
                    .join("brave.exe")
            )
        );
        assert_eq!(
            win[9],
            (
                "Chromium",
                PathBuf::from(r"C:\Program Files")
                    .join("Chromium")
                    .join("Application")
                    .join("chrome.exe")
            )
        );
        assert_eq!(win.len(), 12);

        let mac = candidates(Os::MacOs, &|_| None);
        assert_eq!(
            mac,
            vec![
                (
                    "Chrome",
                    PathBuf::from("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome")
                ),
                (
                    "Edge",
                    PathBuf::from("/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge")
                ),
                (
                    "Brave",
                    PathBuf::from("/Applications/Brave Browser.app/Contents/MacOS/Brave Browser")
                ),
                (
                    "Chromium",
                    PathBuf::from("/Applications/Chromium.app/Contents/MacOS/Chromium")
                ),
            ]
        );

        let linux_path = std::env::join_paths([
            PathBuf::from("relative/skip"),
            #[cfg(windows)]
            PathBuf::from(r"C:\usr\bin"),
            #[cfg(not(windows))]
            PathBuf::from("/usr/bin"),
        ])
        .expect("join_paths");
        let linux = candidates(Os::Linux, &|key| {
            (key == "PATH").then(|| linux_path.clone())
        });
        let expected_dir = if cfg!(windows) {
            PathBuf::from(r"C:\usr\bin")
        } else {
            PathBuf::from("/usr/bin")
        };
        assert_eq!(
            linux,
            vec![
                ("Chrome", expected_dir.join("google-chrome")),
                ("Chrome", expected_dir.join("google-chrome-stable")),
                ("Edge", expected_dir.join("microsoft-edge")),
                ("Edge", expected_dir.join("microsoft-edge-stable")),
                ("Brave", expected_dir.join("brave-browser")),
                ("Brave", expected_dir.join("brave")),
                ("Chromium", expected_dir.join("chromium")),
                ("Chromium", expected_dir.join("chromium-browser")),
            ]
        );
    }
}
