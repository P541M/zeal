//! MCP servers and plugins as seen by one workspace.

#[path = "../../zeal-mcp/tests/support/fake_http.rs"]
mod fake_http;
#[path = "../../zeal-mcp/tests/support/fake_mcp.rs"]
mod fake_mcp;

use fake_http::{FakeHttpServer, HttpBehavior};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use zeal_agents::ExternalToolSet;
use zeal_core::extensions::Extensions;
use zeal_core::{EventStore, WorkspaceTrust, ZealConfig};
use zeal_llm::{InMemorySecretStore, SecretStore, SecretString};
use zeal_mcp::{Limits, ManagerHooks, McpServerConfig, ValueRef};
use zeal_plugins::{Override, PluginCatalog};
use zeal_protocol::{
    ConnectionAccessHint, ConnectionAction, ConnectionHealth, ConnectionKey, ConnectionMembership,
    ConnectionRequirement, ConnectionRequirementKind, ConnectionSourceKind, ExtensionScope,
    McpServerState, WorkspaceTrustState,
};

struct Fixture {
    dir: TempDir,
    root: PathBuf,
    store: EventStore,
    config: ZealConfig,
    plugins: BTreeMap<String, Override>,
    secrets: Arc<InMemorySecretStore>,
}

impl Fixture {
    fn new() -> Self {
        let dir = TempDir::new().expect("tempdir");
        let root = dir.path().join("Repo");
        std::fs::create_dir_all(root.join(".zeal")).expect("mkdir");
        let store = EventStore::open(&dir.path().join("db").join("zeal.db")).expect("open");
        let mut config = ZealConfig::default();
        // The servers write their logs there.
        config
            .sandbox
            .extra_writable_roots
            .push(dir.path().to_path_buf());
        Self {
            dir,
            root,
            store,
            config,
            plugins: BTreeMap::new(),
            secrets: Arc::new(InMemorySecretStore::new()),
        }
    }

    fn log(&self, name: &str) -> PathBuf {
        self.dir.path().join(format!("{name}.jsonl"))
    }

    fn starts(&self, name: &str) -> Vec<Value> {
        fake_mcp::read_log(&self.log(name))
            .into_iter()
            .filter(|entry| entry["event"] == "start")
            .collect()
    }

    fn calls(&self, name: &str) -> usize {
        fake_mcp::read_log(&self.log(name))
            .iter()
            .filter(|entry| entry["method"] == "tools/call")
            .count()
    }

    fn global(&mut self, name: &str, scenario: &str) {
        let command = fake_mcp::command(scenario, &self.log(name));
        self.global_command(name, command);
    }

    fn global_command(&mut self, name: &str, command: Vec<String>) {
        self.config.mcp.servers.insert(
            name.to_string(),
            McpServerConfig {
                command,
                ..McpServerConfig::default()
            },
        );
    }

    /// A server with exactly these tools.
    fn global_with_tools(&mut self, name: &str, tools: &Value) {
        let path = self.dir.path().join(format!("{name}-tools.json"));
        std::fs::write(&path, tools.to_string()).expect("tools");
        let command = fake_mcp::command_with_args(
            "custom",
            &self.log(name),
            &[("tools", path.display().to_string())],
        );
        self.global_command(name, command);
    }

    fn write_project_config(&self, text: &str) {
        std::fs::write(self.root.join(".zeal/config.toml"), text).expect("write config");
    }

    /// `.zeal/config.toml` with one server whose log is called `log`.
    fn project_server(&self, name: &str, log: &str) -> String {
        let command = fake_mcp::command("modern", &self.log(log));
        format!("[mcp.servers.{name}]\ncommand = {}\n", json!(command))
    }

    fn evaluate(&self) -> WorkspaceTrust {
        WorkspaceTrust::evaluate_in(
            &self.store,
            &self.root.to_string_lossy(),
            None,
            Some(self.dir.path()),
        )
    }

    fn trust(&self) -> WorkspaceTrust {
        let sha = self.evaluate().bundle_sha256.expect("hash");
        WorkspaceTrust::grant_in(
            &self.store,
            &self.root.to_string_lossy(),
            &sha,
            None,
            Some(self.dir.path()),
        )
        .expect("grant")
    }

