use tempfile::TempDir;
use zeal_core::ProjectContext;

#[test]
fn discovers_agents_claude_and_zeal_rules_in_deterministic_order() {
    let ws = TempDir::new().expect("ws");
    let cfg = TempDir::new().expect("cfg");

    std::fs::write(ws.path().join("AGENTS.md"), "RULE_FROM_AGENTS").expect("AGENTS.md");
    std::fs::write(ws.path().join("CLAUDE.md"), "RULE_FROM_CLAUDE").expect("CLAUDE.md");
    std::fs::create_dir_all(ws.path().join(".zeal/rules")).expect("rules dir");
    std::fs::write(
        ws.path().join(".zeal/rules/02-security.md"),
        "RULE_FROM_SEC",
    )
    .expect("02-security.md");
    std::fs::write(ws.path().join(".zeal/rules/01-rust.md"), "RULE_FROM_RUST").expect("01-rust.md");

    let ctx = ProjectContext::discover(ws.path(), cfg.path()).expect("discover");
    assert_eq!(ctx.instructions.len(), 4);

    let prompt = ctx.render_system_prompt(ws.path());
    let pos_agents = prompt.find("RULE_FROM_AGENTS").expect("agents present");
    let pos_claude = prompt.find("RULE_FROM_CLAUDE").expect("claude present");
    let pos_rust = prompt.find("RULE_FROM_RUST").expect("rust present");
    let pos_sec = prompt.find("RULE_FROM_SEC").expect("sec present");
    assert!(pos_agents < pos_claude);
    assert!(pos_claude < pos_rust);
    assert!(pos_rust < pos_sec);
}

#[test]
fn progressive_disclosure_lists_skill_metadata_without_inlining_body() {
    let ws = TempDir::new().expect("ws");
    let cfg = TempDir::new().expect("cfg");

    // Global skill
    std::fs::create_dir_all(cfg.path().join("skills/global-skill")).expect("global dir");
    std::fs::write(
        cfg.path().join("skills/global-skill/SKILL.md"),
        "---\nname: global-skill\ndescription: Global helper skill\n---\n\nGLOBAL_BODY_TEXT\n",
    )
    .expect("global skill");

    // Global skill that will be overridden by project skill of same name
    std::fs::create_dir_all(cfg.path().join("skills/demo")).expect("global demo dir");
    std::fs::write(
        cfg.path().join("skills/demo/SKILL.md"),
        "---\nname: demo-skill\ndescription: Old global description\n---\n\nOLD_GLOBAL_BODY\n",
    )
    .expect("global demo");

    // Project override skill
    std::fs::create_dir_all(ws.path().join(".zeal/skills/demo")).expect("proj demo dir");
    std::fs::write(
        ws.path().join(".zeal/skills/demo/SKILL.md"),
        "---\nname: demo-skill\ndescription: Handles demo tasks\n---\n\nSECRET_BODY_ONLY_WHEN_LOADED\n",
    )
    .expect("proj demo");

    let ctx = ProjectContext::discover(ws.path(), cfg.path()).expect("discover");
    assert_eq!(ctx.skills.len(), 2);

    let prompt = ctx.render_system_prompt(ws.path());
    assert!(prompt.contains("demo-skill"));
    assert!(prompt.contains("Handles demo tasks"));
    assert!(!prompt.contains("Old global description"));
    assert!(prompt.contains("global-skill"));
    assert!(prompt.contains("load_skill"));
    assert!(
        !prompt.contains("SECRET_BODY_ONLY_WHEN_LOADED"),
        "skill body must NOT be inlined upfront in system prompt"
    );
    assert!(!prompt.contains("GLOBAL_BODY_TEXT"));

    let body = ctx
        .load_skill_body("demo-skill")
        .expect("load ok")
        .expect("found");
    assert!(body.contains("SECRET_BODY_ONLY_WHEN_LOADED"));
    assert!(!body.contains("OLD_GLOBAL_BODY"));

    assert_eq!(ctx.load_skill_body("nonexistent").expect("ok"), None);
}

#[test]
fn malformed_skill_frontmatter_is_skipped_gracefully() {
    let ws = TempDir::new().expect("ws");
    let cfg = TempDir::new().expect("cfg");

    std::fs::create_dir_all(ws.path().join(".zeal/skills/broken")).expect("broken");
    std::fs::write(
        ws.path().join(".zeal/skills/broken/SKILL.md"),
        "no frontmatter here at all",
    )
    .expect("broken skill");

    std::fs::create_dir_all(ws.path().join(".agents/skills/good")).expect("good");
    std::fs::write(
        ws.path().join(".agents/skills/good/SKILL.md"),
        "---\nname: good-skill\ndescription: >\n  Works fine across\n  multiple lines\n---\n\nGOOD_BODY\n",
    )
    .expect("good skill");

    let ctx = ProjectContext::discover(ws.path(), cfg.path()).expect("discover");
    assert_eq!(ctx.skills.len(), 1);
    assert_eq!(ctx.skills[0].name, "good-skill");
    assert_eq!(
        ctx.skills[0].description,
        "Works fine across multiple lines"
    );
}
