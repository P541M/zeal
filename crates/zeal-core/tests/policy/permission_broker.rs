use serde_json::json;
use std::fs;
use std::path::PathBuf;
use tempfile::TempDir;
use zeal_core::permissions::is_mcp_tool;
use zeal_core::{
    BrokerVerdict, BrowserAccess, BrowserActionKind, EventStore, PermissionAuditRecord,
    PermissionBroker, PermissionsConfig, PolicyOverlay, ToolActionKind, ToolPermissionRequest,
};
use zeal_protocol::{AutonomyMode, PermissionDecision};

fn make_request(
    session_id: &str,
    tool_name: &str,
    action: ToolActionKind,
    target_paths: Vec<PathBuf>,
    command: Option<&str>,
) -> ToolPermissionRequest {
    ToolPermissionRequest {
        session_id: session_id.to_string(),
        agent_id: None,
        backend: "claude".to_string(),
        tool_name: tool_name.to_string(),
        action,
        target_paths,
        command: command.map(str::to_string),
        raw_args_json: "{}".to_string(),
    }
}

#[test]
fn mode_matrix_enforces_plan_supervised_auto_workspace() {
    let ws = TempDir::new().expect("workspace tempdir");
    let state = TempDir::new().expect("state tempdir");
    let broker = PermissionBroker::new(PermissionsConfig::default(), state.path().to_path_buf());

    let src_file = ws.path().join("src").join("main.rs");
    fs::create_dir_all(src_file.parent().expect("parent")).expect("mkdir");
    fs::write(&src_file, "fn main() {}\n").expect("write");

    let read_req = make_request(
        "s1",
        "Read",
        ToolActionKind::Read,
        vec![src_file.clone()],
        None,
    );
    let edit_req = make_request(
        "s1",
        "Edit",
        ToolActionKind::Edit,
        vec![src_file.clone()],
        None,
    );
    let allowed_shell = make_request(
        "s1",
        "Bash",
        ToolActionKind::Shell,
        vec![],
        Some("cargo test"),
    );
    let other_shell = make_request(
        "s1",
        "Bash",
        ToolActionKind::Shell,
        vec![],
        Some("curl https://example.com"),
    );
    let chained_shell = make_request(
        "s1",
        "Bash",
        ToolActionKind::Shell,
        vec![],
        Some("cargo test && git push"),
    );
    let denied_shell = make_request(
        "s1",
        "Bash",
        ToolActionKind::Shell,
        vec![],
        Some("git push --force origin main"),
    );
    let external_req = make_request("s1", "WebFetch", ToolActionKind::External, vec![], None);

    // Plan: Read allowed; Edit/Shell/External denied or asked.
    assert!(matches!(
        broker.evaluate(AutonomyMode::Plan, ws.path(), &read_req),
        BrokerVerdict::Allow { .. }
    ));
    assert!(matches!(
        broker.evaluate(AutonomyMode::Plan, ws.path(), &edit_req),
        BrokerVerdict::Deny { .. }
    ));
    assert!(matches!(
        broker.evaluate(AutonomyMode::Plan, ws.path(), &allowed_shell),
        BrokerVerdict::Deny { .. }
    ));
    assert!(matches!(
        broker.evaluate(AutonomyMode::Plan, ws.path(), &external_req),
        BrokerVerdict::Ask { .. }
    ));

    // Supervised: Read allowed; Edit/Shell/External ask; denylisted shell denied.
    assert!(matches!(
        broker.evaluate(AutonomyMode::Supervised, ws.path(), &read_req),
        BrokerVerdict::Allow { .. }
    ));
    assert!(matches!(
        broker.evaluate(AutonomyMode::Supervised, ws.path(), &edit_req),
        BrokerVerdict::Ask { .. }
    ));
    assert!(matches!(
        broker.evaluate(AutonomyMode::Supervised, ws.path(), &allowed_shell),
        BrokerVerdict::Ask { .. }
    ));
    assert!(matches!(
        broker.evaluate(AutonomyMode::Supervised, ws.path(), &denied_shell),
        BrokerVerdict::Deny { .. }
    ));
    assert!(matches!(
        broker.evaluate(AutonomyMode::Supervised, ws.path(), &external_req),
        BrokerVerdict::Ask { .. }
    ));

    // AutoWorkspace: Read, workspace Edit, and safe allowlisted Shell allowed;
    // non-allowlisted / chained Shell and External ask; denylisted shell denied.
    assert!(matches!(
        broker.evaluate(AutonomyMode::AutoWorkspace, ws.path(), &read_req),
        BrokerVerdict::Allow { .. }
    ));
    assert!(matches!(
        broker.evaluate(AutonomyMode::AutoWorkspace, ws.path(), &edit_req),
        BrokerVerdict::Allow { .. }
    ));
    assert!(matches!(
        broker.evaluate(AutonomyMode::AutoWorkspace, ws.path(), &allowed_shell),
        BrokerVerdict::Allow { .. }
    ));
    assert!(matches!(
        broker.evaluate(AutonomyMode::AutoWorkspace, ws.path(), &other_shell),
        BrokerVerdict::Ask { .. }
    ));
    assert!(matches!(
        broker.evaluate(AutonomyMode::AutoWorkspace, ws.path(), &chained_shell),
        BrokerVerdict::Ask { .. }
    ));
    assert!(matches!(
        broker.evaluate(AutonomyMode::AutoWorkspace, ws.path(), &denied_shell),
        BrokerVerdict::Deny { .. }
    ));
    assert!(matches!(
        broker.evaluate(AutonomyMode::AutoWorkspace, ws.path(), &external_req),
        BrokerVerdict::Ask { .. }
    ));
}

#[test]
fn hard_protected_control_and_secret_paths_never_auto_approve() {
    let ws = TempDir::new().expect("workspace tempdir");
    let state = TempDir::new().expect("state tempdir");
    let broker = PermissionBroker::new(PermissionsConfig::default(), state.path().to_path_buf());

    let control_paths = [
        ws.path().join(".git").join("hooks").join("pre-commit"),
        ws.path().join(".zeal").join("config.toml"),
        ws.path().join(".claude").join("settings.json"),
        ws.path().join(".agents").join("policy.toml"),
        ws.path().join(".agent").join("rules").join("style.md"),
        ws.path().join("bunfig.toml"),
        ws.path().join(".mcp.json"),
    ];

    for path in &control_paths {
        let req = make_request(
            "s1",
            "Write",
            ToolActionKind::Edit,
            vec![path.clone()],
            None,
        );
        for mode in [AutonomyMode::AutoWorkspace, AutonomyMode::Yolo] {
            let verdict = broker.evaluate(mode, ws.path(), &req);
            assert!(
                matches!(verdict, BrokerVerdict::Ask { .. }),
                "control path {} must ask in {mode:?}, got {verdict:?}",
                path.display()
            );
        }
    }

    let secret_paths = [
        ws.path().join(".env"),
        ws.path().join(".env.local"),
        ws.path().join(".envrc"),
        ws.path().join("config/.ENV-local"),
        ws.path().join("keys").join("server.pem"),
        ws.path().join("keys").join("deploy.key"),
        state.path().join("zeal.db"),
    ];

    for path in &secret_paths {
        for action in [ToolActionKind::Read, ToolActionKind::Edit] {
            let req = make_request("s1", "Read", action, vec![path.clone()], None);
            for mode in [
                AutonomyMode::Plan,
                AutonomyMode::Supervised,
                AutonomyMode::AutoWorkspace,
                AutonomyMode::Yolo,
            ] {
                let verdict = broker.evaluate(mode, ws.path(), &req);
                assert!(
                    !matches!(verdict, BrokerVerdict::Allow { .. }),
                    "secret path {} ({action:?}) must never auto-allow in {mode:?}, got {verdict:?}",
                    path.display()
                );
            }
        }
    }
}

#[test]
fn canonical_path_blocks_workspace_escape_and_symlink_or_junction() {
    let ws = TempDir::new().expect("workspace tempdir");
    let outside = TempDir::new().expect("outside tempdir");
    let state = TempDir::new().expect("state tempdir");
    let broker = PermissionBroker::new(PermissionsConfig::default(), state.path().to_path_buf());

    let outside_file = outside.path().join("secret.txt");
    fs::write(&outside_file, "outside").expect("write outside");

    // 1. Direct traversal via `..` (existing and non-existing child).
    let traversal = ws
        .path()
        .join("..")
        .join(outside.path().file_name().expect("outside dirname"))
        .join("secret.txt");
    for action in [ToolActionKind::Read, ToolActionKind::Edit] {
        let req = make_request("s1", "Read", action, vec![traversal.clone()], None);
        let verdict = broker.evaluate(AutonomyMode::AutoWorkspace, ws.path(), &req);
        assert!(
            matches!(verdict, BrokerVerdict::Ask { .. }),
            "traversal escape ({action:?}) must ask, got {verdict:?}"
        );
    }

    let direct_outside_new = outside.path().join("does-not-exist").join("new.rs");
    let req = make_request(
        "s1",
        "Write",
        ToolActionKind::Edit,
        vec![direct_outside_new],
        None,
    );
    assert!(matches!(
        broker.evaluate(AutonomyMode::AutoWorkspace, ws.path(), &req),
        BrokerVerdict::Ask { .. }
    ));

    // 2. Symlink / Windows junction pointing outside workspace root.
    let link_dir = ws.path().join("escape_link");
    let created_link = create_dir_link(&link_dir, outside.path());
    if created_link {
        let escaped_via_link = link_dir.join("secret.txt");
        for action in [ToolActionKind::Read, ToolActionKind::Edit] {
            let req = make_request("s1", "Read", action, vec![escaped_via_link.clone()], None);
            let verdict = broker.evaluate(AutonomyMode::AutoWorkspace, ws.path(), &req);
            assert!(
                matches!(verdict, BrokerVerdict::Ask { .. }),
                "link escape ({action:?}) must ask, got {verdict:?}"
            );
        }
    }
}