    fn extensions(&self) -> Extensions {
        let names: Vec<&str> = self.config.mcp.servers.keys().map(String::as_str).collect();
        let catalog = PluginCatalog::load(&self.dir.path().join("config"), &self.plugins, &names);
        let secrets: Arc<dyn SecretStore> = self.secrets.clone();
        Extensions::new(
            &self.config,
            Arc::new(catalog),
            &self.dir.path().join("state"),
            secrets,
            ManagerHooks::default(),
            Limits {
                start_timeout: Duration::from_secs(20),
                ..Limits::default()
            },
        )
    }
}

fn schema() -> Value {
    json!({ "type": "object" })
}

fn tool(name: &str) -> Value {
    json!({ "name": name, "description": "test", "inputSchema": schema() })
}

fn names(set: Option<&ExternalToolSet>) -> Vec<String> {
    set.map(|set| set.definitions().iter().map(|d| d.name.clone()).collect())
        .unwrap_or_default()
}

async fn turn(
    ext: &Extensions,
    trust: &WorkspaceTrust,
) -> (Option<ExternalToolSet>, Vec<(String, String)>) {
    tokio::time::timeout(
        Duration::from_secs(30),
        ext.turn_tools(trust, &CancellationToken::new()),
    )
    .await
    .expect("turn_tools timeout")
}

async fn shutdown(ext: &Extensions) {
    tokio::time::timeout(Duration::from_secs(20), ext.shutdown())
        .await
        .expect("shutdown timeout");
}

fn github_vars() -> BTreeMap<&'static str, String> {
    BTreeMap::from([
        ("git_owner", "octo".to_string()),
        ("git_repo", "demo".to_string()),
    ])
}

#[tokio::test]
async fn project_server_never_starts_without_trust() {
    let fx = Fixture::new();
    fx.write_project_config(&fx.project_server("docs", "docs"));
    let ext = fx.extensions();

    let untrusted = fx.evaluate();
    assert_eq!(untrusted.state, WorkspaceTrustState::Untrusted);
    let (tools, _) = turn(&ext, &untrusted).await;
    assert!(tools.is_none());
    let cancel = CancellationToken::new();
    for id in ["docs", "project-docs"] {
        assert!(
            ext.prepare_mention(&untrusted, id, "x", &BTreeMap::new(), &cancel)
                .await
                .is_err()
        );
    }
    assert!(ext.restart(&untrusted, "project-docs").await.is_err());
    let (servers, _) = ext.list(&untrusted);
    assert_eq!(servers.len(), 1);
    assert_eq!(servers[0].name, "project-docs");
    assert_eq!(servers[0].state, McpServerState::Untrusted);
    assert_eq!(servers[0].scope, ExtensionScope::Project);
    assert!(fx.starts("docs").is_empty(), "started without trust");

    let trusted = fx.trust();
    let (tools, notices) = turn(&ext, &trusted).await;
    assert_eq!(names(tools.as_ref()), ["mcp__project-docs__echo"]);
    assert_eq!(notices, []);
    let starts = fx.starts("docs");
    assert_eq!(starts.len(), 1);
    // The servers of a project run in the project.
    let cwd = PathBuf::from(starts[0]["cwd"].as_str().expect("cwd"));
    assert_eq!(
        std::fs::canonicalize(cwd).expect("cwd"),
        std::fs::canonicalize(&fx.root).expect("root")
    );

    // A changed configuration ends it.
    fx.write_project_config(&fx.project_server("docs", "other"));
    let (tools, _) = turn(&ext, &fx.evaluate()).await;
    assert!(tools.is_none());
    assert!(fx.starts("other").is_empty());
    shutdown(&ext).await;
}

#[tokio::test]
async fn project_cannot_replace_a_global_server() {
    let mut fx = Fixture::new();
    fx.global("docs", "modern");
    fx.write_project_config(&fx.project_server("docs", "project"));
    let ext = fx.extensions();
    let (tools, _) = turn(&ext, &fx.trust()).await;
    let tools = tools.expect("tools");
    assert_eq!(
        names(Some(&tools)),
        ["mcp__docs__echo", "mcp__project-docs__echo"]
    );

    let cancel = CancellationToken::new();
    let out = tools
        .call("mcp__docs__echo", json!({ "text": "a" }), cancel.clone())
        .await;
    assert_eq!((out.content.as_str(), out.is_error), ("echo:a", false));
    assert_eq!((fx.calls("docs"), fx.calls("project")), (1, 0));
    tools
        .call("mcp__project-docs__echo", json!({ "text": "b" }), cancel)
        .await;
    assert_eq!((fx.calls("docs"), fx.calls("project")), (1, 1));
    shutdown(&ext).await;
}

