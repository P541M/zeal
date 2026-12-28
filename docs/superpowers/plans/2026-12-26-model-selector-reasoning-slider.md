# Model Selector Popup & Adaptive Reasoning Slider Implementation Plan

> **Status:** Done. The work is on `main`. The checkboxes below were not updated during the work and are kept as they were.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace the static composer backend/model badge in `zeal-gui` with an animated, provider-grouped model selector popup featuring crisp vector provider logos and an interactive, model-adaptive thermal reasoning drag bar wired end-to-end through `zeal-protocol`, `zeal-core`, `zeal-llm`, and `zeal-agents`.

**Architecture:** `zeal-core` probes installed CLI/ACP executables alongside API key status in `SettingsSnapshot`/`SettingsReloaded` and persists `reasoning_effort` per session in SQLite (schema v10), forwarding it on every turn to direct API adapters (`anthropic.rs`, `gemini.rs`, `openai.rs`) and external CLIs (`claude.rs`, `codex.rs`). `zeal-gui` pairs a headless-testable curated model catalog and thermal slider math module with embedded provider SVG assets and a custom GPUI `canvas` draggable reasoning bar docked at the bottom of a blooming popover.

**Tech Stack:** Rust 2024, GPUI (`gpui`), SQLite (`rusqlite` bundled), Serde JSON, Lucide SVG + embedded custom provider SVGs, Tokio.

**Spec:** `docs/superpowers/specs/2026-12-26-model-selector-reasoning-slider-design.md`

## Global Constraints

- **Crate boundaries (`AGENTS.md`):** `zeal-protocol` has zero core/UI deps; `zeal-llm` and `zeal-agents` depend only on `zeal-protocol`, `zeal-process`, `zeal-sandbox`; `zeal-core` never depends on `zeal-gui`; `zeal-gui` stays a thin GPUI frontend with headless unit tests for all state/catalog/math logic.
- **No `.unwrap()` / `.expect()` in library code outside tests.** Use `thiserror` / fallible patterns.
- **Wire backwards compatibility:** Every new field on `zeal-protocol` structs/enums uses `#[serde(default)]`.
- **D18 security invariant:** `SetSessionBackend` and `SwitchBackend` remain privileged commands rejected from child-process descendants.
- **Windows-first (D16):** CLI detection uses `zeal_agents::process::resolve_cli` (no Unix-only `which` assumptions).
- **Copy rule (explicit user requirement):** The reasoning slider header displays only `"Reasoning"` on the left and the clean active level name (`"Off"`, `"Low"`, `"Medium"`, `"High"`, `"Extra High"`) tinted in the active thermal color on the right — **never** cost-multiplier or token-estimate text such as `· ~4× cost`.
- **Reduced motion:** Respect `state.appearance.reduced_motion` everywhere (popup bloom `1ms`, instant thumb snap, no shimmer wave or halo pulse).
- **Verification before commit:** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace`.

## Review Focus

- **Zero connected providers / zero installed CLIs:** The popup must never render empty or panic; it synthesizes a fallback entry for the active session and offers an `"Open Models & Keys"` link to Settings (tested in Task 3).
- **Switching from `XHigh` reasoning to a non-reasoning model (`openai/gpt-4o` or `Acp`):** `SetSessionBackend`/`SwitchBackend` with `None` must overwrite SQLite `reasoning_effort` to `NULL` so `openai.rs` omits `"reasoning_effort"` and never triggers HTTP 400 (tested in Tasks 1, 2, 3, 5).
- **Anthropic extended thinking when `req.max_tokens <= budget_tokens`:** Default `LlmConfig::max_tokens` is `8192`, which equals `Medium` (`8192`) and is below `High`/`XHigh`; `anthropic.rs` must auto-raise `max_tokens` to at least `budget_tokens + 4096` (tested in Task 2).
- **Model/reasoning change while a turn is actively streaming:** `CoreEngine` must reject `SetSessionBackend` while a turn is running on that session (matching `SwitchBackend`), and `GuiState` / popup UI must lock controls cleanly so active streamed blocks cannot split (tested in Tasks 1 and 5).
- **Slider drag edge conditions (pointer outside track/window, zero-width bounds, 2-stop vs 5-stop models):** `slider_fraction_from_x` must clamp to `0.0..=1.0` with no NaN/div-by-zero, and `on_mouse_up_out` must cleanly commit and end dragging (tested in Tasks 4 and 6).

---

### Task 1: Wire Protocol, SQLite Schema v10 & Core CLI Availability

**Files:**
- Modify: `crates/zeal-protocol/src/lib.rs`
- Modify: `crates/zeal-protocol/tests/protocol_roundtrip.rs`
- Modify: `crates/zeal-core/src/store.rs`
- Modify: `crates/zeal-core/src/engine.rs`
- Modify: `crates/zeal-core/src/engine/settings.rs`
- Modify: `crates/zeal-core/src/handoff.rs` (if it constructs `SessionUpdated` or calls `update_session_backend*`)
- Modify: `crates/zeal-core/tests/schema_v3.rs`, `crates/zeal-core/tests/acp_and_worktrees.rs`, `crates/zeal-core/tests/gui_backend_queries.rs`, `crates/zeal-core/tests/profile_heatmap.rs` (schema version `9` → `10`)
- Modify: `crates/zeal-tui/src/app.rs`, `crates/zeal-tui/src/lib.rs`, `crates/zeal-cli/src/main.rs`, `crates/zeal-gui/src/state.rs`, `crates/zeal-gui/src/views/mod.rs`, `crates/zeal-gui/tests/` (add new `#[serde(default)]` fields to existing struct literals/patterns so workspace compiles)