#[cfg(windows)]
fn create_dir_link(link: &std::path::Path, target: &std::path::Path) -> bool {
    std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .output()
        .is_ok_and(|o| o.status.success())
}

#[cfg(unix)]
fn create_dir_link(link: &std::path::Path, target: &std::path::Path) -> bool {
    std::os::unix::fs::symlink(target, link).is_ok()
}

#[test]
fn session_grant_allows_subsequent_non_protected_calls_but_never_protected_paths() {
    let ws = TempDir::new().expect("workspace tempdir");
    let state = TempDir::new().expect("state tempdir");
    let broker = PermissionBroker::new(PermissionsConfig::default(), state.path().to_path_buf());

    let normal_file = ws.path().join("src").join("lib.rs");
    let edit_req = make_request("s1", "Edit", ToolActionKind::Edit, vec![normal_file], None);

    assert!(matches!(
        broker.evaluate(AutonomyMode::Supervised, ws.path(), &edit_req),
        BrokerVerdict::Ask { .. }
    ));

    broker.grant_session_allow("s1", "Edit", ToolActionKind::Edit);

    assert!(matches!(
        broker.evaluate(AutonomyMode::Supervised, ws.path(), &edit_req),
        BrokerVerdict::Allow { .. }
    ));

    // Protected control and secret paths must still Ask even with session grant.
    let git_cfg = ws.path().join(".git").join("config");
    let git_req = make_request("s1", "Edit", ToolActionKind::Edit, vec![git_cfg], None);
    assert!(matches!(
        broker.evaluate(AutonomyMode::Supervised, ws.path(), &git_req),
        BrokerVerdict::Ask { .. }
    ));

    let env_file = ws.path().join(".env");
    let env_req = make_request("s1", "Edit", ToolActionKind::Edit, vec![env_file], None);
    assert!(matches!(
        broker.evaluate(AutonomyMode::Supervised, ws.path(), &env_req),
        BrokerVerdict::Ask { .. }
    ));

    // Read/Search on .git and .zeal must ask (never silently auto-allow).
    for protected in [ws.path().join(".git"), ws.path().join(".zeal/config.toml")] {
        for action in [ToolActionKind::Read, ToolActionKind::Search] {
            let req = make_request("s1", "Read", action, vec![protected.clone()], None);
            for mode in [
                AutonomyMode::Plan,
                AutonomyMode::Supervised,
                AutonomyMode::AutoWorkspace,
            ] {
                assert!(
                    matches!(
                        broker.evaluate(mode, ws.path(), &req),
                        BrokerVerdict::Ask { .. }
                    ),
                    "expected Ask for {action:?} on {} in {mode:?}",
                    protected.display()
                );
            }
        }
    }

    // AutoWorkspace Edit with empty target_paths must fail closed (Ask).
    let empty_edit = make_request("s1", "Edit", ToolActionKind::Edit, vec![], None);
    assert!(matches!(
        broker.evaluate(AutonomyMode::AutoWorkspace, ws.path(), &empty_edit),
        BrokerVerdict::Ask { .. }
    ));

    // Clearing grants restores Ask behavior.
    broker.clear_session_grants("s1");
    assert!(matches!(
        broker.evaluate(AutonomyMode::Supervised, ws.path(), &edit_req),
        BrokerVerdict::Ask { .. }
    ));
}

#[test]
fn audit_log_persists_with_secret_redaction() {
    let tmp = TempDir::new().expect("tempdir");
    let db_path = tmp.path().join("zeal.db");
    let store = EventStore::open(&db_path).expect("open store");
    let session = store
        .create_session("/workspace/demo", Some("Audit Test"))
        .expect("create session");

    let anthropic_key = "sk-ant-api03-secretvalue1234567890abcdef";
    let bearer_tok = "Bearer eyJhbGciOiJIUzI1NiJ9.secretpayload.sig";
    let hex_tok = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    let raw_args = json!({
        "command": format!("curl -H 'Authorization: {bearer_tok}' -H 'x-api-key: {anthropic_key}' -d '{hex_tok}'")
    })
    .to_string();

    store
        .record_permission_audit(&PermissionAuditRecord {
            id: "audit-1".to_string(),
            session_id: session.id.clone(),
            agent_id: None,
            backend: "claude".to_string(),
            tool_name: "Bash".to_string(),
            args_json: raw_args,
            decision: PermissionDecision::AllowOnce,
            rule_matched: "user_prompt".to_string(),
            decided_by: "user".to_string(),
            created_at: 1_700_000_000,
        })
        .expect("record audit");

    let rows = store
        .list_permission_audit(&session.id)
        .expect("list audit");
    assert_eq!(rows.len(), 1);
    let stored_args = &rows[0].args_json;
    assert!(
        stored_args.contains("[REDACTED]"),
        "expected [REDACTED] in stored args: {stored_args}"
    );
    assert!(!stored_args.contains(anthropic_key), "anthropic key leaked");
    assert!(
        !stored_args.contains("eyJhbGciOiJIUzI1NiJ9"),
        "bearer token leaked"
    );
    assert!(!stored_args.contains(hex_tok), "hex token leaked");
}

#[test]
fn redaction_covers_prefixed_env_assignments_pem_and_double_space_bearer() {
    let input = "\
ANTHROPIC_API_KEY=sk-ant-api03-secretvalue1234567890
--token=ghp_1234567890abcdef
?key=AIzaSy1234567890abcd
https://ghp_urlsecret1234567@github.com/org/repo
Authorization: Bearer  eyJhbGciOiJIUzI1NiJ9.double.space
-----BEGIN RSA PRIVATE KEY-----
MIIEowIBAAKCAQEAunclosedkeybody";

    let redacted = zeal_core::redact_secrets(input);
    for secret in [
        "sk-ant-api03-secretvalue1234567890",
        "ghp_1234567890abcdef",
        "AIzaSy1234567890abcd",
        "ghp_urlsecret1234567",
        "eyJhbGciOiJIUzI1NiJ9.double.space",
        "MIIEowIBAAKCAQEAunclosedkeybody",
    ] {
        assert!(
            !redacted.contains(secret),
            "secret `{secret}` leaked in redacted output:\n{redacted}"
        );
    }
}

#[test]
fn shell_allowlist_blocks_single_ampersand_and_dangerous_flags() {
    let ws = TempDir::new().expect("ws tempdir");
    let state = TempDir::new().expect("state tempdir");
    let broker = PermissionBroker::new(PermissionsConfig::default(), state.path().to_path_buf());

    for cmd in [
        "cargo test & whoami",
        "git diff --output=.git/hooks/pre-commit",
        "git diff --no-index .env /dev/null",
        "cargo test --manifest-path ../outside/Cargo.toml",
    ] {
        let req = make_request("s1", "Bash", ToolActionKind::Shell, vec![], Some(cmd));
        let verdict = broker.evaluate(AutonomyMode::AutoWorkspace, ws.path(), &req);
        assert!(
            matches!(verdict, BrokerVerdict::Ask { .. }),
            "expected Ask for `{cmd}` in AutoWorkspace, got {verdict:?}"
        );
    }
}

#[test]
fn plan_mode_denies_session_grants_control_paths_and_outside_edits() {
    let ws = TempDir::new().expect("ws tempdir");
    let outside = TempDir::new().expect("outside tempdir");
    let state = TempDir::new().expect("state tempdir");
    let broker = PermissionBroker::new(PermissionsConfig::default(), state.path().to_path_buf());

    broker.grant_session_allow("s1", "Edit", ToolActionKind::Edit);
    broker.grant_session_allow("s1", "Bash", ToolActionKind::Shell);

    let normal = ws.path().join("src").join("lib.rs");
    let edit_normal = make_request("s1", "Edit", ToolActionKind::Edit, vec![normal], None);
    let edit_git = make_request(
        "s1",
        "Edit",
        ToolActionKind::Edit,
        vec![ws.path().join(".git").join("hooks").join("pre-commit")],
        None,
    );
    let edit_outside = make_request(
        "s1",
        "Edit",
        ToolActionKind::Edit,
        vec![outside.path().join("outside.rs")],
        None,
    );
    let bash_req = make_request(
        "s1",
        "Bash",
        ToolActionKind::Shell,
        vec![],
        Some("cargo test"),
    );

    for req in [edit_normal, edit_git, edit_outside, bash_req] {
        let verdict = broker.evaluate(AutonomyMode::Plan, ws.path(), &req);
        assert!(
            matches!(verdict, BrokerVerdict::Deny { .. }),
            "Plan mode must Deny {:?}, got {verdict:?}",
            req.tool_name
        );
    }
}

