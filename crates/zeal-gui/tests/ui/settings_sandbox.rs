//! The network and container rows of the Permissions settings.

use zeal_core::ZealConfig;
use zeal_gui::sandbox_settings::{check_host_entry, network_note};
use zeal_gui::settings_model::{SettingsFocus, SettingsSection};
use zeal_gui::state::GuiState;
use zeal_protocol::{
    ClientCommand, EventEnvelope, SandboxMode, SandboxSupport, SecretText, ServerEvent,
};

fn global(event: ServerEvent) -> EventEnvelope {
    EventEnvelope {
        session_id: String::new(),
        seq: 0,
        event,
    }
}

fn snapshot(raw: &str, support: Option<SandboxSupport>) -> EventEnvelope {
    global(ServerEvent::SettingsSnapshot {
        raw_toml: SecretText::new(raw.to_string()),
        sha256: format!("hash of {raw}"),
        provider_keys: Vec::new(),
        available_backends: Vec::new(),
        restart_required: Vec::new(),
        problem: None,
        sandbox_support: support,
        setup_status: None,
        has_prior_sessions: false,
        provider_health: Vec::new(),
    })
}

fn loaded(raw: &str) -> GuiState {
    let mut state = GuiState::new("E:\\repo".to_string());
    let _ = state.open_settings(SettingsSection::Permissions);
    state.apply_event(snapshot(raw, None));
    state
}

fn saved_toml(command: Option<ClientCommand>) -> String {
    let Some(ClientCommand::UpdateSettings { raw_toml, .. }) = command else {
        panic!("expected UpdateSettings, got {command:?}");
    };
    raw_toml.expose().to_string()
}

#[test]
fn host_entries_are_checked_before_saving() {
    for good in ["github.com", "*.example.com:8443", "10.0.0.1", "[::1]:3000"] {
        assert_eq!(check_host_entry(good), Ok(()), "{good}");
    }
    for bad in [
        "",
        "*",
        "a b",
        "https://a.test",
        "a.test/path",
        "me@a.test",
        "bücher.test",
    ] {
        assert!(check_host_entry(bad).is_err(), "{bad}");
    }

    let mut state = loaded("");
    let settings = &mut state.settings;
    settings.host_input = "https://a.test".to_string();
    assert_eq!(settings.build_add_host_command(), None);
    assert!(settings.feedback_is_error);
    assert_eq!(settings.host_input, "https://a.test");

    settings.host_input = " a.test ".to_string();
    let toml = saved_toml(settings.build_add_host_command());
    assert!(toml.contains("network_allowlist = [\"a.test\"]"), "{toml}");

    // The daemon decides. What it refuses stays in the field, next to its reason.
    state.apply_event(global(ServerEvent::CommandRejected {
        reason: "network_allowlist cannot be enforced with mode = \"off\"".to_string(),
    }));
    assert_eq!(state.settings.host_input, " a.test ");
    assert!(
        state
            .settings
            .feedback_message
            .as_deref()
            .is_some_and(|message| message.contains("mode = \"off\""))
    );

    assert!(state.settings.build_add_host_command().is_some());
    state.apply_event(snapshot(&toml, None));
    assert_eq!(state.settings.host_input, "");

    state.settings.host_input = "half-typed".to_string();
    state.settings.close_and_discard();
    assert_eq!(state.settings.host_input, "");
}

#[test]
fn a_host_is_added_once_and_can_be_removed() {
    let mut state = loaded("[sandbox]\nnetwork_allowlist = [\"a.test\", \"b.test\"]\n");
    let settings = &mut state.settings;
    settings.focus = SettingsFocus::AllowlistHost;
    settings.host_input = "a.test".to_string();
    assert_eq!(settings.build_add_host_command(), None);
    assert!(settings.feedback_is_error);

    let toml = saved_toml(settings.build_remove_host_command("a.test"));
    assert_eq!(toml, "[sandbox]\nnetwork_allowlist = [\"b.test\"]\n");
}

#[test]
fn the_snapshot_says_what_the_system_can_enforce() {
    let support = SandboxSupport {
        network_block: true,
        ..SandboxSupport::default()
    };
    let mut state = loaded("");
    assert_eq!(state.settings.sandbox_support, None);
    state.apply_event(snapshot("", Some(support)));
    assert_eq!(state.settings.sandbox_support, Some(support));
}

#[test]
fn the_section_shows_what_is_enforced() {
    let none = SandboxSupport::default();
    let linux = SandboxSupport {
        process_tree_kill: true,
        resource_quotas: false,
        fs_write_isolation: true,
        network_block: true,
        network_allowlist: true,
        syscall_filter: true,
        app_container: false,
    };
    let macos = SandboxSupport {
        syscall_filter: false,
        ..linux
    };
    let containers = SandboxSupport {
        process_tree_kill: true,
        resource_quotas: true,
        app_container: true,
        ..none
    };
    let settings = ZealConfig::default().sandbox;
    let mut contained = settings.clone();
    contained.app_container = true;

    let columns = [
        network_note(&linux, &settings),
        network_note(&macos, &settings),
        network_note(&none, &settings),
        network_note(&containers, &contained),
    ];
    for (index, note) in columns.iter().enumerate() {
        assert!(!columns[index + 1..].contains(note), "{note}");
    }
    assert!(columns[2].contains("refused"), "{}", columns[2]);
    assert!(
        columns[2].contains("filesystem write isolation"),
        "{}",
        columns[2]
    );
    assert!(
        !columns[2].contains("resource quotas"),
        "without resource_quotas support, note should not claim resource quotas: {}",
        columns[2]
    );
    assert!(
        network_note(&containers, &settings).contains("resource quotas"),
        "with resource_quotas support, note should mention resource quotas"
    );
    assert!(columns[3].contains("AppContainer"), "{}", columns[3]);
    assert!(columns[3].contains("experimental"), "{}", columns[3]);
    assert!(columns[3].contains("unverified"), "{}", columns[3]);
    // Containers that are there, but not asked for, do not enable container isolation.
    assert!(
        !network_note(&containers, &settings).contains("AppContainer"),
        "{}",
        network_note(&containers, &settings)
    );
    assert!(network_note(&none, &contained).contains("refused"));
    let mut off = settings;
    off.mode = SandboxMode::Off;
    assert!(network_note(&linux, &off).contains("off"));
}