**Interfaces:**
- Produces in `zeal-protocol`:
  - `pub struct BackendAvailability { pub backend: BackendKind, #[serde(default)] pub acp_agent: Option<String>, pub available: bool }`
  - `ServerEvent::SettingsSnapshot { ..., #[serde(default)] available_backends: Vec<BackendAvailability> }`
  - `ServerEvent::SettingsReloaded { ..., #[serde(default)] available_backends: Vec<BackendAvailability> }`
  - `SessionSummary { ..., #[serde(default)] pub reasoning_effort: Option<String> }`
  - `ServerEvent::SessionUpdated { ..., #[serde(default)] reasoning_effort: Option<String> }`
  - `ClientCommand::CreateSession { ..., #[serde(default)] reasoning_effort: Option<String> }`
  - `ClientCommand::SetSessionBackend { ..., #[serde(default)] reasoning_effort: Option<String> }`
  - `ClientCommand::SwitchBackend { ..., #[serde(default)] target_reasoning_effort: Option<String> }`
- Produces in `zeal-core`:
  - `SCHEMA_VERSION = 10` with `sessions.reasoning_effort TEXT` column
  - `SessionRecord.reasoning_effort: Option<String>`
  - `EventStore::update_session_backend_full(&self, session_id: &str, backend: BackendKind, model: Option<&str>, acp_agent: Option<&str>, reasoning_effort: Option<&str>) -> Result<SessionRecord, CoreError>` (always overwrites `reasoning_effort`, clearing to `NULL` when `None`; existing `update_session_backend_with_acp` delegates with `None` or preserves current — keep existing helper delegating cleanly while `engine.rs` calls `update_session_backend_full`)
  - `EventStore::create_session_with_options(...)` (or extend `create_session_with_acp_agent` + wrapper) persisting `reasoning_effort`
  - `CoreEngine`: rejects `SetSessionBackend` while `self.active_turns` has an active turn for `session_id`; forwards `latest.reasoning_effort.clone()` into `BackendTurnRequest.effort`; probes CLI availability via `zeal_agents::process::resolve_cli` in `engine/settings.rs`.

- [ ] **Step 1: Write failing protocol and store tests**

Add round-trip tests in `crates/zeal-protocol/tests/protocol_roundtrip.rs` covering `BackendAvailability`, `SettingsSnapshot.available_backends`, `SessionSummary.reasoning_effort`, `SetSessionBackend.reasoning_effort`, `SwitchBackend.target_reasoning_effort`, and backwards-compatible deserialization of legacy JSON without those fields.

Add unit tests in `crates/zeal-core/src/store.rs` (or a new test in `crates/zeal-core/tests/gui_backend_queries.rs`):
- `reasoning_effort_persists_and_clears_to_null`: creates a session with `Some("high")`, updates via `update_session_backend_full(..., Some("xhigh"))` and verifies `SessionRecord.reasoning_effort == Some("xhigh")`, then updates with `None` and verifies `reasoning_effort == None` (not preserved).
- `set_session_backend_rejected_while_turn_running`: verifies `CoreEngine` returns `CommandOutcome::Rejected` when `SetSessionBackend` is dispatched during an active turn.
- `settings_snapshot_includes_available_backends`: verifies `GetSettings` returns `available_backends` entries for `Claude`, `Codex`, and built-in ACP presets (`agy`, `gemini`, `opencode`).

- [ ] **Step 2: Run tests to verify failure**

Run: `cargo test -p zeal-protocol -p zeal-core --test protocol_roundtrip --test gui_backend_queries`
Expected: FAIL (missing `BackendAvailability`, `reasoning_effort`, `available_backends`).

- [ ] **Step 3: Implement protocol fields in `crates/zeal-protocol/src/lib.rs`**

Add `BackendAvailability` and the `#[serde(default)]` `available_backends`, `reasoning_effort`, and `target_reasoning_effort` fields listed in Interfaces. Verify `ClientCommand::is_privileged()` still covers `SetSessionBackend` and `SwitchBackend`.

- [ ] **Step 4: Implement SQLite schema v10, `CoreEngine` busy guard, effort dispatch, and CLI availability probe in `zeal-core`**

