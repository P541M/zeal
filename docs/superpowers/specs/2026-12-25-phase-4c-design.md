# Phase 4C Design — Settings Hot-Reload, Profile 90-Day Heatmap, Skills Hub & TUI Parity

**Date:** 2026-12-25
**Status:** Approved
**Architecture Spec:** `docs/ARCHITECTURE_SPEC.md` (§10.1–10.4, §11.1–11.2, §12 Phase 4)
**Depends On:** Phase 4B (`PROTOCOL_VERSION = 11`, `SCHEMA_VERSION = 6`, 3-pane Mission Control in `zeal-gui`).

---

## 1. Intent & Exit Criteria

Phase 4C completes Phase 4 by adding live hot-reloading Settings (`Ctrl/Cmd+,`), the local-first **Profile & 90-Day Activity Heatmap** dashboard (§10.4), the **Skills Hub** (`SKILL.md` discovery, enable/disable, split viewer/editor, New Skill wizard), full visual configuration across all active Zeal subsystems (Appearance Solid/Frosted, Models/Keychain, Agents/Subscriptions, Plugins/MCP, Permissions/Audit, Hooks, Memory Browser, Usage, Keybindings, Data & Storage), AND matching **TUI Settings & ASCII Heatmap parity** in `zeal-tui`.

**Exit Criteria:**
1. **Settings Hot-Reload (`UpdateSettings` → `SettingsReloaded`):** Editing settings from GPUI or TUI validates TOML, rejects plaintext API keys/secrets, writes `~/.config/zeal/config.toml` atomically, updates `CoreEngine`'s live config, and broadcasts `SettingsReloaded` to all attached GPUI and TUI clients immediately.
2. **Profile & 90-Day Activity Heatmap (§10.4):** SQLite `activity_events` + `usage_ledger` power a 7×13 (90-day) daily token/turn contribution heatmap (5 intensity levels, streak counter, day breakdown, `7d`/`30d`/`90d`/`All` filter, graceful ACP turn-count fallback when tokens are nullable), By-Backend & By-Model proportion bars, and **Skill / Subagent / MCP** invocation counters with top-target drill-downs—100% locally computed from SQLite.
3. **Skills Hub (§10.2):** Lists global, plugin, and trusted-project skills with scope badges, trigger descriptions, estimated token footprints, enable/disable persistence (`skills_state` table), built-in split `SKILL.md` viewer/editor with YAML frontmatter validation, and New Skill scaffold creation (global skills dir).
4. **Full Settings UI (`Ctrl/Cmd+,` in GPUI):** Clean left-nav + content view covering all Phase 0–4 sections (Profile & Activity, General, Appearance Solid/Frosted/fonts/density/reduced-motion, Notifications, Models & Keychain status/set/clear, Agents & Subscriptions, Skills Hub, Plugins & Connections, MCP Servers, Permissions/Sandbox/Audit Log, Hooks, Context/Memory Browser/LSP, Usage & Cost Export, Keybindings, Data & Storage with disk breakdown & orphan worktree cleanup).
5. **TUI Settings & Profile Heatmap Parity (`zeal-tui`):** Pressing `Ctrl+,` or running `/settings` / `/profile` in `zeal-tui` opens a tabbed Settings modal featuring the live ASCII 90-day heatmap (`░ ▒ ▓ █`), Skill/Subagent/MCP counters, theme/mode/settings controls, and hot-reload sync with GPUI!

---

## 2. Approaches Considered

### A. Settings Persistence & Secret Guardrails
1. **Canonical TOML persistence in `zeal-core` + strict secret rejection + OS Keychain commands for API keys — Selected**
   - `UpdateSettings` parses the candidate TOML into `ZealConfig` before writing (rejecting invalid TOML without corrupting `config.toml`), checks `redact_secrets(&raw_toml) == raw_toml` (refusing to save plaintext API keys/tokens into `config.toml`), writes atomically via temp-file rename, and broadcasts `SettingsReloaded`.
   - API keys are managed exclusively via privileged `SetProviderApiKey` / `DeleteProviderApiKey` commands routing straight into `KeyringSecretStore` (never echoed back in `ServerEvent`s!).
2. **Client-side direct edits to `config.toml` — Rejected**
   - Breaks thin-frontend rule, skips validation/redaction, and fails to hot-reload the running daemon or sibling clients.

