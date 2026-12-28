use rusqlite::Connection;
use tempfile::TempDir;
use zeal_core::EventStore;
use zeal_core::pins::{check_pin, render_pins};
use zeal_protocol::{PinSource, PinnedItem};

#[test]
fn pins_survive_reopening_and_can_be_removed() {
    let state = TempDir::new().expect("state");
    let ws = TempDir::new().expect("ws");
    let db_path = state.path().join("zeal.db");

    let store = EventStore::open(&db_path).expect("open");
    let session = store
        .create_session(&ws.path().to_string_lossy(), Some("pin-test"))
        .expect("create session");

    assert!(store.pins(&session.id).expect("empty pins").is_empty());

    let after_one = store
        .add_pin(
            &session.id,
            PinSource::Text {
                content: "always run cargo test".to_string(),
            },
        )
        .expect("add pin 1");
    assert_eq!(after_one.len(), 1);
    let pin1_id = after_one[0].id.clone();

    let after_two = store
        .add_pin(
            &session.id,
            PinSource::File {
                path: "README.md".to_string(),
            },
        )
        .expect("add pin 2");
    assert_eq!(after_two.len(), 2);
    drop(store);

    // Reopen database and verify pins survived.
    let reopened = EventStore::open(&db_path).expect("reopen");
    let loaded = reopened.pins(&session.id).expect("load pins");
    assert_eq!(loaded, after_two);

    // Remove by 8-char prefix.
    let remaining = reopened
        .remove_pin(&session.id, &pin1_id[..8])
        .expect("remove pin 1");
    assert_eq!(remaining.len(), 1);
    assert_eq!(
        remaining[0].source,
        PinSource::File {
            path: "README.md".to_string()
        }
    );
}

#[test]
fn limits_are_enforced() {
    let state = TempDir::new().expect("state");
    let ws = TempDir::new().expect("ws");
    let store = EventStore::open(&state.path().join("zeal.db")).expect("open");
    let session = store
        .create_session(&ws.path().to_string_lossy(), None)
        .expect("create");

    // Text longer than 4,000 chars is refused by check_pin.
    let too_long = "a".repeat(4_001);
    assert!(
        check_pin(ws.path(), PinSource::Text { content: too_long }, &[]).is_err(),
        "text > 4000 chars must be rejected"
    );

    // File larger than 24,000 bytes is refused by check_pin.
    let big_file = ws.path().join("big.txt");
    std::fs::write(&big_file, "x".repeat(24_001)).expect("write big");
    assert!(
        check_pin(
            ws.path(),
            PinSource::File {
                path: "big.txt".to_string()
            },
            &[],
        )
        .is_err(),
        "file > 24000 bytes must be rejected"
    );

    // 20 pins succeed; 21st is refused.
    for i in 0..20 {
        store
            .add_pin(
                &session.id,
                PinSource::Text {
                    content: format!("pin number {i}"),
                },
            )
            .expect("within 20-pin limit");
    }
    assert!(
        store
            .add_pin(
                &session.id,
                PinSource::Text {
                    content: "pin 21".to_string(),
                },
            )
            .is_err(),
        "21st pin must be rejected"
    );
    assert_eq!(store.pins(&session.id).expect("pins").len(), 20);
}

#[test]
fn broken_json_is_an_error_and_is_kept() {
    let state = TempDir::new().expect("state");
    let ws = TempDir::new().expect("ws");
    let db_path = state.path().join("zeal.db");
    let store = EventStore::open(&db_path).expect("open");
    let session = store
        .create_session(&ws.path().to_string_lossy(), None)
        .expect("create");

    // Corrupt pinned_context_json directly in SQLite.
    let raw = Connection::open(&db_path).expect("raw conn");
    raw.execute(
        "UPDATE sessions SET pinned_context_json = '{not valid json' WHERE id = ?1",
        [&session.id],
    )
    .expect("corrupt");

    assert!(store.pins(&session.id).is_err());
    assert!(
        store
            .add_pin(
                &session.id,
                PinSource::Text {
                    content: "new".to_string()
                }
            )
            .is_err()
    );
    assert!(store.remove_pin(&session.id, "1234").is_err());

    // Verify broken JSON was NOT overwritten.
    let stored: String = raw
        .query_row(
            "SELECT pinned_context_json FROM sessions WHERE id = ?1",
            [&session.id],
            |row| row.get(0),
        )
        .expect("select");
    assert_eq!(stored, "{not valid json");
}

