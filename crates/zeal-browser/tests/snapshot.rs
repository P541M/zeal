use serde_json::{Value, json};
use zeal_browser::logs::{PageLog, from_cdp};
use zeal_browser::snapshot::render_tree;
use zeal_protocol::BrowserLogKind;

#[test]
fn snapshot_lists_roles_names_and_refs() {
    let raw: Value =
        serde_json::from_str(include_str!("fixtures/ax_form.json")).expect("ax_form.json");
    let rendered = render_tree(&raw, 40_000);
    let expected = "\
RootWebArea \"Sign in\"
  heading \"Welcome\"
  textbox \"Email\" [ref=11] value=\"alice@example.com\" (focused)
  checkbox \"Remember me\" [ref=12] (checked)
  button \"Submit\" [ref=13] (disabled)";
    assert_eq!(rendered, expected);
}

#[test]
fn snapshot_hides_password_values() {
    let raw: Value =
        serde_json::from_str(include_str!("fixtures/ax_password.json")).expect("ax_password.json");
    let rendered = render_tree(&raw, 40_000);
    assert!(!rendered.contains("hunter2"), "password leaked: {rendered}");
    assert!(rendered.contains("value=[hidden]"), "{rendered}");
}

#[test]
fn snapshot_is_cut_with_a_notice() {
    // Small fixture cut at tight limit.
    let small: Value =
        serde_json::from_str(include_str!("fixtures/ax_large.json")).expect("ax_large.json");
    let cut_small = render_tree(&small, 120);
    assert!(cut_small.chars().count() <= 120, "{cut_small}");
    assert!(
        cut_small.ends_with(" more nodes]"),
        "missing cut notice: {cut_small}"
    );
    assert!(cut_small.contains("[cut: "), "{cut_small}");

    // Large tree cut at 40 000 characters.
    let mut nodes = vec![json!({
        "nodeId": "1",
        "ignored": false,
        "role": { "type": "role", "value": "RootWebArea" },
        "name": { "type": "computedString", "value": "Big" },
        "childIds": (2..=2000).map(|i| i.to_string()).collect::<Vec<_>>()
    })];
    for i in 2..=2000 {
        nodes.push(json!({
            "nodeId": i.to_string(),
            "ignored": false,
            "role": { "type": "role", "value": "StaticText" },
            "name": { "type": "computedString", "value": format!("Row {i}: {}", "x".repeat(40)) }
        }));
    }
    let big = json!({ "nodes": nodes });
    let rendered = render_tree(&big, 40_000);
    assert!(rendered.chars().count() <= 40_000);
    assert!(
        rendered.contains("[cut: ") && rendered.ends_with(" more nodes]"),
        "expected cut notice at end"
    );
}

#[test]
fn log_keeps_200_entries_and_redacts() {
    let mut log = PageLog::new();
    for i in 0..10_000u64 {
        let text = if i == 9_999 {
            "leaked sk-ant-api03-secretvalue1234567890"
        } else {
            "hello"
        };
        log.push(
            BrowserLogKind::Console,
            "log",
            text,
            "https://example.com/a?token=xyz",
            None,
        );
    }
    let entries = log.console();
    assert_eq!(entries.len(), 200);
    assert_eq!(entries.first().expect("first").seq, 9_801);
    let last = entries.last().expect("last");
    assert_eq!(last.seq, 10_000);
    assert!(last.text.contains("[REDACTED]"), "{}", last.text);
    assert!(!last.text.contains("secretvalue"), "{}", last.text);
    assert_eq!(last.url, "https://example.com/a?…");

    // Verify from_cdp maps console and network events.
    let parsed = from_cdp(
        "Runtime.consoleAPICalled",
        &json!({
            "type": "error",
            "args": [{ "value": "boom" }],
            "stackTrace": { "callFrames": [{ "url": "https://example.com/app.js?k=1" }] }
        }),
    )
    .expect("from_cdp");
    assert_eq!(parsed.0, BrowserLogKind::Console);
    assert_eq!(parsed.1, "error");
    assert_eq!(parsed.2, "boom");
}

#[test]
fn new_errors_are_attached_once() {
    let mut log = PageLog::new();
    log.push(BrowserLogKind::Console, "log", "ok", "", None);
    log.push(BrowserLogKind::Console, "error", "err1", "", None);
    log.push(BrowserLogKind::Exception, "error", "exc1", "", None);
    log.push(
        BrowserLogKind::Request,
        "error",
        "Not Found",
        "https://example.com/missing",
        Some(404),
    );
    log.push(
        BrowserLogKind::Request,
        "info",
        "OK",
        "https://example.com/ok",
        Some(200),
    );

    let first = log.take_new_errors(20);
    assert_eq!(first.len(), 3);
    assert_eq!(first[0].text, "err1");
    assert_eq!(first[1].text, "exc1");
    assert_eq!(first[2].status, Some(404));

    let second = log.take_new_errors(20);
    assert!(second.is_empty(), "second call must be empty: {second:?}");
}

#[test]
fn a_very_deep_page_neither_overflows_the_stack_nor_grows_without_limit() {
    const DEPTH: usize = 200_000;
    let nodes: Vec<Value> = (0..DEPTH)
        .map(|i| {
            json!({
                "nodeId": i.to_string(),
                "ignored": false,
                "role": { "type": "role", "value": "group" },
                "name": { "type": "computedString", "value": "n" },
                "childIds": [(i + 1).to_string()]
            })
        })
        .collect();

    let rendered = render_tree(&Value::Array(nodes), 40_000);

    assert!(rendered.chars().count() <= 40_000);
    assert!(rendered.ends_with(" more nodes]"));
    // The indentation stops growing, so deep nodes still fit into the budget.
    let widest = rendered.lines().map(str::len).max().unwrap_or(0);
    assert!(widest <= 120, "a line has {widest} bytes");
}

#[test]
fn text_inside_a_password_field_is_hidden() {
    let nodes = json!([
        {
            "nodeId": "1",
            "ignored": false,
            "role": { "type": "role", "value": "textbox" },
            "name": { "type": "computedString", "value": "Password" },
            "value": { "type": "string", "value": "hunter2" },
            "backendDOMNodeId": 5,
            "properties": [
                { "name": "protected", "value": { "type": "boolean", "value": true } }
            ],
            "childIds": ["2"]
        },
        {
            "nodeId": "2",
            "ignored": true,
            "childIds": ["3"]
        },
        {
            "nodeId": "3",
            "ignored": false,
            "role": { "type": "role", "value": "StaticText" },
            "name": { "type": "computedString", "value": "hunter2" }
        }
    ]);
    let rendered = render_tree(&nodes, 40_000);
    assert_eq!(rendered, "textbox \"Password\" [ref=5] value=[hidden]");
}
