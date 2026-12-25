# Phase 4B Design — GPUI 3-Pane Mission Control, Embedded Terminal & Command Palette

**Date:** 2026-12-25
**Status:** Approved
**Architecture Spec:** `docs/ARCHITECTURE_SPEC.md` (§5.5, §5.7, §6, §7.2, §9.1, §12 Phase 4)
**Depends On:** Phase 4A (`PROTOCOL_VERSION = 10`, `zeal-gui` shell & core chat canvas).

---

## 1. Intent & Exit Criteria

Phase 4B completes the collapsible **3-Pane Mission Control** desktop workspace in `zeal-gui`, giving full desktop parity with every Phase 0–3C core workflow: slide-in Left Pane (workspaces, threads, active tasks/subagents, provider/ACP health), slide-in tabbed Right Pane (Side Chat, Diffs & Worktrees with inline cross-review findings, Files viewer with select-lines-to-`@file:L1-L2`, Checkpoints rewind timeline, and Embedded PTY Terminal), Focus Mode, and the keyboard-first Command Palette (`Ctrl/Cmd+K`).

**Exit Criteria:**
1. **Left Pane (Slide-in):** Lists workspaces, threads (grouped/filterable), active background tasks & subagents (with cancel/attach), and live Provider/ACP health + rate-limit countdown badges.
2. **Right Pane (Slide-in Tabbed):**
   - **Side Chat tab:** Zero-pollution quick ask wired to `SendSideChatMessage` / `PromoteSideChatToMain` / `CancelSideChat`.
   - **Diffs & Worktrees tab:** Split/unified hunk-by-hunk accept/reject (`ApplyWorktreeHunks`), inline cross-agent review findings (`RequestCrossReview`), 1-click "Address findings" (`AddressReviewFindings`), and discard worktree (`RemoveWorktree`).
   - **Files tab:** Workspace file tree (`ListWorkspaceFiles`) + line-numbered code viewer (`ReadWorkspaceFile`, strictly enforcing protected-path exclusions!) + select-line-range shortcut inserting `@path:Lstart-Lend` into Main Chat or Side Chat.
   - **Checkpoints tab:** Visual checkpoint timeline (`ListCheckpoints`) with 1-click rewind & undo (`RestoreCheckpoint`).
   - **Terminal tab:** Live interactive terminal backed by daemon-managed `portable-pty` + pure-Rust `vt100` screen buffer (`StartTerminal`, `RunTerminalInput`, `ResizeTerminal`, `CloseTerminal`), wrapped in `SandboxRunner` / `ZEAL_*` env scrubbing.
3. **Focus Mode & Command Palette (`Ctrl/Cmd+K`):** Collapsing both panes restores the zero-clutter centered canvas; `Ctrl/Cmd+K` fuzzy-searches sessions, files, and actions (switch backend/handoff, toggle mode, rewind checkpoint, open Side Chat, toggle panes, open Settings).
4. All pure panel models, file-path security guards, PTY terminal bridge, `vt100` screen reducer, and Command Palette fuzzy matcher are unit/integration tested headlessly on `windows-latest` CI.

---

## 2. Approaches Considered

### A. Embedded Terminal Architecture
1. **Daemon-owned `portable-pty` session + `vt100` grid in `zeal-gui` (`zeal-protocol` v11 events) — Selected**
   - Respects `AGENTS.md` §2 ("Headless core, thin frontends"): the PTY lives in `zeal-core` / `zeal-daemon` (scrubbing `ZEAL_*` env vars, registering child PID in `ChildPidRegistry` per D18, and cleaning up via Job Objects), while `zeal-gui` simply renders the `vt100::Parser` cell grid and forwards keystrokes via privileged `RunTerminalInput`.
   - Even allows re-attaching or sharing terminal context (`@terminal`) cleanly later!
2. **Spawning local shells directly inside `zeal-gui` — Rejected**
   - Violates headless-core architecture and bypasses daemon `ChildPidRegistry` tracking (D18).

### B. Workspace File Viewer Safety
1. **Daemon-served `ListWorkspaceFiles` / `ReadWorkspaceFile` enforcing `PermissionBroker` & `code_intel::is_excluded` — Selected**
   - Never bypasses canonical path / symlink / `.env*` / `.git` / `<state_dir>` protections even when browsing files in the GUI Right Pane, and works cleanly if Zeal later supports remote/SSH daemons.

---

## 3. Component Design

### 3.1 `zeal-protocol` (v11)
- Bump `PROTOCOL_VERSION = 11` (from v10).
- Add `WorkspaceFileEntry { path: String, is_dir: bool, size_bytes: Option<u64> }`.
- Add `ClientCommand`:
  - `ListWorkspaceFiles { session_id: String, #[serde(default)] path: Option<String> }` (non-privileged)
  - `ReadWorkspaceFile { session_id: String, path: String, #[serde(default)] start_line: Option<usize>, #[serde(default)] end_line: Option<usize> }` (non-privileged; protected paths rejected server-side!)
  - `StartTerminal { session_id: String, cols: u16, rows: u16 }` (**privileged** — D18!)
  - `RunTerminalInput { session_id: String, data: String }` (**privileged** — D18!)
  - `ResizeTerminal { session_id: String, cols: u16, rows: u16 }` (**privileged**)
  - `CloseTerminal { session_id: String }` (**privileged**)
- Add `ServerEvent`:
  - `WorkspaceFileList { session_id: String, path: Option<String>, entries: Vec<WorkspaceFileEntry> }`
  - `WorkspaceFileContent { session_id: String, path: String, start_line: usize, total_lines: usize, truncated: bool, content: String }`
  - `TerminalOutput { session_id: String, data: String }`
  - `TerminalExited { session_id: String, exit_code: Option<i32> }`

### 3.2 `zeal-core` — Workspace File Browsing & Managed Interactive PTY
- `crates/zeal-core/src/terminal.rs`: `TerminalManager` managing one interactive `portable-pty` shell per session (default shell: `powershell.exe` / `cmd.exe` on Windows, `$SHELL` / `/bin/sh` on Unix), scrubbing `ZEAL_*` env vars, invoking `ChildPidCallback` (D18), enforcing Windows Job Object / Unix process-group cleanup on `CloseTerminal` or drop, and streaming `TerminalOutput` / `TerminalExited` events.
- `CoreEngine`: wires `ListWorkspaceFiles` (respecting `.gitignore`/`.zealignore` and excluding `.git`/`.zeal`/`.env*`) and `ReadWorkspaceFile` (canonicalized inside workspace root, strictly rejecting hard-protected secret/state paths and capping at 64 KiB / 800 lines).

### 3.3 `zeal-gui` — Mission Control Views & Command Palette
- **`right_pane.rs` & pure sub-models:**
  - `RightPaneTab { SideChat, Diffs, Files, Checkpoints, Terminal }`
  - `TerminalScreen` wrapping `vt100::Parser` (pure headless-testable ANSI/VT100 grid reducer)
  - `FileViewerState` (directory tree, selected file lines, line-range selection -> `"@path:L10-L24"` pill helper)
  - `DiffPanelState` (hunk selection toggles, inline `ReviewFinding` badges, `ApplyWorktreeHunks`, `RequestCrossReview`, `AddressReviewFindings`)
- **`left_pane.rs`:** Workspaces, Threads list, Active Tasks & Subagents list, Provider/ACP health & rate-limit badges, Settings shortcut button.
- **`palette.rs`:** `CommandPaletteState` (`Ctrl/Cmd+K`) with fuzzy scoring over static actions + live sessions + workspace files.