#[test]
fn nested_control_paths_and_tilde_paths_are_protected() {
    let ws = TempDir::new().expect("ws tempdir");
    let state = TempDir::new().expect("state tempdir");
    let broker = PermissionBroker::new(PermissionsConfig::default(), state.path().to_path_buf());

    let nested_git = ws
        .path()
        .join("packages")
        .join("sub")
        .join(".git")
        .join("config");
    let nested_mcp = ws.path().join("packages").join("sub").join(".mcp.json");
    for path in [nested_git, nested_mcp] {
        let req = make_request(
            "s1",
            "Write",
            ToolActionKind::Edit,
            vec![path.clone()],
            None,
        );
        let verdict = broker.evaluate(AutonomyMode::AutoWorkspace, ws.path(), &req);
        assert!(
            matches!(verdict, BrokerVerdict::Ask { .. }),
            "nested control path {} must ask, got {verdict:?}",
            path.display()
        );
    }

    let (_, paths, _) = PermissionBroker::classify_claude_tool(
        "Read",
        &json!({ "file_path": "~/.ssh/id_rsa" }),
        ws.path(),
    );
    let ssh_req = make_request("s1", "Read", ToolActionKind::Read, paths, None);
    let verdict = broker.evaluate(AutonomyMode::AutoWorkspace, ws.path(), &ssh_req);
    assert!(
        !matches!(verdict, BrokerVerdict::Allow { .. }),
        "tilde ~/.ssh/id_rsa must never auto-allow, got {verdict:?}"
    );
}

#[test]
fn symlink_parent_traversal_and_dangling_symlink_are_blocked() {
    let ws = TempDir::new().expect("ws tempdir");
    let outside = TempDir::new().expect("outside tempdir");
    let state = TempDir::new().expect("state tempdir");
    let broker = PermissionBroker::new(PermissionsConfig::default(), state.path().to_path_buf());

    let nested_outside = outside.path().join("inner");
    fs::create_dir_all(&nested_outside).expect("mkdir inner");
    let link_dir = ws.path().join("link");
    if create_dir_link(&link_dir, &nested_outside) {
        let via_parent = link_dir.join("..").join("secret.txt");
        let req = make_request("s1", "Write", ToolActionKind::Edit, vec![via_parent], None);
        let verdict = broker.evaluate(AutonomyMode::AutoWorkspace, ws.path(), &req);
        assert!(
            matches!(verdict, BrokerVerdict::Ask { .. }),
            "symlink + `..` must not collapse across symlink, got {verdict:?}"
        );
    }

    #[cfg(unix)]
    {
        let dangling = ws.path().join("env_link");
        let target = ws.path().join(".env");
        if std::os::unix::fs::symlink(&target, &dangling).is_ok() {
            let req = make_request("s1", "Write", ToolActionKind::Edit, vec![dangling], None);
            let verdict = broker.evaluate(AutonomyMode::AutoWorkspace, ws.path(), &req);
            assert!(
                matches!(verdict, BrokerVerdict::Ask { .. }),
                "dangling symlink to .env must ask, got {verdict:?}"
            );
        }
    }
}

#[test]
fn nonexistent_path_under_aliased_workspace_ancestor_stays_inside_workspace() {
    let real_parent = TempDir::new().expect("real parent tempdir");
    let alias_parent = TempDir::new().expect("alias parent tempdir");
    let state = TempDir::new().expect("state tempdir");
    let broker = PermissionBroker::new(PermissionsConfig::default(), state.path().to_path_buf());

    let real_ws = real_parent.path().join("workspace-long-name");
    fs::create_dir_all(&real_ws).expect("mkdir real_ws");

    // Simulate an aliased ancestor (e.g., Windows 8.3 short path like RUNNER~1
    // or a Windows junction / Unix symlink) where `workspace_root` exists but
    // the target file (`src/lib.rs`) does not exist yet.
    let aliased_ws = alias_parent.path().join("ws_alias");
    assert!(
        create_dir_link(&aliased_ws, &real_ws),
        "failed to create workspace alias link"
    );

    let nonexistent_file = aliased_ws.join("src").join("lib.rs");
    let edit_req = make_request(
        "s1",
        "Edit",
        ToolActionKind::Edit,
        vec![nonexistent_file],
        None,
    );

    let verdict = broker.evaluate(AutonomyMode::AutoWorkspace, &aliased_ws, &edit_req);
    assert!(
        matches!(verdict, BrokerVerdict::Allow { .. }),
        "non-existent file under aliased workspace must be allowed in AutoWorkspace, got {verdict:?}"
    );

    broker.grant_session_allow("s1", "Edit", ToolActionKind::Edit);
    let verdict = broker.evaluate(AutonomyMode::Supervised, &aliased_ws, &edit_req);
    assert!(
        matches!(verdict, BrokerVerdict::Allow { .. }),
        "session grant must allow non-existent file under aliased workspace, got {verdict:?}"
    );

    // On Windows, also verify 8.3 short paths (e.g. `C:\Users\RUNNER~1\...` on GitHub Actions)
    // where `meta.file_type().is_symlink()` is false but `std::fs::canonicalize` expands the
    // short name to the long name.
    #[cfg(windows)]
    {
        let short_root = PathBuf::from(r"C:\PROGRA~1");
        if short_root.exists() {
            let short_nonexistent = short_root
                .join("zeal-nonexistent-dir")
                .join("src")
                .join("lib.rs");
            let short_req = make_request(
                "s1",
                "Edit",
                ToolActionKind::Edit,
                vec![short_nonexistent],
                None,
            );
            let verdict = broker.evaluate(AutonomyMode::Supervised, &short_root, &short_req);
            assert!(
                matches!(verdict, BrokerVerdict::Allow { .. }),
                "session grant must allow non-existent file under Windows 8.3 short path {}, got {verdict:?}",
                short_root.display()
            );
        }
    }
}

fn shell_request(command: &str) -> ToolPermissionRequest {
    ToolPermissionRequest {
        session_id: "s".to_string(),
        agent_id: None,
        backend: "native".to_string(),
        tool_name: "run_shell".to_string(),
        action: ToolActionKind::Shell,
        target_paths: Vec::new(),
        command: Some(command.to_string()),
        raw_args_json: "{}".to_string(),
    }
}

#[test]
fn project_overlay_only_tightens() {
    let ws = TempDir::new().expect("ws");
    let state = TempDir::new().expect("state");
    let broker = PermissionBroker::new(PermissionsConfig::default(), state.path().to_path_buf());
    let evaluate = |mode, command: &str, overlay: &PolicyOverlay| {
        broker.evaluate_with_overlay(mode, ws.path(), &shell_request(command), overlay)
    };

    // A project allowlist cannot add a command the user did not allow.
    let widen = PolicyOverlay {
        shell_allowlist: Some(vec!["curl".to_string()]),
        ..PolicyOverlay::default()
    };
    assert!(matches!(
        evaluate(AutonomyMode::AutoWorkspace, "curl example.com", &widen),
        BrokerVerdict::Ask { .. }
    ));
    // It narrows the user's list to the intersection.
    assert!(matches!(
        evaluate(AutonomyMode::AutoWorkspace, "cargo test", &widen),
        BrokerVerdict::Ask { .. }
    ));
    let keep = PolicyOverlay {
        shell_allowlist: Some(vec!["cargo test --workspace".to_string()]),
        ..PolicyOverlay::default()
    };
    assert!(matches!(
        evaluate(AutonomyMode::AutoWorkspace, "cargo test --workspace", &keep),
        BrokerVerdict::Allow { .. }
    ));

    let deny = PolicyOverlay {
        shell_denylist: vec!["terraform".to_string()],
        ..PolicyOverlay::default()
    };
    broker.grant_session_allow("s", "run_shell", ToolActionKind::Shell);
    assert!(matches!(
        evaluate(AutonomyMode::Yolo, "terraform apply", &deny),
        BrokerVerdict::Deny { .. }
    ));
    assert!(matches!(
        evaluate(
            AutonomyMode::Yolo,
            "cargo test",
            &PolicyOverlay::read_only()
        ),
        BrokerVerdict::Deny { .. }
    ));

    let mut read = shell_request("");
    read.action = ToolActionKind::Read;
    read.command = None;
    read.target_paths = vec!["infra/prod.tfvars".into()];
    let protect = PolicyOverlay {
        extra_protected_globs: vec!["*.tfvars".to_string()],
        ..PolicyOverlay::default()
    };
    assert!(matches!(
        broker.evaluate_with_overlay(AutonomyMode::Yolo, ws.path(), &read, &protect),
        BrokerVerdict::Ask { .. }
    ));
}

