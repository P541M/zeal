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
use zeal_protocol::{ExtensionScope, McpServerState, WorkspaceTrustState};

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
