# Desktop Onboarding Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

[GitHub issue #22](https://github.com/P541M/zeal/issues/22) · [Design spec](../specs/2026-12-29-desktop-onboarding-design.md) · [UI style guide](../../UI_STYLE.md)

**Goal** — Connect an agent, choose a safe project and reach a focused first chat on desktop.

**Architecture** — Core supplies a secret-free startup snapshot and persists confirmed preferences. GPUI drives a single dialog and reuses project, model and keychain actions. Session attachment takes precedence over setup.

**Tech stack** — Rust 2024, GPUI, zeal-protocol, existing TOML settings and OS keychain.

## Global constraints

Follow [architecture](../../ARCHITECTURE_SPEC.md) and the linked UI guide. Paths below start at `crates/`. Keep CLI and TUI launch semantics unchanged. Reuse #90, #101, #102 and #103. No new authentication providers, background login, paid probes or implicit trust. Do not store a raw secret in the setup reducer.

## Review focus

| Risk | Test |
| --- | --- |
| Returning or attached user redirected | `setup_entry_precedence` |
| CLI presence mistaken for authentication | `setup_health_is_evidence_based` |
| Keychain failure leaks input or replaces preferences | `setup_secret_failure` |
| Duplicate project or session on retry | `setup_submission_once` |
| Motion or focus blocks setup | `setup_keyboard_and_motion` |

### Task 1 · Decide when setup appears

**Files** — `zeal-core/src/{config,engine,engine/settings}.rs`, `zeal-protocol/src/lib.rs`, `zeal-gui/src/{state,views/mod}.rs`, `zeal-gui/tests/ui/gui_state.rs`, `zeal-core/tests/customization/settings_and_skills_hub.rs`.

- [ ] Extend `fresh_launch_without_workspace_stays_on_project_picker` with a dismissed profile. Add `setup_entry_precedence` covering explicit session, missing marker with prior sessions, valid CLI defaults, unsafe home and empty profile. Assert `assert_eq!(step, SetupStep::Welcome)` and `assert!(create_commands.is_empty())` for a clean profile, and exactly one subscription for explicit attachment.
- [ ] Run `cargo test -p zeal-gui --test ui setup_entry_precedence`. Expect missing entry logic.
- [ ] Add `SetupStatus::{Dismissed, Complete}` as an optional global desktop preference. Missing means undecided. Include status and existing profile evidence in the privileged settings snapshot. Use existing version-checked settings writes, preserve unrelated keys and reject project overrides. Test absent keys, restart, stale writes and a malformed config without overwriting it.
- [ ] Add `SetupStep::{Welcome, Agent, Project, Pending, Done}` and `setup_entry(input: &SetupInputs) -> Option<SetupStep>` in GUI state. Inputs are explicit attachment, setup preference, prior sessions, explicit usable agent, safe launch folder and manual reopen. Implement the spec’s precedence. Gate the current eager CreateSession path in `views/mod.rs` until resolved. Do not delay explicit subscription. A manual reopen leaves the active session intact.
- [ ] Run the new test, `cargo test -p zeal-core --test customization settings_and_skills_hub` and `cargo test -p zeal-protocol --test protocol_roundtrip`. Require the prior project-picker behavior after dismissal. Commit the entry decision.

### Task 2 · Render the welcome and agent chooser

**Files** — New `zeal-gui/src/views/onboarding.rs`, modify `zeal-gui/src/{views/mod,views/launchpad,views/settings,settings_model,models,state}.rs`, `zeal-core/src/{health,engine/settings}.rs`, `zeal-gui/tests/ui/{gui_state,settings_and_profile}.rs`.

- [ ] Add `setup_health_is_evidence_based` for CLI-only, native-only, missing tools, unknown authentication, offline and mismatched model credentials. Assert `assert_eq!(label, "Sign-in unverified")` for executable-only evidence and `assert_eq!(paid_requests, 0)`. Add `setup_secret_failure` with a synthetic failed key save. Assert `assert!(key_input.is_empty())` and unchanged defaults.
- [ ] Run `cargo test -p zeal-gui --test ui setup_` before implementation. Expect missing chooser behavior.
- [ ] Expose provider evidence from `evaluate_provider_health` and `probe_available_backends` through the privileged settings route. Retain per-provider source and availability without values. Add `GuiState::setup_continue_enabled(&self) -> bool` based on the selected provider, compatible model and pending saves. Permit explicit use of installed but unverified agents. Make Check again refresh only local evidence.
- [ ] Render `render_onboarding(app: &mut ZealGuiApp, tokens: &ThemeTokens, cx: &mut Context<ZealGuiApp>) -> impl IntoElement` from the existing window. Implement the design copy, CLI instructions, native billing notice, masked input, model controls and Back/Skip. Reuse `submit_api_key_entry` and the existing key save acknowledgement. Clear tentative values on every exit and failure. Never duplicate credentials in the setup snapshot.
- [ ] Save deliberate defaults via the existing settings writer and `set_default_backend_toml`. Scope one-off selections to session creation. Refresh after conflicts and let users retry without saving the key again. Run the setup tests and core settings suite. Commit the chooser.

### Task 3 · Reuse project creation and finish exactly once

**Files** — `zeal-gui/src/views/{onboarding,mod,launchpad,composer,settings}.rs`, `zeal-gui/src/state.rs`, `zeal-gui/tests/ui/gui_state.rs`.

- [ ] Add `setup_submission_once`. Double-confirm, fail after folder creation, retry and deliver a stale session event. Assert `assert_eq!(folder_creations, 1)`, one successful session, and `assert_eq!(sent_prompts, 0)` after choosing a suggestion. Cover cancelled browse, inaccessible path, home rejection and settings reopen with a draft.
- [ ] Run `cargo test -p zeal-gui --test ui setup_submission_once`. Expect missing pending state.
- [ ] Share the existing New Project form and `submit_new_project` validation with the setup dialog. Show resolved path, optional Git initialization, Supervised explanation and the separate trust decision. Preserve explicit launch flags. Freeze confirmation while pending. After successful creation retry by opening the resulting folder. Use the originating request and project identity to reject unrelated acknowledgements.
- [ ] Persist Complete only on confirmed success and Dismissed only on deliberate skip. On preference failure retry just the write. Add Settings → Run setup and contextual empty-state actions. Focus the composer, preserve existing drafts and fill the optional starter only on click. Re-run the test and verify both project paths. Commit the handoff.

### Task 4 · Check accessibility and first use

**Files** — `zeal-gui/src/views/onboarding.rs`, `zeal-gui/tests/ui/gui_state.rs`, `README.md`.

- [ ] Add `setup_keyboard_and_motion` with `assert_eq!(transition_ms, 0)` for reduced motion and `assert_eq!(transition_ms, 160)` for normal popup motion. Test Escape order, focus return, disabled pending actions and keyboard access to Skip. Run `cargo test -p zeal-gui --test ui setup_keyboard_and_motion` and confirm missing behavior.
- [ ] Use existing animation helpers, 16 px corners and gutters, 480 px maximum width, 4 px grid and fixed action footer. Check the dialog against the nearest settings modal. Verify long paths, visible focus and text contrast on actual backgrounds. Run `cargo test -p zeal-gui --test ui`.
- [ ] Exercise the spec walkthrough in an isolated Windows profile, including restart and launch from a valid folder. Record one authorized streaming reply per connection path without storing prompts or credentials in fixtures. Document setup and recovery in README. Commit the final accessibility and guidance changes.

## Commit and delivery checks

For every task, keep the failing regression in the existing suite, run the indicated check again after the change and require a pass. Before each implementation commit or PR:

- [ ] Run `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace`. Require success including daemon attach, existing TUI behavior and protocol tests.
- [ ] Stage intended paths, update [CODEBASE.md](../../../CODEBASE.md#maintain) following MAINTAIN, regenerate with `python .github/scripts/codebase.py --write` and verify with `python .github/scripts/codebase.py`. Review `git diff --cached --check` and commit the task as a logical unit.
- [ ] For each protocol change update the wire version per repository policy, all constructors, exhaustive matches, privilege classification and saved-event compatibility. Exercise daemon and in-process paths. Use temporary profiles, synthetic secrets and deterministic events.
- [ ] In the implementation PR, link the issue and record observed UI states separately from headless coverage. Hold completion if a required live check remains unverified.
