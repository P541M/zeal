//! Pure host-pattern and IP-address policy evaluation for Zeal's network proxy.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::str::FromStr;

use thiserror::Error;

/// Error returned when parsing a [`HostPattern`].
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum PatternError {
    /// The input string is empty.
    #[error("host pattern must not be empty")]
    Empty,
    /// The input contains non-ASCII characters (punycode is required).
    #[error("host pattern must be ASCII (use punycode for internationalized names): {0}")]
    NonAscii(String),
    /// The input contains disallowed characters (spaces, schemes, paths, etc.).
    #[error("invalid host pattern '{0}': {1}")]
    InvalidSyntax(String, &'static str),
    /// The port suffix is missing, zero, or out of range `1..=65535`.
    #[error("invalid port in host pattern '{0}'")]
    InvalidPort(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum HostKind {
    Domain(String),
    Wildcard(String),
    Ip(IpAddr),
}

/// A normalised host pattern (`host[:port]`, `*.host[:port]`, `ip[:port]`, `[ipv6][:port]`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostPattern {
    kind: HostKind,
    port: Option<u16>,
}

impl HostPattern {
    /// Returns `true` if this pattern, read as an *allow* entry, covers `host` and `port`.
    /// Without a port it covers 80 and 443, and every port of a loopback host.
    #[must_use]
    pub fn matches(&self, host: &str, port: u16) -> bool {
        if port == 0 {
            return false;
        }
        match self.port {
            Some(p) if p != port => return false,
            Some(_) => {}
            None => {
                if !self.is_loopback() && port != 80 && port != 443 {
                    return false;
                }
            }
        }
        self.matches_host(host)
    }

    /// Returns `true` if this pattern, read as a *block* entry, covers `host` and `port`.
    /// Without a port it covers every port, so a blocked host has no way around the entry.
    #[must_use]
    pub fn blocks(&self, host: &str, port: u16) -> bool {
        self.port.is_none_or(|p| p == port) && self.matches_host(host)
    }

    fn matches_host(&self, host: &str) -> bool {
        let norm = normalize_host_for_match(host);
        if norm.is_empty() {
            return false;
        }

        match &self.kind {
            HostKind::Domain(domain) => norm == *domain,
            HostKind::Wildcard(suffix) => {
                // `*.example.com` matches `a.example.com` and `a.b.example.com`,
                // but never `example.com` itself.
                norm.len() > suffix.len() + 1
                    && norm.ends_with(suffix.as_str())
                    && norm.as_bytes()[norm.len() - suffix.len() - 1] == b'.'
            }
            HostKind::Ip(expected) => norm.parse::<IpAddr>().is_ok_and(|ip| ip == *expected),
        }
    }

    /// Returns `true` if every request that `other` covers as an *allow* entry is covered
    /// by this one too.
    #[must_use]
    pub fn covers(&self, other: &HostPattern) -> bool {
        let host = match (&self.kind, &other.kind) {
            (HostKind::Wildcard(suffix), HostKind::Wildcard(inner)) => {
                inner == suffix || inner.ends_with(&format!(".{suffix}"))
            }
            (_, HostKind::Wildcard(_)) => false,
            (_, HostKind::Domain(domain)) => self.matches_host(domain),
            (_, HostKind::Ip(ip)) => self.matches_host(&ip.to_string()),
        };
        let ports = match other.port {
            Some(port) => self
                .port
                .map_or(self.is_loopback() || port == 80 || port == 443, |own| {
                    own == port
                }),
            // Without a port: 80 and 443, and every port of a loopback host.
            None => self.port.is_none(),
        };
        host && ports
    }

    /// Returns `true` if this pattern is a wildcard (`*.host`).
    #[must_use]
    pub fn is_wildcard(&self) -> bool {
        matches!(self.kind, HostKind::Wildcard(_))
    }

    /// Returns `true` if this pattern targets `localhost`, `*.localhost`, or a loopback IP.
    #[must_use]
    pub fn is_loopback(&self) -> bool {
        match &self.kind {
            HostKind::Domain(d) | HostKind::Wildcard(d) => {
                d == "localhost" || d.ends_with(".localhost")
            }
            HostKind::Ip(ip) => is_loopback_ip(*ip),
        }
    }
}

impl fmt::Display for HostPattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            HostKind::Domain(d) => f.write_str(d)?,
            HostKind::Wildcard(d) => write!(f, "*.{d}")?,
            HostKind::Ip(IpAddr::V4(v4)) => write!(f, "{v4}")?,
            HostKind::Ip(IpAddr::V6(v6)) => write!(f, "[{v6}]")?,
        }
        if let Some(port) = self.port {
            write!(f, ":{port}")?;
        }
        Ok(())
    }
}