#[test]
fn protected_and_outside_files_are_refused() {
    let parent = TempDir::new().expect("parent");
    let ws = parent.path().join("ws");
    let outside = parent.path().join("outside.txt");
    std::fs::create_dir_all(ws.join(".git")).expect("mkdir .git");
    std::fs::create_dir_all(ws.join(".zeal")).expect("mkdir .zeal");
    std::fs::create_dir_all(ws.join("sub")).expect("mkdir sub");

    std::fs::write(&outside, "outside secret").expect("outside");
    std::fs::write(ws.join(".env"), "SECRET=1").expect(".env");
    std::fs::write(ws.join(".git/config"), "[core]").expect(".git/config");
    std::fs::write(ws.join(".zeal/config.toml"), "ok = true").expect(".zeal/config.toml");
    std::fs::write(ws.join("key.pem"), "PRIVATE KEY").expect("key.pem");
    std::fs::write(ws.join("custom.secret"), "top secret").expect("custom.secret");
    std::fs::write(ws.join("binary.bin"), [0u8, 0xff, 0xfe, 0x01]).expect("binary");
    std::fs::write(ws.join("good.txt"), "hello").expect("good");

    let globs = vec!["*.secret".to_string()];

    let mut refused = vec![
        ".env".to_string(),
        ".git/config".to_string(),
        ".zeal/config.toml".to_string(),
        "key.pem".to_string(),
        "custom.secret".to_string(),
        "../outside.txt".to_string(),
        outside.to_string_lossy().into_owned(),
        "sub".to_string(),
        "binary.bin".to_string(),
    ];
    #[cfg(windows)]
    refused.push(".ENV".to_string());

    for path in refused {
        assert!(
            check_pin(&ws, PinSource::File { path: path.clone() }, &globs).is_err(),
            "expected '{path}' to be refused"
        );
    }

    let ok = check_pin(
        &ws,
        PinSource::File {
            path: "good.txt".to_string(),
        },
        &globs,
    )
    .expect("good.txt should be allowed");
    assert_eq!(
        ok,
        PinSource::File {
            path: "good.txt".to_string()
        }
    );
}

#[test]
fn a_link_that_later_leaves_the_workspace_is_refused_at_render() {
    let parent = TempDir::new().expect("parent");
    let ws = parent.path().join("ws");
    let outside_dir = parent.path().join("outside_dir");
    std::fs::create_dir_all(ws.join("docs")).expect("mkdir docs");
    std::fs::create_dir_all(&outside_dir).expect("mkdir outside");
    std::fs::write(ws.join("docs/guide.md"), "safe workspace guide").expect("write safe");
    std::fs::write(outside_dir.join("guide.md"), "OUTSIDE SECRET DATA").expect("write outside");

    // Pinning succeeds while docs/ is a real directory inside the workspace.
    let checked = check_pin(
        &ws,
        PinSource::File {
            path: "docs/guide.md".to_string(),
        },
        &[],
    )
    .expect("initial pin should succeed");
    let pins = vec![PinnedItem {
        id: "pin-1234".to_string(),
        source: checked,
    }];

    // Replace docs/ with a junction (Windows) or symlink (Unix) pointing outside.
    std::fs::remove_dir_all(ws.join("docs")).expect("remove docs");
    #[cfg(windows)]
    {
        let output = std::process::Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &ws.join("docs").to_string_lossy(),
                &outside_dir.to_string_lossy(),
            ])
            .output()
            .expect("mklink /J");
        assert!(output.status.success(), "mklink /J failed");
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside_dir, ws.join("docs")).expect("symlink");
    }

    let rendered = render_pins(&ws, &pins, &[]).expect("render should produce a block");
    assert!(
        !rendered.contains("OUTSIDE SECRET DATA"),
        "outside file content must never leak: {rendered}"
    );
    assert!(
        rendered.contains("docs/guide.md") && rendered.contains("outside"),
        "expected visible reason for refused pin: {rendered}"
    );
}