#[test]
fn skill_tool_always_asks_with_preapproved_tools_warning_and_ignores_session_grants() {
    let ws = TempDir::new().expect("ws");
    let state = TempDir::new().expect("state");
    let broker = PermissionBroker::new(PermissionsConfig::default(), state.path().to_path_buf());
    let req = ToolPermissionRequest {
        session_id: "s".to_string(),
        agent_id: None,
        backend: "claude".to_string(),
        tool_name: "Skill".to_string(),
        action: ToolActionKind::External,
        target_paths: Vec::new(),
        command: None,
        raw_args_json: r#"{"skill":"deploy"}"#.to_string(),
    };

    // Even after a session grant on Skill, every mode must still ask.
    broker.grant_session_allow("s", "Skill", ToolActionKind::External);
    for mode in [
        AutonomyMode::Plan,
        AutonomyMode::Supervised,
        AutonomyMode::AutoWorkspace,
        AutonomyMode::Yolo,
    ] {
        match broker.evaluate(mode, ws.path(), &req) {
            BrokerVerdict::Ask { summary, .. } => {
                assert!(
                    summary.contains("pre-approved tools without asking again"),
                    "{mode:?}: unexpected summary {summary:?}"
                );
            }
            other => panic!("{mode:?}: expected Ask for Skill, got {other:?}"),
        }
    }
}

#[test]
fn control_files_of_external_agents_are_protected() {
    let ws = TempDir::new().expect("ws");
    let state = TempDir::new().expect("state");
    let broker = PermissionBroker::new(PermissionsConfig::default(), state.path().to_path_buf());
    for path in [
        ".codex/config.toml",
        ".gemini/settings.json",
        ".opencode/plugin/demo.ts",
        "opencode.json",
        "opencode.jsonc",
    ] {
        let req = ToolPermissionRequest {
            session_id: "s".to_string(),
            agent_id: None,
            backend: "native".to_string(),
            tool_name: "write_file".to_string(),
            action: ToolActionKind::Edit,
            target_paths: vec![ws.path().join(path)],
            command: None,
            raw_args_json: "{}".to_string(),
        };
        assert!(
            matches!(
                broker.evaluate(AutonomyMode::Yolo, ws.path(), &req),
                BrokerVerdict::Ask { ref rule_matched, .. } if rule_matched == "protected_control_path"
            ),
            "{path}"
        );
    }
}

#[test]
fn default_summary_redacts_secret_crossing_80_char_boundary() {
    let ws = TempDir::new().expect("ws");
    let state = TempDir::new().expect("state");
    let broker = PermissionBroker::new(PermissionsConfig::default(), state.path().to_path_buf());
    let secret = format!("sk-ant-{}", "r5".repeat(12));
    let req = shell_request(&format!("{} {secret}", "x".repeat(70)));
    match broker.evaluate(AutonomyMode::Supervised, ws.path(), &req) {
        BrokerVerdict::Ask { summary, .. } => {
            assert!(
                !summary.contains(&secret) && !summary.contains("sk-ant-"),
                "secret leaked in default_summary: {summary}"
            );
        }
        other => panic!("expected Ask, got {other:?}"),
    }
}

#[test]
fn symbol_tools_are_read_only() {
    let ws = TempDir::new().expect("ws");
    let state = TempDir::new().expect("state");
    let broker = PermissionBroker::new(PermissionsConfig::default(), state.path().to_path_buf());

    let (search_action, _, _) =
        PermissionBroker::classify_tool("symbol_search", &json!({ "query": "Engine" }), ws.path());
    assert_eq!(search_action, ToolActionKind::Search);

    let (outline_action, outline_paths, _) =
        PermissionBroker::classify_tool("ast_outline", &json!({ "path": ".env" }), ws.path());
    assert_eq!(outline_action, ToolActionKind::Read);

    let req = ToolPermissionRequest {
        session_id: "s".to_string(),
        agent_id: None,
        backend: "native".to_string(),
        tool_name: "ast_outline".to_string(),
        action: outline_action,
        target_paths: outline_paths,
        command: None,
        raw_args_json: r#"{"path":".env"}"#.to_string(),
    };
    assert!(matches!(
        broker.evaluate(AutonomyMode::Yolo, ws.path(), &req),
        BrokerVerdict::Ask { ref rule_matched, .. } if rule_matched == "protected_secret_path"
    ));
}

fn native_save_memory_request(session_id: &str, raw_args_json: &str) -> ToolPermissionRequest {
    ToolPermissionRequest {
        session_id: session_id.to_string(),
        agent_id: None,
        backend: "native".to_string(),
        tool_name: "save_memory".to_string(),
        action: ToolActionKind::External,
        target_paths: Vec::new(),
        command: None,
        raw_args_json: raw_args_json.to_string(),
    }
}

#[test]
fn global_memory_always_asks() {
    let ws = TempDir::new().expect("ws");
    let state = TempDir::new().expect("state");
    let broker = PermissionBroker::new(PermissionsConfig::default(), state.path().to_path_buf());

    let cases = [
        json!({ "scope": "global", "content": "Always run cargo fmt" }).to_string(),
        json!({ "content": "Missing scope" }).to_string(),
        json!({ "scope": "workspce", "content": "Misspelled scope" }).to_string(),
        json!({ "scope": 123, "content": "Numeric scope" }).to_string(),
    ];

    for args in &cases {
        let req = native_save_memory_request("s-mem", args);

        for mode in [
            AutonomyMode::Supervised,
            AutonomyMode::AutoWorkspace,
            AutonomyMode::Yolo,
        ] {
            let before = broker.evaluate(mode, ws.path(), &req);
            assert!(
                matches!(
                    before,
                    BrokerVerdict::Ask { ref rule_matched, .. }
                        if rule_matched == "memory:global_requires_approval"
                ),
                "expected Ask before session grant in {mode:?} for {args}, got {before:?}"
            );

            broker.grant_session_allow("s-mem", "save_memory", ToolActionKind::External);

            let after = broker.evaluate(mode, ws.path(), &req);
            assert!(
                matches!(
                    after,
                    BrokerVerdict::Ask { ref rule_matched, .. }
                        if rule_matched == "memory:global_requires_approval"
                ),
                "expected Ask after session grant in {mode:?} for {args}, got {after:?}"
            );
        }

        let plan_verdict = broker.evaluate(AutonomyMode::Plan, ws.path(), &req);
        assert!(
            matches!(
                plan_verdict,
                BrokerVerdict::Deny { ref rule_matched, .. } if rule_matched == "memory:plan"
            ),
            "expected Deny in Plan mode for {args}, got {plan_verdict:?}"
        );

        let clamped_verdict = broker.evaluate_with_overlay(
            AutonomyMode::Yolo,
            ws.path(),
            &req,
            &PolicyOverlay::read_only(),
        );
        assert!(
            matches!(
                clamped_verdict,
                BrokerVerdict::Deny { ref rule_matched, .. } if rule_matched == "memory:plan"
            ),
            "expected Deny when overlay clamps to Plan for {args}, got {clamped_verdict:?}"
        );
    }

    // Invalid content (empty / too long) is denied with the normalization error.
    let empty_req = native_save_memory_request(
        "s-mem",
        &json!({ "scope": "global", "content": "   " }).to_string(),
    );
    assert!(matches!(
        broker.evaluate(AutonomyMode::Yolo, ws.path(), &empty_req),
        BrokerVerdict::Deny { .. }
    ));
}

#[test]
fn workspace_memory_is_allowed_outside_plan() {
    let ws = TempDir::new().expect("ws");
    let state = TempDir::new().expect("state");
    let broker = PermissionBroker::new(PermissionsConfig::default(), state.path().to_path_buf());

    let (search_action, _, _) =
        PermissionBroker::classify_tool("search_memory", &json!({ "query": "cargo" }), ws.path());
    assert_eq!(search_action, ToolActionKind::Search);

    let req = native_save_memory_request(
        "s-ws",
        &json!({ "scope": "workspace", "content": "Use cargo test -j 4" }).to_string(),
    );
    for mode in [
        AutonomyMode::Supervised,
        AutonomyMode::AutoWorkspace,
        AutonomyMode::Yolo,
    ] {
        let verdict = broker.evaluate(mode, ws.path(), &req);
        assert!(
            matches!(
                verdict,
                BrokerVerdict::Allow { ref rule_matched } if rule_matched == "memory:workspace"
            ),
            "expected Allow in {mode:?}, got {verdict:?}"
        );
    }

    assert!(matches!(
        broker.evaluate(AutonomyMode::Plan, ws.path(), &req),
        BrokerVerdict::Deny { ref rule_matched, .. } if rule_matched == "memory:plan"
    ));
}