impl FromStr for HostPattern {
    type Err = PatternError;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        if raw.is_empty() {
            return Err(PatternError::Empty);
        }
        if !raw.is_ascii() {
            return Err(PatternError::NonAscii(raw.to_string()));
        }
        if raw
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
        {
            return Err(PatternError::InvalidSyntax(
                raw.to_string(),
                "whitespace and control characters are not allowed",
            ));
        }
        if raw.contains("://")
            || raw.contains('/')
            || raw.contains('\\')
            || raw.contains('?')
            || raw.contains('#')
            || raw.contains('@')
        {
            return Err(PatternError::InvalidSyntax(
                raw.to_string(),
                "schemes, paths, queries, fragments, and userinfo are not allowed",
            ));
        }

        // Bracketed IPv6: `[ipv6]` or `[ipv6]:port`
        if let Some(rest) = raw.strip_prefix('[') {
            let Some(close) = rest.find(']') else {
                return Err(PatternError::InvalidSyntax(
                    raw.to_string(),
                    "unclosed '[' in IPv6 pattern",
                ));
            };
            let ip_str = &rest[..close];
            let after = &rest[close + 1..];
            let port = parse_optional_port(raw, after)?;
            let v6: Ipv6Addr = ip_str.parse().map_err(|_| {
                PatternError::InvalidSyntax(raw.to_string(), "invalid IPv6 address")
            })?;
            return Ok(Self {
                kind: HostKind::Ip(IpAddr::V6(v6)),
                port,
            });
        }

        if raw.contains('[') || raw.contains(']') {
            return Err(PatternError::InvalidSyntax(
                raw.to_string(),
                "unexpected bracket in host pattern",
            ));
        }

        // Split optional `:port` (at most one colon for non-bracketed inputs).
        let (host_part, port) = match raw.find(':') {
            Some(idx) => {
                let host = &raw[..idx];
                let port_str = &raw[idx..];
                if port_str[1..].contains(':') {
                    return Err(PatternError::InvalidSyntax(
                        raw.to_string(),
                        "IPv6 addresses must be enclosed in brackets",
                    ));
                }
                (host, parse_optional_port(raw, port_str)?)
            }
            None => (raw, None),
        };

        if host_part.is_empty() {
            return Err(PatternError::InvalidSyntax(
                raw.to_string(),
                "missing host before port",
            ));
        }

        // Wildcard prefix `*.`
        if let Some(suffix) = host_part.strip_prefix("*.") {
            let norm = validate_and_normalize_domain(raw, suffix)?;
            if norm.parse::<Ipv4Addr>().is_ok() {
                return Err(PatternError::InvalidSyntax(
                    raw.to_string(),
                    "wildcards are not valid for IP addresses",
                ));
            }
            return Ok(Self {
                kind: HostKind::Wildcard(norm),
                port,
            });
        }

        if host_part.contains('*') {
            return Err(PatternError::InvalidSyntax(
                raw.to_string(),
                "wildcard is only allowed as a leading '*.'",
            ));
        }

        // IPv4 literal
        if let Ok(v4) = host_part.parse::<Ipv4Addr>() {
            return Ok(Self {
                kind: HostKind::Ip(IpAddr::V4(v4)),
                port,
            });
        }

        // Domain name
        let norm = validate_and_normalize_domain(raw, host_part)?;
        Ok(Self {
            kind: HostKind::Domain(norm),
            port,
        })
    }
}

fn parse_optional_port(raw: &str, suffix: &str) -> Result<Option<u16>, PatternError> {
    if suffix.is_empty() {
        return Ok(None);
    }
    let Some(digits) = suffix.strip_prefix(':') else {
        return Err(PatternError::InvalidSyntax(
            raw.to_string(),
            "unexpected trailing characters",
        ));
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(PatternError::InvalidPort(raw.to_string()));
    }
    let port: u16 = digits
        .parse()
        .map_err(|_| PatternError::InvalidPort(raw.to_string()))?;
    if port == 0 {
        return Err(PatternError::InvalidPort(raw.to_string()));
    }
    Ok(Some(port))
}