- In `crates/zeal-core/src/store.rs`: bump `SCHEMA_VERSION` to `10`, call `ensure_column(&tx, "sessions", "reasoning_effort", "TEXT")?;`, add `reasoning_effort` to `SessionRecord` + `CREATE TABLE sessions` + all session `SELECT`/`INSERT`/`UPDATE` queries + `to_summary()`. Implement `update_session_backend_full` that overwrites `reasoning_effort` (passing `None` sets SQL `NULL`).
- In `crates/zeal-core/src/engine/settings.rs`: add `probe_available_backends(config: &ZealConfig) -> Vec<BackendAvailability>` using `zeal_agents::process::resolve_cli` for `claude`, `config.codex.binary` (default `"codex"`), `zeal_agents::builtin_acp_presets()`, and any custom `config.acp.agents` keys (deduplicated). Include `available_backends` in `SettingsState`, `SettingsSnapshot`, and `SettingsReloaded`.
- In `crates/zeal-core/src/engine.rs`:
  - Check `self.active_turns` in `ClientCommand::SetSessionBackend` and return `CommandOutcome::Rejected { reason: "cannot change model or reasoning while a turn is running".into() }` when busy.
  - Persist `reasoning_effort` in `CreateSession`, `SetSessionBackend`, and `switch_backend` (`target_reasoning_effort`), emitting it in `ServerEvent::SessionUpdated`.
  - Pass `session.reasoning_effort.clone()` / `latest.reasoning_effort.clone()` into `BackendTurnRequest.effort` (lines ~3511 and ~3978).
- Update existing struct literals/patterns across `zeal-tui`, `zeal-cli`, `zeal-gui`, and existing schema-v9 assertions in `zeal-core/tests/` to schema v10.

- [ ] **Step 5: Run workspace build & targeted tests**

Run: `cargo test -p zeal-protocol -p zeal-core -p zeal-tui -p zeal-cli`
Expected: PASS (0 failures).

- [ ] **Step 6: Commit**

```powershell
git add crates/zeal-protocol crates/zeal-core crates/zeal-tui crates/zeal-cli crates/zeal-gui
git commit -m "feat(protocol,core): persist reasoning effort (schema v10) and report CLI availability"
```

---

### Task 2: Provider Adapter Reasoning Effort & Codex Mid-Session Model Switching

**Files:**
- Modify: `crates/zeal-llm/src/anthropic.rs`
- Modify: `crates/zeal-llm/src/gemini.rs`
- Modify: `crates/zeal-llm/src/openai.rs`
- Modify: `crates/zeal-llm/src/lib.rs`
- Modify: `crates/zeal-agents/src/claude.rs`
- Modify: `crates/zeal-agents/src/codex.rs`
- Test: inline unit tests in `anthropic.rs`, `gemini.rs`, `openai.rs`, `claude.rs`, `codex.rs` (plus existing `crates/zeal-agents/tests/` contract tests)

**Interfaces:**
- Consumes: `LlmRequest.reasoning_effort: Option<String>`, `BackendTurnRequest.effort: Option<String>`, `BackendTurnRequest.model: Option<String>`
- Produces: Canonical `"off" | "low" | "medium" | "high" | "xhigh"` wire serialization across all 5 adapters:
  - Anthropic: `thinking: { type: "enabled", budget_tokens: 2048 | 8192 | 16384 | 32768 }`, bumping `max_tokens` to `max(req.max_tokens, budget_tokens + 4096)`; omitted for `None` or `"off"`.
  - Gemini:
    - `gemini-3*`: `generationConfig.thinkingConfig = { "thinkingLevel": "LOW" | "MEDIUM" | "HIGH" | "MAX", "includeThoughts": true }`; omitted for `None` or `"off"`.
    - Other Gemini (`gemini-2.5*`): `"off"` sets `thinkingConfig = { "thinkingBudget": 0 }` on flash models (omitted on pro); `"low" | "medium" | "high" | "xhigh"` sets `thinkingConfig = { "thinkingBudget": 2048 | 8192 | 16384 | 24576, "includeThoughts": true }`.
  - OpenAI: omits `"reasoning_effort"` when `None`, empty, or `"off"`; sends `"reasoning_effort": <val>` for `"low" | "medium" | "high" | "xhigh"`.
  - Claude Code CLI: omits `--effort` when `None`, empty, or `"off"`; maps `"xhigh"` → `"max"`, passes `"low" | "medium" | "high"` verbatim.
  - Codex CLI: passes `params["model"]` on `thread/start`, `thread/resume`, and `turn/start` when `req.model` is non-empty; passes `params["effort"]` on `turn/start` when `req.effort` is non-empty and not `"off"`.

- [ ] **Step 1: Write failing unit/contract tests for each adapter**

