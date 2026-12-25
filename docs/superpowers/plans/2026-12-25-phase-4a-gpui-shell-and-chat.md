# Phase 4A — GPUI Desktop Shell, Daemon Bridge & Core Chat Canvas Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Ship the `zeal-gui` GPUI desktop application connected to `zeal-daemon` (and `--no-daemon`), featuring the minimal titlebar, FTS5 thread search, centered New-Chat launchpad, ~720px streaming Markdown reading column, auto-folding tool activity tree, inline permission approvals, `@` mention autocomplete, and Solid/Frosted Light & Dark themes.

**Architecture:** `zeal-protocol` (v10) adds `SearchSessions`, `ResolveMentionQuery`, and `GetWorkspaceInfo` commands/events. `zeal-core` migrates SQLite to `SCHEMA_VERSION = 6` (`session_messages_fts` FTS5 table) and implements mention autocomplete + workspace info endpoints. New crate `crates/zeal-gui` separates a 100% headless-testable state/reducer/Markdown layer (`state.rs`, `markdown.rs`, `theme.rs`) from thin `gpui` render views (`bridge.rs`, `views/*.rs`), and `zeal-cli` wires `zeal gui`.

**Tech Stack:** Rust 2024, `gpui`, `tokio`, `serde`, `serde_json`, `thiserror`, `tracing`, `rusqlite` (`bundled` + FTS5), `clap`, `anyhow`, `tempfile` (dev).

**Spec:** `docs/superpowers/specs/2026-12-25-phase-4a-design.md` and `docs/ARCHITECTURE_SPEC.md` (§9.1, §12 Phase 4)

## Global Constraints