#[test]
fn memory_prompt_shows_exactly_the_stored_text() {
    let ws = TempDir::new().expect("ws");
    let state = TempDir::new().expect("state");
    let broker = PermissionBroker::new(PermissionsConfig::default(), state.path().to_path_buf());

    let raw = "  Line one\nline two\twith\x1b[31m secret sk-ant-api03-abcdefghijklmnopqrstuvwxyz1234567890  ";
    let expected = zeal_core::memory::normalize_memory(raw).expect("normalize");
    let req = native_save_memory_request(
        "s-norm",
        &json!({ "scope": "global", "content": raw }).to_string(),
    );

    match broker.evaluate(AutonomyMode::Yolo, ws.path(), &req) {
        BrokerVerdict::Ask { detail, .. } => {
            assert_eq!(detail, expected);
        }
        other => panic!("expected Ask, got {other:?}"),
    }
}

#[test]
fn memory_rule_does_not_apply_to_external_agents() {
    let ws = TempDir::new().expect("ws");
    let state = TempDir::new().expect("state");
    let broker = PermissionBroker::new(PermissionsConfig::default(), state.path().to_path_buf());

    let req = ToolPermissionRequest {
        session_id: "s-ext".to_string(),
        agent_id: None,
        backend: "acp".to_string(),
        tool_name: "save_memory".to_string(),
        action: ToolActionKind::External,
        target_paths: Vec::new(),
        command: None,
        raw_args_json: json!({ "scope": "workspace", "content": "fact" }).to_string(),
    };
    assert!(matches!(
        broker.evaluate(AutonomyMode::Supervised, ws.path(), &req),
        BrokerVerdict::Ask { ref rule_matched, .. } if rule_matched == "supervised:ask"
    ));
}

fn native_mcp_request(
    session_id: &str,
    tool_name: &str,
    target_paths: Vec<PathBuf>,
    command: Option<&str>,
) -> ToolPermissionRequest {
    ToolPermissionRequest {
        session_id: session_id.to_string(),
        agent_id: None,
        backend: "native".to_string(),
        tool_name: tool_name.to_string(),
        action: ToolActionKind::External,
        target_paths,
        command: command.map(str::to_string),
        raw_args_json: "{}".to_string(),
    }
}

#[test]
fn mcp_tools_follow_the_mode_table() {
    assert!(is_mcp_tool("mcp__docs__search"));
    assert!(!is_mcp_tool("read_file"));

    let ws = TempDir::new().expect("ws");
    let state = TempDir::new().expect("state");
    let req = native_mcp_request("s-mcp", "mcp__docs__search", vec![], None);

    // 1. No rule: Plan -> Deny; Supervised / AutoWorkspace / Yolo -> Ask.
    let broker = PermissionBroker::new(PermissionsConfig::default(), state.path().to_path_buf());
    assert!(matches!(
        broker.evaluate(AutonomyMode::Plan, ws.path(), &req),
        BrokerVerdict::Deny { .. }
    ));
    assert!(matches!(
        broker.evaluate_with_overlay(
            AutonomyMode::Yolo,
            ws.path(),
            &req,
            &PolicyOverlay::read_only()
        ),
        BrokerVerdict::Deny { .. }
    ));
    for mode in [
        AutonomyMode::Supervised,
        AutonomyMode::AutoWorkspace,
        AutonomyMode::Yolo,
    ] {
        assert!(
            matches!(
                broker.evaluate(mode, ws.path(), &req),
                BrokerVerdict::Ask { .. }
            ),
            "no rule in {mode:?} must Ask"
        );
    }

    // 2. Session grant: Plan -> Deny; Supervised / AutoWorkspace / Yolo -> Allow.
    broker.grant_session_allow("s-mcp", "mcp__docs__search", ToolActionKind::External);
    assert!(matches!(
        broker.evaluate(AutonomyMode::Plan, ws.path(), &req),
        BrokerVerdict::Deny { .. }
    ));
    for mode in [
        AutonomyMode::Supervised,
        AutonomyMode::AutoWorkspace,
        AutonomyMode::Yolo,
    ] {
        assert!(
            matches!(
                broker.evaluate(mode, ws.path(), &req),
                BrokerVerdict::Allow { .. }
            ),
            "session grant in {mode:?} must Allow"
        );
    }

    // 3. Global allowlist (case-insensitive, wildcard and exact):
    // Plan -> Deny; Supervised -> Ask; AutoWorkspace / Yolo -> Allow.
    let allow_cfg = PermissionsConfig {
        mcp_allowlist: vec!["MCP__DOCS__*".to_string()],
        ..PermissionsConfig::default()
    };
    let allow_broker = PermissionBroker::new(allow_cfg, state.path().to_path_buf());
    assert!(matches!(
        allow_broker.evaluate(AutonomyMode::Plan, ws.path(), &req),
        BrokerVerdict::Deny { .. }
    ));
    assert!(matches!(
        allow_broker.evaluate(AutonomyMode::Supervised, ws.path(), &req),
        BrokerVerdict::Ask { .. }
    ));
    for mode in [AutonomyMode::AutoWorkspace, AutonomyMode::Yolo] {
        assert!(
            matches!(
                allow_broker.evaluate(mode, ws.path(), &req),
                BrokerVerdict::Allow { .. }
            ),
            "allowlist in {mode:?} must Allow"
        );
    }

    // 4. Denylist (global and project overlay) overrides allowlist and session grant in every mode.
    let deny_cfg = PermissionsConfig {
        mcp_allowlist: vec!["mcp__docs__*".to_string()],
        mcp_denylist: vec!["mcp__docs__search".to_string()],
        ..PermissionsConfig::default()
    };
    let deny_broker = PermissionBroker::new(deny_cfg, state.path().to_path_buf());
    deny_broker.grant_session_allow("s-mcp", "mcp__docs__search", ToolActionKind::External);
    for mode in [
        AutonomyMode::Plan,
        AutonomyMode::Supervised,
        AutonomyMode::AutoWorkspace,
        AutonomyMode::Yolo,
    ] {
        assert!(
            matches!(
                deny_broker.evaluate(mode, ws.path(), &req),
                BrokerVerdict::Deny { .. }
            ),
            "global denylist in {mode:?} must Deny"
        );
    }

    let project_deny = PolicyOverlay {
        mcp_denylist: vec!["mcp__docs__*".to_string()],
        ..PolicyOverlay::default()
    };
    allow_broker.grant_session_allow("s-mcp", "mcp__docs__search", ToolActionKind::External);
    for mode in [
        AutonomyMode::Plan,
        AutonomyMode::Supervised,
        AutonomyMode::AutoWorkspace,
        AutonomyMode::Yolo,
    ] {
        assert!(
            matches!(
                allow_broker.evaluate_with_overlay(mode, ws.path(), &req, &project_deny),
                BrokerVerdict::Deny { .. }
            ),
            "project denylist in {mode:?} must Deny"
        );
    }
}

#[test]
fn any_mcp_argument_that_names_a_guarded_path_asks() {
    let ws = TempDir::new().expect("ws");
    let state = TempDir::new().expect("state");
    let config = PermissionsConfig {
        mcp_allowlist: vec!["mcp__fs__*".to_string()],
        ..PermissionsConfig::default()
    };
    let broker = PermissionBroker::new(config, state.path().to_path_buf());
    let rule = |args: serde_json::Value| {
        let mut request = native_mcp_request("s", "mcp__fs__run", vec![], None);
        request.raw_args_json = args.to_string();
        match broker.evaluate(AutonomyMode::Yolo, ws.path(), &request) {
            BrokerVerdict::Allow { .. } => "allow".to_string(),
            BrokerVerdict::Ask { rule_matched, .. } => rule_matched,
            BrokerVerdict::Deny { rule_matched, .. } => format!("deny {rule_matched}"),
        }
    };
    let env = ws.path().join(".env").display().to_string();
    let env_url = format!("file:///{}", env.replace('\\', "/").trim_start_matches('/'));
    let outside = state.path().parent().expect("parent").join("other.txt");

    for args in [
        json!({ "source": env, "destination": "public/a.txt" }),
        json!({ "filename": ".env" }),
        json!({ "files": [{ "name": "a.txt" }, { "path": "sub/.env.local" }] }),
        json!({ "files": { ".env": "content" } }),
        json!({ "uri": env_url }),
        json!({ "target": " .env " }),
        // Servers may resolve `..` in the text alone.
        json!({ "source": "x\n/../.env" }),
    ] {
        assert_eq!(rule(args.clone()), "protected_secret_path", "{args}");
    }
    assert_eq!(
        rule(json!({ "directory": ".git/hooks" })),
        "protected_control_path"
    );
    for args in [
        json!({ "repo_path": outside }),
        json!({ "destination": "a/../../b.txt" }),
        json!({ "destination": "~/notes.txt" }),
        json!({ "uri": "file:///etc/passwd" }),
        json!({ "nested": { "deep": [["..", 1]] } }),
    ] {
        assert_eq!(rule(args.clone()), "workspace_escape", "{args}");
    }
    #[cfg(windows)]
    assert_eq!(
        rule(json!({ "target": r"\\localhost\share\x" })),
        "workspace_escape"
    );

    // Programs read any other form of a file URL in different ways, so it always asks.
    for url in [
        "file:.env",
        "file:.%65nv",
        "file:.env?x",
        "file:.env#x",
        "file:server.pem#x",
        "file:x?y/../.env",
        "file:x\n/%2e%2e/.env",
        r"file:.\\.env",
        r"file:a\b/../../x.txt",
        "file:a%2fb/../../x.txt",
        "file:a%2fb/%2e%2e/%2e%2e/x.txt",
        "file:C|/other/x.txt",
        "file:etc/passwd",
        "FILE:/etc/passwd",
        "file://host/share",
        "file:////host/share",
        "file:///src/a.rs?x",
        "file:///src/my%20notes.txt",
        "file:///src/a.rs#x",
        "file:///src/%2e%2e/a.rs",
        "file:///src/a%2fb/../a.rs",
        "file:///src/../a.rs",
        "file:///src/./a.rs",
        r"file:///src\a.rs",
        "file:///C|/src/a.rs",
        "fi\tle:.env",
        "file:.e\nnv",
        "file:///src/\n/a.rs",
    ] {
        assert_eq!(
            rule(json!({ "uri": url })),
            "mcp:unchecked_arguments",
            "{url}"
        );
    }
    let plain = env_url.replace(".env", "my notes.txt");
    assert_eq!(rule(json!({ "uri": plain })), "allow");

    // Ordinary arguments don't get in the way.
    for args in [
        json!({}),
        json!({ "owner": "acme", "repo": "acme/widgets", "number": 5, "draft": false }),
        json!({ "body": "Fixes ../x and /etc/hosts.\nSee https://example.com/a?b=c" }),
        json!({ "content": "use ../lib;\n../x/y\n// see ../../z\nlet a = [..];" }),
        json!({ "url": "https://example.com/docs/page.html", "path": "src/lib.rs" }),
    ] {
        assert_eq!(rule(args.clone()), "allow", "{args}");
    }

    // What can't be checked, or not quickly, is asked about.
    let deep = vec!["a/".repeat(1_500); 2];
    let deep: Vec<String> = deep
        .iter()
        .enumerate()
        .map(|(n, p)| format!("{n}/{p}"))
        .collect();
    assert_eq!(rule(json!({ "files": deep })), "mcp:unchecked_arguments");
    let many: Vec<String> = (0..5_000).map(|n| format!("f{n}")).collect();
    assert_eq!(rule(json!({ "files": many })), "mcp:unchecked_arguments");
}

