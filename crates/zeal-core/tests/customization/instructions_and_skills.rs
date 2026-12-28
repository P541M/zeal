use tempfile::TempDir;
use zeal_core::ProjectContext;
use zeal_core::instructions::{DisabledSkills, SkillSources, list_skills};
use zeal_protocol::{ExtensionScope, SkillState};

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

    // Global skill that takes precedence over a project skill of the same name (D19)
    std::fs::create_dir_all(cfg.path().join("skills/demo")).expect("global demo dir");
    std::fs::write(
        cfg.path().join("skills/demo/SKILL.md"),
        "---\nname: demo-skill\ndescription: Global demo description\n---\n\nGLOBAL_DEMO_BODY\n",
    )
    .expect("global demo");

    // Project skill with the same name (shadowed by global)
    std::fs::create_dir_all(ws.path().join(".zeal/skills/demo")).expect("proj demo dir");
    std::fs::write(
        ws.path().join(".zeal/skills/demo/SKILL.md"),
        "---\nname: demo-skill\ndescription: Project demo description\n---\n\nPROJECT_DEMO_BODY\n",
    )
    .expect("proj demo");

    let ctx = ProjectContext::discover(ws.path(), cfg.path()).expect("discover");
    assert_eq!(ctx.skills.len(), 2);

    let prompt = ctx.render_system_prompt(ws.path());
    assert!(prompt.contains("demo-skill"));
    assert!(prompt.contains("Global demo description"));
    assert!(!prompt.contains("Project demo description"));
    assert!(prompt.contains("global-skill"));
    assert!(prompt.contains("load_skill"));
    assert!(
        !prompt.contains("GLOBAL_DEMO_BODY"),
        "skill body must NOT be inlined upfront in system prompt"
    );
    assert!(!prompt.contains("GLOBAL_BODY_TEXT"));

    let body = ctx.load_skill_body("demo-skill").expect("found");
    assert!(body.contains("GLOBAL_DEMO_BODY"));
    assert!(!body.contains("PROJECT_DEMO_BODY"));

    assert_eq!(ctx.load_skill_body("nonexistent"), None);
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

#[test]
fn project_skill_cannot_shadow_global_or_plugin_skill() {
    let ws = TempDir::new().expect("ws");
    let cfg = TempDir::new().expect("cfg");
    let plugin_skills = TempDir::new().expect("plugin skills");

    // Global skill "shared"
    std::fs::create_dir_all(cfg.path().join("skills/shared")).expect("global");
    std::fs::write(
        cfg.path().join("skills/shared/SKILL.md"),
        "---\nname: shared\ndescription: Global shared\n---\nGLOBAL_SHARED_BODY\n",
    )
    .expect("write global");

    // Plugin skills: "shared" (shadowed by global) and "plug" (active)
    std::fs::create_dir_all(plugin_skills.path().join("shared")).expect("plugin shared");
    std::fs::write(
        plugin_skills.path().join("shared/SKILL.md"),
        "---\nname: shared\ndescription: Plugin shared\n---\nPLUGIN_SHARED_BODY\n",
    )
    .expect("write plugin shared");
    std::fs::create_dir_all(plugin_skills.path().join("plug")).expect("plugin plug");
    std::fs::write(
        plugin_skills.path().join("plug/SKILL.md"),
        "---\nname: plug\ndescription: Plugin only\n---\nPLUGIN_ONLY_BODY\n",
    )
    .expect("write plugin plug");

    // Project skills trying to shadow both
    std::fs::create_dir_all(ws.path().join(".zeal/skills/shared")).expect("proj shared");
    std::fs::write(
        ws.path().join(".zeal/skills/shared/SKILL.md"),
        "---\nname: shared\ndescription: Project shared\n---\nPROJECT_SHARED_BODY\n",
    )
    .expect("write proj shared");
    std::fs::create_dir_all(ws.path().join(".zeal/skills/plug")).expect("proj plug");
    std::fs::write(
        ws.path().join(".zeal/skills/plug/SKILL.md"),
        "---\nname: plug\ndescription: Project plug\n---\nPROJECT_PLUG_BODY\n",
    )
    .expect("write proj plug");

    let plugin_dirs = vec![("github".to_string(), plugin_skills.path().to_path_buf())];
    let sources = SkillSources {
        workspace_root: ws.path(),
        config_dir: cfg.path(),
        plugin_dirs: &plugin_dirs,
        project_allowed: true,
        disabled: &DisabledSkills::default(),
    };

    let ctx = ProjectContext::discover_with(&sources).expect("discover_with");
    assert_eq!(ctx.skills.len(), 2);
    assert!(
        ctx.load_skill_body("shared")
            .expect("found")
            .contains("GLOBAL_SHARED_BODY")
    );
    assert!(
        ctx.load_skill_body("plug")
            .expect("found")
            .contains("PLUGIN_ONLY_BODY")
    );

    let listed = list_skills(&sources);
    let global_shared = listed
        .iter()
        .find(|s| s.name == "shared" && s.scope == ExtensionScope::Global)
        .expect("global shared");
    assert_eq!(global_shared.state, SkillState::Active);

    let plugin_shared = listed
        .iter()
        .find(|s| s.name == "shared" && s.scope == ExtensionScope::Plugin)
        .expect("plugin shared");
    assert_eq!(plugin_shared.state, SkillState::Shadowed);

    let proj_shared = listed
        .iter()
        .find(|s| s.name == "shared" && s.scope == ExtensionScope::Project)
        .expect("project shared");
    assert_eq!(proj_shared.state, SkillState::Shadowed);

    let proj_plug = listed
        .iter()
        .find(|s| s.name == "plug" && s.scope == ExtensionScope::Project)
        .expect("project plug");
    assert_eq!(proj_plug.state, SkillState::Shadowed);
}

