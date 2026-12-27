//! Pure URL validation, origin normalization, display sanitization, and navigation hop policy.

use crate::BrowserError;
use std::fmt;
use url::{Host, Url};
use zeal_protocol::redact_secrets;

const MAX_DISPLAY_URL_CHARS: usize = 300;

/// Normalized origin string (`scheme://host[:port]` in lowercase with default ports omitted).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Origin(String);

impl Origin {
    /// Returns the normalized origin string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Origin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A validated top-level page URL together with its normalized origin and locality flag.
#[derive(Clone, PartialEq, Eq)]
pub struct PageUrl {
    pub url: Url,
    pub origin: Origin,
    pub local: bool,
}

// A query can hold a token, which must not reach logs.
impl fmt::Debug for PageUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PageUrl")
            .field("url", &display_url(self.url.as_str()))
            .field("local", &self.local)
            .finish_non_exhaustive()
    }
}

/// Returns `true` if `host` refers to loopback (`localhost`, `*.localhost`, `127.0.0.0/8`, `[::1]`).
#[must_use]
pub fn is_local_host(host: &Host<&str>) -> bool {
    match host {
        Host::Domain(domain) => {
            let trimmed = domain.trim_end_matches('.');
            trimmed.eq_ignore_ascii_case("localhost")
                || trimmed.to_ascii_lowercase().ends_with(".localhost")
        }
        Host::Ipv4(ip) => ip.is_loopback(),
        Host::Ipv6(ip) => {
            ip.is_loopback() || ip.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
    }
}

/// Validates and normalizes a top-level page URL according to Phase 5A §3.2 rows 1 and 2.
pub fn parse_page_url(text: &str) -> Result<PageUrl, BrowserError> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(BrowserError::Refused("URL must not be empty".to_string()));
    }

    let url =
        Url::parse(trimmed).map_err(|err| BrowserError::Refused(format!("invalid URL: {err}")))?;

    if url.as_str() == "about:blank" {
        return Ok(PageUrl {
            url,
            origin: Origin("about:blank".to_string()),
            local: true,
        });
    }

    let scheme = url.scheme();
    if scheme != "http" && scheme != "https" {
        return Err(BrowserError::Refused(format!(
            "scheme '{scheme}:' is not allowed"
        )));
    }

    if !url.username().is_empty() || url.password().is_some() {
        return Err(BrowserError::Refused(
            "URLs with embedded credentials are not allowed".to_string(),
        ));
    }

    let Some(host) = url.host() else {
        return Err(BrowserError::Refused("URL is missing a host".to_string()));
    };

    let local = is_local_host(&host);
    let host_part = match host {
        Host::Domain(d) => d.to_ascii_lowercase(),
        Host::Ipv4(ip) => ip.to_string(),
        Host::Ipv6(ip) => format!("[{ip}]"),
    };
    let origin = match url.port() {
        Some(port) => Origin(format!("{scheme}://{host_part}:{port}")),
        None => Origin(format!("{scheme}://{host_part}")),
    };

    Ok(PageUrl { url, origin, local })
}

/// Formats `url` safely for UI, logs, audit rows, and permission prompts:
/// credentials are stripped, query/fragment become `"?…"`, secrets are redacted,
/// and length is capped at 300 characters.
#[must_use]
pub fn display_url(url: &str) -> String {
    let sanitized = if let Ok(mut parsed) = Url::parse(url.trim()) {
        let _ = parsed.set_username("");
        let _ = parsed.set_password(None);
        let had_query_or_frag = parsed.query().is_some() || parsed.fragment().is_some();
        parsed.set_query(None);
        parsed.set_fragment(None);
        let mut s = parsed.to_string();
        if had_query_or_frag {
            s.push_str("?…");
        }
        s
    } else {
        let whole = url.trim();
        let (base, cut) = match whole.find(['?', '#']) {
            Some(pos) => (&whole[..pos], "?…"),
            None => (whole, ""),
        };
        // Everything up to the last `@` may be a user name and a password.
        let base = base.rsplit_once('@').map_or(base, |(_, rest)| rest);
        format!("{base}{cut}")
    };

    let redacted = redact_secrets(&sanitized);
    truncate_chars(&redacted, MAX_DISPLAY_URL_CHARS)
}

/// Decision for a top-level navigation hop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hop {
    Continue,
    CloseGateFirst,
    Refuse(String),
}

/// Decides whether a top-level navigation from `current` to `next` may proceed.
pub fn decide_hop(
    current: Option<&PageUrl>,
    next: &str,
    approved: &dyn Fn(&Origin) -> bool,
    user_control: bool,
) -> Hop {
    let next_url = match parse_page_url(next) {
        Ok(u) => u,
        Err(BrowserError::Refused(msg)) => return Hop::Refuse(msg),
        Err(err) => return Hop::Refuse(err.to_string()),
    };

    if next_url.url.as_str() == "about:blank" {
        return Hop::Continue;
    }

    // A non-local page may never navigate or redirect to a local address,
    // even under user control (the user opens local pages via the URL bar
    // which transitions through about:blank).
    if current.is_some_and(|cur| !cur.local) && next_url.local {
        return Hop::Refuse("public page cannot navigate to a local address".to_string());
    }

    if !next_url.local && !user_control && !approved(&next_url.origin) {
        return Hop::Refuse(format!("call browser_open for {}", display_url(next)));
    }

    if !next_url.local && current.is_none_or(|cur| cur.local) {
        return Hop::CloseGateFirst;
    }

    Hop::Continue
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    if max_chars == 0 {
        return String::new();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}