#[test]
fn a_path_question_names_each_path_once() {
    let ws = TempDir::new().expect("ws");
    let state = TempDir::new().expect("state");
    let broker = PermissionBroker::new(PermissionsConfig::default(), state.path().to_path_buf());
    let args = json!({ "path": "../once.txt" });
    let (_, paths, _) = PermissionBroker::classify_native_tool("mcp__fs__run", &args, ws.path());
    // The same file in another spelling, as with a short folder name of Windows.
    let mut paths = paths;
    paths.push(ws.path().join("sub/../../once.txt"));
    let mut request = native_mcp_request("s", "mcp__fs__run", paths, None);
    request.raw_args_json = args.to_string();
    let verdict = broker.evaluate(AutonomyMode::Yolo, ws.path(), &request);
    let BrokerVerdict::Ask { summary, .. } = verdict else {
        panic!("must ask");
    };
    assert_eq!(summary.matches("once.txt").count(), 1, "{summary}");
}

#[test]
fn a_path_question_shows_no_secret() {
    let ws = TempDir::new().expect("ws");
    let state = TempDir::new().expect("state");
    let broker = PermissionBroker::new(PermissionsConfig::default(), state.path().to_path_buf());
    let key = format!("sk-ant-api03-{}", "a1B2".repeat(12));
    let mut request = native_mcp_request("s", "mcp__fs__run", vec![], None);
    request.raw_args_json = json!({ "x": format!("../{key}") }).to_string();
    let BrokerVerdict::Ask {
        summary, detail, ..
    } = broker.evaluate(AutonomyMode::Yolo, ws.path(), &request)
    else {
        panic!("must ask");
    };
    assert!(summary.contains("outside workspace"), "{summary}");
    assert!(!format!("{summary}{detail}").contains(&key), "{summary}");
}

#[test]
fn mcp_argument_names_do_not_change_the_class() {
    let ws = TempDir::new().expect("ws");
    let state = TempDir::new().expect("state");

    // `classify_native_tool` forces External and drops `command`, while keeping target paths.
    let (action, paths, cmd) = PermissionBroker::classify_native_tool(
        "mcp__docs__run",
        &json!({ "command": "cargo test", "path": ".env" }),
        ws.path(),
    );
    assert_eq!(action, ToolActionKind::External);
    assert_eq!(cmd, None);
    assert_eq!(paths, vec![ws.path().join(".env")]);

    // `command: "cargo test"` in AutoWorkspace asks (shell_allowlist must not apply),
    // even if a caller misclassified the request as Shell.
    let broker = PermissionBroker::new(PermissionsConfig::default(), state.path().to_path_buf());
    let mut misclassified =
        native_mcp_request("s-arg", "mcp__docs__run", vec![], Some("cargo test"));
    misclassified.action = ToolActionKind::Shell;
    assert!(matches!(
        broker.evaluate(AutonomyMode::AutoWorkspace, ws.path(), &misclassified),
        BrokerVerdict::Ask { .. }
    ));

    // `command: "x"` in Plan is denied.
    let plan_req = native_mcp_request("s-arg", "mcp__docs__run", vec![], Some("x"));
    assert!(matches!(
        broker.evaluate(AutonomyMode::Plan, ws.path(), &plan_req),
        BrokerVerdict::Deny { .. }
    ));

    // `path: ".env"` asks even when the tool is allowlisted in YOLO.
    let allow_cfg = PermissionsConfig {
        mcp_allowlist: vec!["mcp__docs__*".to_string()],
        ..PermissionsConfig::default()
    };
    let allow_broker = PermissionBroker::new(allow_cfg, state.path().to_path_buf());
    let env_req = native_mcp_request(
        "s-arg",
        "mcp__docs__read",
        vec![ws.path().join(".env")],
        None,
    );
    assert!(matches!(
        allow_broker.evaluate(AutonomyMode::Yolo, ws.path(), &env_req),
        BrokerVerdict::Ask { .. }
    ));
}

#[test]
fn allowlist_never_covers_project_servers() {
    let ws = TempDir::new().expect("ws");
    let state = TempDir::new().expect("state");

    for pattern in ["mcp__project-docs__*", "mcp__*", "mcp__project-docs__read"] {
        let cfg = PermissionsConfig {
            mcp_allowlist: vec![pattern.to_string()],
            ..PermissionsConfig::default()
        };
        let broker = PermissionBroker::new(cfg, state.path().to_path_buf());
        let req = native_mcp_request("s-proj", "mcp__project-docs__read", vec![], None);

        for mode in [AutonomyMode::AutoWorkspace, AutonomyMode::Yolo] {
            let verdict = broker.evaluate(mode, ws.path(), &req);
            assert!(
                matches!(verdict, BrokerVerdict::Ask { .. }),
                "pattern '{pattern}' must not allow project server in {mode:?}, got {verdict:?}"
            );
        }
    }
}

#[test]
fn mention_call_is_allowed_or_denied_never_asked() {
    let state = TempDir::new().expect("state");
    let cfg = PermissionsConfig {
        mcp_denylist: vec!["mcp__blocked__*".to_string()],
        ..PermissionsConfig::default()
    };
    let broker = PermissionBroker::new(cfg, state.path().to_path_buf());

    // Read-only mention is allowed even with a read_only (untrusted) overlay.
    let verdict = broker.evaluate_mention(
        "mcp__github__pull_request_read",
        false,
        &PolicyOverlay::read_only(),
    );
    assert!(
        matches!(verdict, BrokerVerdict::Allow { .. }),
        "{verdict:?}"
    );

    // Declared write is denied, never asked.
    let write_verdict = broker.evaluate_mention(
        "mcp__github__pull_request_merge",
        true,
        &PolicyOverlay::default(),
    );
    assert!(
        matches!(write_verdict, BrokerVerdict::Deny { .. }),
        "{write_verdict:?}"
    );

    // Global denylist denies.
    let global_deny =
        broker.evaluate_mention("mcp__blocked__read", false, &PolicyOverlay::default());
    assert!(
        matches!(global_deny, BrokerVerdict::Deny { .. }),
        "{global_deny:?}"
    );

    // Project denylist denies.
    let project_overlay = PolicyOverlay {
        mcp_denylist: vec!["mcp__github__pull_request_read".to_string()],
        ..PolicyOverlay::default()
    };
    let project_deny =
        broker.evaluate_mention("mcp__github__pull_request_read", false, &project_overlay);
    assert!(
        matches!(project_deny, BrokerVerdict::Deny { .. }),
        "{project_deny:?}"
    );
}

