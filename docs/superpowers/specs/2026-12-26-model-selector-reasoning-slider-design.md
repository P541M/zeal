# Model Selector Popup & Adaptive Reasoning Slider Design

**Date:** 2026-12-26
**Branch / Worktree:** `fix/gui-polish-2` (`.worktrees/gui-polish-2`)
**Status:** Draft (pending review)

---

## 1. Intent & Why

Today the composer bar in `zeal-gui` shows a static, non-interactive `backend · model` pill (for example `claude · default`), and `zeal-core` hardcodes `effort: None` on every turn. Switching models or controlling how hard a model thinks requires editing `config.toml` or CLI flags instead of interacting naturally inside the chat workspace.

This work turns that pill into Zeal's primary model & reasoning control:
- An animated, origin-anchored popup that blooms smoothly upward from the chat-pane pill, showing all available models grouped by connected provider with crisp vector provider logos (displayed both in the popup and on the chat-pane pill once selected).
- A docked, smoothly draggable, model-adaptive **thermal reasoning bar** at the bottom of the popup whose detent stops adapt to each model's supported reasoning levels and whose color + subtle glow/shimmer intensity visually signal higher token/compute usage as the user drags higher.
- End-to-end persistence and backend wiring so every selected model and reasoning level takes real effect across direct API providers (Anthropic, OpenAI, Gemini) and external CLIs (Claude Code, Codex, ACP) and survives restarts.

---

## 2. Goals, Non-Goals, and Anti-Goals

### Goals
- **Sleek, minimal Zeal aesthetic:** Crisp hairline borders, opaque elevated popover surface (`tokens.popover_bg()`), balanced dark & light theme support, and restrained motion that respects `appearance.reduced_motion`.
- **Seamless blooming popup:** Opens upward directly from the composer selector pill with an ease-out origin expansion and opacity transition, dismissing cleanly on outside click or `Escape`.
- **Connected-only provider grouping:** Show models grouped under their provider name (e.g., Anthropic, Gemini, OpenAI, Claude Code, Codex, ACP) filtered to providers that have a configured API key/env var or an installed CLI executable.
- **Provider logos everywhere:** Render crisp custom SVG logos for each provider inside popup group headers and inside the selected chat-pane pill.
- **Adaptive thermal reasoning drag bar:** Support continuous pointer dragging plus click-to-jump across the active model's exact supported reasoning stops, with spring-smoothed thumb motion and a progressive thermal color/glow/shimmer ramp communicating higher token usage visually.
- **End-to-end reasoning persistence & execution:** Store `reasoning_effort` per session in SQLite (schema v10), sync it over `zeal-protocol`, and serialize it to Anthropic, OpenAI, Gemini, Claude Code CLI, and Codex CLI.

### Non-Goals
- Live HTTP `/v1/models` fetching from provider APIs (deferred; curated catalog + CLI detection keeps popup open instant and guarantees exact reasoning-stop metadata).
- Custom user-edited model catalogs in `config.toml` UI (existing `default_model` input in Settings remains intact; any unrecognized active model ID renders cleanly as a synthesized fallback row).
- Per-message reasoning overrides (reasoning effort is session-scoped and applies to subsequent turns).

### Anti-Goals
- **No cost-multiplier or token-estimate text in the slider label.** The user explicitly rejected text cues like `· ~4× cost`. The header shows only `"Reasoning"` on the left and the clean level name (e.g., `"High"`, `"Extra High"`) tinted in the active thermal color on the right; higher compute/token usage is communicated purely through the slider's color progression, glow halo, and subtle animated shimmer.
- **No neon/arcade visual clutter.** High/Extra High thermal effects must feel refined (like an Apple/Linear/Zed instrument control), never garish or distracting.
- **No empty dead-end popup.** Even if zero API keys and zero CLIs are detected, the popup still displays the current active backend/model plus a clean link to open **Settings → Models & Keys**.

---

## 3. Constraints

- **Crate boundaries (`AGENTS.md`):**
  - `zeal-protocol`: Wire structs/enums only (`#[serde(default)]` on all new fields for wire compatibility).
  - `zeal-llm` & `zeal-agents`: Only depend on `zeal-protocol`, `zeal-process`, `zeal-sandbox`.
  - `zeal-core`: Session persistence (SQLite schema v10), CLI availability probing, turn dispatch. Never depends on `zeal-gui`.
  - `zeal-gui`: Thin GPUI client; all catalog filtering, clamping, and slider geometry/color logic lives in pure headless-testable modules (CI runs without a GPU).
