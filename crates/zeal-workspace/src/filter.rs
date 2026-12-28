//! Path rules deciding what may never enter a checkpoint.

/// Directory names whose contents are never read, stored, or restored.
const EXCLUDED_DIRS: &[&str] = &[".git", ".zeal", ".ssh", ".aws"];

/// File names that hold credentials, compared in lower case.
const SECRET_NAMES: &[&str] = &[
    "credentials",
    "credentials.json",
    ".npmrc",
    ".pypirc",
    ".netrc",
    "_netrc",
    ".git-credentials",
    "secrets.json",
    "secrets.toml",
    "secrets.yaml",
    "secrets.yml",
];

const SECRET_PREFIXES: &[&str] = &[".env", "id_rsa", "id_dsa", "id_ecdsa", "id_ed25519"];
const SECRET_SUFFIXES: &[&str] = &[".pem", ".key", ".pfx", ".p12", ".jks", ".keystore"];

/// Returns `true` if the `/`-separated relative path is a control path or a
/// credential file that must never be copied into the shadow repository.
#[must_use]
pub fn is_builtin_secret(rel: &str) -> bool {
    let lower = rel.to_ascii_lowercase();
    let mut parts = lower.split('/').peekable();
    while let Some(part) = parts.next() {
        // Windows ignores trailing dots and spaces in names.
        let name = part.trim_end_matches(['.', ' ']);
        if EXCLUDED_DIRS.contains(&name) {
            return true;
        }
        if parts.peek().is_none()
            && (SECRET_NAMES.contains(&name)
                || SECRET_PREFIXES.iter().any(|p| name.starts_with(p))
                || SECRET_SUFFIXES.iter().any(|s| name.ends_with(s)))
        {
            return true;
        }
    }
    false
}

/// Matches one `extra_protected_globs` entry against a `/`-separated path,
/// ignoring case. Supports `*suffix`, `dir/**`, and plain names or path suffixes.
#[must_use]
pub fn matches_protected_glob(glob: &str, rel: &str) -> bool {
    let glob = glob.trim().replace('\\', "/").to_ascii_lowercase();
    let rel = rel.to_ascii_lowercase();
    if glob.is_empty() {
        return false;
    }
    let name = rel.rsplit('/').next().unwrap_or(&rel);
    if let Some(suffix) = glob.strip_prefix('*') {
        rel.ends_with(suffix)
    } else if let Some(prefix) = glob.strip_suffix("/**") {
        rel == prefix || rel.starts_with(&format!("{prefix}/"))
    } else {
        name == glob || rel == glob || rel.ends_with(&format!("/{glob}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_and_control_paths_are_excluded_in_any_case() {
        for path in [
            ".env",
            "app/.ENV.local",
            ".envrc",
            "config/.ENV-local",
            "certs/server.PEM",
            ".git/config",
            "sub/.Zeal/hooks.toml",
            ".git./config",
            "home/id_ed25519",
            ".npmrc",
        ] {
            assert!(is_builtin_secret(path), "{path}");
        }
        for path in [
            "src/main.rs",
            "environment.rs",
            "docs/keys.md",
            ".gitignore",
        ] {
            assert!(!is_builtin_secret(path), "{path}");
        }
    }

    #[test]
    fn protected_globs() {
        assert!(matches_protected_glob("*.secret", "a/B.SECRET"));
        assert!(matches_protected_glob("private/**", "private/a/b"));
        assert!(!matches_protected_glob("private/**", "privateer/a"));
        assert!(matches_protected_glob("local.toml", "a/local.toml"));
        assert!(!matches_protected_glob("", "a"));
    }
}