#[tokio::test]
async fn global_servers_start_outside_the_workspace() {
    let mut fx = Fixture::new();
    fx.global("docs", "modern");
    let ext = fx.extensions();
    turn(&ext, &fx.evaluate()).await;
    let starts = fx.starts("docs");
    let cwd = Path::new(starts[0]["cwd"].as_str().expect("cwd"));
    assert_eq!(
        std::fs::canonicalize(cwd).expect("cwd"),
        std::fs::canonicalize(fx.dir.path().join("zeal-mcp")).expect("server directory")
    );
    shutdown(&ext).await;
}

#[tokio::test]
async fn disabled_servers_are_not_offered() {
    let mut fx = Fixture::new();
    fx.global("docs", "modern");
    fx.global("other", "modern");
    fx.write_project_config("[mcp]\ndisabled = [\"docs\"]\n");
    let ext = fx.extensions();
    let trusted = fx.trust();
    let (tools, _) = turn(&ext, &trusted).await;
    assert_eq!(names(tools.as_ref()), ["mcp__other__echo"]);
    assert!(fx.starts("docs").is_empty());
    let (servers, _) = ext.list(&trusted);
    let docs = servers.iter().find(|s| s.name == "docs").expect("docs");
    assert_eq!(docs.state, McpServerState::Disabled);
    assert!(ext.restart(&trusted, "docs").await.is_err());
    shutdown(&ext).await;
}

#[tokio::test]
async fn names_are_safe_and_unique() {
    let mut fx = Fixture::new();
    let long = "x".repeat(200);
    fx.global_with_tools(
        "docs",
        &json!([
            tool("a.b"),
            tool("a_b"),
            tool("A_B"),
            tool(&long),
            tool("größe"),
            tool("read_file"),
            tool("read_file"),
        ]),
    );
    let ext = fx.extensions();
    let (tools, _) = turn(&ext, &fx.evaluate()).await;
    let names = names(tools.as_ref());
    assert_eq!(names.len(), 6, "{names:?}");
    let unique: HashSet<String> = names.iter().map(|n| n.to_ascii_lowercase()).collect();
    assert_eq!(unique.len(), names.len(), "{names:?}");
    for name in &names {
        assert!(name.len() <= 64, "{name}");
        assert!(name.starts_with("mcp__docs__"), "{name}");
        assert!(
            name.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'),
            "{name}"
        );
    }
    // The tool that is really called a_b keeps the name that a rule would use.
    assert!(names[0].starts_with("mcp__docs__a_b_"), "{names:?}");
    assert_eq!(names[1], "mcp__docs__a_b");
    assert!(names[5] == "mcp__docs__read_file");
    shutdown(&ext).await;
}

#[tokio::test]
async fn too_many_tools_are_left_out_with_a_notice() {
    let mut fx = Fixture::new();
    let many: Vec<Value> = (0..130).map(|i| tool(&format!("tool_{i}"))).collect();
    fx.global_with_tools("docs", &json!(many));
    let ext = fx.extensions();
    let trust = fx.evaluate();
    let (tools, notices) = turn(&ext, &trust).await;
    assert_eq!(names(tools.as_ref()).len(), 128);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0].0, "docs");
    assert!(
        notices[0].1.starts_with("2 tools were left out"),
        "{notices:?}"
    );
    let (_, notices) = turn(&ext, &trust).await;
    assert_eq!(notices, []);
    shutdown(&ext).await;

    // The size counts as well.
    let mut fx = Fixture::new();
    let big: Vec<Value> = (0..100)
        .map(|i| {
            json!({
                "name": format!("tool_{i}"),
                "description": "word ".repeat(200),
                "inputSchema": schema(),
            })
        })
        .collect();
    fx.global_with_tools("docs", &json!(big));
    let ext = fx.extensions();
    let (tools, notices) = turn(&ext, &fx.evaluate()).await;
    let offered = names(tools.as_ref()).len();
    assert!((50..=65).contains(&offered), "{offered}");
    assert_eq!(notices.len(), 1);
    shutdown(&ext).await;
}