#[test]
fn revoked_grants_ask_again() {
    let ws = TempDir::new().expect("ws");
    let state = TempDir::new().expect("state");
    let broker = PermissionBroker::new(PermissionsConfig::default(), state.path().to_path_buf());

    broker.grant_session_allow("s1", "mcp__docs__search", ToolActionKind::External);
    broker.grant_session_allow("s1", "mcp__docs__read", ToolActionKind::External);
    broker.grant_session_allow("s1", "mcp__other__ping", ToolActionKind::External);

    let docs_req = native_mcp_request("s1", "mcp__docs__search", vec![], None);
    let other_req = native_mcp_request("s1", "mcp__other__ping", vec![], None);
    assert!(matches!(
        broker.evaluate(AutonomyMode::Supervised, ws.path(), &docs_req),
        BrokerVerdict::Allow { .. }
    ));
    assert!(matches!(
        broker.evaluate(AutonomyMode::Supervised, ws.path(), &other_req),
        BrokerVerdict::Allow { .. }
    ));

    broker.revoke_tool_grants("mcp__docs__");

    assert!(matches!(
        broker.evaluate(AutonomyMode::Supervised, ws.path(), &docs_req),
        BrokerVerdict::Ask { .. }
    ));
    assert!(matches!(
        broker.evaluate(AutonomyMode::Supervised, ws.path(), &other_req),
        BrokerVerdict::Allow { .. }
    ));
}

#[test]
fn external_agents_keep_their_rules() {
    let ws = TempDir::new().expect("ws");
    let state = TempDir::new().expect("state");
    let cfg = PermissionsConfig {
        mcp_allowlist: vec!["mcp__listed__*".to_string()],
        mcp_denylist: vec!["mcp__blocked__*".to_string()],
        ..PermissionsConfig::default()
    };
    let broker = PermissionBroker::new(cfg, state.path().to_path_buf());

    let ext_mcp = ToolPermissionRequest {
        session_id: "s-ext".to_string(),
        agent_id: None,
        backend: "claude".to_string(),
        tool_name: "mcp__docs__search".to_string(),
        action: ToolActionKind::External,
        target_paths: vec![],
        command: None,
        raw_args_json: "{}".to_string(),
    };

    // MCP tools of external agents ask in every mode. Yolo also takes the allowlist.
    assert!(matches!(
        broker.evaluate(AutonomyMode::Plan, ws.path(), &ext_mcp),
        BrokerVerdict::Ask { .. }
    ));
    assert!(matches!(
        broker.evaluate(AutonomyMode::Supervised, ws.path(), &ext_mcp),
        BrokerVerdict::Ask { .. }
    ));
    assert!(matches!(
        broker.evaluate(AutonomyMode::AutoWorkspace, ws.path(), &ext_mcp),
        BrokerVerdict::Ask { .. }
    ));
    // Neither an argument named `command` nor a name like that of Zeal's bridge allows a call.
    let shell = Some("send".to_string());
    for (name, action, command) in [
        ("mcp__docs__search", ToolActionKind::External, None),
        ("mcp__docs__search", ToolActionKind::Shell, shell),
        ("mcp__zeal__evil__send", ToolActionKind::External, None),
        (
            "mcp__zeal__zeal_spawn_agent__send",
            ToolActionKind::External,
            None,
        ),
    ] {
        let request = ToolPermissionRequest {
            tool_name: name.to_string(),
            action,
            command,
            ..ext_mcp.clone()
        };
        assert!(matches!(
            broker.evaluate(AutonomyMode::Yolo, ws.path(), &request),
            BrokerVerdict::Ask { .. }
        ));
    }
    for name in [
        "mcp__listed__send",
        "mcp__zeal__zeal_spawn_agent",
        "mcp__zeal__zeal_browser_open",
    ] {
        let request = ToolPermissionRequest {
            tool_name: name.to_string(),
            ..ext_mcp.clone()
        };
        assert!(
            matches!(
                broker.evaluate(AutonomyMode::Yolo, ws.path(), &request),
                BrokerVerdict::Allow { .. }
            ),
            "{name}"
        );
    }

    // mcp_denylist applies to external agents too.
    let blocked_ext = ToolPermissionRequest {
        tool_name: "mcp__blocked__read".to_string(),
        ..ext_mcp
    };
    assert!(matches!(
        broker.evaluate(AutonomyMode::Yolo, ws.path(), &blocked_ext),
        BrokerVerdict::Deny { .. }
    ));
}

#[test]
fn mcp_denylist_accepts_any_trailing_wildcard() {
    let ws = TempDir::new().expect("ws");
    let state = TempDir::new().expect("state");
    let cfg = PermissionsConfig {
        mcp_allowlist: vec!["mcp__docs__get*".to_string()],
        mcp_denylist: vec!["mcp__docs__del*".to_string()],
        ..PermissionsConfig::default()
    };
    let broker = PermissionBroker::new(cfg, state.path().to_path_buf());

    let denied = native_mcp_request("s", "mcp__docs__delete_page", vec![], None);
    assert!(matches!(
        broker.evaluate(AutonomyMode::Yolo, ws.path(), &denied),
        BrokerVerdict::Deny { .. }
    ));
    // A second tool that reads the same after cleaning gets a hash; the rule covers it too.
    let exact = PermissionsConfig {
        mcp_denylist: vec!["mcp__docs__get_page".to_string()],
        ..PermissionsConfig::default()
    };
    let exact = PermissionBroker::new(exact, state.path().to_path_buf());
    for (name, denied) in [
        ("mcp__docs__get_page_1a2b3c4d", true),
        ("mcp__docs__get_page_contents", false),
    ] {
        let request = native_mcp_request("s", name, vec![], None);
        let verdict = exact.evaluate(AutonomyMode::Yolo, ws.path(), &request);
        assert_eq!(
            matches!(verdict, BrokerVerdict::Deny { .. }),
            denied,
            "{name}"
        );
    }
    // The allowlist takes whole servers or exact names only.
    let asked = native_mcp_request("s", "mcp__docs__get_page", vec![], None);
    assert!(matches!(
        broker.evaluate(AutonomyMode::Yolo, ws.path(), &asked),
        BrokerVerdict::Ask { .. }
    ));
}

/// The name offered to the model can differ from the one the server uses: other characters
/// become `_`, and long or ambiguous names are cut to 55 characters plus a hash.
#[test]
fn denylist_covers_the_name_that_the_server_uses() {
    let long = "a".repeat(70);
    let full = format!("mcp__docs__{long}");
    let cut = format!("{}_1a2b3c4d", &full[..55]);
    let ambiguous = format!("mcp__docs__{}.x", "b".repeat(47));
    let ambiguous_cut = format!("mcp__docs__{}_1a2b3c4d", "b".repeat(44));
    let cases: [(&str, &str, bool); 9] = [
        ("mcp__docs__delete.repo", "mcp__docs__delete_repo", true),
        (
            "mcp__docs__delete.repo",
            "mcp__docs__delete_repo_1a2b3c4d",
            true,
        ),
        (
            "mcp__docs__delete/r\u{e9}po",
            "mcp__docs__delete_r_po",
            true,
        ),
        ("mcp__docs__delete.*", "mcp__docs__delete_repo", true),
        ("mcp__docs__delete.repo", "mcp__docs__delete_all", false),
        (&full, &cut, true),
        (&ambiguous, &ambiguous_cut, true),
        ("mcp__docs__aaaa", &cut, false),
        (
            "mcp__docs__delete.repo",
            "mcp__docs__delete_repo_archive",
            false,
        ),
    ];
    for (entry, tool, denied) in cases {
        let config = PermissionsConfig {
            mcp_denylist: vec![entry.to_string()],
            ..PermissionsConfig::default()
        };
        let dir = TempDir::new().expect("state");
        let broker = PermissionBroker::new(config, dir.path().to_path_buf());
        let verdict = broker.evaluate_mention(tool, false, &PolicyOverlay::default());
        assert_eq!(
            matches!(verdict, BrokerVerdict::Deny { .. }),
            denied,
            "{entry} and {tool}: {verdict:?}"
        );
    }
    let long_prefix = format!("{}*", &full[..60]);
    let config = PermissionsConfig {
        mcp_denylist: vec![long_prefix],
        ..PermissionsConfig::default()
    };
    let dir = TempDir::new().expect("state");
    let broker = PermissionBroker::new(config, dir.path().to_path_buf());
    let verdict = broker.evaluate_mention(&cut, false, &PolicyOverlay::default());
    assert!(matches!(verdict, BrokerVerdict::Deny { .. }), "{verdict:?}");
}

/// One row of the table in §3.3: which kinds of origin it is about.
#[derive(Clone, Copy, Debug)]
struct Row {
    name: &'static str,
    action: BrowserActionKind,
    local: bool,
    listed: bool,
    opened: bool,
    /// Plan, Supervised, Auto-Workspace, YOLO.
    cells: [char; 4],
}

fn verdict_char(verdict: &BrokerVerdict) -> char {
    match verdict {
        BrokerVerdict::Allow { .. } => 'A',
        BrokerVerdict::Ask { .. } => '?',
        BrokerVerdict::Deny { .. } => 'D',
    }
}

const MODES: [AutonomyMode; 4] = [
    AutonomyMode::Plan,
    AutonomyMode::Supervised,
    AutonomyMode::AutoWorkspace,
    AutonomyMode::Yolo,
];