- In `crates/zeal-llm/src/anthropic.rs`: test `build_request_body` with `reasoning_effort = None`, `Some("off")` (no `thinking` key), `Some("medium")` with `max_tokens = 8192` (assert `thinking.budget_tokens == 8192` AND `max_tokens >= 12288`), and `Some("xhigh")` (assert `budget_tokens == 32768` AND `max_tokens >= 36864`).
- In `crates/zeal-llm/src/gemini.rs`: test `build_request_body` for `gemini-2.5-pro` (`high` → `thinkingBudget: 16384, includeThoughts: true`; `off` → no `thinkingConfig`), `gemini-2.5-flash` (`off` → `thinkingBudget: 0`; `low` → `thinkingBudget: 2048, includeThoughts: true`), and `gemini-3.1-pro-preview` (`xhigh` → `thinkingLevel: "MAX", includeThoughts: true`; `medium` → `thinkingLevel: "MEDIUM", includeThoughts: true`).
- In `crates/zeal-llm/src/openai.rs`: test `build_request_body` omits `reasoning_effort` for `None` and `Some("off")`, and emits `"high"` / `"xhigh"` otherwise.
- In `crates/zeal-agents/src/claude.rs`: test `build_args` omits `--effort` for `Some("off")`, maps `Some("xhigh")` to `["--effort", "max"]`, and preserves `Some("high")`.
- In `crates/zeal-agents/src/codex.rs` (or `crates/zeal-agents/tests/codex_contract.rs`): test that a resumed turn with `model: Some("gpt-5.4")` and `effort: Some("high")` sends `"model": "gpt-5.4"` on `thread/resume` and both `"model": "gpt-5.4"` and `"effort": "high"` on `turn/start`, while `effort: Some("off")` omits `"effort"`.

- [ ] **Step 2: Run tests to verify failure**

Run: `cargo test -p zeal-llm -p zeal-agents`
Expected: FAIL on the new serialization assertions.

- [ ] **Step 3: Implement provider reasoning serialization & Codex mid-session model override**

- Update `build_request_body` in `anthropic.rs`, `gemini.rs`, and `openai.rs`.
- Add cost estimates for `gemini-3`, `gpt-5.3`, `gpt-5.4`, `o4-mini` in `crates/zeal-llm/src/lib.rs` (keeping `None` for unrecognized models).
- Update `claude.rs` `--effort` mapping.
- Update `codex.rs` `thread/resume` and `turn/start` payload construction.

- [ ] **Step 4: Run tests to verify pass**

Run: `cargo test -p zeal-llm -p zeal-agents`
Expected: PASS (all existing contract tests + new tests green).

- [ ] **Step 5: Commit**

```powershell
git add crates/zeal-llm crates/zeal-agents
git commit -m "feat(llm,agents): wire reasoning effort across Anthropic, Gemini, OpenAI, Claude, and Codex"
```

---

### Task 3: Curated Model Catalog, Connected Filtering & Adaptive Clamping (`zeal-gui/src/models.rs`)

**Files:**
- Create: `crates/zeal-gui/src/models.rs`
- Modify: `crates/zeal-gui/src/lib.rs` (export `pub mod models;`)

**Interfaces:**
- Consumes: `zeal_protocol::{ApiKeySource, BackendAvailability, BackendKind, LlmProviderKind, ProviderKeyStatus}`
- Produces in `zeal_gui::models`:
  - `#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)] pub enum ProviderBrand { Anthropic, Gemini, OpenAi, ClaudeCode, Codex, Acp }`
    - `pub const fn label(self) -> &'static str`
    - `pub const fn section_title(self) -> &'static str`
    - `pub const fn logo_asset_path(self) -> &'static str`
  - `#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)] pub enum ReasoningLevel { Off, Low, Medium, High, XHigh }`
    - `pub const fn as_wire_str(self) -> &'static str`
    - `pub fn from_wire_str(s: &str) -> Option<Self>`
    - `pub const fn label(self) -> &'static str` (`"Off"`, `"Low"`, `"Medium"`, `"High"`, `"Extra High"`)
    - `pub const fn tick_label(self) -> &'static str` (`"Off"`, `"Low"`, `"Med"`, `"High"`, `"XHigh"`)
    - `pub const fn thermal_intensity(self) -> f32` (`0.0`, `0.25`, `0.50`, `0.78`, `1.0`)
  - `#[derive(Debug, Clone, PartialEq, Eq)] pub struct ModelSpec { pub id: String, pub display_name: String, pub provider: ProviderBrand, pub backend: BackendKind, pub acp_agent: Option<String>, pub supported_reasoning: Vec<ReasoningLevel>, pub default_reasoning: Option<ReasoningLevel>, pub unset_display_reasoning: Option<ReasoningLevel>, pub context_window_tokens: u64 }`
  - `#[derive(Debug, Clone, PartialEq, Eq)] pub struct ProviderGroup { pub brand: ProviderBrand, pub models: Vec<ModelSpec> }`
  - `pub fn curated_catalog(available_backends: &[BackendAvailability]) -> Vec<ModelSpec>`
  - `pub fn visible_provider_groups(provider_keys: &[ProviderKeyStatus], available_backends: &[BackendAvailability], active_backend: BackendKind, active_model: Option<&str>, active_acp_agent: Option<&str>) -> Vec<ProviderGroup>`
  - `pub fn resolve_active_model(groups: &[ProviderGroup], active_backend: BackendKind, active_model: Option<&str>, active_acp_agent: Option<&str>) -> ModelSpec`
  - `pub fn effective_reasoning_level(spec: &ModelSpec, wire_effort: Option<&str>) -> Option<ReasoningLevel>` (uses `unset_display_reasoning` when `wire_effort` is `None`, or parses & clamps when `Some`)
  - `pub fn clamp_reasoning_for_switch(target: &ModelSpec, current: Option<ReasoningLevel>) -> Option<ReasoningLevel>` (returns `None` when `target.supported_reasoning.is_empty()`, preserves `current` if supported, clamps downward when `current > max` or upward when `current < min`, or falls back to `target.default_reasoning` when `current` is `None`)
  - `pub fn has_any_connected_provider(provider_keys: &[ProviderKeyStatus], available_backends: &[BackendAvailability]) -> bool`

