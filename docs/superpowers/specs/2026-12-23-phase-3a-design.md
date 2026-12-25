# Phase 3A Design — Generic ACP Adapter, `zeal acp-serve`, Smart Git Worktrees & Hunk Diff Review

**Date:** 2026-12-23
**Status:** Ready for Implementation
**Architecture Spec:** `docs/ARCHITECTURE_SPEC.md` (§6.2, §7.1, §7.4, §12 Phase 3)
**Depends On:** Phase 2A (`main` at `280c59c`). Zero dependency on Phase 2B — safe to build in parallel with Phase 2B.

---

## 1. Intent & Exit Criteria

Phase 3A delivers two high-value, independent foundations of Phase 3:
1. **Universal ACP Interoperability (`zeal-agents`, `zeal-cli`):** A generic JSON-RPC 2.0 ACP client adapter unlocking **Antigravity (`agy acp`)**, **Gemini CLI**, **OpenCode**, and any custom ACP binary registered in `config.toml` behind Zeal's `AgentBackend` trait and `PermissionBroker`, plus `zeal acp-serve` so external editors (Zed, JetBrains) can drive Zeal natively.
2. **Smart Git Worktrees & Hunk-by-Hunk Diff Review (`zeal-workspace`, `zeal-core`, `zeal-tui`):** Isolated `.zeal/worktrees/<id>` worktrees on dedicated `zeal/<session>/<agent>` branches using `zeal-workspace`'s isolated `GitBinary`, paired with a `similar`-based hunk diff engine and an interactive TUI hunk review drawer (`Ctrl+D`) that accepts/rejects individual hunks and merges cleanly back to the primary checkout.

**Exit Criteria:**
1. `AcpBackend` drives any ACP v1 JSON-RPC stdio binary (with built-in presets for `agy`, `gemini`, `opencode` and custom `[acp.agents.<name>]` entries), routing `session/request_permission` fail-closed through `PermissionBroker` and verified by deterministic recorded-transcript contract tests in CI.
2. Project-local custom ACP binaries declared in `.zeal/config.toml` remain inert until hash-pinned Workspace Trust (D19) is granted.
3. `zeal acp-serve` exposes Zeal's `CoreEngine` as a standard ACP server over JSON-RPC stdio (`initialize`, `session/new`, `session/prompt`, `session/cancel`, streaming `session/update`, and `session/request_permission`).
4. `WorktreeManager` creates, inspects, cleans up, and removes isolated Git worktrees on Windows/macOS/Linux cleanly (handling Windows locks and long paths).
5. `HunkDiffEngine` computes file/hunk diffs between a worktree and base branch and applies only user-selected hunks cleanly (rolling back atomically on conflict), usable end-to-end via the TUI Diff Review drawer (`Ctrl+D`) and `zeal worktree` CLI.

---

## 2. Approaches Considered

