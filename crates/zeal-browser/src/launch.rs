//! Pure Chromium command-line argument construction.

use std::ffi::OsString;
use std::path::PathBuf;

/// Parameters for launching an isolated Chromium browser instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchSpec {
    pub executable: PathBuf,
    pub profile_dir: PathBuf,
    pub proxy_port: u16,
    pub headless: bool,
}

/// Builds the exact Chromium argument list specified in Phase 5A §3.1.
///
/// On Windows, `--remote-debugging-io-pipes=<r>,<w>` is appended by `host::run_host`
/// once the inheritable pipe handles have been created.
#[must_use]
pub fn browser_args(spec: &LaunchSpec) -> Vec<OsString> {
    let mut user_data_dir = OsString::from("--user-data-dir=");
    user_data_dir.push(&spec.profile_dir);

    let mut args = vec![
        OsString::from("--remote-debugging-pipe"),
        user_data_dir,
        OsString::from("--no-first-run"),
        OsString::from("--no-default-browser-check"),
        OsString::from("--disable-background-networking"),
        OsString::from("--disable-component-update"),
        OsString::from("--disable-sync"),
        OsString::from("--disable-quic"),
        OsString::from("--disable-extensions"),
        OsString::from("--dns-prefetch-disable"),
        OsString::from("--force-webrtc-ip-handling-policy=disable_non_proxied_udp"),
        OsString::from(format!(
            "--proxy-server=http://127.0.0.1:{}",
            spec.proxy_port
        )),
        OsString::from("--proxy-bypass-list=<-loopback>"),
    ];
    if spec.headless {
        args.push(OsString::from("--headless=new"));
    }
    args.push(OsString::from("about:blank"));
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_are_exact_and_never_weaken_the_browser() {
        let spec = LaunchSpec {
            executable: PathBuf::from("/usr/bin/chromium"),
            profile_dir: PathBuf::from("/tmp/zeal-profile"),
            proxy_port: 43210,
            headless: true,
        };
        let args = browser_args(&spec);
        let expected: Vec<OsString> = [
            "--remote-debugging-pipe",
            "--user-data-dir=/tmp/zeal-profile",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-background-networking",
            "--disable-component-update",
            "--disable-sync",
            "--disable-quic",
            "--disable-extensions",
            "--dns-prefetch-disable",
            "--force-webrtc-ip-handling-policy=disable_non_proxied_udp",
            "--proxy-server=http://127.0.0.1:43210",
            "--proxy-bypass-list=<-loopback>",
            "--headless=new",
            "about:blank",
        ]
        .into_iter()
        .map(OsString::from)
        .collect();
        assert_eq!(args, expected);

        let headed = LaunchSpec {
            headless: false,
            ..spec
        };
        let headed_args = browser_args(&headed);
        assert!(!headed_args.iter().any(|a| a == "--headless=new"));
        assert_eq!(
            headed_args.last().map(OsString::as_os_str),
            Some("about:blank".as_ref())
        );

        for arg in args.iter().chain(headed_args.iter()) {
            let s = arg.to_string_lossy();
            assert!(!s.starts_with("--no-sandbox"), "forbidden arg: {s}");
            assert!(
                !s.starts_with("--remote-debugging-port"),
                "forbidden arg: {s}"
            );
            assert!(
                !s.starts_with("--disable-web-security"),
                "forbidden arg: {s}"
            );
        }
    }
}
