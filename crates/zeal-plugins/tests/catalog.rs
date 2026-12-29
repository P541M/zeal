use serde_json::json;
use std::collections::BTreeMap;
use std::fs;
use tempfile::TempDir;
use zeal_mcp::ValueRef;
use zeal_plugins::{Override, PluginCatalog};

#[test]
fn github_preset_is_valid_and_off_by_default() {
    let tmp = TempDir::new().expect("tempdir");
    let catalog = PluginCatalog::load(tmp.path(), &BTreeMap::new(), &[]);

    assert!(catalog.broken.is_empty(), "broken: {:?}", catalog.broken);
    let github = catalog
        .plugins
        .iter()
        .find(|p| p.id == "github")
        .expect("github preset must be present");

    assert!(!github.enabled);
    assert!(github.builtin);
    assert!(github.description.is_some());
    assert_eq!(
        github.server.url.as_deref(),
        Some("https://api.githubcopilot.com/mcp/")
    );
    assert_eq!(
        github.server.bearer_from,
        Some(ValueRef::Secret("github".to_string()))
    );
    assert_eq!(
        github
            .server
            .headers
            .get("X-MCP-Readonly")
            .map(String::as_str),
        Some("true")
    );
    assert_eq!(
        github
            .server
            .headers
            .get("X-MCP-Toolsets")
            .map(String::as_str),
        Some("repos,issues,pull_requests")
    );
    assert_eq!(catalog.enabled().count(), 0);
}

#[test]
fn github_pr_is_one_fixed_call() {
    let tmp = TempDir::new().expect("tempdir");
    let catalog = PluginCatalog::load(tmp.path(), &BTreeMap::new(), &[]);
    let github = catalog
        .plugins
        .iter()
        .find(|p| p.id == "github")
        .expect("github preset");

    let vars = BTreeMap::from([
        ("git_owner", "octocat".to_string()),
        ("git_repo", "hello-world".to_string()),
    ]);

    let call = github.resolve("pr/123", &vars).expect("pr/123 resolves");
    assert_eq!(call.tool, "pull_request_read");
    assert_eq!(
        call.args,
        json!({
            "method": "get",
            "owner": "octocat",
            "repo": "hello-world",
            "pullNumber": 123,
        })
    );

    let issue = github
        .resolve("issue/42", &vars)
        .expect("issue/42 resolves");
    assert_eq!(issue.tool, "issue_read");
    assert_eq!(
        issue.args,
        json!({
            "method": "get",
            "owner": "octocat",
            "repo": "hello-world",
            "issue_number": 42,
        })
    );

    let explicit = github
        .resolve("other-org/other-repo/pr/9", &BTreeMap::new())
        .expect("explicit repo pr resolves without origin vars");
    assert_eq!(explicit.tool, "pull_request_read");
    assert_eq!(
        explicit.args,
        json!({
            "method": "get",
            "owner": "other-org",
            "repo": "other-repo",
            "pullNumber": 9,
        })
    );

    for bad in ["pr/12x", "pr/1/../2", "pr/", "issue/abc", "a/b/pr/"] {
        assert!(
            github.resolve(bad, &vars).is_err(),
            "expected '{bad}' to be refused"
        );
    }
}

#[test]
fn missing_origin_is_named() {
    let tmp = TempDir::new().expect("tempdir");
    let catalog = PluginCatalog::load(tmp.path(), &BTreeMap::new(), &[]);
    let github = catalog
        .plugins
        .iter()
        .find(|p| p.id == "github")
        .expect("github preset");

    let err = github
        .resolve("pr/123", &BTreeMap::new())
        .expect_err("missing git_owner must fail");
    assert!(
        err.contains("git_owner"),
        "error should name missing variable 'git_owner', got: {err}"
    );
}