### A. ACP JSON-RPC Implementation
1. **Focused internal JSON-RPC 2.0 ACP v1 module in `zeal-agents` (`acp.rs` + `acp_server.rs`) — Selected**
   - Matches our battle-tested `codex.rs` JSON-RPC 2.0 pattern using `serde_json` + `ManagedChild` + `apply_scrubbed_env`.
   - Zero dependency on rapidly churning pre-1.0 external SDK crates; full control over tolerant parsing of unknown `session/update` variants, Windows npm `.cmd` resolution (PR #5), and fail-closed `session/request_permission`.
2. **External `agent-client-protocol` crate — Deferred**
   - Adds tight coupling to draft SDK trait signatures and async runtime constraints (`!Send` local sets in some versions) that conflict with Zeal's `Send + Sync` `AgentBackend` trait.

### B. Worktree Hunk Application Strategy
1. **Pure-Rust `similar` hunk computation + deterministic per-file hunk patch application with atomic rollback — Selected**
   - Computes structured `FileDiff` / `DiffHunk` objects directly in `zeal-workspace` (zero dependency on `git apply` quirks or Windows CRLF patch rejections), preserving original line endings and restoring all touched files if any hunk fails to apply.
2. **Shelling out to `git apply --unidiff-zero` — Rejected**
   - Brittle with selective hunk subsets, Windows CRLF/autocrlf settings, and partial failure rollback.

---

## 3. Component Design

### 3.1 `zeal-protocol` (v5)
- Bump `PROTOCOL_VERSION = 5`.
- Add `BackendKind::Acp` (with `acp_agent: Option<String>` on `CreateSession`, `SetSessionBackend`, `SessionSummary`, `SessionUpdated`).
- Add Worktree & Diff types: `CheckoutMode { Local, Worktree }`, `WorktreeSummary { id, session_id, path, branch, base_ref, changed_files, status }`, `DiffLineKind { Context, Add, Remove }`, `DiffLine`, `DiffHunk { id, old_start, old_lines, new_start, new_lines, lines, accepted }`, `FileDiff { path, status, hunks }`.
- Add `ClientCommand`: `CreateWorktree { session_id, label }`, `ListWorktrees { session_id }`, `GetWorktreeDiff { worktree_id }`, `ApplyWorktreeHunks { worktree_id, selected_hunk_ids: Vec<String> }`, `RemoveWorktree { worktree_id, force: bool }`.
- Add `ServerEvent`: `WorktreeStatusChanged { worktree: WorktreeSummary }`, `WorktreeList { worktrees: Vec<WorktreeSummary> }`, `DiffUpdated { worktree_id: String, files: Vec<FileDiff> }`, `WorktreeMerged { worktree_id: String, applied_files: Vec<String>, applied_hunks: usize }`.

### 3.2 `zeal-workspace` — Smart Git Worktrees & Hunk Diff Engine
- `crates/zeal-workspace/src/worktree.rs`:
  - `WorktreeManager::new(git: GitBinary, repo_root: PathBuf)`.
  - Creates worktrees under `<repo_root>/.zeal/worktrees/<worktree-id>` on branch `zeal/<session-short>/<id>` from current `HEAD` (recording `base_commit_oid`).
  - Retries transient Windows index/file-lock errors with bounded backoff; scrubs `GIT_*` env via `GitBinary`.
  - `list_worktrees()`, `remove_worktree(id, force)` (removes worktree directory + deletes branch safely), `prune_orphans()`.
- `crates/zeal-workspace/src/diff.rs`:
  - `compute_worktree_diff(base_root_or_oid, worktree_root, git)` collects modified, added, and deleted tracked/untracked non-secret files (filtering out `.git`, `.zeal`, `.env*` via existing `filter::is_builtin_secret`).
  - Uses `similar::TextDiff::from_lines` to generate structured `FileDiff` + stable `DiffHunk` IDs (`<path>#<index>:<content-hash>`).
  - Git runs with all hooks (also those in settings, in newer versions of git) and all filter drivers, fsmonitor, submodules, and object fetching switched off, because their settings can name programs. This includes filters in the user's own settings: Git LFS, for example, reads further settings from the repository. Filtered files therefore appear as they are stored.
  - `apply_selected_hunks(target_root, worktree_root, diffs, selected_ids)`: validates every hunk's context against current `target_root` before mutating; preserves CRLF/LF; backs up original bytes in memory and restores all touched files if any write fails.

### 3.3 `zeal-agents` — Generic `AcpBackend` & `AcpServer`
- `crates/zeal-agents/src/acp.rs`:
  - `AcpAgentPreset`: built-in defaults for `agy` (`agy acp`), `gemini` (`gemini --experimental-acp`), `opencode` (`opencode acp`), plus custom `AcpAgentConfig { name, command, args, env, permission_timeout }`.
  - Spawns via `ManagedChild` + `apply_scrubbed_env` + Windows npm/PATH resolution (`process.rs` from PR #5), calling `on_spawn(pid)` for D18 `ChildPidRegistry`. Refuses to start while the project configuration is untrusted, or if a `.env` or `.gemini/.env` file of the workspace or a directory above it (except the user's home) sets variables such as `NODE_OPTIONS`. The check is stricter than the parsers of the agents: a commented-out assignment counts too. The trust review pins `.gemini/.env` without showing its content.
  - Speaks ACP JSON-RPC 2.0 over stdio: `initialize` → `session/new` (or `session/load` when `external_session_id` is set and supported) → `session/prompt` → streaming `session/update` (`agent_message_chunk`, `agent_thought_chunk`, `tool_call`, `tool_call_update`) → `session/request_permission` (routed fail-closed to `PermissionCallback`, answering with selected `allow_once` / `reject_once` optionId; an agent that offers only `allow_always` gets `cancelled`) → `session/cancel` on cancel.
- `crates/zeal-agents/src/acp_server.rs`:
  - `run_acp_server<R, W>(reader, writer, handler)` implementing the server side of ACP JSON-RPC 2.0 (`initialize`, `session/new`, `session/prompt`, `session/cancel`, emitting `session/update` notifications and `session/request_permission` requests back to Zed/JetBrains).

### 3.4 `zeal-core`, `zeal-tui` & `zeal-cli`
- `zeal-core`: `AcpSettings` in `ZealConfig` (custom project ACP entries require Workspace Trust D19; untrusted repos cannot execute repo-defined ACP binaries!), `worktrees` table in SQLite (`SCHEMA_VERSION = 2`), `CoreEngine` commands for worktree lifecycle + hunk diff/merge, and `AcpBackend` registration in `BackendRegistry`.
- `zeal-tui`: `Ctrl+P` shows configured ACP agents (`ACP: agy`, `ACP: gemini`, etc.); `Ctrl+D` opens the Hunk Diff Review overlay (file/hunk list, colored `+`/`-` diff preview, `Space` toggle hunk accept/reject, `m` apply selected hunks, `x` discard worktree).
- `zeal-cli`: `--backend acp --acp-agent <name>` on `zeal` and `zeal run`, `zeal acp-serve` subcommand (logging strictly to stderr!), and `zeal worktree ls|diff|merge|rm`.