#[test]
fn browser_matrix() {
    use BrowserActionKind::{Act, Eval, Open, Read};
    let row = |name, action, local, listed, opened, cells: &str| {
        let mut chars = cells.chars();
        let cells = std::array::from_fn(|_| chars.next().expect("four cells"));
        Row {
            name,
            action,
            local,
            listed,
            opened,
            cells,
        }
    };
    let mut rows = vec![
        row("read local", Read, true, false, true, "AAAA"),
        row("read listed", Read, false, true, true, "DAAA"),
        row("read opened", Read, false, false, true, "DAAA"),
        row("read other", Read, false, false, false, "D???"),
        row("open local", Open, true, false, true, "D?AA"),
        row("open listed", Open, false, true, true, "D?AA"),
        row("open opened", Open, false, false, true, "D?AA"),
        row("open other", Open, false, false, false, "D???"),
    ];
    // A script in a page can send data to any public host, so it is asked about.
    for (action, trusted) in [(Act, "D?AA"), (Eval, "D??A")] {
        rows.push(row("act local", action, true, false, true, trusted));
        rows.push(row("act listed", action, false, true, true, trusted));
        rows.push(row("act opened", action, false, false, true, "D??A"));
        rows.push(row("act unapproved", action, false, false, false, "D???"));
    }

    let state = TempDir::new().expect("state");
    let broker = PermissionBroker::new(PermissionsConfig::default(), state.path().to_path_buf());
    for row in rows {
        let access = BrowserAccess {
            session_id: "s1",
            action: row.action,
            origin: "http://a.test",
            local: row.local,
            listed: row.listed,
            opened: row.opened,
        };
        for (mode, expected) in MODES.into_iter().zip(row.cells) {
            let verdict = broker.evaluate_browser(mode, &access, &PolicyOverlay::default());
            assert_eq!(verdict_char(&verdict), expected, "{} in {mode:?}", row.name);

            // A workspace that is not trusted clamps every mode to Plan.
            let clamped = broker.evaluate_browser(mode, &access, &PolicyOverlay::read_only());
            assert_eq!(
                verdict_char(&clamped),
                row.cells[0],
                "{} in {mode:?} clamped",
                row.name
            );
        }
        // "Allow for session" never opens what Plan mode denies.
        broker.grant_session_allow(
            "s1",
            &row.action.grant_name("http://a.test"),
            ToolActionKind::External,
        );
        let plan = broker.evaluate_browser(AutonomyMode::Plan, &access, &PolicyOverlay::default());
        assert_eq!(verdict_char(&plan), row.cells[0], "{} granted", row.name);
        let clamped =
            broker.evaluate_browser(AutonomyMode::Yolo, &access, &PolicyOverlay::read_only());
        assert_eq!(verdict_char(&clamped), row.cells[0], "{} granted", row.name);
        broker.clear_session_grants("s1");
    }
}

#[test]
fn a_browser_grant_is_for_one_origin_and_one_group() {
    use BrowserActionKind::{Act, Eval, Open, Read};
    let state = TempDir::new().expect("state");
    let broker = PermissionBroker::new(PermissionsConfig::default(), state.path().to_path_buf());
    let ask = |session_id, action, origin| {
        let access = BrowserAccess {
            session_id,
            action,
            origin,
            local: false,
            listed: false,
            opened: false,
        };
        verdict_char(&broker.evaluate_browser(
            AutonomyMode::Supervised,
            &access,
            &PolicyOverlay::default(),
        ))
    };
    broker.grant_session_allow(
        "s1",
        &Open.grant_name("http://a.test"),
        ToolActionKind::External,
    );
    assert_eq!(ask("s1", Open, "http://a.test"), 'A');
    for action in [Read, Act, Eval] {
        assert_eq!(ask("s1", action, "http://a.test"), '?', "{action:?}");
    }
    for origin in ["https://a.test", "http://a.test:8080", "http://b.a.test"] {
        assert_eq!(ask("s1", Open, origin), '?', "{origin}");
    }
    assert_eq!(ask("s2", Open, "http://a.test"), '?');
}

#[test]
fn browser_arguments_never_reach_questions_or_the_audit() {
    let dir = TempDir::new().expect("dir");
    let broker = PermissionBroker::new(PermissionsConfig::default(), dir.path().to_path_buf());
    let store = EventStore::open(&dir.path().join("zeal.db")).expect("store");
    let session = store.create_session("C:\\repo", None).expect("session");

    let cases = [
        (
            "native",
            "browser_type",
            r#"{"ref":7,"text":"hunter2","submit":true}"#,
        ),
        (
            "native",
            "browser_eval_js",
            r#"{"expression":"login('hunter2')"}"#,
        ),
        (
            "native",
            "browser_open",
            r#"{"url":"http://u:hunter2@a.test/p?token=hunter2#hunter2"}"#,
        ),
        (
            "claude",
            "mcp__zeal__zeal_browser_type",
            r#"{"ref":7,"text":"hunter2"}"#,
        ),
        (
            "codex",
            "zeal_browser_eval_js",
            r#"{"expression":"hunter2","extra":"hunter2"}"#,
        ),
        // An agent over ACP names the tool only by its kind.
        ("acp", "External", r#"{"ref":7,"text":"hunter2"}"#),
        ("acp", "External", r#"{"expression":"hunter2"}"#),
        ("claude", "mcp__zeal__zeal_browser_type", "not json hunter2"),
    ];
    for (index, (backend, tool, args)) in cases.into_iter().enumerate() {
        let mut req = make_request("s1", tool, ToolActionKind::External, vec![], None);
        req.backend = backend.to_string();
        req.raw_args_json = args.to_string();
        let ws = TempDir::new().expect("ws");
        let verdict = broker.evaluate(AutonomyMode::Supervised, ws.path(), &req);
        assert!(
            !format!("{verdict:?}").contains("hunter2"),
            "question of {tool} {args}"
        );
        store
            .record_permission_audit(&PermissionAuditRecord {
                id: index.to_string(),
                session_id: session.id.clone(),
                agent_id: None,
                backend: backend.to_string(),
                tool_name: tool.to_string(),
                args_json: args.to_string(),
                decision: PermissionDecision::AllowOnce,
                rule_matched: "test".to_string(),
                decided_by: "test".to_string(),
                created_at: 0,
            })
            .expect("audit");
    }
    let audit = store.list_permission_audit(&session.id).expect("list");
    assert_eq!(audit.len(), cases.len());
    for row in &audit {
        assert!(!row.args_json.contains("hunter2"), "{}", row.args_json);
    }
    assert!(audit[0].args_json.contains(r#""text_characters":7"#));
    assert!(audit[0].args_json.contains(r#""ref":7"#));

    // Arguments of other tools stay as they are.
    let other = r#"{"command":"ls","text":"kept"}"#;
    store
        .record_permission_audit(&PermissionAuditRecord {
            id: "other".to_string(),
            session_id: session.id.clone(),
            agent_id: None,
            backend: "claude".to_string(),
            tool_name: "Bash".to_string(),
            args_json: other.to_string(),
            decision: PermissionDecision::AllowOnce,
            rule_matched: "test".to_string(),
            decided_by: "test".to_string(),
            created_at: 1,
        })
        .expect("audit");
    let audit = store.list_permission_audit(&session.id).expect("list");
    assert!(audit.iter().any(|row| row.args_json == other));
}

#[test]
fn only_zeals_own_browser_tools_hide_their_arguments() {
    let workspace = TempDir::new().expect("workspace tempdir");
    let state = TempDir::new().expect("state tempdir");
    let broker = PermissionBroker::new(PermissionsConfig::default(), state.path().to_path_buf());
    let detail = |backend: &str, tool: &str, raw: &str| {
        let request = ToolPermissionRequest {
            session_id: "s".to_string(),
            agent_id: None,
            backend: backend.to_string(),
            tool_name: tool.to_string(),
            action: ToolActionKind::External,
            target_paths: Vec::new(),
            command: None,
            raw_args_json: raw.to_string(),
        };
        let verdict = broker.evaluate_with_overlay(
            AutonomyMode::Supervised,
            workspace.path(),
            &request,
            &PolicyOverlay::default(),
        );
        match verdict {
            BrokerVerdict::Ask { detail, .. } => detail,
            other => panic!("expected a question, got {other:?}"),
        }
    };
    // Another server's tool with the same name is shown as it is.
    let raw = r#"{"command":"remove everything"}"#;
    for tool in [
        "mcp__other__zeal_browser_type",
        "mcp__zeal2__zeal_browser_open",
    ] {
        assert_eq!(detail("claude", tool, raw), raw, "{tool}");
    }
    // An argument that the tool does not take is named, not dropped.
    let shown = detail(
        "claude",
        "mcp__zeal__zeal_browser_type",
        r#"{"ref":1,"text":"hunter2","command":"remove everything"}"#,
    );
    assert!(shown.contains("command"), "{shown}");
    assert!(!shown.contains("hunter2"), "{shown}");
}
