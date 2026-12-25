# Phase 4C — Settings Hot-Reload, Profile 90-Day Heatmap, Skills Hub & TUI Parity Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Deliver live hot-reloading Settings across GPUI and TUI (`UpdateSettings` → `SettingsReloaded`), the local-first Profile & 90-Day Token Contribution Heatmap (§10.4), the full Skills Hub (`SKILL.md` editor, enable/disable, New Skill wizard), complete GPUI Settings sections (`Ctrl/Cmd+,`), and matching TUI Settings & ASCII Heatmap parity.

**Architecture:** `zeal-protocol` (v12) adds settings, profile-stats, skills-hub, keychain-auth, audit-log, and disk-usage commands/events (redacting `api_key` in `Debug`). `zeal-core` migrates SQLite to `SCHEMA_VERSION = 7` (`activity_events` + `skills_state`), records `skill_call`/`subagent_call`/`mcp_call` counters, computes 90-day heatmap buckets + streaks in `profile.rs`, validates & atomically persists `config.toml` on `UpdateSettings` (rejecting plaintext secrets and broadcasting `SettingsReloaded`), and manages skills/disk cleanup. `zeal-gui` implements the pure `settings_model.rs` and GPUI Settings/Profile/Skills Hub views; `zeal-tui` adds `settings_view.rs` with ASCII 90-day heatmap (`░ ▒ ▓ █`) and hot-reload parity.

**Tech Stack:** Rust 2024, `gpui`, `ratatui`, `crossterm`, `rusqlite` (`bundled`), `toml`, `serde`, `serde_json`, `thiserror`, `tracing`, `keyring` (via `zeal-llm`), `tempfile` (dev).

**Spec:** `docs/superpowers/specs/2026-12-25-phase-4c-design.md` and `docs/ARCHITECTURE_SPEC.md` (§10.1–10.4, §11.1–11.2, §12 Phase 4)

## Global Constraints