- **Security (D18):** `SetSessionBackend` and `SwitchBackend` remain privileged daemon commands; no new unauthenticated commands are introduced.
- **Safety & Quality:** No `.unwrap()`/`.expect()` in library code outside tests; must pass `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace`.
- **Windows-first (D16):** CLI detection uses `zeal_agents::process::resolve_cli` (which handles Windows `.exe`/`.cmd`/`.bat` PATHEXT resolution cleanly).

---

## 4. Approaches Considered

1. **Approach A — Full End-to-End Wiring + Instant Curated Catalog (Chosen):**
   - `zeal-core` probes installed CLI/ACP binaries alongside `provider_keys` in `SettingsSnapshot` / `SettingsReloaded`, so `zeal-gui` has complete connected-provider state before the user ever clicks the pill (zero open latency).
   - A curated catalog defines provider groups, logos, and per-model reasoning stops.
   - `reasoning_effort` is persisted in SQLite (schema v10), carried on `zeal-protocol` session commands/events, and serialized by every provider adapter.
   - *Why chosen:* Instant zero-jank UI, strict adherence to Zeal's headless-core design, and real end-to-end reasoning control across every backend.
2. **Approach B — GUI-Only Visual Pass First (Rejected):**
   - Smaller diff restricted to `zeal-gui`, but dragging the reasoning slider would not affect LLM requests or persist across restarts until wired later.
3. **Approach C — On-Demand `ListModels` Daemon RPC (Rejected):**
   - Adds an async IPC round-trip whenever the popup opens, risking pop-in latency unless cached locally in GUI anyway.

---

## 5. Architecture & Detailed Design

### 5.1 Wire Protocol (`zeal-protocol`)

1. **CLI / Backend availability snapshot:**
   Add a lightweight wire struct:
   ```rust
   #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
   pub struct BackendAvailability {
       pub backend: BackendKind,
       #[serde(default)]
       pub acp_agent: Option<String>,
       pub available: bool,
   }
   ```
   Attach `#[serde(default)] pub available_backends: Vec<BackendAvailability>` to:
   - `ServerEvent::SettingsSnapshot`
   - `ServerEvent::SettingsReloaded`

2. **Session reasoning effort:**
   Canonical wire values (lowercase strings, or `None` for "no explicit override / provider default"): `"off"`, `"low"`, `"medium"`, `"high"`, `"xhigh"`.
   Attach `#[serde(default)] pub reasoning_effort: Option<String>` to:
   - `SessionSummary`
   - `ServerEvent::SessionUpdated`
   - `ClientCommand::CreateSession`
   - `ClientCommand::SetSessionBackend`
   - `ClientCommand::SwitchBackend` (named `target_reasoning_effort: Option<String>` to match `target_backend`/`target_model`/`target_acp_agent`).
   - **Overwrite semantics (design call):** On `SetSessionBackend` and `SwitchBackend`, `reasoning_effort` / `target_reasoning_effort` always overwrites the session's stored `reasoning_effort` column (`None` clears it to `NULL`). This ensures switching to a non-reasoning model like `openai/gpt-4o` or `Acp` clears any previous `"high"` value and never sends an invalid `reasoning_effort` payload. Existing GUI handoff callers (`PaletteAction::SwitchBackendHandoff`) explicitly forward the clamped effort.

### 5.2 Persistence & Core Engine (`zeal-core`)

1. **SQLite Schema v10 (`crates/zeal-core/src/store.rs`):**
   - Bump `SCHEMA_VERSION` from `9` to `10`.
   - Add `ensure_column(&tx, "sessions", "reasoning_effort", "TEXT")?;`.
   - Add `pub reasoning_effort: Option<String>` to `SessionRecord`.
   - Update `sessions` SELECT/INSERT/UPDATE queries, `create_session_with_options`, `update_session_backend_with_acp` (or add `reasoning_effort: Option<&str>` parameter / helper), and `SessionRecord::to_summary()`.
   - Update existing schema version test assertions (`schema_v3.rs`, `acp_and_worktrees.rs`, `gui_backend_queries.rs`, `profile_heatmap.rs`).

