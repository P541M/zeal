//! Safe OS browser opener for TUI provider sign-in URLs.

use std::io;
use std::process::{Command, Stdio};

/// Opens an `https://` URL in the user's default browser without invoking a shell.
///
/// On Windows, passes the URL as a single argument to `rundll32 url.dll,FileProtocolHandler`
/// (never `cmd /c start`). Stdio is always redirected to null.
pub(crate) fn open_url(url: &str) -> io::Result<()> {
    if !is_safe_https_url(url) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing to open non-HTTPS or malformed URL",
        ));
    }

    #[cfg(windows)]
    let mut cmd = {
        let mut c = Command::new("rundll32");
        c.arg("url.dll,FileProtocolHandler").arg(url);
        c
    };

    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = Command::new("open");
        c.arg(url);
        c
    };

    #[cfg(all(unix, not(target_os = "macos")))]
    let mut cmd = {
        let mut c = Command::new("xdg-open");
        c.arg(url);
        c
    };

    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(())
}

fn is_safe_https_url(url: &str) -> bool {
    url.len() >= 8
        && url.len() <= 8 * 1024
        && url[..8].eq_ignore_ascii_case("https://")
        && !url.chars().any(|c| c.is_control() || c.is_whitespace())
}

#[cfg(test)]
mod tests {
    use super::is_safe_https_url;

    #[test]
    fn rejects_non_https_and_control_urls() {
        assert!(is_safe_https_url("https://auth.example.test/login?a=1"));
        assert!(!is_safe_https_url("http://auth.example.test/login"));
        assert!(!is_safe_https_url("https://auth.example.test/\ncmd"));
        assert!(!is_safe_https_url("javascript:alert(1)"));
    }
}