fn validate_and_normalize_domain(raw: &str, domain: &str) -> Result<String, PatternError> {
    if domain.is_empty() || domain == "." {
        return Err(PatternError::InvalidSyntax(
            raw.to_string(),
            "empty domain name",
        ));
    }
    // Strip at most one trailing dot.
    let trimmed = domain.strip_suffix('.').unwrap_or(domain);
    if trimmed.is_empty() || trimmed.len() > 253 {
        return Err(PatternError::InvalidSyntax(
            raw.to_string(),
            "invalid domain length",
        ));
    }
    for label in trimmed.split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err(PatternError::InvalidSyntax(
                raw.to_string(),
                "invalid domain label",
            ));
        }
        if label.starts_with('-') || label.ends_with('-') {
            return Err(PatternError::InvalidSyntax(
                raw.to_string(),
                "domain label cannot start or end with '-'",
            ));
        }
        if !label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(PatternError::InvalidSyntax(
                raw.to_string(),
                "domain label contains invalid characters",
            ));
        }
    }
    Ok(trimmed.to_ascii_lowercase())
}

fn normalize_host_for_match(host: &str) -> String {
    let stripped = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);
    let no_dot = stripped.strip_suffix('.').unwrap_or(stripped);
    no_dot.to_ascii_lowercase()
}

/// Returns `true` if the requested host name or literal IP is local
/// (`localhost`, `*.localhost`, `127.0.0.0/8`, or `::1`).
pub(crate) fn is_local_host(host: &str) -> bool {
    let norm = normalize_host_for_match(host);
    if norm == "localhost" || norm.ends_with(".localhost") {
        return true;
    }
    norm.parse::<IpAddr>().is_ok_and(is_loopback_ip)
}

fn is_loopback_ip(ip: IpAddr) -> bool {
    match unpack_ipv4(ip) {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => v6.is_loopback(),
    }
}

/// Default policy when no explicit rule matches a host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetDefault {
    /// Allow public hosts (used by the browser when no allowlist is configured).
    Public,
    /// Refuse unlisted hosts (used by the sandbox allowlist).
    Deny,
}

/// Network allow/deny policy evaluated by the forward proxy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetPolicy {
    /// Fallback behaviour when no `allow` or `block` pattern matches.
    pub default: NetDefault,
    /// Allowed host patterns.
    pub allow: Vec<HostPattern>,
    /// Blocked host patterns (always beat `allow`).
    pub block: Vec<HostPattern>,
    /// Loopback ports allowed regardless of `allow` / `default` (e.g. Zeal's bridge port).
    pub internal_allow: Vec<u16>,
    /// Loopback ports refused unconditionally (beats `internal_allow`).
    pub internal_deny: Vec<u16>,
}

/// Address classes permitted after DNS resolution for an allowed host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AddressRule {
    /// Whether loopback addresses (`127.0.0.0/8`, `::1`) are allowed.
    pub loopback: bool,
    /// Whether private / CGNAT / ULA addresses are allowed.
    pub private: bool,
}

/// Outcome of checking a requested `(host, port)` before DNS resolution.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostVerdict {
    /// Host is allowed if all resolved IP addresses satisfy [`AddressRule`].
    Allow(AddressRule),
    /// Host is refused immediately (no DNS lookup).
    Deny,
}

impl NetPolicy {
    /// Evaluates the policy in strict precedence order:
    /// `internal_deny` -> `internal_allow` -> `block` -> `allow` -> `default`.
    #[must_use]
    pub fn check_host(&self, host: &str, port: u16, loopback_open: bool) -> HostVerdict {
        if port == 0 || host.is_empty() {
            return HostVerdict::Deny;
        }

        let local = is_local_host(host);

        if local {
            if self.internal_deny.contains(&port) {
                return HostVerdict::Deny;
            }
            if self.internal_allow.contains(&port) {
                return HostVerdict::Allow(AddressRule {
                    loopback: true,
                    private: false,
                });
            }
        }

        if self.block.iter().any(|pat| pat.blocks(host, port)) {
            return HostVerdict::Deny;
        }

        let mut matched_allow = false;
        let mut allow_loopback = false;
        let mut allow_private = false;
        for pat in &self.allow {
            if pat.matches(host, port) {
                matched_allow = true;
                if pat.is_loopback() {
                    allow_loopback = true;
                }
                if !pat.is_wildcard() {
                    allow_private = true;
                }
            }
        }
        if matched_allow {
            if loopback_open && local {
                allow_loopback = true;
            }
            return HostVerdict::Allow(AddressRule {
                loopback: allow_loopback,
                private: allow_private,
            });
        }

        if loopback_open && local {
            return HostVerdict::Allow(AddressRule {
                loopback: true,
                private: false,
            });
        }

        match self.default {
            NetDefault::Public => HostVerdict::Allow(AddressRule {
                loopback: false,
                private: false,
            }),
            NetDefault::Deny => HostVerdict::Deny,
        }
    }

