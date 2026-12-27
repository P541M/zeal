use std::net::IpAddr;
use std::str::FromStr;

use zeal_sandbox::net_policy::{
    AddressRule, HostPattern, HostVerdict, NetDefault, NetPolicy, check_address,
};

#[test]
fn patterns_that_parse() {
    let cases = [
        ("example.com", "example.com", false, false),
        ("Example.COM.", "example.com", false, false),
        ("*.example.com:8443", "*.example.com:8443", true, false),
        ("127.0.0.1:3000", "127.0.0.1:3000", false, true),
        ("[::1]:3000", "[::1]:3000", false, true),
        ("localhost", "localhost", false, true),
    ];

    for (input, expected_display, expected_wildcard, expected_loopback) in cases {
        let parsed = HostPattern::from_str(input)
            .unwrap_or_else(|err| panic!("expected '{input}' to parse, got error: {err}"));
        assert_eq!(parsed.to_string(), expected_display, "input: {input}");
        assert_eq!(parsed.is_wildcard(), expected_wildcard, "input: {input}");
        assert_eq!(parsed.is_loopback(), expected_loopback, "input: {input}");
    }
}

#[test]
fn patterns_that_do_not() {
    let invalid = [
        "*",
        "*.",
        "http://a",
        "a/b",
        "a b",
        "a:0",
        "a:70000",
        "a.*.b",
        "m\u{00fc}nchen.de",
        "",
    ];

    for input in invalid {
        assert!(
            HostPattern::from_str(input).is_err(),
            "expected '{input}' to be rejected"
        );
    }
}

#[test]
fn wildcards_do_not_match_the_domain_itself() {
    let pat = HostPattern::from_str("*.example.com").unwrap();
    assert!(!pat.matches("example.com", 443));
    assert!(!pat.matches("notexample.com", 443));
    assert!(pat.matches("api.example.com", 443));
    assert!(pat.matches("a.b.example.com", 80));
    assert!(pat.matches("API.EXAMPLE.COM.", 443));
}

#[test]
fn ports_default_to_80_and_443() {
    let pat = HostPattern::from_str("example.com").unwrap();
    assert!(pat.matches("example.com", 80));
    assert!(pat.matches("example.com", 443));
    assert!(!pat.matches("example.com", 22));
    assert!(!pat.matches("example.com", 8080));

    let explicit = HostPattern::from_str("*.example.com:8443").unwrap();
    assert!(explicit.matches("sub.example.com", 8443));
    assert!(!explicit.matches("sub.example.com", 443));
    assert!(!explicit.matches("sub.example.com", 80));
}

#[test]
fn loopback_patterns_match_every_port() {
    for text in ["localhost", "127.0.0.1", "[::1]"] {
        let pat = HostPattern::from_str(text).unwrap();
        assert!(pat.is_loopback(), "{text} should be loopback");
        let host = text.trim_start_matches('[').trim_end_matches(']');
        assert!(pat.matches(host, 80));
        assert!(pat.matches(host, 443));
        assert!(pat.matches(host, 3000));
        assert!(pat.matches(host, 5173));
        assert!(pat.matches(host, 65535));
    }

    let pinned = HostPattern::from_str("127.0.0.1:3000").unwrap();
    assert!(pinned.matches("127.0.0.1", 3000));
    assert!(!pinned.matches("127.0.0.1", 3001));
}

#[test]
fn rules_apply_in_order() {
    let policy = NetPolicy {
        default: NetDefault::Deny,
        allow: vec![
            HostPattern::from_str("example.com").unwrap(),
            HostPattern::from_str("*.example.com").unwrap(),
        ],
        block: vec![HostPattern::from_str("blocked.example.com").unwrap()],
        internal_allow: vec![4000, 5000],
        internal_deny: vec![4000],
    };

    // Port in both internal_deny and internal_allow is refused.
    assert_eq!(
        policy.check_host("127.0.0.1", 4000, true),
        HostVerdict::Deny
    );
    assert_eq!(
        policy.check_host("localhost", 4000, true),
        HostVerdict::Deny
    );

    // Port in internal_allow only is allowed with loopback=true.
    assert_eq!(
        policy.check_host("127.0.0.1", 5000, false),
        HostVerdict::Allow(AddressRule {
            loopback: true,
            private: false,
        })
    );

    // block beats allow.
    assert_eq!(
        policy.check_host("blocked.example.com", 443, false),
        HostVerdict::Deny
    );

    // Exact allow gives private=true; wildcard allow gives private=false.
    assert_eq!(
        policy.check_host("example.com", 443, false),
        HostVerdict::Allow(AddressRule {
            loopback: false,
            private: true,
        })
    );
    assert_eq!(
        policy.check_host("sub.example.com", 443, false),
        HostVerdict::Allow(AddressRule {
            loopback: false,
            private: false,
        })
    );
}