2. **CLI Availability Probing (`crates/zeal-core/src/engine/settings.rs`):**
   - Inside `build_settings_state` / `get_settings` (running in `spawn_blocking`), probe installed binaries via `zeal_agents::process::resolve_cli`:
     - `BackendKind::Claude` (`"claude"` or configured binary)
     - `BackendKind::Codex` (`config.codex.binary` or `"codex"`)
     - Built-in ACP presets (`zeal_agents::builtin_acp_presets()`: `agy`, `gemini`, `opencode`) plus any custom `[acp.agents.<name>]` entries from `config.acp.agents`.
   - Return them as `available_backends: Vec<BackendAvailability>` on `SettingsSnapshot` and `SettingsReloaded`.

3. **Dispatching Effort on Turns (`crates/zeal-core/src/engine.rs`):**
   - Pass `latest.reasoning_effort.clone()` into `BackendTurnRequest.effort` (replacing hardcoded `effort: None` in turn execution).
   - When `SetSessionBackend` runs while a turn is actively running on that session, reject it cleanly (matching `SwitchBackend`'s existing busy guard) so mid-turn `SessionUpdated` events cannot split active streaming output.
   - When `SetSessionBackend` or `SwitchBackend` runs on an idle session, persist `reasoning_effort` (overwriting to `NULL` when `None`) and include it in the emitted `ServerEvent::SessionUpdated`.
   - Update `handoff.rs` / `switch_backend` to apply `target_reasoning_effort` directly.

### 5.3 Provider Adapter Wiring (`zeal-llm` & `zeal-agents`)

Every backend translates the canonical `reasoning_effort` string (`"off" | "low" | "medium" | "high" | "xhigh"`):

| Provider / Adapter | File | Wire Mapping |
|---|---|---|
| **OpenAI (Direct API)** | `crates/zeal-llm/src/openai.rs` | `"off"` → omit field; `"low" \| "medium" \| "high" \| "xhigh"` → `"reasoning_effort": <value>` (already wired, just skip `"off"`). |
| **Anthropic (Direct API)** | `crates/zeal-llm/src/anthropic.rs` | `"off"` → omit `thinking`; `"low"` → `budget_tokens: 2048`, `"medium"` → `8192`, `"high"` → `16384`, `"xhigh"` → `32768` under `"thinking": { "type": "enabled", "budget_tokens": N }`. Automatically raise `body["max_tokens"]` to at least `budget_tokens + 4096` when `req.max_tokens <= budget_tokens` so Anthropic never rejects the request with HTTP 400. |
| **Google Gemini (Direct API)** | `crates/zeal-llm/src/gemini.rs` | For `gemini-3*` models: `generationConfig.thinkingConfig = { "thinkingLevel": "LOW" \| "MEDIUM" \| "HIGH" \| "MAX", "includeThoughts": true }` (omitted or `"MINIMAL"` for `"off"`). For `gemini-2.5*` and other Gemini models: `generationConfig.thinkingConfig = { "thinkingBudget": N, "includeThoughts": true }` (`"off"` → `0` on Flash / omitted on Pro; `"low"` → `2048`, `"medium"` → `8192`, `"high"` → `16384`, `"xhigh"` → `24576`). |
| **Claude Code CLI** | `crates/zeal-agents/src/claude.rs` | `"off"` → omit `--effort`; `"low" \| "medium" \| "high"` → `--effort <val>`; `"xhigh"` → `--effort max`. |
| **Codex CLI** | `crates/zeal-agents/src/codex.rs` | Pass `params["model"]` on `thread/start`, `thread/resume`, and `turn/start` when `req.model` is non-empty so mid-session Codex model switches take effect without resetting the thread. For `req.effort`: `"off"` → omit; `"low" \| "medium" \| "high" \| "xhigh"` → set `params["effort"] = json!(val)` in `turn/start`. |
| **ACP Agents** | `crates/zeal-agents/src/acp.rs` | No extra flag (ACP agents control reasoning internally). |

Also update `estimate_anthropic_cost_micros` in `crates/zeal-llm/src/lib.rs` to recognize newer model prefixes (`gemini-3`, `gpt-5.3`, `gpt-5.4`, `o4-mini`) where pricing is known, keeping `None` for unknown models.

### 5.4 Curated Model Catalog & Adaptive Capabilities (`crates/zeal-gui/src/models.rs`)

Create a pure, headless-testable module `crates/zeal-gui/src/models.rs`:

- **`ProviderBrand` enum:**
  - `Anthropic` — label `"Anthropic"`, logo `"providers/anthropic.svg"`
  - `Gemini` — label `"Gemini"`, logo `"providers/gemini.svg"`
  - `OpenAi` — label `"OpenAI"`, logo `"providers/openai.svg"`
  - `ClaudeCode` — label `"Claude Code"`, logo `"providers/claude.svg"`
  - `Codex` — label `"Codex"`, logo `"providers/codex.svg"`
  - `Acp` — label `"ACP"`, logo `"providers/acp.svg"`

- **`ReasoningLevel` enum:**
  - `Off` (`"off"`, label `"Off"`, tick `"Off"`)
  - `Low` (`"low"`, label `"Low"`, tick `"Low"`)
  - `Medium` (`"medium"`, label `"Medium"`, tick `"Med"`)
  - `High` (`"high"`, label `"High"`, tick `"High"`)
  - `XHigh` (`"xhigh"`, label `"Extra High"`, tick `"XHigh"`)

- **`ModelSpec` struct:**
  - `id: String` — wire model identifier (`"anthropic/claude-opus-4-6"`, `"gemini/gemini-2.5-pro"`, `"claude-sonnet-4-6"`, etc.)
  - `display_name: String` — sleek UI label (e.g., `"Claude Opus 4.6"`, `"Gemini 2.5 Pro"`, `"GPT-5.4"`)
  - `provider: ProviderBrand`
  - `backend: BackendKind`
  - `acp_agent: Option<String>`
  - `supported_reasoning: Vec<ReasoningLevel>` (ordered ascending; empty means no configurable reasoning slider)
  - `default_reasoning: Option<ReasoningLevel>` — level eagerly sent over the wire when the user picks this model from the popup (or starts a new GUI session with it) when no compatible level is active.
  - `unset_display_reasoning: Option<ReasoningLevel>` — level displayed in the UI if an existing/migrated session arrives with `reasoning_effort: None` (so UI never lies about runtime behavior: e.g., `Some(Off)` for Anthropic direct API where omitting `thinking` disables extended thinking, `Some(Medium)` for OpenAI/Gemini Pro/Claude Code/Codex, `Some(Low)` for Gemini Flash, `None` for non-reasoning models).
  - `context_window_tokens: u64`

- **Initial curated catalog:**
  - **Anthropic (Direct API — `BackendKind::Native`):**
    - `anthropic/claude-opus-4-6` — `"Claude Opus 4.6"` — `[Off, Low, Medium, High, XHigh]`, default `Medium`, 200k
    - `anthropic/claude-sonnet-4-6` — `"Claude Sonnet 4.6"` — `[Off, Low, Medium, High]`, default `Medium`, 200k
    - `anthropic/claude-haiku-4-5` — `"Claude Haiku 4.5"` — `[Off, Low, Medium, High]`, default `Off`, 200k
  - **Gemini (Direct API — `BackendKind::Native`):**
    - `gemini/gemini-3.1-pro-preview` — `"Gemini 3.1 Pro"` — `[Low, Medium, High, XHigh]`, default `Medium`, 1M
    - `gemini/gemini-2.5-pro` — `"Gemini 2.5 Pro"` — `[Low, Medium, High, XHigh]`, default `Medium`, 1M
    - `gemini/gemini-2.5-flash` — `"Gemini 2.5 Flash"` — `[Off, Low, Medium, High]`, default `Low`, 1M
  - **OpenAI (Direct API — `BackendKind::Native`):**
    - `openai/gpt-5.4` — `"GPT-5.4"` — `[Low, Medium, High, XHigh]`, default `Medium`, 200k
    - `openai/gpt-5.3-codex` — `"GPT-5.3 Codex"` — `[Low, Medium, High, XHigh]`, default `Medium`, 200k
    - `openai/o4-mini` — `"o4-mini"` — `[Low, Medium, High]`, default `Medium`, 200k
    - `openai/gpt-4o` — `"GPT-4o"` — `[]`, default `None`, 128k
  - **Claude Code (CLI — `BackendKind::Claude`):**
    - `""` — `"Claude (default)"` — provider default row (always first; `default_reasoning: None`, `unset_display_reasoning: None`, `context_window_tokens: 0`; `supported_reasoning` is the intersection of curated Claude stops)
    - `claude-opus-4-6` — `"Claude Opus 4.6"` — `[Low, Medium, High, XHigh]`, default `Medium`, 200k
    - `claude-sonnet-4-6` — `"Claude Sonnet 4.6"` — `[Low, Medium, High]`, default `Medium`, 200k
    - `claude-haiku-4-5` — `"Claude Haiku 4.5"` — `[Off, Low, Medium]`, default `Off`, 200k
  - **Codex (CLI — `BackendKind::Codex`):**
    - `""` — `"Codex (default)"` — provider default row (always first; `default_reasoning: None`, `unset_display_reasoning: None`, `context_window_tokens: 0`; `supported_reasoning` is the intersection of curated Codex stops)
    - `gpt-5.3-codex` — `"GPT-5.3 Codex"` — `[Low, Medium, High, XHigh]`, default `Medium`, 200k
    - `gpt-5.4` — `"GPT-5.4"` — `[Low, Medium, High, XHigh]`, default `Medium`, 200k
    - `o4-mini` — `"o4-mini"` — `[Low, Medium, High]`, default `Medium`, 200k
  - **ACP Agents (`BackendKind::Acp`):**
    - Dynamically built from `available_backends` where `backend == BackendKind::Acp && available`: e.g., `"Antigravity (agy)"`, `"Gemini CLI"`, `"OpenCode"`, or custom agent name; `supported_reasoning: []`.

- **Filtering & Fallback Rules:**
  - Direct API groups (`Anthropic`, `Gemini`, `OpenAi`) are included iff `provider_keys` has `source != ApiKeySource::None` for that `LlmProviderKind`.
  - CLI/ACP groups are included iff `available_backends` reports `available == true`.
  - **Active-session fallback:** If the session's current `(active_backend, model, acp_agent)` does not match any visible connected entry (for example, a fresh workspace before any API keys or CLIs are set, or a custom model ID from `config.toml`), resolve its `ProviderBrand` (using `infer_provider_from_model` for `Native`, or backend kind for CLI/ACP) and synthesize a visible entry marked active (`context_window_tokens: 0`). **No fallback may ever come from list order**: an unset model (`None`) always resolves to the provider default row (`id: ""`), never the first catalog entry.
  - **Adaptive clamping & wire emission (`reasoning_for_selection` / `clamp_reasoning_for_switch`):** When selecting a provider default row (`id.is_empty()`), `zeal-gui` always emits `None` so it never fabricates an explicit effort level for an unknown default model. Otherwise, when the user switches from model A to model B in the popup: if B has no `supported_reasoning`, send `None`; else if the active level is in B's `supported_reasoning`, preserve it; else clamp to the nearest supported stop in B (preferring clamping downward when B's max is lower, e.g., `XHigh` → `High`, or using `B.default_reasoning` if switching from a non-reasoning model).
  - **Active streaming lock (design call):** While `state.streaming` is `true`, the model selector popup can still be inspected, or the pill/popup controls render in a subtly disabled state with a quiet `"Wait for current turn to finish"` footer hint — preventing model switches or reasoning changes from splitting an in-flight streamed turn.
  - **Context window sync:** When a model is selected, also update `ContextGauge.window_tokens` from `ModelSpec.context_window_tokens` so the circular context ring accurately reflects 128k / 200k / 1M windows.

