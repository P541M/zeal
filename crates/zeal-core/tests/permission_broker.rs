use serde_json::json;
use std::fs;
use std::path::PathBuf;
use tempfile::TempDir;
use zeal_core::{
    BrokerVerdict, EventStore, PermissionAuditRecord, PermissionBroker, PermissionsConfig,
    ToolActionKind, ToolPermissionRequest,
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
