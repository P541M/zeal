# Phase 4A Design — GPUI Desktop Shell, Daemon Bridge & Core Chat Canvas

**Date:** 2026-12-25
**Status:** Approved
**Architecture Spec:** `docs/ARCHITECTURE_SPEC.md` (§3, §4, §5.7, §9.1, §12 Phase 4)
**Depends On:** Phase 3C (`main` at `35bbf8d`, `PROTOCOL_VERSION = 9`, `SCHEMA_VERSION = 5`).

---

## 1. Intent & Exit Criteria

Phase 4A introduces Zeal's native GPU-accelerated Rust desktop frontend (`crates/zeal-gui`), wired to the exact same `zeal-daemon` IPC protocol (and `--no-daemon` in-process transport) that `zeal-tui` uses. It focuses on nailing the core daily-driver visual canvas first—zero-clutter launchpad, smooth streaming Markdown, auto-folding tool activity tree, inline permission approvals, `@` mention autocomplete, and Light/Dark + Frosted Glass surfaces—before layering on the full 3-pane workspace (Phase 4B) and Settings/Profile dashboard (Phase 4C).

**Exit Criteria:**
1. `zeal gui` (and `zeal gui --no-daemon`) opens a native GPUI desktop window on Windows (`x86_64-pc-windows-msvc`), macOS, and Linux, attaching to `zeal-daemon` with `ClientKind::Gui`.
2. Opening `zeal gui` and `zeal` (TUI) on the same session mirrors user prompts, streaming Markdown, auto-folding tool activity trees, inline permission approval cards, and Workspace Trust banners in exact lockstep.
3. Fresh sessions open in the centered New-Chat launchpad (`workspace @ hostname`, composer, checkout mode `Local`/`Worktree`, active Git branch, context gauge ring `◔`) and transition into the ~720px centered reading column on first submit.
4. `🔍` Thread Search queries SQLite FTS5 across session titles and persisted messages (`SearchSessions`), and typing `@` in the composer opens live fuzzy autocomplete (`ResolveMentionQuery`) across workspace files, symbols, git refs, and connected plugins.
5. Solid Light, Solid Dark, and Frosted Glass (`WindowBackgroundAppearance::Blurred`) surface modes switch cleanly.
6. All pure GUI state/reducer/Markdown/autocomplete/search logic is unit-tested headlessly in `cargo test --workspace` on `windows-latest` CI without requiring a hardware GPU.

---

## 2. Approaches Considered

### A. GPUI Dependency Strategy
1. **Direct `gpui` crate with focused internal Zeal UI primitives + pure headless `GuiState` model — Selected**
   - Avoids tight semver lock-in and transitive C/build bloat from third-party wrapper kits while giving full control over Zeal's exact aesthetic (720px reading column, hairline auto-folding tool tree, Solid + Frosted Glass tokens, context ring).
   - Keeps `zeal-gui`'s pure state/reducer/Markdown/layout-model completely decoupled from `gpui::Window` so `cargo test --workspace` verifies every interaction headlessly on `windows-latest` CI.
2. **Bundling `gpui-component` / `gpui-kit` upfront — Deferred**
   - Adds heavy transitive dependencies and version-pinning friction across Rust/MSVC releases; we only need ~10 clean primitives (button, pill, text input, scrollable list, disclosure tree, popover, ring gauge) that are trivial to own directly in `crates/zeal-gui/src/theme.rs` & `components.rs`.

### B. Multi-Client Parity & Daemon Integration
1. **Strict thin client speaking only `zeal-protocol` over `DaemonClient` / `InProcessClient` (`ClientKind::Gui`) — Selected**
   - Enforces `AGENTS.md` §2 ("Headless core, thin frontends"): zero SQLite, broker, or Git logic in `zeal-gui`.
   - Bridges `tokio` async `DaemonClient` / `InProcessClient` streams into GPUI's foreground executor via an async channel task that updates the root `Entity<GuiApp>` on every `EventEnvelope`.

---

## 3. Component Design

### 3.1 `zeal-protocol` (v10) & `zeal-core` (`SCHEMA_VERSION = 6`)
- Bump `PROTOCOL_VERSION = 10` (from v9).
- Add `ClientCommand`:
  - `SearchSessions { query: String, #[serde(default)] limit: u32 }`
  - `ResolveMentionQuery { session_id: String, query: String, #[serde(default)] limit: u32 }`
  - `GetWorkspaceInfo { workspace_root: String }`