### 5.5 Embedded Provider Logos (`crates/zeal-gui/src/icons.rs`)

Extend `LucideAssets::load` in `crates/zeal-gui/src/icons.rs` to serve embedded vector SVGs for `"providers/<name>.svg"` before falling through to `lucide_static_svg::asset_bytes`:
- `providers/anthropic.svg` — clean geometric Anthropic "A" emblem (`currentColor`)
- `providers/gemini.svg` — clean 4-point Gemini sparkle star (`currentColor`)
- `providers/openai.svg` — clean 6-petal OpenAI geometric knot (`currentColor`)
- `providers/claude.svg` — clean Anthropic/Claude starburst rays (`currentColor`)
- `providers/codex.svg` — clean OpenAI hexagonal terminal emblem (`currentColor`)
- `providers/acp.svg` — clean minimal connected-nodes glyph (`currentColor`)

Expose `provider_logo(brand: ProviderBrand, size_px: f32, color: u32) -> Svg` and `provider_brand_color(brand: ProviderBrand, mode: ThemeMode) -> u32` (refined muted brand accents tuned for dark and light canvases so logos look crisp and cohesive without clashing with Zeal's palette).

### 5.6 Composer Pill, Blooming Popup & Adaptive Thermal Drag Bar (`crates/zeal-gui/src/views/composer.rs`, `anim.rs`, `state.rs`, `views/mod.rs`)

#### 1. Chat-Pane Selector Pill
Replaces the static badge under the composer (`id("model-selector-btn")`):
- Layout: `[ <provider_logo 13px>  <Model Display Name>  (· <thermal_dot 6px> <Short Level>)  <ChevronDown/Up 12px> ]`
- Reasoning dot + short level (e.g. `· ● High`) renders only when the model has configurable reasoning and the active level is not `Off`.
- Hover state lifts background to `tokens.bg_surface_elevated`; open state uses `tokens.bg_surface_elevated` + subtle border highlight (`tokens.border_hairline` blended with accent) so the popup visually stems from the pill.

#### 2. Seamless Blooming Popup
- Anchored directly above the pill (`absolute`, `left(px(0.0))`, `bottom(px(36.0))`, `w(px(312.0))`, `rounded_2xl`, `bg(tokens.popover_bg())`, `border_1`, `shadow_lg`, `occlude()`).
- Entrance animation via `with_animation` (`180ms`, smooth cubic ease-out, `1ms` under `reduced_motion`): smoothly blooms upward from `bottom(px(24.0))` to `bottom(px(36.0))` while fading opacity `0.0 → 1.0` and subtly expanding inner content scale/padding, giving a seamless "stemming out of the button" motion.
- **Provider-grouped model list:**
  - Scrollable vertical stack (`max_h(px(280.0))`, `overflow_y_scroll()`).
  - Each connected provider group starts with a sleek header row: `<provider_logo 12px>` + uppercase tracked provider name (`"ANTHROPIC"`, `"GEMINI"`, `"OPENAI"`, `"CLAUDE CODE"`, `"CODEX"`, `"ACP"`), separated from previous groups by a subtle `1px` `tokens.border_hairline` divider.
  - Each model row (`cursor_pointer`, `rounded_lg`, `px_2p5`, `py_1p5`) shows the model display name on the left and a crisp accent `Icon::Check` on the right when selected.
  - **Selection behavior:** Clicking a model switches the session's model/backend immediately (clamping reasoning effort cleanly to the new model's stops) and **keeps the popup open** so the user sees the bottom reasoning slider smoothly morph to the newly selected model's stops and can immediately dial in reasoning effort if desired (clicking the already-selected model, clicking outside, or pressing `Escape` closes the popup).
  - If zero providers are connected, show a quiet muted row (*"No providers connected"*) + clickable `"Open Models & Keys"` button that opens `SettingsSection::Models`.