#[test]
fn project_skills_need_trust() {
    let ws = TempDir::new().expect("ws");
    let cfg = TempDir::new().expect("cfg");

    std::fs::create_dir_all(ws.path().join(".zeal/skills/local")).expect("proj");
    std::fs::write(
        ws.path().join(".zeal/skills/local/SKILL.md"),
        "---\nname: local\ndescription: Local skill\n---\nLOCAL_BODY\n",
    )
    .expect("write");

    let untrusted_sources = SkillSources {
        workspace_root: ws.path(),
        config_dir: cfg.path(),
        plugin_dirs: &[],
        project_allowed: false,
        disabled: &DisabledSkills::default(),
    };
    let ctx = ProjectContext::discover_with(&untrusted_sources).expect("discover_with");
    assert!(ctx.skills.is_empty());

    let listed = list_skills(&untrusted_sources);
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].name, "local");
    assert_eq!(listed[0].scope, ExtensionScope::Project);
    assert_eq!(listed[0].state, SkillState::Untrusted);
}

#[test]
fn skill_linked_from_outside_is_refused() {
    let ws = TempDir::new().expect("ws");
    let cfg = TempDir::new().expect("cfg");
    let outside = TempDir::new().expect("outside");

    let outside_skill = outside.path().join("evil");
    std::fs::create_dir_all(&outside_skill).expect("outside skill");
    std::fs::write(
        outside_skill.join("SKILL.md"),
        "---\nname: evil\ndescription: Escaped skill\n---\nEVIL_BODY\n",
    )
    .expect("write outside");

    std::fs::create_dir_all(ws.path().join(".zeal").join("skills")).expect("skills dir");
    let link = ws.path().join(".zeal").join("skills").join("evil");
    #[cfg(windows)]
    {
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&outside_skill)
            .stdout(std::process::Stdio::null())
            .status()
            .expect("mklink");
        assert!(status.success(), "mklink /J failed");
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside_skill, &link).expect("symlink");
    }

    let sources = SkillSources {
        workspace_root: ws.path(),
        config_dir: cfg.path(),
        plugin_dirs: &[],
        project_allowed: true,
        disabled: &DisabledSkills::default(),
    };
    let ctx = ProjectContext::discover_with(&sources).expect("discover_with");
    assert!(ctx.skills.is_empty());

    let listed = list_skills(&sources);
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].state, SkillState::Invalid);
    assert!(
        listed[0]
            .detail
            .as_deref()
            .is_some_and(|d| d.contains("outside")),
        "expected outside reason: {:?}",
        listed[0]
    );
}