- [ ] **Step 1: Write failing unit tests in `crates/zeal-gui/src/models.rs`**

Test cases:
- `filters_to_connected_api_providers_and_available_clis`: only `Anthropic` key + `Codex` CLI connected → returns Anthropic + Codex groups (hides Gemini, OpenAI, ClaudeCode, ACP).
- `synthesizes_fallback_when_zero_providers_connected`: empty `provider_keys` & all `available_backends` false with active `(BackendKind::Claude, None, None)` → returns non-empty group with active fallback model and `has_any_connected_provider == false`.
- `clamps_xhigh_down_to_high_and_clears_for_gpt4o`: switching `gemini-2.5-pro` (`XHigh`) → `gemini-2.5-flash` (`[Off, Low, Medium, High]`) clamps to `Some(High)`; switching to `openai/gpt-4o` (`[]`) returns `None`; switching from `gpt-4o` (`None`) → `claude-opus-4-6` picks `default_reasoning` (`Some(Medium)`).
- `effective_reasoning_respects_unset_provider_defaults`: `wire_effort = None` on Anthropic `claude-opus-4-6` displays `Some(Off)` (matching omitted `thinking` block), while `None` on `gemini-2.5-pro` displays `Some(Medium)`, and `Some("high")` overrides both.
- `dynamic_acp_agents_appear_when_available`: available `agy` + custom `"my-agent"` appear under `ProviderBrand::Acp` with empty `supported_reasoning`.

- [ ] **Step 2: Run tests to verify failure**

Run: `cargo test -p zeal-gui models::tests`
Expected: FAIL (module not yet implemented).

- [ ] **Step 3: Implement `crates/zeal-gui/src/models.rs` and export in `crates/zeal-gui/src/lib.rs`**

Implement all types, curated models from Spec §5.4 (Anthropic Opus 4.6 / Sonnet 4.6 / Haiku 4.5; Gemini 3.1 Pro / 2.5 Pro / 2.5 Flash; OpenAI GPT-5.4 / GPT-5.3 Codex / o4-mini / GPT-4o; Claude Code CLI; Codex CLI; dynamic ACP entries), filtering, active-model matching (handling both bare `"claude-sonnet-4-6"` and prefixed `"anthropic/claude-sonnet-4-6"` cleanly), fallback synthesis, and clamping helpers.

- [ ] **Step 4: Run tests to verify pass**

Run: `cargo test -p zeal-gui models::tests`
Expected: PASS.

- [ ] **Step 5: Commit**

```powershell
git add crates/zeal-gui/src/models.rs crates/zeal-gui/src/lib.rs
git commit -m "feat(gui): add curated model catalog, connected provider filtering, and reasoning clamping"
```

---

### Task 4: Provider SVG Logos & Thermal Reasoning Slider Geometry/Color Helpers

**Files:**
- Modify: `crates/zeal-gui/src/icons.rs`
- Modify: `crates/zeal-gui/src/anim.rs`

**Interfaces:**
- Consumes: `crate::models::{ProviderBrand, ReasoningLevel}`, `crate::theme::{ThemeMode, ThemeTokens}`
- Produces in `zeal_gui::icons`:
  - `LucideAssets::load` resolves `"providers/anthropic.svg"`, `"providers/gemini.svg"`, `"providers/openai.svg"`, `"providers/claude.svg"`, `"providers/codex.svg"`, `"providers/acp.svg"` (crisp `viewBox="0 0 24 24"`, `currentColor` SVGs) before Lucide fallback.
  - `pub fn provider_logo(brand: ProviderBrand, size_px: f32, color: u32) -> Svg`
  - `pub fn provider_brand_color(brand: ProviderBrand, mode: ThemeMode) -> u32`
- Produces in `zeal_gui::anim`:
  - `pub const MODEL_POPUP_DURATION: Duration = Duration::from_millis(180);`
  - `pub const REASONING_THUMB_DURATION: Duration = Duration::from_millis(160);`
  - `pub const THERMAL_SHIMMER_PERIOD_SECS: f32 = 2.2;`
  - `pub fn lerp_packed_rgba(a: u32, b: u32, t: f32) -> u32`
  - `pub fn thermal_reasoning_color(level: ReasoningLevel, mode: ThemeMode, tokens: &ThemeTokens) -> u32`
  - `pub fn thermal_color_at_fraction(stops: &[ReasoningLevel], fraction: f32, mode: ThemeMode, tokens: &ThemeTokens) -> u32`
  - `pub fn thermal_halo_params(intensity: f32, shimmer_phase: f32, reduced_motion: bool) -> (f32, f32)` (returns `(radius_px, alpha)` scaling from `(0.0, 0.0)` at `Off` up to `(16.0, ~0.34)` with gentle breathing at `XHigh`)
  - `pub fn slider_fraction_from_x(pointer_x: f32, track_left: f32, track_width: f32, inset_px: f32) -> f32` (clamped `0.0..=1.0`, zero-width safe, never NaN)
  - `pub fn nearest_stop_index(fraction: f32, stop_count: usize) -> usize`
  - `pub fn stop_fraction(index: usize, stop_count: usize) -> f32`

