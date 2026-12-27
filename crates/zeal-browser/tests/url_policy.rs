use zeal_browser::BrowserError;
use zeal_browser::url_policy::{Hop, Origin, decide_hop, display_url, parse_page_url};

#[test]
fn page_urls_that_are_refused() {
    let refused = [
        "file:///C:/x",
        "chrome://version",
        "edge://settings",
        "devtools://x",
        "view-source:http://a",
        "data:text/html,x",
        "javascript:1",
        "blob:http://a/1",
        "ftp://a",
        "http://user:pw@a/",
        " JaVaScRiPt:1",
        "",
    ];
    for raw in refused {
        let err = parse_page_url(raw).expect_err(&format!("expected refusal for {raw:?}"));
        assert!(
            matches!(err, BrowserError::Refused(_)),
            "expected Refused for {raw:?}, got {err:?}"
        );
    }

    let blank = parse_page_url("about:blank").expect("about:blank must pass");
    assert_eq!(blank.url.as_str(), "about:blank");
    assert!(blank.local);
}

#[test]
fn origins_are_normalised() {
    let example = parse_page_url("HTTP://Example.COM:80/x").expect("example");
    assert_eq!(example.origin.as_str(), "http://example.com");
    assert!(!example.local);

    let https_default = parse_page_url("HTTPS://Example.COM:443/y").expect("https");
    assert_eq!(https_default.origin.as_str(), "https://example.com");

    let custom_port = parse_page_url("http://LOCALHOST:3000/app").expect("localhost");
    assert_eq!(custom_port.origin.as_str(), "http://localhost:3000");
    assert!(custom_port.local);

    let hex_loopback = parse_page_url("http://0x7f.1/").expect("hex loopback");
    assert!(hex_loopback.local, "0x7f.1 must be local");

    let int_loopback = parse_page_url("http://2130706433/").expect("int loopback");
    assert!(int_loopback.local, "2130706433 must be local");

    let evil = parse_page_url("http://localhost.evil.com/").expect("evil");
    assert!(!evil.local, "localhost.evil.com must not be local");
}

#[test]
fn hops() {
    let local = parse_page_url("http://localhost:3000/").expect("local");
    let public_a = parse_page_url("https://a.example/").expect("public a");
    let approved_a = |origin: &Origin| origin.as_str() == "https://a.example";
    let none_approved = |_: &Origin| false;

    // Non-local to local: refused with or without user control.
    assert!(matches!(
        decide_hop(
            Some(&public_a),
            "http://localhost:3000/",
            &approved_a,
            false
        ),
        Hop::Refuse(_)
    ));
    assert!(matches!(
        decide_hop(Some(&public_a), "http://localhost:3000/", &approved_a, true),
        Hop::Refuse(_)
    ));

    // Local to approved non-local: CloseGateFirst.
    assert_eq!(
        decide_hop(Some(&local), "https://a.example/page", &approved_a, false),
        Hop::CloseGateFirst
    );

    // Local to unapproved non-local without user control: Refuse naming browser_open + display_url.
    match decide_hop(
        Some(&local),
        "https://b.example/path?secret=123",
        &approved_a,
        false,
    ) {
        Hop::Refuse(msg) => {
            assert!(msg.contains("call browser_open for "), "{msg}");
            assert!(msg.contains("https://b.example/path?…"), "{msg}");
            assert!(!msg.contains("secret=123"), "{msg}");
        }
        other => panic!("expected Refuse, got {other:?}"),
    }

    // Local to any public origin under user control: CloseGateFirst.
    assert_eq!(
        decide_hop(Some(&local), "https://b.example/", &none_approved, true),
        Hop::CloseGateFirst
    );

    // Public to approved public: Continue.
    assert_eq!(
        decide_hop(
            Some(&public_a),
            "https://a.example/next",
            &approved_a,
            false
        ),
        Hop::Continue
    );

    // Public to unapproved public under user control: Continue.
    assert_eq!(
        decide_hop(Some(&public_a), "https://b.example/", &none_approved, true),
        Hop::Continue
    );

    // Local to local: Continue.
    assert_eq!(
        decide_hop(
            Some(&local),
            "http://127.0.0.1:8080/",
            &none_approved,
            false
        ),
        Hop::Continue
    );

    // Forbidden scheme: Refuse.
    assert!(matches!(
        decide_hop(Some(&local), "file:///etc/passwd", &approved_a, true),
        Hop::Refuse(_)
    ));
}

#[test]
fn display_url_hides_query_and_credentials() {
    let shown = display_url("https://alice:hunter2@example.com/callback?token=abc#frag");
    assert_eq!(shown, "https://example.com/callback?…");
    assert!(!shown.contains("token=abc"));
    assert!(!shown.contains("hunter2"));
    assert!(!shown.contains("alice"));

    let plain = display_url("https://example.com/docs");
    assert_eq!(plain, "https://example.com/docs");

    let long_path = format!("https://example.com/{}", "a".repeat(400));
    let shortened = display_url(&long_path);
    assert!(shortened.chars().count() <= 300);
}

#[test]
fn display_url_hides_credentials_of_a_url_that_cannot_be_parsed() {
    let shown = display_url("http://alice:hunter2@exa mple.com:99999/a?token=abc");
    assert!(!shown.contains("hunter2"), "{shown}");
    assert!(!shown.contains("alice"), "{shown}");
    assert!(!shown.contains("token=abc"), "{shown}");
    assert!(shown.contains("mple.com"), "{shown}");
}

#[test]
fn debug_output_has_no_query() {
    let page = parse_page_url("https://a.test/reset?token=hunter2#hunter3").expect("url");
    let debug = format!("{page:?}");
    assert!(debug.contains("https://a.test/reset"), "{debug}");
    assert!(!debug.contains("hunter"), "{debug}");
}