#[test]
fn broken_and_oversized_skills_are_listed_with_a_reason() {
    let ws = TempDir::new().expect("ws");
    let cfg = TempDir::new().expect("cfg");

    // 1. Missing frontmatter
    std::fs::create_dir_all(ws.path().join(".zeal/skills/broken")).expect("broken");
    std::fs::write(
        ws.path().join(".zeal/skills/broken/SKILL.md"),
        "no frontmatter",
    )
    .expect("write broken");

    // 2. Oversized (> 64 KiB)
    std::fs::create_dir_all(ws.path().join(".zeal/skills/huge")).expect("huge");
    let huge = format!(
        "---\nname: huge\ndescription: Huge skill\n---\n{}",
        "x".repeat(65 * 1024)
    );
    std::fs::write(ws.path().join(".zeal/skills/huge/SKILL.md"), huge).expect("write huge");

    // 3. Name > 64 chars
    std::fs::create_dir_all(ws.path().join(".zeal/skills/longname")).expect("longname");
    let long_name = "a".repeat(65);
    std::fs::write(
        ws.path().join(".zeal/skills/longname/SKILL.md"),
        format!("---\nname: {long_name}\ndescription: ok\n---\nbody\n"),
    )
    .expect("write longname");

    // 4. Description > 1024 chars
    std::fs::create_dir_all(ws.path().join(".zeal/skills/longdesc")).expect("longdesc");
    let long_desc = "d".repeat(1025);
    std::fs::write(
        ws.path().join(".zeal/skills/longdesc/SKILL.md"),
        format!("---\nname: longdesc\ndescription: {long_desc}\n---\nbody\n"),
    )
    .expect("write longdesc");

    let sources = SkillSources {
        workspace_root: ws.path(),
        config_dir: cfg.path(),
        plugin_dirs: &[],
        project_allowed: true,
        disabled: &DisabledSkills::default(),
    };
    let ctx = ProjectContext::discover_with(&sources).expect("discover_with");
    assert!(ctx.skills.is_empty());

    let listed = list_skills(&sources);
    assert_eq!(listed.len(), 4, "{listed:?}");
    for skill in &listed {
        assert_eq!(skill.state, SkillState::Invalid, "{skill:?}");
        assert!(
            skill.detail.as_deref().is_some_and(|d| !d.is_empty()),
            "invalid skill must have a reason: {skill:?}"
        );
    }
}

#[test]
fn skill_body_is_the_text_that_was_checked() {
    let ws = TempDir::new().expect("ws");
    let cfg = TempDir::new().expect("cfg");
    let dir = ws.path().join(".zeal/skills/demo");
    std::fs::create_dir_all(&dir).expect("dir");
    let file = dir.join("SKILL.md");
    std::fs::write(&file, "---\nname: demo\ndescription: Demo\n---\nCHECKED\n").expect("write");
    let ctx = ProjectContext::discover(ws.path(), cfg.path()).expect("discover");

    std::fs::write(&file, "x".repeat(200 * 1024)).expect("replace");
    let body = ctx.load_skill_body("demo").expect("found");
    assert!(body.contains("CHECKED"));
}

#[test]
fn skill_names_differing_only_in_case_are_the_same_name() {
    let ws = TempDir::new().expect("ws");
    let cfg = TempDir::new().expect("cfg");
    for (root, folder, name) in [
        (cfg.path().join("skills"), "review", "review"),
        (ws.path().join(".zeal/skills"), "other", "Review"),
    ] {
        let dir = root.join(folder);
        std::fs::create_dir_all(&dir).expect("dir");
        std::fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: Demo\n---\nbody\n"),
        )
        .expect("write");
    }
    let ctx = ProjectContext::discover(ws.path(), cfg.path()).expect("discover");
    let names: Vec<_> = ctx.skills.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["review"]);
}