#[test]
fn a_grown_file_is_cut_with_a_note() {
    let ws = TempDir::new().expect("ws");
    let file = ws.path().join("notes.txt");
    std::fs::write(&file, "short initial content").expect("write short");

    let checked = check_pin(
        ws.path(),
        PinSource::File {
            path: "notes.txt".to_string(),
        },
        &[],
    )
    .expect("pin small file");
    let pins = vec![PinnedItem {
        id: "pin-grown".to_string(),
        source: checked,
    }];

    // File grows past 24,000 bytes after being pinned.
    std::fs::write(&file, format!("START-{}", "a".repeat(30_000))).expect("grow file");

    let rendered = render_pins(ws.path(), &pins, &[]).expect("render");
    assert!(rendered.contains("START-"));
    assert!(
        rendered.contains("truncated"),
        "expected visible truncation note: {}",
        &rendered[rendered.len().saturating_sub(200)..]
    );
    assert!(
        rendered.len() < 26_000,
        "rendered grown file should be bounded, got {} bytes",
        rendered.len()
    );
}

#[test]
fn file_content_and_text_are_redacted() {
    let ws = TempDir::new().expect("ws");
    let secret = "sk-ant-api03-abcdefghijklmnopqrstuvwxyz1234567890";
    std::fs::write(ws.path().join("doc.txt"), format!("token={secret}")).expect("write doc");

    let checked_text = check_pin(
        ws.path(),
        PinSource::Text {
            content: format!("remember {secret}"),
        },
        &[],
    )
    .expect("check text");
    match &checked_text {
        PinSource::Text { content } => assert!(!content.contains(secret)),
        _ => panic!("expected Text"),
    }

    let checked_file = check_pin(
        ws.path(),
        PinSource::File {
            path: "doc.txt".to_string(),
        },
        &[],
    )
    .expect("check file");

    let pins = vec![
        PinnedItem {
            id: "pin-t".to_string(),
            source: checked_text,
        },
        PinnedItem {
            id: "pin-f".to_string(),
            source: checked_file,
        },
    ];
    let rendered = render_pins(ws.path(), &pins, &[]).expect("render");
    assert!(!rendered.contains(secret));
    assert!(rendered.contains("trust=\"user\""));
    assert!(rendered.contains("trust=\"data\""));
}

#[test]
fn a_secret_across_the_cut_of_a_long_file_is_redacted() {
    let ws = TempDir::new().expect("ws");
    let secret = "sk-ant-api03-abcdefghijklmnopqrstuvwxyz1234567890";
    let head = "a ".repeat(11_995);
    std::fs::write(
        ws.path().join("long.txt"),
        format!("{head}{secret} {}", "b ".repeat(4_000)),
    )
    .expect("write long file");
    let pins = vec![PinnedItem {
        id: "pin-long".to_string(),
        source: PinSource::File {
            path: "long.txt".to_string(),
        },
    }];
    let rendered = render_pins(ws.path(), &pins, &[]).expect("render");
    assert!(!rendered.contains("sk-ant"));
    assert!(rendered.contains("truncated"));
}

#[test]
fn a_long_file_with_invalid_text_is_refused() {
    let ws = TempDir::new().expect("ws");
    let mut bytes = b"start ".to_vec();
    bytes.push(0xff);
    bytes.extend(std::iter::repeat_n(b'a', 30_000));
    std::fs::write(ws.path().join("bad.txt"), bytes).expect("write");
    let pins = vec![PinnedItem {
        id: "pin-bad".to_string(),
        source: PinSource::File {
            path: "bad.txt".to_string(),
        },
    }];
    let rendered = render_pins(ws.path(), &pins, &[]).expect("render");
    assert!(rendered.contains("not a valid UTF-8"), "{rendered}");
}