#### 3. Adaptive Thermal Reasoning Drag Bar (Bottom Dock)
Docked at the bottom of the popup behind a `1px` `tokens.border_hairline` divider (`bg` subtly inset or matching elevated surface):
- When `supported_reasoning.len() < 2`: displays a compact single-row muted notice (`"Reasoning"` on left, `"Standard"` on right) with no drag track.
- When `supported_reasoning.len() >= 2`:
  - **Header row:** `"Reasoning"` (`text_xs`, `tokens.text_muted`) on the left; active level display name (`"Off"`, `"Low"`, `"Medium"`, `"High"`, `"Extra High"`, `text_xs`, `FontWeight::MEDIUM`, tinted in the active thermal color) on the right. **No cost-multiplier text.**
  - **Interactive custom GPUI `canvas` track (`h(px(28.0))`, full width):**
    - Records its painted `Bounds<Pixels>` in `app.reasoning_slider_bounds: Rc<RefCell<Option<Bounds<Pixels>>>>`.
    - Horizontal padding `10px` on left/right so the thumb & glow halo never clip against the card edge.
    - **Pointer dragging:**
      - `on_mouse_down` (Left): stops propagation, starts `app.reasoning_dragging = true`, maps `ev.position.x` into continuous normalized fraction `u ∈ [0.0, 1.0]`, snaps to the nearest stop index `i`, sets `app.reasoning_drag_fraction = Some(u)`, and updates the displayed preview level immediately.
      - Window-level `on_mouse_move` (in `views/mod.rs`): while `app.reasoning_dragging`, smoothly tracks the pointer `u ∈ [0.0, 1.0]` with live thermal color blending and stop preview.
      - Window-level `on_mouse_up`: ends dragging, sets `app.reasoning_thumb_anim` target to the snapped detent fraction `i / (stops.len() - 1)`, clears `reasoning_drag_fraction`, and dispatches `SetSessionBackend` with the new `reasoning_effort` (if changed).
      - Clicking any stop label beneath the track directly animates `reasoning_thumb_anim` to that stop and dispatches `SetSessionBackend`.
    - **Thermal visual progression (`thermal_reasoning_color` in `crates/zeal-gui/src/anim.rs`):**
      Each `ReasoningLevel` maps to a curated, theme-aware color + intensity weight `w ∈ [0.0, 1.0]`:
      - `Off` (`w = 0.00`): muted neutral slate (`tokens.text_muted`)
      - `Low` (`w = 0.25`): calm emerald-teal (`0x46C994FF` dark / `0x1B8A63FF` light)
      - `Medium` (`w = 0.50`): warm Zeal amber-peach (`tokens.accent`)
      - `High` (`w = 0.78`): glowing warm orange-amber (`0xFF8B3DFF` dark / `0xD45E14FF` light)
      - `XHigh` (`w = 1.00`): luminous coral-crimson (`0xFF5468FF` dark / `0xD12E47FF` light)
      During continuous drag, the color interpolates smoothly between adjacent stops' colors so dragging feels fluid and tactile.
    - **Canvas painting details (sleek & minimal):**
      1. **Base track:** Slim `4px` rounded pill track in `tokens.bg_pill`.
      2. **Active thermal fill:** `4px` rounded bar from left detent to thumb X, painted as a smooth multi-segment gradient across the stops traversed so far (cooling on the left, heating toward the thumb).
      3. **Animated shimmer sheen (High / XHigh only, disabled under `reduced_motion`):** A soft, translucent bright highlight band (`~24px` wide, `0.28` peak alpha) sweeping slowly (`~2.2s` period) along the active fill bar from left to thumb, driven by a lightweight phase timer in the existing GUI poller loop (only ticking at active cadence while the model popup is open at High/XHigh or while animating).
      4. **Detent dots:** Subtle `5px` circular stops along the track; traversed stops carry the local gradient hue, untraversed stops use subtle hairline tint.
      5. **Thumb & thermal halo:**
         - Soft concentric halo behind the thumb whose radius (`0px` at Off → `9px` at Low/Med → `13px` at High → `16px` at XHigh) and peak alpha (`0.0` → `0.14` → `0.24` → `0.34`, gently breathing ±15% at XHigh when motion is enabled) signal compute intensity effortlessly.
         - Crisp `12px` (`14px` while dragging) circular thumb core in elevated surface/white with a `2px` ring in the active thermal color.
  - **Stop labels row:** Flex row aligned with the detents showing compact tick labels (`Off`, `Low`, `Med`, `High`, `XHigh`) in `10px` muted text, with the active stop highlighted in crisp primary/thermal text. Each label is clickable to jump smoothly to that stop.

#### 4. Backend Switching Behavior
- Switching models **within the same backend** (e.g., `Native` Anthropic → `Native` Gemini, or `Claude` Sonnet → `Claude` Opus) sends `ClientCommand::SetSessionBackend` with updated `(backend, model, acp_agent, reasoning_effort)`.
- Switching **across different backends** (e.g., `Claude` CLI → `Native` Gemini, or `Native` → `Codex` CLI) sends `ClientCommand::SwitchBackend` when the session already has conversation history (so Zeal's seamless context handoff runs!), or `ClientCommand::SetSessionBackend` when the session is brand-new/empty.

---

## 6. Left to the Builder

- Exact SVG path coordinates for the 6 minimal provider marks (clean `viewBox="0 0 24 24"`, monochrome `fill="currentColor"` / `stroke="currentColor"`, verified crisp at `12px–16px`).
- Exact animation easing constants (`180ms` popup bloom, `160ms` thumb snap tween, `2.2s` shimmer cycle) and poller active-tick wake predicate so CPU stays idle when the popup is closed.
- Exact unit test suite layout across `zeal-protocol`, `zeal-llm`, `zeal-agents`, `zeal-core`, and `zeal-gui`.