#[tokio::test]
async fn broken_server_does_not_hide_the_others() {
    let mut fx = Fixture::new();
    fx.global("bad", "fail_start");
    fx.global("good", "modern");
    let ext = fx.extensions();
    let trust = fx.evaluate();
    let (tools, notices) = turn(&ext, &trust).await;
    assert_eq!(names(tools.as_ref()), ["mcp__good__echo"]);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0].0, "bad");
    assert!(
        notices[0].1.contains("simulated startup failure"),
        "{notices:?}"
    );
    let (tools, notices) = turn(&ext, &trust).await;
    assert_eq!(names(tools.as_ref()), ["mcp__good__echo"]);
    assert_eq!(notices, [], "the same problem is reported once");
    shutdown(&ext).await;
}

#[tokio::test]
async fn missing_secret_says_what_to_do() {
    let mut fx = Fixture::new();
    fx.global("docs", "modern");
    let server = fx.config.mcp.servers.get_mut("docs").expect("docs");
    server.env_from.insert(
        "TOKEN".to_string(),
        ValueRef::Secret("docs-key".to_string()),
    );
    let ext = fx.extensions();
    let (_, notices) = turn(&ext, &fx.evaluate()).await;
    assert!(
        notices[0].1.contains("zeal auth set-secret docs-key"),
        "{notices:?}"
    );
    assert!(fx.starts("docs").is_empty());

    // The user stores it and restarts the server.
    fx.secrets
        .set_named("docs-key", &SecretString::new("value-123456".to_string()))
        .expect("set");
    ext.restart(&fx.evaluate(), "docs").await.expect("restart");
    let (servers, _) = ext.list(&fx.evaluate());
    assert_eq!(servers[0].state, McpServerState::Ready);
    assert_eq!(servers[0].variables, ["secret:docs-key"]);
    let listed = format!("{servers:?}");
    assert!(!listed.contains("value-123456"));
    assert!(!listed.contains("scenario="), "arguments aren't listed");
    shutdown(&ext).await;
}

#[tokio::test]
async fn github_mention_becomes_one_call() {
    let server = FakeHttpServer::start(HttpBehavior::Custom {
        tools: json!([
            { "name": "pull_request_read", "description": "", "inputSchema": schema(),
              "annotations": { "readOnlyHint": true } },
            { "name": "issue_read", "description": "", "inputSchema": schema(),
              "annotations": { "readOnlyHint": false } },
        ]),
        reply: "PR text".to_string(),
    })
    .await;
    let mut fx = Fixture::new();
    fx.secrets
        .set_named("github", &SecretString::new("token-123456".to_string()))
        .expect("set");
    let cancel = CancellationToken::new();
    let trust = fx.evaluate();

    // Off until the user turns it on.
    let ext = fx.extensions();
    let err = ext
        .prepare_mention(&trust, "github", "pr/123", &github_vars(), &cancel)
        .await
        .expect_err("off");
    assert!(err.contains("enabled = true"), "{err}");

    fx.plugins.insert(
        "github".to_string(),
        Override {
            enabled: true,
            url: Some(server.url.clone()),
            bearer_from: None,
        },
    );
    // Another server must not start for a mention.
    fx.global("other", "modern");
    let ext = fx.extensions();
    let call = ext
        .prepare_mention(&trust, "github", "pr/123", &github_vars(), &cancel)
        .await
        .expect("prepare");
    assert_eq!(call.tool_name, "mcp__github__pull_request_read");
    assert!(!call.declared_write);
    let calls = || -> Vec<Value> {
        server
            .recorded()
            .iter()
            .filter_map(|r| serde_json::from_str::<Value>(&r.body).ok())
            .filter(|m| m["method"] == "tools/call")
            .collect()
    };
    assert!(calls().is_empty(), "prepare must not run the call");

    let text = ext.run_mention(&trust, call, &cancel).await.expect("run");
    assert_eq!(text, "PR text");
    let calls = calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["params"]["name"], "pull_request_read");
    assert_eq!(
        calls[0]["params"]["arguments"],
        json!({ "method": "get", "owner": "octo", "repo": "demo", "pullNumber": 123 })
    );
    assert!(
        server
            .recorded()
            .iter()
            .all(|r| r.headers.get("authorization").map(String::as_str)
                == Some("Bearer token-123456"))
    );
    assert!(fx.starts("other").is_empty());

    let issue = ext
        .prepare_mention(&trust, "github", "issue/7", &github_vars(), &cancel)
        .await
        .expect("prepare");
    assert!(issue.declared_write);
    let err = ext
        .prepare_mention(&trust, "github", "pr/123", &BTreeMap::new(), &cancel)
        .await
        .expect_err("no repository");
    assert!(err.contains("origin"), "{err}");
    shutdown(&ext).await;
}