- [ ] **Step 1: Write failing unit tests in `icons.rs` and `anim.rs`**

- In `crates/zeal-gui/src/icons.rs`: test `loads_all_provider_brand_logos` verifying `LucideAssets.load(brand.logo_asset_path())` returns `Some(bytes)` containing `<svg` and `viewBox` for all 6 `ProviderBrand` variants, and `provider_brand_color` returns non-zero opaque RGBA in both `ThemeMode::Dark` and `ThemeMode::Light`.
- In `crates/zeal-gui/src/anim.rs`:
  - `thermal_colors_progress_across_levels_in_dark_and_light`: verifies distinct packed colors for `Off`, `Low`, `Medium`, `High`, `XHigh` and smooth midpoint blending via `thermal_color_at_fraction`.
  - `thermal_halo_scales_with_intensity_and_respects_reduced_motion`: `Off` → `(0.0, 0.0)`, `XHigh` radius > `High` radius > `Medium` radius, and `reduced_motion == true` gives identical output across different `shimmer_phase` values.
  - `slider_fraction_and_snap_handle_edges_and_degenerate_bounds`: tests `track_width <= 0.0`, `track_width <= 2 * inset_px`, pointer left of track (`0.0`), right of track (`1.0`), midpoint on 2-stop, 3-stop, 4-stop, and 5-stop arrays.

- [ ] **Step 2: Run tests to verify failure**

Run: `cargo test -p zeal-gui icons::tests anim::tests`
Expected: FAIL (missing SVG assets and helper functions).

- [ ] **Step 3: Implement embedded provider SVGs in `icons.rs` and thermal math helpers in `anim.rs`**

Author clean, crisp geometric `24×24` SVG strings in `icons.rs` using `fill="currentColor"` / `stroke="currentColor"` (distinct marks for Anthropic, Gemini 4-point star, OpenAI blossom, Claude starburst, Codex hex-terminal, ACP connected nodes). Implement `provider_logo`, `provider_brand_color`, and all thermal/geometry helpers in `anim.rs`.

- [ ] **Step 4: Run tests to verify pass**

Run: `cargo test -p zeal-gui icons::tests anim::tests`
Expected: PASS.

- [ ] **Step 5: Commit**

```powershell
git add crates/zeal-gui/src/icons.rs crates/zeal-gui/src/anim.rs
git commit -m "feat(gui): embed provider SVG logos and thermal reasoning slider math"
```

---

### Task 5: GUI State Wiring for Model Selector, Reasoning Effort & Handoff

**Files:**
- Modify: `crates/zeal-gui/src/state.rs`
- Modify: `crates/zeal-gui/src/settings_model.rs` (if `available_backends` is also stored or forwarded)
- Modify: `crates/zeal-gui/src/views/mod.rs` (handoff palette action forwarding clamped effort; opening/closing `model_menu_open`)
- Test: `crates/zeal-gui/tests/mission_control_state.rs` (and/or unit tests in `crates/zeal-gui/src/state.rs`)

**Interfaces:**
- Consumes: `crate::models::*`, `zeal_protocol::{BackendAvailability, ServerEvent, SessionSummary}`
- Produces on `GuiState`:
  - `pub model_menu_open: bool`
  - `pub reasoning_effort: Option<String>`
  - `pub available_backends: Vec<BackendAvailability>`
  - `pub fn visible_model_groups(&self) -> Vec<ProviderGroup>`
  - `pub fn active_model_spec(&self) -> ModelSpec`
  - `pub fn active_reasoning_level(&self) -> Option<ReasoningLevel>`
  - `pub fn sync_context_window_for_active_model(&mut self)` (updates `context_gauge.window_tokens` from `active_model_spec().context_window_tokens`)
  - Closes `model_menu_open` whenever `autonomy_menu_open` is closed (session switch, search open, settings open, palette open, `Escape`).

- [ ] **Step 1: Write failing headless state tests in `crates/zeal-gui/tests/mission_control_state.rs`**

Test cases:
- `settings_snapshot_hydrates_available_backends_and_model_groups`: applying `SettingsSnapshot` with Anthropic key + Codex CLI available exposes Anthropic + Codex in `state.visible_model_groups()`.
- `session_updated_syncs_reasoning_effort_and_context_window`: applying `SessionUpdated` with `Native` + `gemini/gemini-2.5-pro` + `Some("high")` sets `state.active_reasoning_level() == Some(ReasoningLevel::High)` and `state.context_gauge.window_tokens == 1_000_000`; switching to `openai/gpt-4o` + `None` sets `active_reasoning_level() == None` and `window_tokens == 128_000`.
- `model_menu_closes_on_overlay_transitions`: opening search, settings, or selecting another session closes `state.model_menu_open`.

- [ ] **Step 2: Run tests to verify failure**