#[test]
fn addresses() {
    let none = AddressRule {
        loopback: false,
        private: false,
    };
    let loopback_only = AddressRule {
        loopback: true,
        private: false,
    };
    let private_only = AddressRule {
        loopback: false,
        private: true,
    };
    let both = AddressRule {
        loopback: true,
        private: true,
    };

    // (ip, allowed_with_none, allowed_with_loopback, allowed_with_private, allowed_with_both)
    let table: &[(&str, bool, bool, bool, bool)] = &[
        // Never allowed: unspecified, multicast, broadcast, link-local, metadata
        ("0.0.0.0", false, false, false, false),
        ("::", false, false, false, false),
        ("224.0.0.1", false, false, false, false),
        ("ff02::1", false, false, false, false),
        ("255.255.255.255", false, false, false, false),
        ("169.254.1.1", false, false, false, false),
        ("169.254.169.254", false, false, false, false),
        ("fe80::1", false, false, false, false),
        ("fd00:ec2::254", false, false, false, false),
        ("::7f00:1", false, false, false, false),
        ("::a00:1", false, false, false, false),
        // Addresses that a local NAT64 translates, to where it alone knows
        ("64:ff9b:1::7f00:1", false, false, false, false),
        ("64:ff9b:1:a00:0:100::", false, false, false, false),
        // Loopback (direct and IPv4-in-IPv6 unpacked)
        ("127.0.0.1", false, true, false, true),
        ("127.255.0.1", false, true, false, true),
        ("::1", false, true, false, true),
        ("::ffff:127.0.0.1", false, true, false, true),
        ("64:ff9b::7f00:1", false, true, false, true),
        ("2002:7f00:1::", false, true, false, true),
        // Private, CGNAT, ULA (direct and IPv4-in-IPv6 unpacked)
        ("10.0.0.1", false, false, true, true),
        ("172.16.0.1", false, false, true, true),
        ("192.168.1.1", false, false, true, true),
        ("100.64.0.1", false, false, true, true),
        ("fc00::1", false, false, true, true),
        ("fd12:3456::1", false, false, true, true),
        ("fec0::1", false, false, true, true),
        ("feff::1", false, false, true, true),
        ("::ffff:10.0.0.1", false, false, true, true),
        ("::ffff:169.254.169.254", false, false, false, false),
        // Public
        ("93.184.216.34", true, true, true, true),
        ("2606:2800:220:1:248:1893:25c8:1946", true, true, true, true),
    ];

    for &(ip_str, exp_none, exp_lo, exp_priv, exp_both) in table {
        let ip: IpAddr = ip_str.parse().unwrap();
        assert_eq!(check_address(ip, none), exp_none, "{ip_str} with none");
        assert_eq!(
            check_address(ip, loopback_only),
            exp_lo,
            "{ip_str} with loopback_only"
        );
        assert_eq!(
            check_address(ip, private_only),
            exp_priv,
            "{ip_str} with private_only"
        );
        assert_eq!(check_address(ip, both), exp_both, "{ip_str} with both");
    }
}

#[test]
fn the_gate_opens_only_local_names() {
    let public_policy = NetPolicy {
        default: NetDefault::Public,
        allow: vec![],
        block: vec![],
        internal_allow: vec![],
        internal_deny: vec![],
    };

    // Gate open: localhost:3000 gets loopback=true and 127.0.0.1 passes.
    let local_verdict = public_policy.check_host("localhost", 3000, true);
    match local_verdict {
        HostVerdict::Allow(rule) => {
            assert!(rule.loopback);
            assert!(check_address("127.0.0.1".parse().unwrap(), rule));
        }
        HostVerdict::Deny => panic!("expected localhost:3000 to be allowed when gate is open"),
    }

    // Gate open: rebind.example.com is NOT a local name, so 127.0.0.1 is still refused.
    let rebind_verdict = public_policy.check_host("rebind.example.com", 3000, true);
    match rebind_verdict {
        HostVerdict::Allow(rule) => {
            assert!(!rule.loopback);
            assert!(!check_address("127.0.0.1".parse().unwrap(), rule));
        }
        HostVerdict::Deny => panic!("expected rebind.example.com to get public address rule"),
    }

    // Gate closed: localhost:3000 cannot reach 127.0.0.1.
    let closed_verdict = public_policy.check_host("localhost", 3000, false);
    if let HostVerdict::Allow(rule) = closed_verdict {
        assert!(!check_address("127.0.0.1".parse().unwrap(), rule));
    }
}

