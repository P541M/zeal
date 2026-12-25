# Phase 4B — GPUI 3-Pane Mission Control, Embedded Terminal & Command Palette Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build the slide-in Left Pane (workspaces, threads, tasks/subagents, provider health), tabbed Right Pane (Side Chat, Diffs & Worktrees with inline cross-review findings, Files viewer with line-range `@` mentions, Checkpoints timeline, Embedded PTY Terminal), Focus Mode, and `Ctrl/Cmd+K` Command Palette in `zeal-gui`.

**Architecture:** `zeal-protocol` (v11) adds workspace file browsing and daemon-managed interactive PTY terminal commands/events (marking terminal input commands privileged per D18). `zeal-core` implements `TerminalManager` (`portable-pty`, `ZEAL_*` env scrubbing, `ChildPidCallback`, Job Object cleanup) and protected-path-safe `ListWorkspaceFiles` / `ReadWorkspaceFile`. `zeal-gui` adds pure headless-testable panel models (`palette.rs`, `terminal_view.rs` with `vt100`, `files_view.rs`, `diff_panel.rs`) and GPUI render views (`left_pane.rs`, `right_pane.rs`) wired over `GuiBridge`.

**Tech Stack:** Rust 2024, `gpui`, `vt100`, `portable-pty`, `tokio`, `serde`, `serde_json`, `thiserror`, `tracing`, `tempfile` (dev).

**Spec:** `docs/superpowers/specs/2026-12-25-phase-4b-design.md` and `docs/ARCHITECTURE_SPEC.md` (§9.1, §12 Phase 4)

## Global Constraints

- **Language & License:** 100% Pure Rust, Rust 2024 edition, dual `Apache-2.0 OR MIT` (D17).
- **Crate Boundaries (`AGENTS.md` §2):** `zeal-gui` never spawns shells or reads workspace files directly—everything flows over `zeal-protocol` through `zeal-daemon` / `zeal-core`.
- **Security Invariants (D18):**
  - `StartTerminal`, `RunTerminalInput`, `ResizeTerminal`, and `CloseTerminal` are **privileged** `ClientCommand`s (rejected from daemon child descendants!).
  - Interactive terminal processes scrub `ZEAL_*` env vars, register their PID via `ChildPidCallback` in `zeal-daemon`'s `ChildPidRegistry`, and tear down their process tree cleanly on close/drop.
  - `ListWorkspaceFiles` and `ReadWorkspaceFile` enforce canonical path containment inside workspace root and reject hard-protected secret/state paths (`.env*`, `*.pem`, `*.key`, `~/.ssh`, `<state_dir>`).