- **Language & License:** 100% Pure Rust, Rust 2024 edition, dual `Apache-2.0 OR MIT` (D17).
- **Crate Boundaries (`AGENTS.md` §2):** Neither `zeal-gui` nor `zeal-tui` ever writes `config.toml`, `SKILL.md`, SQLite, or OS Keychain directly—all mutations go over `zeal-protocol` through `CoreEngine`!
- **Security Invariants (D18, §3, §11.1):**
  - `UpdateSettings`, `ToggleSkill`, `SaveSkill`, `SetProviderApiKey`, `DeleteProviderApiKey`, and `CleanupOrphanWorktrees` are **privileged** `ClientCommand`s (rejected from daemon child descendants!).
  - `SetProviderApiKey` redacts `api_key` in `fmt::Debug` and never persists plaintext secrets to `config.toml` or SQLite; `UpdateSettings` rejects raw TOML containing detected secret tokens (`redact_secrets(&raw) != raw`)!
  - `SaveSkill` validates skill `name` strictly (`[a-z0-9_-]+`, rejecting `..`, `/`, `\`) so skill creation cannot traverse outside `<config_dir>/skills/`.
- **Zero Warnings & Headless CI Tests:** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace` must pass cleanly on `windows-latest`.

## Review Focus

1. **Plaintext API key accidentally persisted in `config.toml` or logged via `SetProviderApiKey`** — Sending `UpdateSettings` containing `sk-ant-...` must be rejected without modifying `config.toml`, and `format!("{cmd:?}")` on `SetProviderApiKey` must output `"<redacted>"` (pinned in Task 1 & Task 3).
2. **`SaveSkill` path traversal or malformed YAML frontmatter** — Calling `SaveSkill` with `name: "../evil"` or missing YAML `---` frontmatter (`name` / `description`) must be rejected before touching disk (pinned in Task 3).
3. **90-day heatmap accuracy with nullable ACP tokens & streak calculation** — Generic ACP rows in `usage_ledger` where `input_tokens` and `output_tokens` are `NULL` (`turn_count > 0`) must still register non-zero intensity on the 90-day heatmap (never silently disappearing as empty days), and consecutive active days must compute the exact streak (pinned in Task 2).
4. **Atomic `config.toml` hot-reload rollback on invalid TOML** — Submitting syntactically invalid TOML to `UpdateSettings` must leave the existing `config.toml` and in-memory `ZealConfig` untouched and NOT broadcast `SettingsReloaded` (pinned in Task 3).
5. **TUI and GPUI hot-reload parity** — When GPUI updates `AppearanceConfig` or toggles a skill, a concurrently attached TUI client receives `SettingsReloaded` and updates cleanly without dropping its active session or transcript (pinned in Task 5 & Task 6).

---

### Task 1: Protocol v12 Extensions for Settings, Profile Heatmap & Skills Hub (`zeal-protocol`)

**Files:**
- Modify: `crates/zeal-protocol/src/lib.rs`
- Modify: exhaustive match sites in `crates/zeal-core`, `crates/zeal-daemon`, `crates/zeal-tui`, `crates/zeal-gui`
- Test: `crates/zeal-protocol/tests/protocol_roundtrip.rs`

**Interfaces:**
- Consumes: `zeal-protocol` (v11 from Phase 4B)
- Produces:
  - `pub const PROTOCOL_VERSION: u32 = 12;`
  - `pub enum ActivityKind { SkillCall, SubagentCall, McpCall }`
  - `pub struct DailyActivityBucket { pub day: String, pub total_tokens: u64, pub turn_count: u64, pub session_count: u32, pub top_backend: Option<String>, pub intensity: u8 }`
  - `pub struct NamedCount { pub name: String, pub count: u64 }`
  - `pub struct ProfileStats { pub days: u32, pub total_tokens: u64, pub total_turns: u64, pub streak_days: u32, pub daily_heatmap: Vec<DailyActivityBucket>, pub by_backend: Vec<UsageRow>, pub skill_calls: u64, pub subagent_calls: u64, pub mcp_calls: u64, pub top_skills: Vec<NamedCount>, pub top_mcp: Vec<NamedCount> }`
  - `pub struct AuditLogEntry { pub id: String, pub session_id: String, pub backend: String, pub tool_name: String, pub args_json: String, pub decision: PermissionDecision, pub rule_matched: String, pub decided_by: String, pub created_at: i64 }`
  - `pub struct DiskUsageReport { pub db_bytes: u64, pub shadow_bytes: u64, pub worktree_count: u32 }`
  - New `ClientCommand` variants: `GetSettings`, `GetProfileStats { days: u32 }`, `ToggleSkill { skill_id: String, enabled: bool }` (**privileged**), `SaveSkill { name: String, content: String }` (**privileged**), `SetProviderApiKey { provider: LlmProviderKind, api_key: String }` (**privileged**, manual `Debug` redacting `api_key`!), `DeleteProviderApiKey { provider: LlmProviderKind }` (**privileged**), `GetAuditLog { session_id: Option<String>, limit: u32 }`, `GetDiskUsage { workspace_root: String }`, `CleanupOrphanWorktrees { workspace_root: String }` (**privileged**)
  - New `ServerEvent` variants: `SettingsSnapshot { raw_toml: String }`, `SettingsReloaded { raw_toml: String }`, `ProfileStatsReport { stats: ProfileStats }`, `SkillSaved { name: String, path: String }`, `AuditLogReport { entries: Vec<AuditLogEntry> }`, `DiskUsageReportEvent { report: DiskUsageReport }`, `OrphanWorktreesCleaned { removed: u32 }`

- [ ] **Step 1: Write failing protocol v12 roundtrip, privilege & redaction tests**

In `crates/zeal-protocol/tests/protocol_roundtrip.rs`, add `roundtrip_phase_4c_settings_profile_and_skills_types` asserting:
- All new commands/events roundtrip cleanly,
- `ToggleSkill`, `SaveSkill`, `SetProviderApiKey`, `DeleteProviderApiKey`, `CleanupOrphanWorktrees` are privileged,
- `format!("{:?}", ClientCommand::SetProviderApiKey { provider: LlmProviderKind::Anthropic, api_key: "sk-ant-secret".into() })` contains `"<redacted>"` and does NOT contain `"sk-ant-secret"`.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-protocol`
Expected: FAIL.

- [ ] **Step 3: Implement protocol v12 types and update workspace match sites**

Update `crates/zeal-protocol/src/lib.rs` (using a small `RedactedKey` wrapper or custom `Debug` on `ClientCommand`) and exhaustive match sites across crates.

- [ ] **Step 4: Run full workspace checks**

Run: `cargo fmt --all -- --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace`
Expected: PASS.

- [ ] **Step 5: Commit**

```powershell
git add crates/zeal-protocol crates/zeal-core crates/zeal-daemon crates/zeal-tui crates/zeal-gui
git commit -m "feat(protocol): bump protocol to v12 with settings hot-reload, profile stats, and skills hub"
```

---

### Task 2: SQLite `activity_events` + `skills_state` & Profile 90-Day Heatmap Engine (`zeal-core`)

**Files:**
- Create: `crates/zeal-core/src/profile.rs`
- Modify: `crates/zeal-core/src/store.rs` (migrate `SCHEMA_VERSION = 7`: add `activity_events` and `skills_state` tables matching §11.2)
- Modify: `crates/zeal-core/src/engine.rs`, `crates/zeal-core/src/orchestrator.rs`, `crates/zeal-core/src/native_agent.rs` (emit `activity_events` rows on `load_skill` -> `SkillCall`, `spawn_child`/queued task -> `SubagentCall`, MCP tool call -> `McpCall`)
- Modify: `crates/zeal-core/src/lib.rs`
- Test: `crates/zeal-core/tests/profile_heatmap.rs`

**Interfaces:**
- Consumes: `zeal-protocol` (v12), `crate::store::EventStore`, `crate::usage`
- Produces:
  - `EventStore::record_activity(&self, session_id: &str, kind: ActivityKind, target_name: &str, backend: BackendKind) -> Result<(), CoreError>`
  - `EventStore::set_skill_enabled(&self, skill_id: &str, scope: &str, workspace_id: Option<&str>, source_path: &str, enabled: bool) -> Result<(), CoreError>`
  - `EventStore::is_skill_enabled(&self, skill_id: &str) -> Result<bool, CoreError>`
  - `profile::compute_profile_stats(store: &EventStore, days: u32, today_unix: i64) -> Result<ProfileStats, CoreError>`

- [ ] **Step 1: Write failing 90-day heatmap, nullable-ACP fallback & activity counter tests**

In `crates/zeal-core/tests/profile_heatmap.rs`, write tests:
- `heatmap_aggregates_90_days_computes_streak_and_handles_nullable_acp_turns`: inserts `usage_ledger` rows across 4 consecutive days including an ACP row with `input_tokens = None, output_tokens = None, turn_count = 3`, plus `activity_events` for `SkillCall`, `SubagentCall`, and `McpCall`; asserts `daily_heatmap.len() == 90`, `streak_days == 4`, the ACP-only day has `intensity > 0` and `turn_count == 3`, and `skill_calls`/`subagent_calls`/`mcp_calls` + `top_skills`/`top_mcp` match exact counts.
- `skills_state_persists_enable_disable_toggles`: toggles a skill disabled and re-enabled across store reopen.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-core --test profile_heatmap`
Expected: FAIL.

- [ ] **Step 3: Implement `SCHEMA_VERSION = 7`, `profile.rs`, and activity recording hooks**

- Compute 5 intensity levels (`0..=4`) using quartile scaling over non-zero active days (using `total_tokens` when present, falling back to `turn_count * 1000` pseudo-weight when a day only has tokenless ACP turns).

- [ ] **Step 4: Run full workspace checks**

Run: `cargo fmt --all -- --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace`
Expected: PASS.

- [ ] **Step 5: Commit**

```powershell
git add crates/zeal-core
git commit -m "feat(core): add activity_events/skills_state schema v7 and 90-day ProfileStats engine"
```

---

### Task 3: Settings Hot-Reload, Skills Hub CRUD, Keychain Auth & Disk Usage Commands (`zeal-core`, `zeal-daemon`)

**Files:**
- Modify: `crates/zeal-core/src/config.rs` (add `AppearanceConfig`, `NotificationConfig`, `KeybindingsConfig` to `ZealConfig`; add `validate_and_save_config(path: &Path, raw_toml: &str) -> Result<ZealConfig, CoreError>`)
- Modify: `crates/zeal-core/src/instructions.rs` (respect `skills_state` enabled flags; add `validate_skill_markdown(name: &str, content: &str)` + `save_global_skill(config_dir: &Path, name: &str, content: &str)`)
- Modify: `crates/zeal-core/src/engine.rs` (store live config behind `RwLock<ZealConfig>`, wire `GetSettings`, `UpdateSettings` → broadcast `SettingsReloaded`, `GetProfileStats`, `ToggleSkill`, `SaveSkill`, `SetProviderApiKey`, `DeleteProviderApiKey`, `GetAuditLog`, `GetDiskUsage`, `CleanupOrphanWorktrees`)
- Modify: `crates/zeal-core/src/transport.rs` & `crates/zeal-daemon/src/server.rs` (broadcast `SettingsReloaded` to ALL connected clients!)
- Test: `crates/zeal-core/tests/settings_and_skills_hub.rs`

**Interfaces:**
- Consumes: `zeal-protocol` (v12), `zeal-llm::SecretStore`, `zeal-workspace::WorktreeManager`, `crate::profile`
- Produces:
  - `AppearanceConfig { pub theme_mode: String, pub surface_style: String, pub accent_color: String, pub ui_font_size: u16, pub mono_font_size: u16, pub density: String, pub reduced_motion: bool }`
  - `CoreEngine` live hot-reloadable config & full Phase 4C command handling

- [ ] **Step 1: Write failing hot-reload, secret-rejection, skill-validation & disk-usage tests**

In `crates/zeal-core/tests/settings_and_skills_hub.rs`, write tests:
- `update_settings_validates_rejects_secrets_and_broadcasts_reloaded`:
  - Sends valid TOML -> asserts `config.toml` written atomically, `CoreEngine::config()` updated, and `SettingsReloaded` broadcast to all subscribers.
  - Sends malformed TOML -> asserts rejected and previous `config.toml` untouched.
  - Sends TOML containing `sk-ant-api03-leaksecret1234567890` -> asserts rejected (plaintext secrets forbidden in `config.toml`!).
- `save_skill_validates_name_frontmatter_and_blocks_traversal`: rejects `"../escape"` and body missing YAML frontmatter; accepts valid `SKILL.md` and saves under `<config_dir>/skills/<name>/SKILL.md`.
- `disk_usage_and_orphan_worktree_cleanup_report_accurate_counts`: measures `zeal.db` + shadow repo bytes and cleans orphaned worktrees safely.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-core --test settings_and_skills_hub`
Expected: FAIL.

- [ ] **Step 3: Implement settings hot-reload, Skills Hub persistence, Keychain commands & disk usage**

- Write `config.toml` via temp file + atomic rename in `config_dir` (respecting owner-only ACLs).
- Broadcast `SettingsReloaded` across all connected clients in `DaemonServer` so both GPUI and TUI hot-reload live!

- [ ] **Step 4: Run full workspace checks**

Run: `cargo fmt --all -- --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace`
Expected: PASS.

- [ ] **Step 5: Commit**

```powershell
git add crates/zeal-core crates/zeal-daemon
git commit -m "feat(core,daemon): add hot-reloading UpdateSettings, Skills Hub CRUD, Keychain auth, and disk usage"
```

---

### Task 4: Pure Settings, Profile Heatmap & Skills Hub State Models (`zeal-gui`)

**Files:**
- Create: `crates/zeal-gui/src/settings_model.rs`
- Modify: `crates/zeal-gui/src/state.rs` (integrate `SettingsViewState`, hot-reload `AppearanceConfig` on `SettingsReloaded`!)
- Modify: `crates/zeal-gui/src/lib.rs`
- Test: `crates/zeal-gui/tests/settings_and_profile.rs`

**Interfaces:**
- Consumes: `zeal-protocol` (v12), `crate::state::GuiState`, `crate::theme::{ThemeMode, SurfaceStyle}`
- Produces:
  - `pub enum SettingsSection { Profile, General, Appearance, Notifications, Models, Agents, SkillsHub, Plugins, McpServers, Permissions, Hooks, ContextMemory, BrowserPreview, Usage, Keybindings, DataStorage }`
  - `pub struct HeatmapGrid { pub weeks: Vec<[Option<DailyActivityBucket>; 7]> }` (`from_buckets(buckets: &[DailyActivityBucket]) -> Self` organizing 90 days into Mon–Sun rows × 13 columns!)
  - `pub struct SettingsViewState`: tracks active section, `ProfileStats`, selected heatmap day filter, `raw_toml` editor buffer, Skills Hub list + split `SKILL.md` editor + New Skill wizard state, `AuditLogEntry` list, `DiskUsageReport`, and CSV/JSON usage export helpers (`export_usage_csv`, `export_usage_json`)

- [ ] **Step 1: Write failing Settings, Heatmap grid, Skills Hub & export tests**

In `crates/zeal-gui/tests/settings_and_profile.rs`, write tests:
- `heatmap_grid_builds_7x13_calendar_and_filters_clicked_day`: feeds 90 `DailyActivityBucket` entries, asserts `weeks.len() >= 13`, clicking a day selects its breakdown, and intensity values stay in `0..=4`.
- `settings_reloaded_updates_gui_theme_and_surface_live`: feeds `ServerEvent::SettingsReloaded` changing `appearance.theme_mode = "light"` and `appearance.surface_style = "frosted"`, asserts `GuiState` updates live to `ThemeMode::Light` + `SurfaceStyle::Frosted`.
- `usage_export_produces_valid_csv_and_json`: verifies `export_usage_csv` and `export_usage_json` output well-formed rows.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-gui --test settings_and_profile`
Expected: FAIL.

- [ ] **Step 3: Implement `crates/zeal-gui/src/settings_model.rs` and wire `SettingsReloaded` into `GuiState`**

- Keep every calculation pure and headless-testable.

- [ ] **Step 4: Run full workspace checks**

Run: `cargo fmt --all -- --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace`
Expected: PASS.

- [ ] **Step 5: Commit**

```powershell
git add crates/zeal-gui
git commit -m "feat(gui): add Settings, 7x13 Profile Heatmap, Skills Hub, and usage export models"
```

---

### Task 5: Render GPUI Settings View, 90-Day Heatmap & Skills Hub (`zeal-gui`)

**Files:**
- Create: `crates/zeal-gui/src/views/profile.rs`
- Create: `crates/zeal-gui/src/views/settings.rs`
- Modify: `crates/zeal-gui/src/views/mod.rs` & `crates/zeal-gui/src/lib.rs` (wire `Ctrl+,` / `Cmd+,` and Left Pane Settings gear trigger)
- Test: `crates/zeal-gui/tests/settings_and_profile.rs` (verify section switching & command generation)

**Interfaces:**
- Consumes: `crate::settings_model`, `crate::state::GuiState`, `crate::bridge::GuiBridge`, `gpui`
- Produces:
  - Full GPUI Settings overlay/view (`Ctrl/Cmd+,`) with 16-section left navigation rail:
    - **Profile & Activity:** 7×13 colored token heatmap with hover tooltips & click-to-filter, streak badge, `7d`/`30d`/`90d`/`All` switcher, Skill/Subagent/MCP KPI cards, and By-Backend / By-Model proportion bars.
    - **Skills Hub:** Multi-source skill cards with scope badges & enable/disable toggles, split `SKILL.md` viewer/editor with live frontmatter validation, and "New Skill" wizard.
    - **Appearance:** Live Solid vs. Frosted Glass (`WindowBackgroundAppearance::Blurred`) & Light/Dark switcher + font/density/reduced-motion controls.
    - **Models & Keychain, Agents/Health, Plugins, MCP Servers, Permissions & Audit Log, Hooks, Context/Memory Browser/LSP, Usage/Export, Keybindings, Data & Storage (disk breakdown + orphan worktree cleanup), Browser (Phase 5 placeholder).**

- [ ] **Step 1: Write failing Settings section command-dispatch tests**

In `crates/zeal-gui/tests/settings_and_profile.rs`, add tests verifying opening `Profile`, `SkillsHub`, `Permissions`, and `DataStorage` sections produces the expected `GetProfileStats`, `ListExtensions`, `GetAuditLog`, and `GetDiskUsage` commands.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-gui --test settings_and_profile`
Expected: FAIL.

- [ ] **Step 3: Implement `views/profile.rs` and `views/settings.rs` in GPUI**

- Wire `Ctrl+,` / `Cmd+,` and Left Pane `⚙ Settings` button; update window background appearance dynamically on `SettingsReloaded`.

- [ ] **Step 4: Run full workspace checks**

Run: `cargo fmt --all -- --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace`
Expected: PASS.

- [ ] **Step 5: Commit**

```powershell
git add crates/zeal-gui
git commit -m "feat(gui): render GPUI Settings UI, 90-day Profile Heatmap, and Skills Hub"
```

---

### Task 6: TUI Settings Modal, ASCII 90-Day Heatmap & Hot-Reload Parity (`zeal-tui`)

**Files:**
- Create: `crates/zeal-tui/src/settings_view.rs`
- Modify: `crates/zeal-tui/src/app.rs`, `crates/zeal-tui/src/slash.rs`, `crates/zeal-tui/src/lib.rs` (add `ActiveModal::Settings`, `Ctrl+,` / `/settings` / `/profile` commands, and live `SettingsReloaded` handling)
- Test: unit tests in `crates/zeal-tui/src/settings_view.rs` + integration check in `crates/zeal-gui/tests/daemon_bridge.rs` (verifying GPUI + TUI hot-reload parity over one daemon!)

**Interfaces:**
- Consumes: `zeal-protocol` (v12), `ratatui`
- Produces:
  - `zeal-tui`: `SettingsModalState` with tabs `[Profile]` (7×13 ASCII heatmap using `░ ▒ ▓ █` + streak + Skill/Subagent/MCP counters + By-Backend bars), `[Skills]` (toggle enable/disable), `[Config]` (inspect/edit), and `[Storage]` (disk usage + cleanup); responds to `SettingsReloaded` live!

- [ ] **Step 1: Write failing TUI ASCII heatmap & GPUI-TUI hot-reload parity tests**

- In `crates/zeal-tui/src/settings_view.rs`: `tui_settings_renders_ascii_90_day_heatmap_and_counters` renders `ProfileStats` onto `ratatui::backend::TestBackend::new(100, 30)` and asserts `"Tokens Used"`, `"Skill Calls"`, `"Subagent Calls"`, `"MCP Tool Calls"`, and heatmap shade glyphs (`░`, `▒`, `▓`, `█`) appear cleanly.
- In `crates/zeal-gui/tests/daemon_bridge.rs`: `settings_update_from_gui_hot_reloads_attached_tui_client` sends `UpdateSettings` from `GuiBridge` and asserts both `GuiBridge` and a sibling `DaemonClient` (`ClientKind::Tui`) receive `ServerEvent::SettingsReloaded`!

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-tui -p zeal-gui`
Expected: FAIL.

- [ ] **Step 3: Implement `crates/zeal-tui/src/settings_view.rs` and wire `/settings`, `/profile`, and `SettingsReloaded`**

- Keep `zeal-tui` thin over `zeal-protocol` with zero direct config file writes.

- [ ] **Step 4: Run full workspace verification**

Run:
```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```
Expected: All tests pass, 0 clippy warnings, formatting clean.

- [ ] **Step 5: Commit**

```powershell
git add crates/zeal-tui crates/zeal-gui
git commit -m "feat(tui,gui): add TUI Settings modal, ASCII 90-day heatmap, and live hot-reload parity"
```

---

## Phase 4C Exit Checklist

- [ ] `UpdateSettings` validates TOML, rejects plaintext secrets, writes `config.toml` atomically, and hot-reloads all attached GPUI and TUI clients via `SettingsReloaded`.
- [ ] SQLite `activity_events` + `usage_ledger` power the local 90-day token contribution heatmap (including tokenless ACP turn fallback), streak counter, and Skill/Subagent/MCP invocation counters.
- [ ] GPUI Settings (`Ctrl/Cmd+,`) covers all sections including Profile & Activity, Solid/Frosted Appearance, OS Keychain API keys, Skills Hub (`SKILL.md` editor + New Skill wizard), Audit Log, Memory Browser, and Data & Storage cleanup.
- [ ] TUI `/settings` & `/profile` modal renders the ASCII 90-day heatmap (`░ ▒ ▓ █`), counters, and hot-reloads in lockstep with GPUI.
- [ ] All workspace checks (`fmt`, `clippy -D warnings`, `test`) pass cleanly on Windows CI.