#[test]
fn a_block_entry_without_a_port_blocks_every_port() {
    let policy = |entry: &str, default| NetPolicy {
        internal_allow: vec![],
        internal_deny: vec![],
        block: vec![HostPattern::from_str(entry).unwrap()],
        allow: vec![HostPattern::from_str("example.com:8443").unwrap()],
        default,
    };

    for default in [NetDefault::Public, NetDefault::Deny] {
        let whole_host = policy("example.com", default);
        for port in [80, 443, 8443, 9000] {
            assert_eq!(
                whole_host.check_host("example.com", port, false),
                HostVerdict::Deny,
                "port {port}"
            );
        }
    }

    let wildcard = policy("*.example.com", NetDefault::Public);
    assert_eq!(
        wildcard.check_host("a.example.com", 8443, false),
        HostVerdict::Deny
    );

    // An entry with a port blocks that port only.
    let one_port = policy("example.com:9000", NetDefault::Public);
    assert_eq!(
        one_port.check_host("example.com", 9000, false),
        HostVerdict::Deny
    );
    assert_ne!(
        one_port.check_host("example.com", 443, false),
        HostVerdict::Deny
    );
}

#[test]
fn blocked_addresses_are_compared_in_one_form() {
    let policy = NetPolicy {
        default: NetDefault::Public,
        allow: vec![],
        block: ["93.184.216.34", "[2606:4700::1]:443", "127.0.0.1"]
            .iter()
            .map(|entry| HostPattern::from_str(entry).unwrap())
            .collect(),
        internal_allow: vec![5000],
        internal_deny: vec![],
    };
    let blocked = |host: &str, ip: &str, port| {
        policy.blocks_address(host, IpAddr::from_str(ip).unwrap(), port)
    };

    for ip in [
        "93.184.216.34",
        "::ffff:93.184.216.34",
        "64:ff9b::5db8:d822",
    ] {
        assert!(blocked("alias.example.com", ip, 8443), "{ip}");
    }
    assert!(!blocked("alias.example.com", "93.184.216.35", 443));

    // An entry with a port blocks that port only.
    assert!(blocked("alias.example.com", "2606:4700::1", 443));
    assert!(!blocked("alias.example.com", "2606:4700::1", 8443));

    // Zeal's own port stays reachable: `internal_allow` comes before `block`.
    assert!(!blocked("localhost", "127.0.0.1", 5000));
    assert!(blocked("localhost", "127.0.0.1", 5001));
    assert!(blocked("alias.example.com", "127.0.0.1", 5000));
}

#[test]
fn a_pattern_covers_what_it_allows() {
    let pattern = |text: &str| text.parse::<HostPattern>().expect(text);
    for (outer, inner) in [
        ("a.test", "a.test"),
        ("a.test", "a.test:443"),
        ("a.test:8443", "a.test:8443"),
        ("*.a.test", "b.a.test"),
        ("*.a.test", "*.a.test"),
        ("*.a.test", "*.b.a.test"),
        ("localhost", "localhost:3000"),
        ("10.0.0.1", "10.0.0.1"),
    ] {
        assert!(pattern(outer).covers(&pattern(inner)), "{outer} {inner}");
    }
    for (outer, inner) in [
        ("a.test", "b.a.test"),
        ("a.test", "a.test:8443"),
        ("a.test:443", "a.test"),
        ("*.a.test", "a.test"),
        ("a.test", "*.a.test"),
        ("*.b.a.test", "*.a.test"),
        ("10.0.0.1", "10.0.0.2"),
    ] {
        assert!(!pattern(outer).covers(&pattern(inner)), "{outer} {inner}");
    }
}