#[tokio::test]
async fn withdrawing_trust_stops_only_project_servers() {
    let mut fx = Fixture::new();
    fx.global("docs", "modern");
    fx.write_project_config(&fx.project_server("docs", "project"));
    let ext = fx.extensions();
    let trusted = fx.trust();
    turn(&ext, &trusted).await;
    ext.withdraw_project(&fx.root).await;
    let (servers, _) = ext.list(&trusted);
    let state = |name: &str| servers.iter().find(|s| s.name == name).expect(name).state;
    assert_eq!(state("docs"), McpServerState::Ready);
    assert_eq!(state("project-docs"), McpServerState::Stopped);
    shutdown(&ext).await;
}

#[tokio::test]
async fn plugin_bridge_tools_respect_allowed_set_plan_mode_and_denylist() {
    use zeal_core::PermissionBroker;
    use zeal_protocol::AutonomyMode;

    let server = FakeHttpServer::start(HttpBehavior::Custom {
        tools: json!([
            {
                "name": "pull_request_read",
                "description": "Read a PR",
                "inputSchema": { "type": "object" },
                "annotations": { "readOnlyHint": true }
            },
            {
                "name": "issue_write",
                "description": "Write an issue",
                "inputSchema": { "type": "object" },
                "annotations": { "readOnlyHint": false }
            }
        ]),
        reply: "ok-read".to_string(),
    })
    .await;
    let mut fx = Fixture::new();
    fx.secrets
        .set_named("github", &SecretString::new("token-123456".to_string()))
        .expect("set");
    fx.plugins.insert(
        "github".to_string(),
        Override {
            enabled: true,
            url: Some(server.url.clone()),
            bearer_from: None,
        },
    );
    let ext = fx.extensions();
    let trust = fx.evaluate();
    let cancel = CancellationToken::new();
    let broker = PermissionBroker::new(fx.config.permissions.clone(), fx.dir.path().to_path_buf());

    // Start plugin server by preparing a mention.
    let _ = ext
        .prepare_mention(&trust, "github", "pr/1", &github_vars(), &cancel)
        .await
        .expect("prepare");

    // Empty allowed_plugins exposes no bridge tools.
    assert!(
        ext.plugin_bridge_tools(&fx.root, &HashSet::new())
            .is_empty()
    );

    // Allowed plugin exposes zeal_plugin_github__* tools.
    let allowed: HashSet<String> = ["github".to_string()].into_iter().collect();
    let tools = ext.plugin_bridge_tools(&fx.root, &allowed);
    let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    assert!(names.contains(&"zeal_plugin_github__pull_request_read"));
    assert!(names.contains(&"zeal_plugin_github__issue_write"));

    // Plan mode allows read-only tool, denies declared-write tool.
    let ok = ext
        .call_plugin_bridge_tool(
            &trust,
            &allowed,
            "zeal_plugin_github__pull_request_read",
            json!({}),
            &broker,
            AutonomyMode::Plan,
            "sess-1",
            "agent-1",
            &cancel,
        )
        .await
        .expect("read tool in Plan mode");
    assert_eq!(ok["text"], "ok-read");

    let denied_write = ext
        .call_plugin_bridge_tool(
            &trust,
            &allowed,
            "zeal_plugin_github__issue_write",
            json!({}),
            &broker,
            AutonomyMode::Plan,
            "sess-1",
            "agent-1",
            &cancel,
        )
        .await;
    assert!(
        denied_write.is_err(),
        "declared_write plugin tool must be denied in Plan mode"
    );

    // Calling without github in allowed_plugins fails.
    let denied_cap = ext
        .call_plugin_bridge_tool(
            &trust,
            &HashSet::new(),
            "zeal_plugin_github__pull_request_read",
            json!({}),
            &broker,
            AutonomyMode::Plan,
            "sess-1",
            "agent-1",
            &cancel,
        )
        .await;
    assert!(denied_cap.is_err(), "unlisted plugin must be denied");

    shutdown(&ext).await;
}

