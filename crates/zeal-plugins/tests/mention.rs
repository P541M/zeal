use zeal_plugins::{Found, Mention, find_mentions};

#[test]
fn finds_every_kind() {
    let cases: &[(&str, &[&str], Mention, &str)] = &[
        (
            "check @src/main.rs please",
            &["github"],
            Mention::Path {
                path: "src/main.rs".to_string(),
                lines: None,
                quoted: false,
            },
            "src/main.rs",
        ),
        (
            "look at @src/lib.rs:10-40",
            &["github"],
            Mention::Path {
                path: "src/lib.rs".to_string(),
                lines: Some((10, 40)),
                quoted: false,
            },
            "src/lib.rs:10-40",
        ),
        (
            "look at @src/lib.rs:L10-L40",
            &["github"],
            Mention::Path {
                path: "src/lib.rs".to_string(),
                lines: Some((10, 40)),
                quoted: false,
            },
            "src/lib.rs:L10-L40",
        ),
        (
            "read @\"a b.rs\" now",
            &["github"],
            Mention::Path {
                path: "a b.rs".to_string(),
                lines: None,
                quoted: true,
            },
            "a b.rs",
        ),
        (
            "read @\"a b.rs\":10-40 now",
            &["github"],
            Mention::Path {
                path: "a b.rs".to_string(),
                lines: Some((10, 40)),
                quoted: true,
            },
            "a b.rs:10-40",
        ),
        (
            "scan @crates/zeal-plugins/",
            &["github"],
            Mention::Path {
                path: "crates/zeal-plugins/".to_string(),
                lines: None,
                quoted: false,
            },
            "crates/zeal-plugins/",
        ),
        (
            "explain @symbol:PluginCatalog",
            &["github"],
            Mention::Symbol("PluginCatalog".to_string()),
            "symbol:PluginCatalog",
        ),
        (
            "review @git-diff",
            &["github"],
            Mention::GitDiff,
            "git-diff",
        ),
        (
            "review @git-staged",
            &["github"],
            Mention::GitStaged,
            "git-staged",
        ),
        (
            "review @git-branch",
            &["github"],
            Mention::GitBranch,
            "git-branch",
        ),
        (
            "inspect @commit:a1b2c3d",
            &["github"],
            Mention::Commit("a1b2c3d".to_string()),
            "commit:a1b2c3d",
        ),
        (
            "summarize @github:pr/123",
            &["github"],
            Mention::Plugin {
                id: "github".to_string(),
                item: "pr/123".to_string(),
            },
            "github:pr/123",
        ),
    ];

    for (text, plugins, expected_mention, expected_label) in cases {
        let found = find_mentions(text, plugins);
        assert_eq!(
            found,
            vec![Found {
                label: (*expected_label).to_string(),
                mention: expected_mention.clone(),
            }],
            "failed for input: {text}"
        );
    }
}

#[test]
fn ignores_what_is_not_a_mention() {
    assert!(find_mentions("email user@host.com today", &["github"]).is_empty());
    assert!(find_mentions("bare @ and @. and @,", &["github"]).is_empty());
    assert!(find_mentions("bare @github alone", &["github"]).is_empty());
    assert!(find_mentions("bare @symbol and @commit", &["github"]).is_empty());
    assert!(find_mentions("unknown @unknown:x plugin", &["github"]).is_empty());
    assert!(find_mentions("unclosed @\"no end quote", &["github"]).is_empty());
    assert!(find_mentions("empty @\"\" quote", &["github"]).is_empty());

    // @param gives an unquoted Path without a separator (Task 5 decides whether it exists).
    let found = find_mentions("see @param here", &["github"]);
    assert_eq!(
        found,
        vec![Found {
            label: "param".to_string(),
            mention: Mention::Path {
                path: "param".to_string(),
                lines: None,
                quoted: false,
            },
        }]
    );
}

#[test]
fn punctuation_and_quotes() {
    let text = "Compare (@src/a.rs), [@src/b.rs:5-10]; \"@github:pr/7\"! Also @dir/, and ```\n@src/c.rs\n```.";
    let found = find_mentions(text, &["github"]);
    let mentions: Vec<Mention> = found.into_iter().map(|f| f.mention).collect();
    assert_eq!(
        mentions,
        vec![
            Mention::Path {
                path: "src/a.rs".to_string(),
                lines: None,
                quoted: false,
            },
            Mention::Path {
                path: "src/b.rs".to_string(),
                lines: Some((5, 10)),
                quoted: false,
            },
            Mention::Plugin {
                id: "github".to_string(),
                item: "pr/7".to_string(),
            },
            Mention::Path {
                path: "dir/".to_string(),
                lines: None,
                quoted: false,
            },
            Mention::Path {
                path: "src/c.rs".to_string(),
                lines: None,
                quoted: false,
            },
        ]
    );
}

#[test]
fn windows_paths() {
    let found = find_mentions(
        r"open @src\a.rs:3 and @C:\x\y.rs and @D:\dir\f.rs:10-20",
        &["c", "d"],
    );
    let mentions: Vec<Mention> = found.into_iter().map(|f| f.mention).collect();
    assert_eq!(
        mentions,
        vec![
            Mention::Path {
                path: r"src\a.rs".to_string(),
                lines: Some((3, 3)),
                quoted: false,
            },
            Mention::Path {
                path: r"C:\x\y.rs".to_string(),
                lines: None,
                quoted: false,
            },
            Mention::Path {
                path: r"D:\dir\f.rs".to_string(),
                lines: Some((10, 20)),
                quoted: false,
            },
        ]
    );
}

#[test]
fn deduplicates_and_caps_at_21() {
    let mut parts = Vec::new();
    for i in 0..30 {
        parts.push(format!("@src/file_{i}.rs"));
    }
    // Add a duplicate near the front.
    parts.insert(2, "@src/file_0.rs".to_string());
    let text = parts.join(" ");

    let found = find_mentions(&text, &[]);
    assert_eq!(found.len(), 21);
    assert_eq!(found[0].label, "src/file_0.rs");
    assert_eq!(found[1].label, "src/file_1.rs");
    assert_eq!(found[2].label, "src/file_2.rs");
    assert_eq!(found[20].label, "src/file_20.rs");
}

#[test]
fn any_text_is_accepted() {
    let long_token = format!("@{}", "a".repeat(20_000));
    let text = format!(
        "日本語@ignored.rs 日本語 @café/naïve.rs — 🦀 @\"日本語 ファイル.rs\" {long_token}"
    );
    let found = find_mentions(&text, &["github"]);
    assert_eq!(found.len(), 3);
    assert_eq!(
        found[0].mention,
        Mention::Path {
            path: "café/naïve.rs".to_string(),
            lines: None,
            quoted: false,
        }
    );
    assert_eq!(
        found[1].mention,
        Mention::Path {
            path: "日本語 ファイル.rs".to_string(),
            lines: None,
            quoted: true,
        }
    );
    assert_eq!(
        found[2].mention,
        Mention::Path {
            path: "a".repeat(20_000),
            lines: None,
            quoted: false,
        }
    );
}