- **Zero Warnings & Headless CI Tests:** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace` must pass on `windows-latest` without a hardware GPU.

## Review Focus

1. **Embedded terminal privilege escalation & orphan shells (D18)** — A daemon-spawned child process sending `RunTerminalInput` must be rejected by `zeal-daemon`, the interactive shell must observe zero `ZEAL_*` env vars, and calling `CloseTerminal` (or dropping `TerminalManager`) must kill the child process tree cleanly (pinned in Task 2).
2. **`ReadWorkspaceFile` path traversal & secret leak** — Requesting `../../.ssh/id_rsa`, `.env.local`, or a symlink pointing outside the workspace root via `ReadWorkspaceFile` must return `CommandRejected` / `Error`, never file contents (pinned in Task 2).
3. **VT100 terminal screen handling ANSI escapes, resizes & UTF-8 splits** — Streaming partial ANSI escape sequences and multi-byte UTF-8 across `TerminalOutput` chunks plus `ResizeTerminal` must update the `vt100` screen grid cleanly without panicking (pinned in Task 4).
4. **Hunk diff review + inline cross-review findings mapping** — `ReviewFinding` items referencing specific `(file, line)` pairs must attach to the matching `DiffHunk` (or file-level banner when `line` is `None`), and toggling hunk checkboxes must send only accepted hunk IDs to `ApplyWorktreeHunks` (pinned in Task 3).
5. **Command Palette (`Ctrl/Cmd+K`) fuzzy filtering & keyboard navigation** — Empty queries, non-matching queries, and rapid `Up`/`Down`/`Enter` navigation must clamp indices safely and never panic on empty result lists (pinned in Task 5).

---

### Task 1: Protocol v11 Extensions for File Viewer & Interactive Terminal (`zeal-protocol`)

**Files:**
- Modify: `crates/zeal-protocol/src/lib.rs`
- Modify: exhaustive match sites in `crates/zeal-core`, `crates/zeal-daemon`, `crates/zeal-tui`, `crates/zeal-gui`
- Test: `crates/zeal-protocol/tests/protocol_roundtrip.rs`

**Interfaces:**
- Consumes: `zeal-protocol` (v10 from Phase 4A)
- Produces:
  - `pub const PROTOCOL_VERSION: u32 = 11;`
  - `pub struct WorkspaceFileEntry { pub path: String, pub is_dir: bool, pub size_bytes: Option<u64> }`
  - New `ClientCommand` variants:
    - `ListWorkspaceFiles { session_id: String, #[serde(default)] path: Option<String> }` (non-privileged)
    - `ReadWorkspaceFile { session_id: String, path: String, #[serde(default)] start_line: Option<usize>, #[serde(default)] end_line: Option<usize> }` (non-privileged)
    - `StartTerminal { session_id: String, cols: u16, rows: u16 }` (**privileged**)
    - `RunTerminalInput { session_id: String, data: String }` (**privileged**)
    - `ResizeTerminal { session_id: String, cols: u16, rows: u16 }` (**privileged**)
    - `CloseTerminal { session_id: String }` (**privileged**)
  - New `ServerEvent` variants:
    - `WorkspaceFileList { session_id: String, path: Option<String>, entries: Vec<WorkspaceFileEntry> }`
    - `WorkspaceFileContent { session_id: String, path: String, start_line: usize, total_lines: usize, truncated: bool, content: String }`
    - `TerminalOutput { session_id: String, data: String }`
    - `TerminalExited { session_id: String, exit_code: Option<i32> }`

- [x] **Step 1: Write failing protocol v11 roundtrip & privilege tests**

In `crates/zeal-protocol/tests/protocol_roundtrip.rs`, add `roundtrip_phase_4b_files_and_terminal_types` and assert `StartTerminal`, `RunTerminalInput`, `ResizeTerminal`, `CloseTerminal` are privileged while `ListWorkspaceFiles` / `ReadWorkspaceFile` are non-privileged.

- [x] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-protocol`
Expected: FAIL.

- [x] **Step 3: Implement protocol v11 types and update workspace match sites**

Update `crates/zeal-protocol/src/lib.rs` and exhaustive match arms across `zeal-core`, `zeal-daemon`, `zeal-tui`, and `zeal-gui`.

- [x] **Step 4: Run full workspace checks**

Run: `cargo fmt --all -- --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace`
Expected: PASS.

- [x] **Step 5: Commit**

```powershell
git add crates/zeal-protocol crates/zeal-core crates/zeal-daemon crates/zeal-tui crates/zeal-gui
git commit -m "feat(protocol): bump protocol to v11 with workspace file viewer and interactive terminal events"
```

---

### Task 2: Protected File Viewer Queries & Daemon-Managed Interactive PTY (`zeal-core`, `zeal-daemon`)

**Files:**
- Create: `crates/zeal-core/src/terminal.rs`
- Modify: `crates/zeal-core/Cargo.toml` (add `portable-pty` if not already direct)
- Modify: `crates/zeal-core/src/engine.rs`, `crates/zeal-core/src/lib.rs`, `crates/zeal-core/src/transport.rs`, `crates/zeal-daemon/src/server.rs`
- Test: `crates/zeal-core/tests/workspace_files_and_terminal.rs`

**Interfaces:**
- Consumes: `zeal-protocol` (v11), `crate::permissions::PermissionBroker`, `crate::code_intel::is_excluded`, `zeal-tools::read_file`, `zeal-process::scrubbed_child_env`
- Produces:
  - `pub struct TerminalManager`: `start(session_id, cwd, cols, rows, on_output, on_exit, on_spawn)`, `write_input(session_id, data)`, `resize(session_id, cols, rows)`, `close(session_id)` (RAII cleanup on drop killing all active PTY process trees!)
  - `CoreEngine` handling of `ListWorkspaceFiles`, `ReadWorkspaceFile`, `StartTerminal`, `RunTerminalInput`, `ResizeTerminal`, `CloseTerminal`

- [x] **Step 1: Write failing file-guard & interactive PTY tests**

In `crates/zeal-core/tests/workspace_files_and_terminal.rs`, write tests:
- `workspace_file_browser_lists_non_secret_files_and_blocks_env_and_traversal`: creates `src/main.rs`, `.env.local`, and `../outside.txt`; asserts `ListWorkspaceFiles` omits `.env.local`, `ReadWorkspaceFile("src/main.rs")` succeeds, and `ReadWorkspaceFile(".env.local")` / `ReadWorkspaceFile("../outside.txt")` are rejected!
- `interactive_terminal_starts_scrubs_zeal_env_runs_command_and_closes_cleanly`: starts a terminal session via `CoreEngine`, writes an echo command + env check via `RunTerminalInput`, asserts `TerminalOutput` receives output and zero `ZEAL_*` vars leak, resizes, and closes cleanly emitting `TerminalExited`.
- `unprivileged_caller_rejected_on_terminal_commands`: asserts `allow_privileged == false` returns `CommandOutcome::Rejected` for `StartTerminal` and `RunTerminalInput`.

- [x] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-core --test workspace_files_and_terminal`
Expected: FAIL.

- [x] **Step 3: Implement `terminal.rs` and wire into `CoreEngine` / `DaemonServer`**

- Invoke `ChildPidCallback` immediately after spawning the PTY child so `zeal-daemon` registers it in `ChildPidRegistry`.
- `TerminalOutput` / `TerminalExited` are ephemeral live stream events (broadcast without bloating SQLite `events` table on every keystroke!).

- [x] **Step 4: Run full workspace checks**

Run: `cargo fmt --all -- --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace`
Expected: PASS.

- [x] **Step 5: Commit**

```powershell
git add Cargo.toml Cargo.lock crates/zeal-core crates/zeal-daemon
git commit -m "feat(core,daemon): add protected workspace file browser and managed interactive PTY terminal"
```

---

### Task 3: Right Pane Pure Models — Side Chat, Diffs & Worktrees, Files, Checkpoints (`zeal-gui`)

**Files:**
- Create: `crates/zeal-gui/src/right_pane.rs`
- Modify: `crates/zeal-gui/src/state.rs` (integrate `RightPaneState` + `LeftPaneState` into `GuiState::apply_event`)
- Modify: `crates/zeal-gui/src/lib.rs`
- Test: `crates/zeal-gui/tests/mission_control_state.rs`

**Interfaces:**
- Consumes: `zeal-protocol` (v11), `crate::state::GuiState`
- Produces:
  - `pub enum RightPaneTab { SideChat, Diffs, Files, Checkpoints, Terminal }`
  - `pub struct SideChatPanelState` (questions/answers, streaming state, promote-to-main command builder)
  - `pub struct DiffPanelState` (active `worktree_id`, `Vec<FileDiff>`, `HashSet<String>` accepted hunk IDs, inline `Vec<ReviewFinding>` matched to hunks via `findings_for_hunk(&self, file, hunk)`, `build_apply_command()`)
  - `pub struct FileViewerState` (entries, open file path/content, `selected_lines: Option<(usize, usize)>`, `format_line_range_mention() -> Option<String>` producing `"@path:L10-L24"`)
  - `pub struct CheckpointsPanelState` (`Vec<CheckpointSummary>`, last restore report)
  - `pub struct LeftPaneState` (grouped workspaces -> sessions, active `Vec<TaskSummary>`, `Vec<SubagentSummary>`, `Vec<ProviderHealthEntry>`)

- [ ] **Step 1: Write failing Mission Control panel state tests**

In `crates/zeal-gui/tests/mission_control_state.rs`, write tests:
- `diff_panel_maps_inline_review_findings_and_builds_selective_apply`: feeds `DiffUpdated` (2 hunks) + `CrossReviewCompleted` (finding on line inside hunk 1 + file-level finding with `line: None`), toggles hunk 2 off, verifies finding-to-hunk mapping and `build_apply_command()` includes only hunk 1.
- `file_viewer_formats_line_range_mention_for_main_and_side_chat`: selects lines `12..=25` of `crates/zeal-gui/src/state.rs`, asserts `format_line_range_mention()` returns `Some("@crates/zeal-gui/src/state.rs:12-25")`.
- `side_chat_checkpoints_and_left_pane_track_live_events`: feeds `SideChatQuestion`/`SideChatAnswer`, `CheckpointList`, `TaskQueueUpdated`, `SubagentUpdated`, and `ProviderHealthUpdated` into `GuiState` and verifies all pane states update cleanly.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-gui --test mission_control_state`
Expected: FAIL.

- [ ] **Step 3: Implement `crates/zeal-gui/src/right_pane.rs` and update `state.rs`**

- Keep all pane state updates inside `GuiState::apply_event` so both live and replayed events stay consistent.

- [ ] **Step 4: Run full workspace checks**

Run: `cargo fmt --all -- --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace`
Expected: PASS.

- [ ] **Step 5: Commit**

```powershell
git add crates/zeal-gui
git commit -m "feat(gui): add Left/Right Mission Control panel state models for Side Chat, Diffs, Files, and Checkpoints"
```

---

### Task 4: Pure `vt100` Embedded Terminal Reducer & Screen Grid (`zeal-gui`)

**Files:**
- Modify: `Cargo.toml` & `crates/zeal-gui/Cargo.toml` (add `vt100`)
- Create: `crates/zeal-gui/src/terminal_model.rs`
- Modify: `crates/zeal-gui/src/right_pane.rs` & `crates/zeal-gui/src/lib.rs`
- Test: unit tests in `crates/zeal-gui/src/terminal_model.rs`

**Interfaces:**
- Consumes: `vt100`
- Produces:
  - `pub struct TerminalCell { pub ch: String, pub fg: TermColor, pub bg: TermColor, pub bold: bool }`
  - `pub struct TerminalScreen`: `new(rows: u16, cols: u16)`, `process_bytes(&mut self, bytes: &[u8])`, `resize(&mut self, rows: u16, cols: u16)`, `visible_lines(&self) -> Vec<String>`, `cursor_position(&self) -> (u16, u16)`, `exited(&self) -> Option<i32>`

- [x] **Step 1: Write failing VT100 terminal screen tests**

In `crates/zeal-gui/src/terminal_model.rs`, write tests:
- `vt100_screen_renders_ansi_colors_cursor_moves_and_split_utf8`: feeds ANSI colored output, `\r\n`, split escape sequences (`"\x1b["` followed by `"32mOK\x1b[0m"`), and multi-byte UTF-8 across chunks; asserts `visible_lines()` contains `"OK"` with accurate cursor position.
- `vt100_screen_resizes_safely_without_panic`: tests resizing down to `(5, 20)` and back up to `(40, 120)`.

- [x] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-gui terminal_model`
Expected: FAIL.

- [x] **Step 3: Implement `crates/zeal-gui/src/terminal_model.rs`**

- Wrap `vt100::Parser::new(rows, cols, 1000)` cleanly, wiring `ServerEvent::TerminalOutput` and `ServerEvent::TerminalExited` into `GuiState`.

- [x] **Step 4: Run full workspace checks**

Run: `cargo fmt --all -- --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace`
Expected: PASS.

- [x] **Step 5: Commit**

```powershell
git add Cargo.toml Cargo.lock crates/zeal-gui
git commit -m "feat(gui): add vt100-backed embedded terminal screen model"
```

---

### Task 5: Keyboard-First Command Palette (`Ctrl/Cmd+K`) (`zeal-gui`)

**Files:**
- Create: `crates/zeal-gui/src/palette.rs`
- Modify: `crates/zeal-gui/src/state.rs` & `crates/zeal-gui/src/lib.rs`
- Test: unit tests in `crates/zeal-gui/src/palette.rs`

**Interfaces:**
- Consumes: `crate::state::GuiState`
- Produces:
  - `pub enum PaletteAction { NewSession, SwitchSession(String), OpenSideChat, OpenDiffs, OpenFiles, OpenCheckpoints, OpenTerminal, ToggleLeftPane, ToggleRightPane, ToggleFocusMode, SwitchBackendHandoff, SetAutonomyMode(AutonomyMode), CompactSession, OpenSettings, OpenFile(String) }`
  - `pub struct PaletteItem { pub label: String, pub category: String, pub shortcut: Option<String>, pub action: PaletteAction }`
  - `pub struct CommandPaletteState`: `open(&mut self, items: Vec<PaletteItem>)`, `close(&mut self)`, `set_query(&mut self, q: String)`, `filtered_items(&self) -> Vec<&PaletteItem>`, `move_up(&mut self)`, `move_down(&mut self)`, `confirm(&mut self) -> Option<PaletteAction>`

- [x] **Step 1: Write failing Command Palette fuzzy search & bounds tests**

In `crates/zeal-gui/src/palette.rs`, write tests:
- `palette_fuzzy_ranks_matches_and_handles_empty_results_safely`: verifies `"sich"` matches `"Open Side Chat"`, `"zzzzzz"` yields 0 items where `move_up`/`move_down`/`confirm` return `None` without panicking, and `confirm()` returns the selected `PaletteAction` and closes the palette.

- [x] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-gui palette`
Expected: FAIL.

- [x] **Step 3: Implement `crates/zeal-gui/src/palette.rs`**

- Subsequence fuzzy matcher favoring prefix & word-boundary matches, clamping `selected_index` whenever `query` changes.

- [x] **Step 4: Run full workspace checks**

Run: `cargo fmt --all -- --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace`
Expected: PASS.

- [x] **Step 5: Commit**

```powershell
git add crates/zeal-gui
git commit -m "feat(gui): add keyboard-first Ctrl/Cmd+K Command Palette fuzzy matcher and state"
```

---

### Task 6: Render 3-Pane Mission Control, Focus Mode & Palette Views in GPUI (`zeal-gui`)

**Files:**
- Create: `crates/zeal-gui/src/views/left_pane.rs`
- Create: `crates/zeal-gui/src/views/right_pane.rs`
- Create: `crates/zeal-gui/src/views/palette_modal.rs`
- Modify: `crates/zeal-gui/src/views/mod.rs` & `crates/zeal-gui/src/lib.rs`
- Test: `crates/zeal-gui/tests/mission_control_state.rs` (add Focus Mode & palette action dispatch integration checks)

**Interfaces:**
- Consumes: `crate::state::GuiState`, `crate::right_pane`, `crate::terminal_model`, `crate::palette`, `crate::bridge::GuiBridge`, `gpui`
- Produces:
  - Full 3-pane GPUI layout: collapsible `LeftPane` + centered `Chat`/`Launchpad` + collapsible tabbed `RightPane` (`Side Chat`, `Diffs`, `Files`, `Checkpoints`, `Terminal`) + `CommandPaletteModal` overlay (`Ctrl/Cmd+K`) + Focus Mode (`both panes collapsed`).

- [ ] **Step 1: Write failing Focus Mode & palette action dispatch tests**

In `crates/zeal-gui/tests/mission_control_state.rs`, add `focus_mode_and_palette_actions_toggle_panes_and_tabs` verifying toggling Focus Mode collapses both panes and palette actions switch Right Pane tabs and emit corresponding `ClientCommand`s.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-gui --test mission_control_state`
Expected: FAIL.

- [ ] **Step 3: Implement `left_pane.rs`, `right_pane.rs`, `palette_modal.rs` and wire into root GPUI view**

- Wire `Ctrl+K` / `Cmd+K` to open Command Palette, `[◧]` / `[◨]` titlebar buttons to toggle panes, and every Right Pane action (`Promote to Main`, `Merge Selected Hunks`, `Cross-Review`, `Address Findings`, `Attach @file:L1-L2`, `Rewind`, Terminal keypresses & resize) through `GuiBridge::send`.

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
git add crates/zeal-gui
git commit -m "feat(gui): render 3-pane Mission Control, embedded terminal, Focus Mode, and Command Palette"
```

---

## Phase 4B Exit Checklist

- [ ] Slide-in Left Pane displays workspaces, threads, active tasks/subagents, and live Provider/ACP health & cooldown badges.
- [ ] Slide-in Right Pane tabs work end-to-end over `zeal-protocol`: Side Chat, Diffs & Worktrees (with inline cross-review findings + selective hunk merge), Files (protected-path-safe + `@file:L1-L2`), Checkpoints (rewind/undo), and Embedded PTY Terminal (`vt100` + privileged daemon PTY).
- [ ] Collapsing both panes enters Focus Mode; `Ctrl/Cmd+K` opens the fuzzy Command Palette.
- [ ] All workspace checks (`fmt`, `clippy -D warnings`, `test`) pass cleanly on Windows CI.