### B. 90-Day Heatmap Calculation
1. **Deterministic pure bucketing in `zeal-core::profile` + shared intensity scaling in `zeal-protocol` / UI — Selected**
   - Computes UTC/local `YYYY-MM-DD` buckets from `usage_ledger` (summing `input_tokens + output_tokens`, falling back to `turn_count` for generic ACP backends that omit token counts per §10.4) and `activity_events` (`skill_call`, `subagent_call`, `mcp_call`) in a single fast SQLite aggregation query, returning a compact `ProfileStats` wire payload that both GPUI and `zeal-tui` render identically.

---

## 3. Component Design

### 3.1 `zeal-protocol` (v12) & `zeal-core` (`SCHEMA_VERSION = 7`)
- Bump `PROTOCOL_VERSION = 12` (from v11).
- Migrate SQLite to `SCHEMA_VERSION = 7`: add `activity_events` (`id`, `session_id`, `workspace_id`, `kind`, `target_name`, `agent_backend`, `day_bucket`, `created_at`) and `skills_state` (`skill_id`, `scope`, `workspace_id`, `source_path`, `enabled`, `last_triggered_at`) matching §11.2!
- Add `ActivityKind { SkillCall, SubagentCall, McpCall }`, `DailyActivityBucket { day: String, total_tokens: u64, turn_count: u64, session_count: u32, top_backend: Option<String>, intensity: u8 }`, `NamedCount { name: String, count: u64 }`, `ProfileStats`, `DiskUsageReport`, `SkillDetail`, `AppearanceConfig` (in `ZealConfig`: `theme_mode`, `surface_style`, `accent_color`, `ui_font_size`, `mono_font_size`, `density`, `reduced_motion`).
- Add `ClientCommand`:
  - `GetSettings` (non-privileged)
  - `GetProfileStats { days: u32 }` (non-privileged)
  - `ToggleSkill { skill_id: String, enabled: bool }` (**privileged**)
  - `SaveSkill { name: String, content: String }` (**privileged** — writes validated `SKILL.md` under global `<config_dir>/skills/<name>/SKILL.md`)
  - `SetProviderApiKey { provider: LlmProviderKind, api_key: String }` (**privileged** — redacted in `Debug`, stored strictly in OS Keychain!)
  - `DeleteProviderApiKey { provider: LlmProviderKind }` (**privileged**)
  - `GetAuditLog { #[serde(default)] session_id: Option<String>, #[serde(default)] limit: u32 }` (non-privileged)
  - `GetDiskUsage { workspace_root: String }` (non-privileged)
  - `CleanupOrphanWorktrees { workspace_root: String }` (**privileged**)
- Add `ServerEvent`: `SettingsSnapshot`, `SettingsReloaded`, `ProfileStatsReport`, `SkillSaved`, `AuditLogReport`, `DiskUsageReport`, `OrphanWorktreesCleaned`.

### 3.2 `zeal-gui` — Full Settings View & Profile Heatmap
- `crates/zeal-gui/src/settings_model.rs`: pure headless-testable state for all 15 active Settings sections (Browser section shown as "Coming in Phase 5" badge), live `SKILL.md` frontmatter validator, 7×13 heatmap grid builder, and CSV/JSON usage export formatter.
- `crates/zeal-gui/src/views/settings.rs` & `crates/zeal-gui/src/views/profile.rs`: GPUI Settings modal/view (`Ctrl/Cmd+,`) with left section rail, 7×13 interactive token contribution heatmap with hover tooltip & click-day filter, proportion bars, Skills Hub split viewer/editor + New Skill wizard, Appearance Solid/Frosted live toggle, Keychain API key form, Permissions/Audit viewer, Memory Browser, and Data & Storage cleanup.

### 3.3 `zeal-tui` — Settings & Profile Heatmap Parity
- `crates/zeal-tui/src/settings_view.rs`: `Ctrl+,` / `/settings` / `/profile` modal in `ratatui` rendering the 7×13 ASCII heatmap (`░ ▒ ▓ █`), Skill/Subagent/MCP counter boxes, Backend/Model usage bars, Skills enable/disable list, and live settings hot-reload handling (`SettingsReloaded`).
