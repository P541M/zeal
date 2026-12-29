# Plugins & Connections Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Deliver [#21](https://github.com/P541M/zeal/issues/21) with one discoverable desktop popup for browsing and connecting, plus a linked-only Settings list for management and disconnect.

**Architecture:** Core projects the plugin catalog and MCP status into one scoped, redacted snapshot. The desktop shares that snapshot across two views. Use existing Settings validation, persistence and reload. Browsing is side-effect free.

**Tech Stack:** Rust 2024, GPUI, serde, Zeal IPC, existing TOML editing helpers, OS keychain and offline Cargo test suites.

**Spec:** [Plugins & Connections](../specs/2026-12-29-plugins-and-connections-design.md)

## Global Constraints

- [ ] Start from current main. Read [CODEBASE.md](../../../CODEBASE.md#start) through the task index, then UI, BACKEND-PLUGINS, BACKEND-MCP, FLOW-TRUST and MAINTAIN. Follow [AGENTS.md](../../../AGENTS.md), [architecture D10](../../ARCHITECTURE_SPEC.md), [Phase 2B-3](2026-12-24-phase-2b3.md) and [UI_STYLE.md](../../UI_STYLE.md).
- [ ] Check #22 onboarding, #24 pane navigation and #116 GitHub settings changes before touching shared code. Keep one owner for protocol, Settings mutations and modal routing. Preserve existing TUI and skills listing. No live account, network service or real user config in tests.
- [ ] Paths below are repository-relative. New type and test names are proposals. Extend existing suites. For each task run the listed test first, verify the intended failure, implement, rerun and check that the case ran. Apply the final repository checks before each logical commit and PR.

## Review Focus

| Risk | Evidence |
| --- | --- |
| An empty profile looks like an empty catalog | `hub_before_session` lists GitHub without creating a session |
| A plugin is listed twice or a broken entry hides others | `hub_inventory` checks scoped identity, grouping and failures |
| Discovery starts a server or exposes a secret | `hub_discovery_is_inert` checks side effects and serialized output |
| A stale action removes another connection | `hub_edit_conflict` verifies revision and source checks |
| A disabled plugin still contributes tools or mentions | `hub_disconnect_reload` exercises next-turn behavior |
| The popup loses a draft or traps focus | `hub_navigation` and Windows walkthrough |

### Task 1. Define the catalog projection

**Modify** `crates/zeal-core/src/extensions.rs`, `crates/zeal-protocol/src/lib.rs` and, only for missing source metadata, `crates/zeal-plugins/src/catalog.rs`. **Test** `crates/zeal-core/tests/extensions.rs`.

- [ ] Add `hub_inventory` with a disabled GitHub preset, an enabled local plugin and backing server, a broken neighbor, global and project entries with similar labels. Run `cargo test -p zeal-core --test extensions hub_inventory`.
- [ ] Define a scoped key using source kind and canonical ID. Model saved membership separately from runtime health. Expose sanitized names, safe target, mention patterns, known tools, access hints and eligible actions. Keep malformed rows non-actionable.
- [ ] Factor the existing `Extensions::list` projection so global inventory needs no workspace. Merge only `ExtensionScope::Plugin` rows into the corresponding plugin. Preserve standalone scopes and statuses. Reload installed manifest metadata on explicit refresh without activating new server definitions.
- [ ] Assert a disabled preset appears once in Available, an enabled stopped plugin remains linked and idle, and blocked project entries cannot be activated. Repeat the test and `cargo test -p zeal-plugins --test catalog`. Commit `feat(core): project scoped plugin and connection inventory`.

### Task 2. Make the catalog available before first chat

**Modify** `crates/zeal-protocol/src/lib.rs`, `crates/zeal-core/src/engine.rs`, `crates/zeal-core/src/store.rs` and exhaustive client matches in `crates/zeal-gui/src/state.rs` and `crates/zeal-tui/src/app.rs`. **Test** `crates/zeal-protocol/tests/protocol_roundtrip.rs` and `crates/zeal-core/tests/extensions_engine.rs`.

- [ ] Add `hub_before_session` and `hub_discovery_is_inert`. With no session expect one built-in GitHub row and zero new sessions. With an untrusted project expect no executable activation. Use fake MCP request counters and a sentinel token. Run `cargo test -p zeal-core --test extensions_engine hub_`.
- [ ] Add `hub_protocol` covering request ID, optional session, privilege classification and redaction. Run `cargo test -p zeal-protocol --test protocol_roundtrip hub_protocol`. Keep the existing `ListExtensions` and `ExtensionList` contracts intact.
- [ ] Wire a privileged `GetConnections { request_id, session_id: Option<String> }` to a direct snapshot reply with the same identifiers and source revision. Use global-only scope for None. Reject unknown session IDs. Return no raw TOML, secret values, arguments or query strings. Ensure no persistence or broadcast. Follow current version negotiation.
- [ ] Repeat both commands. Assert no starts, tool calls, credential probes or sentinel bytes during browsing. Commit `feat(protocol): allow private connection discovery before first chat`.

### Task 3. Persist safe connection changes

**Modify** `crates/zeal-core/src/engine/settings.rs`, `crates/zeal-core/src/engine.rs`, `crates/zeal-core/src/extensions.rs` and `crates/zeal-protocol/src/lib.rs`. Reuse `crates/zeal-llm/src/secrets.rs` named-secret access. **Test** `crates/zeal-core/tests/customization/settings_and_skills_hub.rs` and `crates/zeal-core/tests/extensions_engine.rs`.

- [ ] Add `hub_edit_conflict` using a temporary config with neighboring tables, comments and an existing override. Assert byte-for-byte preservation on conflict, changed manifest, invalid target, project removal or write failure. Run `cargo test -p zeal-core --test customization hub_edit_conflict`.
- [ ] Implement typed privileged actions for setup check, enable, disable and separately confirmed global server removal. Accept stable identifiers and expected revision only. Resolve prerequisites from validated global definitions, never a client-supplied secret name. Return missing, unavailable or present without the value. Never send credentials during setup checks.
- [ ] Revalidate the source and config immediately before saving. Patch only `plugins.<id>.enabled` or the specifically confirmed global MCP table using literal TOML keys. Reuse the existing revision-checked Settings update and reload path. Keep unrelated entries, token references and manifest files intact. Refresh clients after success. Do not repeat a successful write on refresh failure.
- [ ] Add `hub_disconnect_reload` with an in-memory secret and fake server. Run `cargo test -p zeal-core --test extensions_engine hub_disconnect_reload`. Exercise enable → use → disable → reopen. Verify the next turn excludes tools, plugin skills and mentions, the keychain entry survives and an unrelated server still works.
- [ ] Repeat both tests. Extend the protocol case for privileged actions and direct replies. Commit `feat(core): apply revision-checked connection changes`.

### Task 4. Share desktop state across the hub and Settings

**Create** `crates/zeal-gui/src/connections.rs`. **Modify** `crates/zeal-gui/src/{lib,state,settings_model,actions}.rs`. **Test** `crates/zeal-gui/tests/ui/settings_and_profile.rs`.

- [ ] Add `hub_projection`. Apply a mixed snapshot, search by name, ID and mention, switch sessions, then deliver an older response. Assert Settings contains linked global items only, the hub shows every scoped item once and stale replies do not replace the new selection. Run `cargo test -p zeal-gui --test ui hub_projection`.
- [ ] Hold one confirmed snapshot with pending request identity, session and transport generation. Derive both lists from it. Keep query, selected key, scroll, invoking control and pending action local to the dialog. Preserve the existing settings model’s Skills and MCP requests.
- [ ] On confirmation send one action and disable repeat clicks. Reflect membership only after success. Separate save failure from stale refresh. Invalidate snapshots on reconnect, scope change and external settings reload. Preserve or explicitly resolve dirty Settings before mutation.
- [ ] Repeat the test, including failed save and duplicate click cases. Commit `feat(gui): share connection state between Settings and the hub`.

### Task 5. Add the popup and simplify Settings

**Create** `crates/zeal-gui/src/views/connections.rs`. **Modify** `crates/zeal-gui/src/views/{left_pane,mod,settings}.rs`, `crates/zeal-gui/src/{actions,palette}.rs`. **Test** `crates/zeal-gui/tests/ui/gui_state.rs`.

- [ ] Add `hub_navigation` for sidebar, palette and Settings entry, nested Escape, approval interruption and focus restoration with an unsent draft. Run `cargo test -p zeal-gui --test ui hub_navigation`.
- [ ] Route all entry points to one modal action. Insert the top-left row immediately after New project. Reuse existing dialog focus and keyboard routing. Keep search, close and refresh reachable at small sizes.
- [ ] Render grouped rows and details using the spec’s state table. Implement the setup command, credential recheck, explicit Connect, repair, Disconnect and distinct removal confirmation. Ensure setup can be cancelled without changing config. Derive examples from valid manifest patterns.
- [ ] Replace `render_plugins_section` toggles with linked rows, status, Disconnect and Browse plugins. Leave `render_mcp_section` diagnostics and restart intact. Return to the originating view without resetting draft or pane state.
- [ ] Repeat the navigation test and `cargo test -p zeal-gui --test ui hub_`. Commit `feat(gui): open Plugins and Connections from the sidebar`.

### Task 6. Verify the whole experience

- [ ] Follow the design walkthrough on Windows with temporary state and fake credentials. Check first launch, no project, active chat, unavailable daemon, invalid manifest, duplicate labels, narrow layout, high scaling, both themes, keyboard-only use, reduced motion and an incoming approval. Confirm a hidden sidebar still permits access.
- [ ] Check Settings after disconnect and restart. Verify MCP diagnostics, TUI attach, streaming, `/plugins` and `/mcp` still work. Record actual visual evidence separately from automated results. Do not imply live GitHub authentication was verified with a fake.
- [ ] Update `README.md` Plugins and MCP guidance, `AGENTS.md` privileged command inventory, `docs/ARCHITECTURE_SPEC.md` protocol notes and `CODEBASE.md` per MAINTAIN. Stage new paths before `python .github/scripts/codebase.py --write`.
- [ ] Run `python .github/scripts/codebase.py`, `git diff --cached --check`, `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace`. Inspect the final diff against #21 and document any unverified states. Commit `docs: explain plugin discovery and disconnect behavior`.