Run: `cargo test -p zeal-gui --test mission_control_state`
Expected: FAIL (missing `model_menu_open`, `reasoning_effort`, `available_backends`, helper methods).

- [ ] **Step 3: Implement `GuiState` fields, event handling, and handoff effort forwarding**

- Add `model_menu_open`, `reasoning_effort`, and `available_backends` to `GuiState` (`Default`/`new`).
- Hydrate `available_backends` in `ServerEvent::SettingsSnapshot` and `ServerEvent::SettingsReloaded`.
- Hydrate `reasoning_effort` in `ServerEvent::SessionUpdated` and when syncing from `SessionSummary` (`SessionList` / `select_session`), and call `self.sync_context_window_for_active_model()`.
- Clear `model_menu_open = false` alongside every place `autonomy_menu_open = false` is set.
- Update `PaletteAction::SwitchBackendHandoff` handler in `crates/zeal-gui/src/views/mod.rs` to forward the clamped reasoning effort for the target backend.

- [ ] **Step 4: Run tests to verify pass**

Run: `cargo test -p zeal-gui --test mission_control_state`
Expected: PASS.

- [ ] **Step 5: Commit**

```powershell
git add crates/zeal-gui/src/state.rs crates/zeal-gui/src/views/mod.rs crates/zeal-gui/tests/mission_control_state.rs
git commit -m "feat(gui): wire model selector state, reasoning effort sync, and context window sizing"
```

---

### Task 6: Animated Blooming Model Selector Popup & Interactive Thermal Drag Bar UI

**Files:**
- Modify: `crates/zeal-gui/src/views/composer.rs`
- Modify: `crates/zeal-gui/src/views/mod.rs`

**Interfaces:**
- Consumes: `crate::models::*`, `crate::icons::{provider_logo, provider_brand_color}`, `crate::anim::*`, `GuiState::{model_menu_open, reasoning_effort, visible_model_groups, active_model_spec, active_reasoning_level}`
- Produces on `ZealGuiApp`:
  - `reasoning_thumb_anim: SmoothValue`
  - `pub(crate) reasoning_thumb_fraction: f32`
  - `pub(crate) reasoning_dragging: bool`
  - `pub(crate) reasoning_drag_fraction: Option<f32>`
  - `pub(crate) reasoning_drag_preview_level: Option<ReasoningLevel>`
  - `pub(crate) reasoning_slider_bounds: Rc<RefCell<Option<Bounds<Pixels>>>>`
  - `pub(crate) thermal_shimmer_origin: Instant`
  - `pub(crate) fn select_model_spec(&mut self, spec: &ModelSpec, cx: &mut Context<Self>)`
  - `pub(crate) fn commit_reasoning_level(&mut self, level: Option<ReasoningLevel>, cx: &mut Context<Self>)`
  - `pub(crate) fn update_reasoning_drag(&mut self, pointer_x: Pixels, cx: &mut Context<Self>)`
  - `pub(crate) fn finish_reasoning_drag(&mut self, cx: &mut Context<Self>)`
- Produces in `views/composer.rs`:
  - Interactive `model-selector-btn` pill (provider logo + model display name + optional thermal dot & short level + chevron)
  - `render_model_popover` (seamless upward blooming animation, scrollable provider-grouped model list with SVG headers & hairline dividers, empty-connected fallback link to `SettingsSection::Models`, streaming lock banner, and bottom-docked custom `canvas` thermal reasoning drag bar + clickable stop labels).

- [ ] **Step 1: Wire drag state, animation frames, dismissal, and command dispatch in `crates/zeal-gui/src/views/mod.rs`**

- Add the slider animation/drag fields to `ZealGuiApp` (`new` initializes `reasoning_thumb_anim` with `REASONING_THUMB_DURATION`, `thermal_shimmer_origin = Instant::now()`).
- In `render`:
  - Target `reasoning_thumb_anim` toward the active stop fraction (unless actively dragging, in which case `reasoning_thumb_fraction` follows `reasoning_drag_fraction`).
  - Include `self.reasoning_thumb_anim.is_animating(now)` AND `(self.state.model_menu_open && !reduced_motion && active_level >= High)` in `any_animating` / `window.request_animation_frame()` (and wake the poller at `ACTIVE_TICK_TIMEOUT` only when needed so CPU stays idle when closed).
  - Dismiss `model_menu_open` (and cancel drag) on outside `on_mouse_down` and `Escape` in `on_key_down`.
  - In window-level `on_mouse_move`: if `app.reasoning_dragging`, if `!ev.dragging()` finish drag, else call `app.update_reasoning_drag(ev.position.x, cx)`.
  - In window-level `on_mouse_up` AND `on_mouse_up_out` (Left): if `app.reasoning_dragging`, call `app.finish_reasoning_drag(cx)`.
- Implement `select_model_spec`:
  - Guard `if self.state.streaming { return; }`.
  - If the clicked `spec` is already active, close `model_menu_open` and return.
  - Otherwise compute `clamped = clamp_reasoning_for_switch(spec, self.state.active_reasoning_level())`, update optimistic `state` fields (`active_backend`, `model`, `acp_agent`, `reasoning_effort`, `sync_context_window_for_active_model`), animate `reasoning_thumb_anim` to the new stop fraction, and dispatch `ClientCommand::SwitchBackend` (if backend changed and session has chat blocks) or `ClientCommand::SetSessionBackend` (otherwise). Keep `model_menu_open = true` so the user can immediately adjust the adapted slider.