- Add `ServerEvent`:
  - `SessionSearchResults { query: String, matches: Vec<SessionSearchMatch> }` (`session_id`, `title`, `workspace_root`, `snippet`, `created_at`)
  - `MentionSuggestions { query: String, items: Vec<MentionSuggestion> }` (`trigger`, `label`, `kind`, `detail`, `insert_text`)
  - `WorkspaceInfo { workspace_root: String, hostname: String, git_branch: Option<String>, is_git_repo: bool }`
- `zeal-core`:
  - Migrate SQLite to `SCHEMA_VERSION = 6`: add FTS5 virtual table `session_messages_fts(session_id UNINDEXED, seq UNINDEXED, title, body)` populated on `CreateSession` / `UserMessage` / `TurnCompleted` (and backfilled on migration, always using redacted content).
  - Implement `ResolveMentionQuery` using existing `zeal-tools` file listing / `code_intel` symbol index / `extensions` plugin catalog + built-in `@git-diff`/`@git-staged`/`@git-branch` suggestions, strictly excluding protected secret paths.
  - Implement `GetWorkspaceInfo` returning hostname + current Git branch via `zeal-workspace::GitBinary`.

### 3.2 `zeal-gui` Architecture (`crates/zeal-gui`)
- **`state.rs` (Pure, Headless-Testable State Store):**
  - `GuiState`: active session, thread navigation history stack (`back_stack` / `forward_stack`), launchpad vs. active-conversation mode, `Vec<ChatBlock>` (user bubble, assistant Markdown block, collapsible `ToolActivityGroup` that auto-folds when assistant text resumes), inline `PendingApproval`, `WorkspaceTrustBanner`, composer text + `@` mention popover state + `/` slash popover state, `CheckoutMode` (`Local` / `Worktree`), `WorkspaceInfo`, `ContextGauge`, `ThemeMode` (`Light` / `Dark`) + `SurfaceStyle` (`Solid` / `Frosted`), and `LeftPaneOpen` / `RightPaneOpen` toggles (placeholders wired in 4B).
  - Deterministic `apply_event(&mut self, EventEnvelope)` reducer sharing 100% parity with `zeal-tui`.
- **`markdown.rs`:** Pure incremental Markdown AST/block parser (`Heading`, `Paragraph` with bold/italic/inline-code spans, `CodeBlock { lang, code }`, `ListItem`) resilient to unclosed fences/backticks during live streaming.
- **`theme.rs`:** Zeal Light & Dark color tokens + `WindowBackgroundAppearance::Opaque` (Solid) vs `WindowBackgroundAppearance::Blurred` (Frosted Glass).
- **`bridge.rs`:** Dedicated `tokio` background runtime bridge connecting `DaemonClient::connect_or_spawn(..., ClientKind::Gui)` or `InProcessClient` to GPUI via `mpsc` channels (`send_command` + live `EventEnvelope` stream).
- **`views/`:**
  - `titlebar.rs`: `[◧]` · `←` `→` · `+` · `🔍` Thread Search popover · active session title + provider badge + `repo @ host` slug · `[◨]`.
  - `launchpad.rs`: centered ~720px initial New-Chat canvas transitioning smoothly into `chat.rs` once the first prompt is sent.
  - `chat.rs`: ~720px reading column with right-aligned user pill bubble, live incremental Markdown blocks, auto-folding tool activity tree (`Read`/`Search`/`Run`/`Plugin`/`Subagent` pills), live thinking elapsed indicator, inline permission approval card (`Allow once` / `Allow session` / `Deny`), and untrusted workspace banner.
  - `composer.rs`: multi-line input, `@` mention autocomplete popover, `/` slash menu, inline `Backend · Model · Mode` selector pill, `Local checkout` vs. `Worktree` selector, Git branch badge, and `◔` context window gauge ring.
- **`zeal-cli`:** Add `zeal gui [--no-daemon] [--session <id>] [--backend ...] [--model ...] [--mode ...]` subcommand (gated behind optional `gui` cargo feature or enabled by default once GPUI builds cleanly on Windows CI; ensure `zeal` TUI continues working identically!).