    /// Returns `true` if `ip`, an answer of the lookup for `host`, is a blocked address.
    ///
    /// [`Self::check_host`] sees only the text of the request. A blocked address can also be
    /// written in another form (`1572395042`, `::ffff:93.184.216.34`) or stand behind a name.
    #[must_use]
    pub fn blocks_address(&self, host: &str, ip: IpAddr, port: u16) -> bool {
        if is_local_host(host) && self.internal_allow.contains(&port) {
            return false;
        }
        let ip = unpack_ipv4(ip);
        self.block.iter().any(|pat| {
            matches!(pat.kind, HostKind::Ip(blocked) if unpack_ipv4(blocked) == ip)
                && pat.port.is_none_or(|p| p == port)
        })
    }
}

/// Unpacks IPv4 addresses embedded inside IPv6:
/// - IPv4-mapped (`::ffff:0:0/96`)
/// - NAT64 well-known prefix (`64:ff9b::/96`)
/// - 6to4 (`2002::/16`)
fn unpack_ipv4(ip: IpAddr) -> IpAddr {
    let IpAddr::V6(v6) = ip else {
        return ip;
    };
    if let Some(v4) = v6.to_ipv4_mapped() {
        return IpAddr::V4(v4);
    }
    let seg = v6.segments();
    // NAT64 well-known prefix: 64:ff9b::/96
    if seg[0] == 0x0064
        && seg[1] == 0xff9b
        && seg[2] == 0
        && seg[3] == 0
        && seg[4] == 0
        && seg[5] == 0
    {
        let raw = ((u32::from(seg[6])) << 16) | u32::from(seg[7]);
        return IpAddr::V4(Ipv4Addr::from(raw));
    }
    // 6to4 prefix: 2002::/16
    if seg[0] == 0x2002 {
        let raw = ((u32::from(seg[1])) << 16) | u32::from(seg[2]);
        return IpAddr::V4(Ipv4Addr::from(raw));
    }
    IpAddr::V6(v6)
}

/// Checks whether a single resolved IP address is permitted under `rule`.
///
/// Embedded IPv4 addresses (`::ffff:`, `64:ff9b::/96`, `2002::/16`) are unpacked
/// before classification. Unspecified, local-use NAT64 (`64:ff9b:1::/48`), multicast, broadcast, link-local, and
/// cloud metadata addresses (`169.254.169.254`, `fd00:ec2::254`) are never allowed.
#[must_use]
pub fn check_address(ip: IpAddr, rule: AddressRule) -> bool {
    match unpack_ipv4(ip) {
        IpAddr::V4(v4) => check_ipv4(v4, rule),
        IpAddr::V6(v6) => check_ipv6(v6, rule),
    }
}

fn check_ipv4(v4: Ipv4Addr, rule: AddressRule) -> bool {
    let octets = v4.octets();
    // Unspecified / "this network" (0.0.0.0/8), broadcast, multicast, link-local (incl. 169.254.169.254), reserved (240.0.0.0/4)
    if v4.is_unspecified()
        || octets[0] == 0
        || v4.is_broadcast()
        || v4.is_multicast()
        || v4.is_link_local()
        || octets[0] >= 240
    {
        return false;
    }
    if v4.is_loopback() {
        return rule.loopback;
    }
    // RFC 1918 private or CGNAT 100.64.0.0/10
    let is_cgnat = octets[0] == 100 && (octets[1] & 0b1100_0000) == 64;
    if v4.is_private() || is_cgnat {
        return rule.private;
    }
    true
}

fn check_ipv6(v6: Ipv6Addr, rule: AddressRule) -> bool {
    let seg = v6.segments();
    // AWS IPv6 metadata endpoint fd00:ec2::254 (must be checked before ULA).
    const AWS_IMDS_V6: Ipv6Addr = Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254);
    if v6 == AWS_IMDS_V6 {
        return false;
    }
    // Unspecified (::), multicast (ff00::/8), link-local (fe80::/10)
    if v6.is_unspecified() || v6.is_multicast() || (seg[0] & 0xffc0) == 0xfe80 {
        return false;
    }
    if v6.is_loopback() {
        return rule.loopback;
    }
    // IPv4-compatible (::/96), long out of use: no public host has such an address.
    if seg[..6] == [0; 6] {
        return false;
    }
    // Local-use NAT64 (64:ff9b:1::/48). Only the local network knows which part of the
    // address holds the IPv4 address.
    if seg[..3] == [0x64, 0xff9b, 1] {
        return false;
    }
    // Unique local address (fc00::/7) and its predecessor, site-local (fec0::/10)
    if (seg[0] & 0xfe00) == 0xfc00 || (seg[0] & 0xffc0) == 0xfec0 {
        return rule.private;
    }
    true
}