- Implement `commit_reasoning_level`:
  - Guard `if self.state.streaming { return; }`.
  - Optimistically update `state.reasoning_effort` and send `ClientCommand::SetSessionBackend` with current `(active_backend, model, acp_agent)` and the new `reasoning_effort`.
  - Also pass `reasoning_effort` when creating a new session on first prompt submit in `submit_composer` / `CreateSession`.

- [ ] **Step 2: Build the interactive chat-pane pill, blooming popup, and custom `canvas` thermal drag bar in `crates/zeal-gui/src/views/composer.rs`**

- Replace the static `{} · {model_label}` div with clickable `id("model-selector-btn")`:
  - Provider logo (`provider_logo(active_spec.provider, 13.0, brand_color)`)
  - Model display name (`active_spec.display_name`)
  - When `active_reasoning` is `Some(lvl)` and `lvl != ReasoningLevel::Off`: subtle `·`, `6px` thermal-colored circular dot, and `lvl.tick_label()` in muted/secondary text
  - `Icon::ChevronUp` when open, `Icon::ChevronDown` when closed
  - `on_mouse_down(Left)`: `cx.stop_propagation()`, toggle `model_menu_open`, close `autonomy_menu_open` / `slash_open` / `mention_suggestions`.
- Render `render_model_popover` when `state.model_menu_open` (painted last alongside `autonomy_popover` so it floats cleanly above the composer):
  - `with_animation("model-popover-enter", Animation::new(dur).with_easing(ease_out_cubic), ...)` blooming upward smoothly from the button (`bottom` sliding from `24px` → `36px`, opacity `0.0 → 1.0`).
  - Scrollable list (`max_h(px(280.0))`, `overflow_y_scroll()`): for each `ProviderGroup`, render hairline divider (after first group), provider header row (`provider_logo(group.brand, 12.0, brand_color)` + uppercase tracked `group.brand.section_title()`), and clickable model rows with `Icon::Check` on the active model.
  - If `!has_any_connected_provider(...)`: render subtle hint row with clickable `"Open Models & Keys"` pill calling `app.open_settings_section(SettingsSection::Models, cx)`.
  - If `state.streaming`: render muted lock hint `"Wait for current turn to finish"` and disable row/slider clicks.
  - Bottom-docked thermal reasoning section (separated by `border_t_1` hairline):
    - Header row: `"Reasoning"` on left; active/preview `ReasoningLevel::label()` tinted in the active thermal color on right (**no cost/token multiplier text**).
    - If `supported_reasoning.len() < 2`: show `"Standard"` on the right with no drag track.
    - Otherwise: custom GPUI `canvas` (`h(px(28.0))`, `cursor_ew_resize` / `cursor_pointer`, recording `bounds` into `app.reasoning_slider_bounds`):
      1. `4px` rounded neutral base track (`tokens.bg_pill`)
      2. Multi-segment smooth thermal gradient fill from left detent to thumb X
      3. Sweeping translucent shimmer band along the active fill when at `High`/`XHigh` and `!reduced_motion`
      4. `5px` detent circles at every stop
      5. Soft concentric thermal halo behind the thumb (radius & alpha from `thermal_halo_params`)
      6. Crisp `12px` (`14px` when dragging) orb thumb with `2px` active thermal ring
    - Stop labels row directly below the track (`justify_between`, `px(6px)`): clickable `tick_label()` pills highlighting the active stop in primary/thermal text.

- [ ] **Step 3: Full workspace verification (`fmt`, `clippy`, `test`)**

Run:
```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```
Expected: 0 warnings, 0 failures across the entire workspace.

- [ ] **Step 4: Commit**

```powershell
git add crates/zeal-gui/src/views/composer.rs crates/zeal-gui/src/views/mod.rs
git commit -m "feat(gui): add animated blooming model selector popup and thermal reasoning slider"
```

---

## Self-Review Notes

- **Spec coverage:** Every section (§5.1 protocol, §5.2 SQLite v10 & CLI availability & busy guard, §5.3 all 5 provider adapters + Codex mid-session model override, §5.4 curated catalog + filtering + fallback + clamping + context window sync, §5.5 6 embedded provider SVGs, §5.6 chat-pane pill + blooming popup + thermal canvas drag bar with zero cost-multiplier copy) maps cleanly to Tasks 1–6.
- **Type consistency:** `BackendAvailability`, `ProviderBrand`, `ReasoningLevel`, `ModelSpec`, `ProviderGroup`, `update_session_backend_full`, `clamp_reasoning_for_switch`, `effective_reasoning_level`, `thermal_reasoning_color`, `thermal_color_at_fraction`, `thermal_halo_params`, `slider_fraction_from_x`, and `nearest_stop_index` share identical names and signatures across all task Interfaces blocks.
- **Review Focus coverage:** All 5 failure modes have explicit tests pinned to their owning tasks.