#[tokio::test]
async fn hub_inventory() {
    let mut fx = Fixture::new();
    let config_dir = fx.dir.path().join("config");
    let plugins_dir = config_dir.join("plugins");

    // 1. Enabled local plugin with a backing fake MCP server and a stored secret.
    fx.secrets
        .set_named(
            "tracker-key",
            &SecretString::new("tracker-sentinel-value".to_string()),
        )
        .expect("set tracker-key");
    let tracker_dir = plugins_dir.join("tracker");
    std::fs::create_dir_all(&tracker_dir).expect("mkdir tracker");
    let tracker_cmd = fake_mcp::command("modern", &fx.log("tracker"));
    std::fs::write(
        tracker_dir.join("plugin.toml"),
        format!(
            r#"
id = "tracker"
name = "Local Tracker"
description = "Track local work items."

[server]
command = {cmd}

[server.env_from]
API_TOKEN = "secret:tracker-key"

[[mentions]]
pattern = "item/{{id}}"
tool = "get_item"
[mentions.args]
id = "{{id}}"
"#,
            cmd = json!(tracker_cmd)
        ),
    )
    .expect("write tracker manifest");
    fx.plugins.insert(
        "tracker".to_string(),
        Override {
            enabled: true,
            url: None,
            bearer_from: None,
        },
    );

    // 1b. Disabled local plugin declaring an env requirement (never started, no env mutation).
    let env_dir = plugins_dir.join("env-helper");
    std::fs::create_dir_all(&env_dir).expect("mkdir env-helper");
    std::fs::write(
        env_dir.join("plugin.toml"),
        r#"
id = "env-helper"
name = "Env Helper"

[server]
url = "https://env-helper.example.com/mcp?secret=ignored"

[server.env_from]
WORKSPACE_ID = "env:TRACKER_WS"
"#,
    )
    .expect("write env-helper manifest");
    fx.plugins.insert(
        "env-helper".to_string(),
        Override {
            enabled: false,
            url: None,
            bearer_from: None,
        },
    );

    // 2. Broken neighbor manifest (must not leak inline secret or hide valid plugins).
    let broken_dir = plugins_dir.join("broken-neighbor");
    std::fs::create_dir_all(&broken_dir).expect("mkdir broken");
    std::fs::write(
        broken_dir.join("plugin.toml"),
        "id = \"broken-neighbor\"\nname = \"Broken\"\n[server]\nenv = \"super-secret-hub-token\"\n",
    )
    .expect("write broken manifest");

    // 3. Standalone global MCP and project MCP sharing the same name "docs".
    fx.global("docs", "modern");
    fx.write_project_config(&fx.project_server("docs", "project-docs"));

    let load_catalog = |plugins: &BTreeMap<String, Override>, cfg: &ZealConfig| {
        let names: Vec<&str> = cfg.mcp.servers.keys().map(String::as_str).collect();
        PluginCatalog::load(&config_dir, plugins, &names)
    };

    let catalog = load_catalog(&fx.plugins, &fx.config);
    let ext = Extensions::new(
        &fx.config,
        Arc::new(catalog.clone()),
        &fx.dir.path().join("state"),
        fx.secrets.clone(),
        ManagerHooks::default(),
        Limits {
            start_timeout: Duration::from_secs(20),
            ..Limits::default()
        },
    );

    // --- Without a session (trust = None): global sources only ---
    let no_session = ext.project_connections(&catalog, &fx.config.mcp.servers, None);
    assert!(
        no_session
            .iter()
            .all(|e| e.source != ConnectionSourceKind::ProjectMcp),
        "no project entries when trust is None: {no_session:?}"
    );
    let gh_rows: Vec<_> = no_session.iter().filter(|e| e.key.id == "github").collect();
    assert_eq!(gh_rows.len(), 1, "github must appear exactly once");
    let gh = gh_rows[0];
    assert_eq!(
        gh.key,
        ConnectionKey {
            source: ConnectionSourceKind::BuiltinPreset,
            id: "github".to_string(),
        }
    );
    assert_eq!(gh.source, ConnectionSourceKind::BuiltinPreset);
    assert_eq!(gh.scope, ExtensionScope::Plugin);
    assert_eq!(gh.membership, ConnectionMembership::Available);
    assert_eq!(gh.health, ConnectionHealth::Idle);
    assert_eq!(gh.access, ConnectionAccessHint::ReadOnly);
    assert_eq!(gh.target.as_deref(), Some("api.githubcopilot.com"));
    assert!(gh.purpose.is_some());
    assert!(gh.requirements.contains(&ConnectionRequirement {
        kind: ConnectionRequirementKind::Secret,
        name: "github".to_string(),
        setup_command: Some("zeal auth set-secret github".to_string()),
    }));
    assert!(gh.example_mentions.contains(&"@github:pr/123".to_string()));
    assert!(
        gh.example_mentions
            .contains(&"@github:issue/42".to_string())
    );
    assert_eq!(gh.actions, vec![ConnectionAction::Connect]);
    assert!(!gh.tools_discovered);
    assert!(gh.tools.is_empty());

    let tracker_no_session = no_session
        .iter()
        .filter(|e| e.key.id == "tracker")
        .collect::<Vec<_>>();
    assert_eq!(
        tracker_no_session.len(),
        1,
        "enabled plugin must not be duplicated"
    );
    assert_eq!(
        tracker_no_session[0].membership,
        ConnectionMembership::Connected
    );
    assert_eq!(tracker_no_session[0].health, ConnectionHealth::Idle);
    assert!(!tracker_no_session[0].tools_discovered);
    assert_eq!(
        tracker_no_session[0].actions,
        vec![ConnectionAction::Disconnect]
    );
    assert_eq!(
        tracker_no_session[0].requirements,
        vec![ConnectionRequirement {
            kind: ConnectionRequirementKind::Secret,
            name: "tracker-key".to_string(),
            setup_command: Some("zeal auth set-secret tracker-key".to_string()),
        }]
    );
    let env_helper = no_session
        .iter()
        .find(|e| e.key.id == "env-helper")
        .expect("env-helper");
    assert_eq!(env_helper.target.as_deref(), Some("env-helper.example.com"));
    assert_eq!(
        env_helper.requirements,
        vec![ConnectionRequirement {
            kind: ConnectionRequirementKind::Env,
            name: "TRACKER_WS".to_string(),
            setup_command: None,
        }]
    );
    assert!(
        !format!("{no_session:?}").contains("tracker-sentinel-value"),
        "projection must never expose secret values"
    );
    assert_eq!(
        tracker_no_session[0].example_mentions,
        vec!["@tracker:item/value"]
    );
    assert_eq!(
        tracker_no_session[0].purpose.as_deref(),
        Some("Track local work items.")
    );
    assert!(
        !tracker_no_session[0]
            .target
            .as_deref()
            .unwrap_or("")
            .contains("scenario="),
        "target must never expose command args"
    );

    // --- With untrusted workspace ---
    let untrusted = fx.evaluate();
    let entries = ext.project_connections(&catalog, &fx.config.mcp.servers, Some(&untrusted));

    // Broken neighbor is isolated and non-actionable.
    let broken = entries
        .iter()
        .find(|e| e.key.id == "broken-neighbor")
        .expect("broken neighbor listed");
    assert_eq!(broken.source, ConnectionSourceKind::InvalidPlugin);
    assert_eq!(broken.membership, ConnectionMembership::NeedsAttention);
    assert_eq!(broken.health, ConnectionHealth::Invalid);
    assert!(broken.actions.is_empty());
    let broken_detail = broken.detail.as_deref().unwrap_or("");
    assert!(!broken_detail.is_empty());
    assert!(
        !broken_detail.contains("super-secret-hub-token"),
        "broken detail leaked secret: {broken_detail}"
    );

    // Global and project "docs" have separate scoped keys.
    let global_docs = entries
        .iter()
        .find(|e| {
            e.key
                == ConnectionKey {
                    source: ConnectionSourceKind::GlobalMcp,
                    id: "docs".to_string(),
                }
        })
        .expect("global docs");
    assert_eq!(global_docs.scope, ExtensionScope::Global);
    assert_eq!(global_docs.membership, ConnectionMembership::Connected);
    assert_eq!(global_docs.health, ConnectionHealth::Idle);
    assert_eq!(
        global_docs.actions,
        vec![
            ConnectionAction::RemoveGlobalServer,
            ConnectionAction::Restart
        ]
    );

    let project_docs = entries
        .iter()
        .find(|e| {
            e.key
                == ConnectionKey {
                    source: ConnectionSourceKind::ProjectMcp,
                    id: "docs".to_string(),
                }
        })
        .expect("project docs");
    assert_eq!(project_docs.scope, ExtensionScope::Project);
    assert_eq!(project_docs.membership, ConnectionMembership::Workspace);
    assert_eq!(project_docs.health, ConnectionHealth::Restricted);
    assert_eq!(project_docs.actions, vec![ConnectionAction::InspectTrust]);
    assert!(!project_docs.actions.contains(&ConnectionAction::Connect));
    assert!(
        !project_docs
            .actions
            .contains(&ConnectionAction::RemoveGlobalServer)
    );

    // Enabled unstarted plugin shows Idle + Disconnect + Restart.
    let tracker_idle = entries
        .iter()
        .find(|e| e.key.id == "tracker")
        .expect("tracker");
    assert_eq!(tracker_idle.health, ConnectionHealth::Idle);
    assert!(!tracker_idle.tools_discovered);
    assert_eq!(
        tracker_idle.actions,
        vec![ConnectionAction::Disconnect, ConnectionAction::Restart]
    );

    // Nothing started while browsing.
    assert!(fx.starts("tracker").is_empty());
    assert!(fx.starts("docs").is_empty());
    assert!(fx.starts("project-docs").is_empty());

    // --- After trust and starting servers ---
    let trusted = fx.trust();
    let (_, _) = turn(&ext, &trusted).await;
    let running = ext.project_connections(&catalog, &fx.config.mcp.servers, Some(&trusted));

    let tracker_rows: Vec<_> = running.iter().filter(|e| e.key.id == "tracker").collect();
    assert_eq!(
        tracker_rows.len(),
        1,
        "running plugin must still appear once"
    );
    assert_eq!(tracker_rows[0].health, ConnectionHealth::Ready);
    assert!(tracker_rows[0].tools_discovered);
    assert!(
        tracker_rows[0]
            .tools
            .iter()
            .any(|t| t == "mcp__tracker__echo"),
        "expected discovered tool, got {:?}",
        tracker_rows[0].tools
    );
    assert_eq!(tracker_rows[0].actions, vec![ConnectionAction::Disconnect]);

    let trusted_project_docs = running
        .iter()
        .find(|e| {
            e.key
                == ConnectionKey {
                    source: ConnectionSourceKind::ProjectMcp,
                    id: "docs".to_string(),
                }
        })
        .expect("trusted project docs");
    assert_eq!(trusted_project_docs.health, ConnectionHealth::Ready);
    assert!(trusted_project_docs.actions.is_empty());

    // --- Explicit reload/rescan picks up a newly written manifest without starting it ---
    let fresh_dir = plugins_dir.join("fresh");
    std::fs::create_dir_all(&fresh_dir).expect("mkdir fresh");
    let fresh_cmd = fake_mcp::command("modern", &fx.log("fresh"));
    std::fs::write(
        fresh_dir.join("plugin.toml"),
        format!(
            "id = \"fresh\"\nname = \"Fresh Plugin\"\n[server]\ncommand = {}\n",
            json!(fresh_cmd)
        ),
    )
    .expect("write fresh");

    let rescanned = load_catalog(&fx.plugins, &fx.config);
    let after_rescan = ext.project_connections(&rescanned, &fx.config.mcp.servers, Some(&trusted));
    let fresh = after_rescan
        .iter()
        .find(|e| e.key.id == "fresh")
        .expect("fresh plugin picked up on rescan");
    assert_eq!(fresh.source, ConnectionSourceKind::InstalledPlugin);
    assert_eq!(fresh.membership, ConnectionMembership::Connected);
    assert_eq!(fresh.health, ConnectionHealth::Idle);
    assert!(!fresh.tools_discovered);
    assert!(
        fx.starts("fresh").is_empty(),
        "rescan must not start newly discovered plugin server"
    );

    shutdown(&ext).await;
}