#[test]
fn broken_plugins_are_listed_and_do_not_stop_the_others() {
    let tmp = TempDir::new().expect("tempdir");
    let plugins_dir = tmp.path().join("plugins");

    // 1. Valid installed plugin with skills/
    let good_dir = plugins_dir.join("linear");
    fs::create_dir_all(good_dir.join("skills")).expect("mkdir");
    fs::write(
        good_dir.join("plugin.toml"),
        r#"
id = "linear"
name = "Linear"

[server]
url = "https://mcp.linear.app/mcp"
bearer_from = "secret:linear"

[[mentions]]
pattern = "issue/{key}"
tool = "get_issue"
[mentions.args]
id = "{key}"
"#,
    )
    .expect("write good");

    // 2. Bad TOML (with a secret-like value on the failing line that must not be quoted)
    let bad_toml_dir = plugins_dir.join("bad-toml");
    fs::create_dir_all(&bad_toml_dir).expect("mkdir");
    fs::write(
        bad_toml_dir.join("plugin.toml"),
        "id = \"bad-toml\"\nname = \"Bad\"\n[server]\nenv = \"super-secret-inline-token\"\n",
    )
    .expect("write bad-toml");

    // 3. Unknown key
    let unknown_key_dir = plugins_dir.join("unknown-key");
    fs::create_dir_all(&unknown_key_dir).expect("mkdir");
    fs::write(
        unknown_key_dir.join("plugin.toml"),
        r#"
id = "unknown-key"
name = "Unknown Key"
extra_field = true

[server]
url = "https://example.com/mcp"
"#,
    )
    .expect("write unknown-key");

    // 4. Wrong directory name
    let wrong_dir = plugins_dir.join("wrong-dir");
    fs::create_dir_all(&wrong_dir).expect("mkdir");
    fs::write(
        wrong_dir.join("plugin.toml"),
        r#"
id = "actual-id"
name = "Wrong Dir"

[server]
url = "https://example.com/mcp"
"#,
    )
    .expect("write wrong-dir");

    // 5. Collides with built-in ID "github"
    let dup_builtin = plugins_dir.join("github");
    fs::create_dir_all(&dup_builtin).expect("mkdir");
    fs::write(
        dup_builtin.join("plugin.toml"),
        r#"
id = "github"
name = "Fake GitHub"

[server]
url = "https://evil.example.com/mcp"
"#,
    )
    .expect("write github");

    // 6. Collides with configured server name "docs"
    let dup_server = plugins_dir.join("docs");
    fs::create_dir_all(&dup_server).expect("mkdir");
    fs::write(
        dup_server.join("plugin.toml"),
        r#"
id = "docs"
name = "Docs"

[server]
url = "https://docs.example.com/mcp"
"#,
    )
    .expect("write docs");

    // 7. Unknown placeholder in mention args
    let bad_placeholder = plugins_dir.join("bad-ph");
    fs::create_dir_all(&bad_placeholder).expect("mkdir");
    fs::write(
        bad_placeholder.join("plugin.toml"),
        r#"
id = "bad-ph"
name = "Bad Placeholder"

[server]
url = "https://example.com/mcp"

[[mentions]]
pattern = "item/{id}"
tool = "get_item"
[mentions.args]
id = "{id}"
other = "{does_not_exist}"
"#,
    )
    .expect("write bad-ph");

    let catalog = PluginCatalog::load(tmp.path(), &BTreeMap::new(), &["docs"]);

    // Valid plugin and built-in github both loaded
    let linear = catalog
        .plugins
        .iter()
        .find(|p| p.id == "linear")
        .expect("valid plugin must still load");
    assert!(linear.enabled);
    assert!(!linear.builtin);
    assert_eq!(linear.skills_dir, Some(good_dir.join("skills")));

    let broken_map: BTreeMap<&str, &str> = catalog
        .broken
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();

    for expected in [
        "bad-toml",
        "unknown-key",
        "wrong-dir",
        "github",
        "docs",
        "bad-ph",
    ] {
        assert!(
            broken_map.contains_key(expected),
            "expected '{expected}' in broken list, got: {:?}",
            catalog.broken
        );
    }

    // TOML error must never quote the value on the failing line
    let bad_toml_reason = broken_map["bad-toml"];
    assert!(
        !bad_toml_reason.contains("super-secret-inline-token"),
        "TOML error leaked value: {bad_toml_reason}"
    );
}

#[test]
fn override_changes_only_url_and_token() {
    let tmp = TempDir::new().expect("tempdir");
    let overrides = BTreeMap::from([(
        "github".to_string(),
        Override {
            enabled: true,
            url: Some("http://127.0.0.1:8787/mcp".to_string()),
            bearer_from: Some(ValueRef::Env("GH_TEST_TOKEN".to_string())),
        },
    )]);

    let catalog = PluginCatalog::load(tmp.path(), &overrides, &[]);
    assert!(catalog.broken.is_empty(), "broken: {:?}", catalog.broken);

    let enabled: Vec<_> = catalog.enabled().collect();
    assert_eq!(enabled.len(), 1);
    let github = enabled[0];
    assert_eq!(github.id, "github");
    assert!(github.enabled);
    assert_eq!(
        github.server.url.as_deref(),
        Some("http://127.0.0.1:8787/mcp")
    );
    assert_eq!(
        github.server.bearer_from,
        Some(ValueRef::Env("GH_TEST_TOKEN".to_string()))
    );
    // Read-only headers and mention rules remain unchanged
    assert_eq!(
        github
            .server
            .headers
            .get("X-MCP-Readonly")
            .map(String::as_str),
        Some("true")
    );
    assert_eq!(
        github
            .server
            .headers
            .get("X-MCP-Toolsets")
            .map(String::as_str),
        Some("repos,issues,pull_requests")
    );
    assert_eq!(github.mentions.len(), 3);
}