- **Language & License:** 100% Pure Rust, Rust 2024 edition, dual `Apache-2.0 OR MIT` (D17).
- **Crate Boundaries (`AGENTS.md` §2):** `zeal-gui` is a thin client speaking ONLY `zeal-protocol` via `zeal-daemon` (`DaemonClient`) or `zeal-core` (`InProcessClient` for `--no-daemon`). Never touch SQLite, Git, or `PermissionBroker` directly from `zeal-gui`.
- **Errors & Secrets:** `thiserror` in libraries; zero `.unwrap()`/`.expect()` outside tests; never log `control_token` or API keys; `session_messages_fts` indexes only secret-redacted text.
- **TUI Stability (D2):** Every task keeps `zeal-tui` and all existing Phase 0–3C tests green.
- **Windows-First CI (D16):** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace` must pass cleanly on `windows-latest` without a hardware GPU (keep all unit tests in `zeal-gui` headless!).

## Review Focus

1. **Mention autocomplete leaking `.env*` / `.git` / `.zeal` secret files** — `ResolveMentionQuery` for `@.env` or `@.git` must never suggest protected secret or control paths (pinned in Task 2).
2. **FTS5 thread search crashing on SQLite syntax characters (`"`, `*`, `OR`, `-`, `:`)** — Searching for `"foo:bar -baz*"` in `SearchSessions` must sanitize/quote FTS5 query terms so SQLite never throws a syntax error (pinned in Task 2).
3. **Incremental Markdown panicking on multi-byte UTF-8 or half-streamed syntax** — Streaming partial ```` ```rust ````, unclosed `**bold`, or multi-byte emoji/CJK chunks into `markdown.rs` must never panic or slice mid-codepoint (pinned in Task 4).
4. **Auto-folding tool activity tree & multi-client lockstep parity** — A second `GuiState` attaching mid-turn via `SubscribeSession` replay must reconstruct the exact same tool groups, auto-fold state, pending permission card, and transcript as a live-attached client (pinned in Task 3).
5. **Daemon bridge shutdown & reconnect cleanliness** — Closing the GPUI window must drop the IPC client cleanly **without** killing `zeal-daemon` or cancelling an active agent turn, and re-opening `zeal gui --session <id>` must replay and resume live streaming (pinned in Task 5 & Task 6).

---

### Task 1: Protocol v10 Extensions for Search, Mentions & Workspace Info (`zeal-protocol`)

**Files:**
- Modify: `crates/zeal-protocol/src/lib.rs`
- Modify: exhaustive match sites in `crates/zeal-core`, `crates/zeal-daemon`, `crates/zeal-tui`
- Test: `crates/zeal-protocol/tests/protocol_roundtrip.rs`

**Interfaces:**
- Consumes: `zeal-protocol` (v9)
- Produces:
  - `pub const PROTOCOL_VERSION: u32 = 10;`
  - `pub struct SessionSearchMatch { pub session_id: String, pub title: String, pub workspace_root: String, pub snippet: String, pub created_at: i64 }`
  - `pub enum MentionSuggestionKind { File, Folder, Symbol, Git, Plugin, Builtin }`
  - `pub struct MentionSuggestion { pub kind: MentionSuggestionKind, pub label: String, pub detail: String, pub insert_text: String }`
  - New `ClientCommand` variants (non-privileged): `SearchSessions { query: String, #[serde(default)] limit: u32 }`, `ResolveMentionQuery { session_id: String, query: String, #[serde(default)] limit: u32 }`, `GetWorkspaceInfo { workspace_root: String }`
  - New `ServerEvent` variants: `SessionSearchResults { query: String, matches: Vec<SessionSearchMatch> }`, `MentionSuggestions { query: String, items: Vec<MentionSuggestion> }`, `WorkspaceInfo { workspace_root: String, hostname: String, git_branch: Option<String>, is_git_repo: bool }`

- [ ] **Step 1: Write failing protocol v10 roundtrip & privilege tests**

In `crates/zeal-protocol/tests/protocol_roundtrip.rs`, add `roundtrip_phase_4a_search_mentions_and_workspace_info` and verify `SearchSessions`, `ResolveMentionQuery`, and `GetWorkspaceInfo` are non-privileged.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-protocol`
Expected: FAIL.

- [ ] **Step 3: Implement protocol v10 types and update match sites**

Update `crates/zeal-protocol/src/lib.rs` and exhaustive match arms across `zeal-core`, `zeal-daemon`, and `zeal-tui`.

- [ ] **Step 4: Run full workspace checks**

Run: `cargo fmt --all -- --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace`
Expected: PASS.

- [ ] **Step 5: Commit**

```powershell
git add crates/zeal-protocol crates/zeal-core crates/zeal-daemon crates/zeal-tui
git commit -m "feat(protocol): bump protocol to v10 with SearchSessions, ResolveMentionQuery, and WorkspaceInfo"
```

---

### Task 2: FTS5 Session Search, Mention Autocomplete & Workspace Info (`zeal-core`)

**Files:**
- Modify: `crates/zeal-core/src/store.rs` (migrate `SCHEMA_VERSION = 6`: add `session_messages_fts` FTS5 table + `search_sessions(&self, query: &str, limit: u32)`)
- Modify: `crates/zeal-core/src/mentions.rs` (add `suggest_mentions(workspace_root, query, limit, code_intel, extensions, extra_protected_globs)`)
- Modify: `crates/zeal-core/src/engine.rs`, `crates/zeal-core/src/transport.rs`, `crates/zeal-daemon/src/server.rs` (handle `SearchSessions`, `ResolveMentionQuery`, `GetWorkspaceInfo`)
- Test: `crates/zeal-core/tests/gui_backend_queries.rs`

**Interfaces:**
- Consumes: `zeal-protocol` (v10), `crate::code_intel`, `crate::extensions::Extensions`, `zeal-workspace::GitBinary`
- Produces:
  - `EventStore::search_sessions(&self, query: &str, limit: u32) -> Result<Vec<SessionSearchMatch>, CoreError>`
  - `mentions::suggest_mentions(...) -> Vec<MentionSuggestion>`
  - `CoreEngine` handling of `SearchSessions`, `ResolveMentionQuery`, and `GetWorkspaceInfo`

- [ ] **Step 1: Write failing FTS5 search, mention-filter, and workspace-info tests**

In `crates/zeal-core/tests/gui_backend_queries.rs`, write tests:
- `search_sessions_finds_title_and_message_text_and_sanitizes_fts_syntax`: creates 2 sessions with distinct titles/messages, asserts `SearchSessions` returns matching session with snippet, and asserts queries containing `foo:bar -baz* "unclosed` do NOT error.
- `resolve_mention_query_matches_files_symbols_git_and_excludes_secrets`: creates `src/composer.rs`, `.env.local`, `.git/config`; queries `"comp"` (returns `src/composer.rs`), `"git-"` (returns `@git-diff`, `@git-staged`, `@git-branch`), and `".env"` / `".git"` (returns zero protected file suggestions).
- `get_workspace_info_returns_hostname_and_git_branch`: verifies `is_git_repo == true` and branch name inside a temp Git repo, and `is_git_repo == false` outside one.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-core --test gui_backend_queries`
Expected: FAIL.

- [ ] **Step 3: Implement `SCHEMA_VERSION = 6` FTS5 index, `suggest_mentions`, and engine handlers**

- Always quote/escape user FTS5 tokens safely and index only `redact_secrets`-cleaned text.
- Filter every file suggestion through `code_intel::is_excluded` / `zeal_workspace::is_builtin_secret`.

- [ ] **Step 4: Run full workspace checks**

Run: `cargo fmt --all -- --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace`
Expected: PASS.

- [ ] **Step 5: Commit**

```powershell
git add crates/zeal-core crates/zeal-daemon
git commit -m "feat(core,daemon): add FTS5 session search, mention autocomplete, and workspace info"
```

---

### Task 3: Scaffold `zeal-gui` Crate & Headless `GuiState` Reducer (`zeal-gui`)

**Files:**
- Modify: `Cargo.toml` (add `"crates/zeal-gui"` to workspace members and add `gpui` to `[workspace.dependencies]`)
- Create: `crates/zeal-gui/Cargo.toml`
- Create: `crates/zeal-gui/src/lib.rs`
- Create: `crates/zeal-gui/src/state.rs`
- Create: `crates/zeal-gui/src/theme.rs`
- Test: `crates/zeal-gui/tests/gui_state.rs`

**Interfaces:**
- Consumes: `zeal-protocol` (v10), `zeal-core::InProcessClient`, `zeal-daemon::DaemonClient`
- Produces:
  - `pub enum ThemeMode { Light, Dark }` and `pub enum SurfaceStyle { Solid, Frosted }`
  - `pub struct ThemeTokens` (`ThemeTokens::for_mode(ThemeMode, SurfaceStyle)`)
  - `pub enum ToolRowKind { Read, Search, Run, Plugin, Subagent, Other }`
  - `pub struct ToolActivityItem { pub call_id: String, pub kind: ToolRowKind, pub tool_name: String, pub summary: String, pub output: String, pub completed: bool, pub is_error: bool }`
  - `pub struct ToolActivityGroup { pub items: Vec<ToolActivityItem>, pub expanded: bool }` (with `summary_label(&self) -> String`, e.g., `"Ran 1 command · read 2 files"`)
  - `pub enum ChatBlock { User(String), Assistant { thinking: String, markdown: String, streaming: bool }, ToolGroup(ToolActivityGroup), SystemNotice(String), HandoffDivider { from: BackendKind, to: BackendKind, reason: String } }`
  - `pub struct GuiState`: full pure UI state (`apply_event(&mut self, EventEnvelope)`, `is_launchpad(&self) -> bool`, `navigate_back()`, `navigate_forward()`, `toggle_tool_group(idx)`, `toggle_left_pane()`, `toggle_right_pane()`, `set_theme(ThemeMode, SurfaceStyle)`, `active_mention_prefix(&self) -> Option<&str>`, `accept_mention(&mut self, insert_text: &str)`)

- [ ] **Step 1: Write failing `GuiState` reducer, auto-fold, history nav & mention tests**

In `crates/zeal-gui/tests/gui_state.rs`, write tests:
- `launchpad_transitions_to_chat_and_replays_in_lockstep`: feeds a full turn (`SessionCreated`, `UserMessage`, `ThinkingDelta`, `ToolCallStarted`, `ToolCallCompleted`, `TokenDelta`, `TurnCompleted`) into both a live `GuiState` and a late-attaching `GuiState`; asserts `is_launchpad()` switches `true -> false`, the tool group is expanded while tools run and **auto-folds** once `TokenDelta` arrives, and both states match identically!
- `thread_history_back_and_forward_navigation_and_pane_toggles`: switches across 3 sessions, tests `navigate_back()` / `navigate_forward()` and `toggle_left_pane()` / `toggle_right_pane()`.
- `composer_mention_detection_and_insertion`: tests typing `"check @comp"` extracts `Some("comp")` and `accept_mention("@src/composer.rs")` replaces `@comp` cleanly with `"check @src/composer.rs "`.
- `permission_card_and_trust_banner_lifecycle`: verifies `PermissionRequested` -> `PermissionResolved` and `WorkspaceTrustStatus(Untrusted)` -> `WorkspaceTrustStatus(Trusted)`.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-gui --test gui_state`
Expected: FAIL.

- [ ] **Step 3: Implement `zeal-gui` crate skeleton, `state.rs`, and `theme.rs`**

- Keep `state.rs` and `theme.rs` completely independent of `gpui::Window` so headless CI tests run fast and deterministically.
- Verify `gpui` compiles cleanly on Windows MSVC (`cargo check -p zeal-gui`).

- [ ] **Step 4: Run full workspace checks**

Run: `cargo fmt --all -- --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace`
Expected: PASS.

- [ ] **Step 5: Commit**

```powershell
git add Cargo.toml Cargo.lock crates/zeal-gui
git commit -m "feat(gui): scaffold zeal-gui crate with headless GuiState reducer and Solid/Frosted themes"
```

---

### Task 4: Incremental Streaming Markdown Parser (`zeal-gui`)

**Files:**
- Create: `crates/zeal-gui/src/markdown.rs`
- Modify: `crates/zeal-gui/src/lib.rs`
- Test: unit tests in `crates/zeal-gui/src/markdown.rs`

**Interfaces:**
- Consumes: none (pure Rust parser)
- Produces:
  - `pub enum InlineSpan { Text(String), Bold(String), Italic(String), Code(String) }`
  - `pub enum MarkdownBlock { Heading { level: u8, spans: Vec<InlineSpan> }, Paragraph(Vec<InlineSpan>), CodeBlock { lang: Option<String>, code: String, closed: bool }, BulletItem(Vec<InlineSpan>), NumberedItem { number: u32, spans: Vec<InlineSpan> } }`
  - `pub fn parse_streaming_markdown(input: &str) -> Vec<MarkdownBlock>`

- [ ] **Step 1: Write failing streaming Markdown tests**

In `crates/zeal-gui/src/markdown.rs`, write tests:
- `parses_headings_lists_bold_code_and_fenced_blocks`
- `handles_unclosed_code_fence_bold_and_multibyte_utf8_streaming`: feeds every UTF-8 prefix of a mixed Markdown document containing emojis, CJK, bold, inline code, and a Rust fenced block into `parse_streaming_markdown` and asserts zero panics and valid trailing `CodeBlock { closed: false }` before closing fence arrives.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-gui markdown`
Expected: FAIL.

- [ ] **Step 3: Implement `crates/zeal-gui/src/markdown.rs`**

- Pure, allocation-lean line-by-line block parser + inline span scanner operating on `char_indices()` (never slicing raw byte offsets blindly).

- [ ] **Step 4: Run full workspace checks**

Run: `cargo fmt --all -- --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace`
Expected: PASS.

- [ ] **Step 5: Commit**

```powershell
git add crates/zeal-gui
git commit -m "feat(gui): add streaming-safe incremental Markdown block and inline parser"
```

---

### Task 5: Async Daemon Bridge & Core GPUI Views (`zeal-gui`)

**Files:**
- Create: `crates/zeal-gui/src/bridge.rs`
- Create: `crates/zeal-gui/src/views/mod.rs`
- Create: `crates/zeal-gui/src/views/titlebar.rs`
- Create: `crates/zeal-gui/src/views/launchpad.rs`
- Create: `crates/zeal-gui/src/views/chat.rs`
- Create: `crates/zeal-gui/src/views/composer.rs`
- Modify: `crates/zeal-gui/src/lib.rs` (expose `GuiLaunchOptions` and `pub fn run_gui(opts: GuiLaunchOptions) -> Result<(), GuiError>`)
- Test: `crates/zeal-gui/tests/daemon_bridge.rs`

**Interfaces:**
- Consumes: `crate::state::GuiState`, `crate::markdown`, `crate::theme::ThemeTokens`, `zeal-daemon::DaemonClient`, `zeal-core::InProcessClient`, `gpui`
- Produces:
  - `pub struct GuiBridge`: wraps `DaemonClient` (`ClientKind::Gui`) or `InProcessClient` on a dedicated `tokio` runtime thread, exposing non-blocking `send(ClientCommand)` and `try_recv_event()` / async notification channel to GPUI without blocking the 120fps UI thread.
  - `pub struct GuiLaunchOptions { pub no_daemon: bool, pub session_id: Option<String>, pub workspace_root: String, pub backend: Option<BackendKind>, pub model: Option<String>, pub autonomy_mode: Option<AutonomyMode> }`
  - `pub fn run_gui(opts: GuiLaunchOptions) -> Result<(), GuiError>`: opens GPUI `Window` with `WindowBackgroundAppearance::Blurred` when `SurfaceStyle::Frosted` is selected (else `Opaque`), renders `Titlebar` + centered `Launchpad` (transitioning to ~720px `ChatView` + `Composer`), inline permission cards, Workspace Trust banner, and `@` mention / `🔍` search popovers.

- [ ] **Step 1: Write failing daemon-bridge multi-client lockstep test**

In `crates/zeal-gui/tests/daemon_bridge.rs`, write `gui_bridge_mirrors_tui_client_and_leaves_daemon_alive_on_drop`:
- Starts a real `DaemonServer` in a `TempDir`, connects a `GuiBridge` (`ClientKind::Gui`) and a `DaemonClient` (`ClientKind::Tui`) to the same session, sends a prompt from the TUI client, feeds events received by `GuiBridge` into `GuiState`, asserts both mirror the exact stream, then drops `GuiBridge` and asserts the daemon and TUI client remain alive and functional!

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-gui --test daemon_bridge`
Expected: FAIL.

- [ ] **Step 3: Implement `bridge.rs` and GPUI views (`titlebar.rs`, `launchpad.rs`, `chat.rs`, `composer.rs`)**

- Wire `WindowOptions` with `WindowBackgroundAppearance` respecting `SurfaceStyle`.
- Ensure clicking `Allow once` / `Allow session` / `Deny` sends `ApprovePermission` / `DenyPermission`, clicking a tool disclosure header calls `toggle_tool_group`, and typing `@` debounces `ResolveMentionQuery`.

- [ ] **Step 4: Run full workspace checks**

Run: `cargo fmt --all -- --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace`
Expected: PASS.

- [ ] **Step 5: Commit**

```powershell
git add crates/zeal-gui
git commit -m "feat(gui): implement GPUI daemon bridge, titlebar, launchpad, chat stream, and composer"
```

---

### Task 6: Wire `zeal gui` Entrypoint in `zeal-cli`

**Files:**
- Modify: `crates/zeal-cli/Cargo.toml` (add `zeal-gui`)
- Modify: `crates/zeal-cli/src/main.rs` (add `Commands::Gui` subcommand launching `zeal_gui::run_gui`)
- Test: `crates/zeal-cli/tests/cli_modes.rs`

**Interfaces:**
- Consumes: `zeal_gui::{GuiLaunchOptions, run_gui}`
- Produces:
  - `zeal gui [--no-daemon] [--session <id>] [--backend ...] [--model ...] [--mode ...]`

- [ ] **Step 1: Write failing CLI `gui` subcommand help test**

In `crates/zeal-cli/tests/cli_modes.rs`, add `cli_help_lists_gui_subcommand` verifying `zeal --help` lists `gui` and `zeal gui --help` parses `--no-daemon`, `--session`, `--backend`, `--model`, and `--mode`.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-cli cli_help_lists_gui_subcommand`
Expected: FAIL.

- [ ] **Step 3: Wire `Commands::Gui` in `crates/zeal-cli/src/main.rs`**

- Note: GPUI's `Application::new().run(...)` owns the main OS thread, so dispatch `Commands::Gui` *before* entering `#[tokio::main]` (or build a `tokio::runtime::Runtime` inside non-GUI branches while `Commands::Gui` runs directly on the main thread with `GuiBridge`'s background tokio runtime!). This is critical on macOS/Windows UI event loops!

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
git add crates/zeal-cli
git commit -m "feat(cli): add zeal gui entrypoint running GPUI on the main thread"
```

---

## Phase 4A Exit Checklist

- [ ] `zeal gui` launches the native GPUI desktop app on the main OS thread (both daemon IPC and `--no-daemon`).
- [ ] `zeal gui` and `zeal` (TUI) attach to the same live daemon session and mirror events in lockstep; closing the GUI leaves the daemon running.
- [ ] Centered launchpad transitions to ~720px streaming Markdown + auto-folding tool activity tree + inline permission approval cards + Workspace Trust banner.
- [ ] `🔍` FTS5 thread search (`SearchSessions`) and `@` mention autocomplete (`ResolveMentionQuery`) work without leaking protected paths or failing on FTS syntax.
- [ ] Solid Light, Solid Dark, and Frosted Glass surface modes render cleanly.
- [ ] All workspace checks (`fmt`, `clippy -D warnings`, `test`) pass cleanly on Windows CI.
