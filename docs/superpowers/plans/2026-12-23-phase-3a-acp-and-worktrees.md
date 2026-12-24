# Phase 3A — Generic ACP Adapter, `zeal acp-serve`, Smart Git Worktrees & Hunk Diff Review Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add universal ACP client support (`agy acp`, Gemini CLI, OpenCode, and custom ACP binaries), `zeal acp-serve` for external editors, and smart Git worktrees with interactive hunk-by-hunk diff review and selective merge.

**Architecture:** `zeal-protocol` (v5) adds `BackendKind::Acp` and worktree/hunk-diff wire types. `zeal-workspace` adds `WorktreeManager` (reusing its isolated `GitBinary`) and `HunkDiffEngine` (powered by `similar` with atomic rollback on apply failure). `zeal-agents` adds `AcpBackend` (JSON-RPC 2.0 stdio client reusing `ManagedChild` + Windows safe launch) and `acp_server` (JSON-RPC 2.0 stdio server). `zeal-core` wires ACP config (respecting Workspace Trust D19), SQLite `worktrees` metadata (`SCHEMA_VERSION = 2`), and worktree/diff commands; `zeal-tui` adds the `Ctrl+D` hunk review overlay and ACP picker entries; `zeal-cli` adds `zeal acp-serve` and `zeal worktree`.

**Tech Stack:** Rust 2024, `tokio`, `tokio-util`, `serde`, `serde_json`, `similar`, `thiserror`, `tracing`, `rusqlite` (`bundled`), `ratatui`, `crossterm`, `clap`, `anyhow`, `tempfile` (dev).

**Spec:** `docs/superpowers/specs/2026-12-23-phase-3a-design.md` and `docs/ARCHITECTURE_SPEC.md` (§6.2, §7.1, §7.4, §12 Phase 3)

## Global Constraints

- **Language & License:** 100% Pure Rust, Rust 2024 edition, dual `Apache-2.0 OR MIT` (D17).
- **Crate Boundaries (`AGENTS.md` §2):** `zeal-workspace` has zero dependency on other Zeal crates; `zeal-agents` depends only on `zeal-protocol`; `zeal-core` never depends on `zeal-daemon` or UI crates; `zeal-tui` speaks only `zeal-protocol`.
- **Errors & Logging:** `thiserror` in libraries, `anyhow` only in `zeal-cli`; zero `.unwrap()`/`.expect()` outside tests; `zeal acp-serve` must write ONLY JSON-RPC frames to `stdout` (all `tracing` logs strictly to `stderr`).
- **Security Invariants (D6, D18, D19):**
  - `AcpBackend` never bypasses permissions; every `session/request_permission` routes through `PermissionBroker` and fails closed on timeout/cancel.
  - Spawned ACP child PIDs invoke `on_spawn(pid)` (registered in `zeal-daemon`'s `ChildPidRegistry`), scrub `ZEAL_*` env vars, and never launch executables from the workspace working directory (PR #5 hardening).
  - Custom ACP binaries declared in repo-local `.zeal/config.toml` remain inert until Workspace Trust (D19) is granted.
  - Worktree diffing and selective merge exclude protected secret files (`.env*`, `*.pem`, `*.key`, `.git`, `.zeal`) via `zeal_workspace::is_builtin_secret`.
- **Zero Warnings:** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace` must pass at every task boundary.

## Review Focus

1. **Selective hunk apply conflict & partial-write corruption** — Applying selected hunks when the target file diverged (or when hunk 2 of 2 fails) must return a typed conflict error and leave ALL files in `target_root` completely unmodified (pinned in Task 3).
2. **Worktree diff leaking `.env*` / secret files or CRLF corruption** — Added/modified `.env.local` in a worktree must be excluded from `FileDiff`, and applying selected hunks to a Windows CRLF file must preserve `\r\n` (pinned in Task 3).
3. **ACP permission fail-closed, unknown updates & cancel cleanup** — Unknown `session/update` variants must be ignored without aborting; cancelling or timing out on `session/request_permission` must send a `cancelled`/reject response and kill the ACP child process tree (pinned in Task 4).
4. **Untrusted repo attempting to execute a project-defined ACP binary (D19)** — Opening an untrusted repo with `[acp.agents.evil] command = ...` in `.zeal/config.toml` must refuse to load or spawn that binary until Workspace Trust is granted (pinned in Task 5).
5. **`zeal acp-serve` stdout purity** — No `tracing` log or non-JSON-RPC line may ever appear on `stdout` during `zeal acp-serve` execution, or external editors (Zed/JetBrains) will immediately drop the connection (pinned in Task 6).

---

### Task 1: Protocol v5 Extensions for ACP & Worktree Hunk Review (`zeal-protocol`)

**Files:**
- Modify: `crates/zeal-protocol/src/lib.rs`
- Modify: exhaustive match sites in `crates/zeal-core`, `crates/zeal-tui`, `crates/zeal-cli`
- Test: `crates/zeal-protocol/tests/protocol_roundtrip.rs`

**Interfaces:**
- Consumes: existing `zeal-protocol` (v4)
- Produces:
  - `pub const PROTOCOL_VERSION: u32 = 5;`
  - `BackendKind::Acp` (`as_str() -> "acp"`)
  - `pub enum CheckoutMode { Local, Worktree }`
  - `pub enum WorktreeStatus { Active, Merged, Discarded }`
  - `pub struct WorktreeSummary { pub id: String, pub session_id: String, pub path: String, pub branch: String, pub base_oid: String, pub changed_files: u32, pub status: WorktreeStatus, pub created_at: i64 }`
  - `pub enum DiffLineKind { Context, Add, Remove }`
  - `pub struct DiffLine { pub kind: DiffLineKind, pub content: String }`
  - `pub struct DiffHunk { pub id: String, pub old_start: usize, pub old_lines: usize, pub new_start: usize, pub new_lines: usize, pub lines: Vec<DiffLine> }`
  - `pub enum FileDiffStatus { Added, Modified, Deleted }`
  - `pub struct FileDiff { pub path: String, pub status: FileDiffStatus, pub hunks: Vec<DiffHunk> }`
  - New `ClientCommand` variants: `CreateWorktree { session_id: String, label: Option<String> }`, `ListWorktrees { session_id: String }`, `GetWorktreeDiff { worktree_id: String }`, `ApplyWorktreeHunks { worktree_id: String, selected_hunk_ids: Vec<String> }`, `RemoveWorktree { worktree_id: String, force: bool }`, plus `#[serde(default)] acp_agent: Option<String>` on `CreateSession`, `SetSessionBackend`, `SessionSummary`, and `SessionUpdated`.
  - `ClientCommand::is_privileged`: `ApplyWorktreeHunks` and `RemoveWorktree` return `true` (mutates primary checkout / deletes branches; child processes must not self-merge their own worktrees!).
  - New `ServerEvent` variants: `WorktreeStatusChanged { worktree: WorktreeSummary }`, `WorktreeList { worktrees: Vec<WorktreeSummary> }`, `DiffUpdated { worktree_id: String, files: Vec<FileDiff> }`, `WorktreeMerged { worktree_id: String, applied_files: Vec<String>, applied_hunks: usize }`.

- [ ] **Step 1: Write failing protocol v5 roundtrip & privilege tests**

In `crates/zeal-protocol/tests/protocol_roundtrip.rs`, add `roundtrip_phase_3a_acp_and_worktree_types` and assert `ApplyWorktreeHunks` / `RemoveWorktree` are privileged while `ListWorktrees` / `GetWorktreeDiff` are non-privileged.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-protocol`
Expected: FAIL.

- [ ] **Step 3: Implement protocol v5 types and update workspace match sites**

Update `crates/zeal-protocol/src/lib.rs` and minimal exhaustive matches in `zeal-core`, `zeal-tui`, and `zeal-cli`.

- [ ] **Step 4: Run full workspace checks**

Run: `cargo fmt --all -- --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace`
Expected: PASS.

- [ ] **Step 5: Commit**

```powershell
git add crates/zeal-protocol crates/zeal-core crates/zeal-tui crates/zeal-cli
git commit -m "feat(protocol): bump protocol to v5 with ACP backend and worktree diff/merge commands"
```

---

### Task 2: Smart Git Worktree Manager (`zeal-workspace`)

**Files:**
- Create: `crates/zeal-workspace/src/worktree.rs`
- Modify: `crates/zeal-workspace/src/lib.rs`
- Test: `crates/zeal-workspace/tests/worktree_manager.rs`

**Interfaces:**
- Consumes: `crate::git::GitBinary`, `crate::WorkspaceError`
- Produces:
  - `pub struct WorktreeInfo { pub id: String, pub path: PathBuf, pub branch: String, pub base_oid: String }`
  - `pub struct WorktreeManager`
  - `impl WorktreeManager`:
    - `pub fn new(git: GitBinary, repo_root: PathBuf) -> Result<Self, WorkspaceError>` (verifies `repo_root` is inside a Git repo)
    - `pub fn create(&self, session_short: &str, id: &str) -> Result<WorktreeInfo, WorkspaceError>` (creates `<repo_root>/.zeal/worktrees/<id>` on new branch `zeal/<session_short>/<id>` from `HEAD`)
    - `pub fn list(&self) -> Result<Vec<WorktreeInfo>, WorkspaceError>` (parses `git worktree list --porcelain` filtering to `.zeal/worktrees/`)
    - `pub fn remove(&self, id: &str, force: bool) -> Result<(), WorkspaceError>` (runs `git worktree remove` + deletes `zeal/...` branch cleanly)
    - `pub fn prune_orphans(&self) -> Result<usize, WorkspaceError>` (runs `git worktree prune` and cleans stale empty dirs under `.zeal/worktrees/`)

- [ ] **Step 1: Write failing worktree lifecycle tests**

In `crates/zeal-workspace/tests/worktree_manager.rs`, initialize a real temp Git repo and write tests:
- `create_list_edit_and_remove_worktree_isolated_from_primary`: creates a worktree, writes a file inside the worktree, asserts primary checkout is untouched, asserts `list()` returns the worktree, and `remove(id, true)` cleans up both directory and branch.
- `create_rejects_invalid_id_traversal`: asserts IDs containing `..`, `/`, or `\` return `Err(WorkspaceError::Unsupported(_))`.
- `prune_orphans_cleans_manually_deleted_worktree`: deletes a worktree directory manually, calls `prune_orphans()`, and asserts `git worktree list` no longer reports it.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-workspace --test worktree_manager`
Expected: FAIL.

- [ ] **Step 3: Implement `crates/zeal-workspace/src/worktree.rs`**

- Validate `id` and `session_short` strictly (`[a-zA-Z0-9_-]+`, max 48 chars) to prevent path or branch-name injection.
- Reuse `GitBinary` so all `git` invocations are environment-scrubbed and Windows-safe. Retry transient Windows file-lock errors up to 3 times with short backoff on `remove`.

- [ ] **Step 4: Run full workspace checks**

Run: `cargo fmt --all -- --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace`
Expected: PASS.

- [ ] **Step 5: Commit**

```powershell
git add crates/zeal-workspace
git commit -m "feat(workspace): add Smart Git WorktreeManager isolated under .zeal/worktrees"
```

---

### Task 3: Hunk-by-Hunk Diff Engine & Atomic Selective Apply (`zeal-workspace`)

**Files:**
- Modify: `crates/zeal-workspace/Cargo.toml` (add `similar`, `sha2` from workspace deps)
- Create: `crates/zeal-workspace/src/diff.rs`
- Modify: `crates/zeal-workspace/src/lib.rs`
- Test: `crates/zeal-workspace/tests/hunk_diff.rs`

**Interfaces:**
- Consumes: `crate::git::GitBinary`, `crate::filter::is_builtin_secret`, `crate::WorkspaceError`
- Produces:
  - `pub struct WorkspaceDiffLine { pub kind: WorkspaceDiffLineKind, pub content: String }` (`Context`, `Add`, `Remove`)
  - `pub struct WorkspaceDiffHunk { pub id: String, pub old_start: usize, pub old_lines: usize, pub new_start: usize, pub new_lines: usize, pub lines: Vec<WorkspaceDiffLine> }`
  - `pub enum WorkspaceFileDiffStatus { Added, Modified, Deleted }`
  - `pub struct WorkspaceFileDiff { pub path: String, pub status: WorkspaceFileDiffStatus, pub hunks: Vec<WorkspaceDiffHunk> }`
  - `pub struct ApplyReport { pub applied_files: Vec<String>, pub applied_hunks: usize }`
  - `pub fn compute_worktree_diff(git: &GitBinary, worktree_root: &Path, base_oid: &str) -> Result<Vec<WorkspaceFileDiff>, WorkspaceError>`
  - `pub fn apply_selected_hunks(target_root: &Path, worktree_root: &Path, diffs: &[WorkspaceFileDiff], selected_hunk_ids: &HashSet<String>) -> Result<ApplyReport, WorkspaceError>`

- [ ] **Step 1: Write failing hunk diff, secret-exclusion, CRLF & rollback tests**

In `crates/zeal-workspace/tests/hunk_diff.rs`, write tests:
- `computes_two_separate_hunks_and_applies_only_selected_hunk`: modifies lines 2 and 25 of a 30-line CRLF file in a worktree, verifies `compute_worktree_diff` yields 2 distinct hunks, applies ONLY hunk #1 via `apply_selected_hunks`, and asserts line 2 changed, line 25 remained original, AND `\r\n` line endings were preserved!
- `excludes_secret_files_and_supports_added_and_deleted_files`: adds `.env.local` and `new.rs`, deletes `old.rs` in worktree; asserts `.env.local` never appears in `compute_worktree_diff`, while `new.rs` (`Added`) and `old.rs` (`Deleted`) apply cleanly when selected.
- `rolls_back_all_files_atomically_when_second_file_conflicts`: selects hunks across `a.rs` and `b.rs`, mutates `b.rs` in `target_root` so hunk application conflicts, asserts `apply_selected_hunks` returns an error AND `a.rs` in `target_root` is completely unchanged!

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-workspace --test hunk_diff`
Expected: FAIL.

- [ ] **Step 3: Implement `crates/zeal-workspace/src/diff.rs`**

- Use `git status --porcelain=v1 -z` + `git diff --name-status -z <base_oid>` inside `worktree_root` to enumerate changed/added/deleted paths, skipping `.git`, `.zeal`, and `is_builtin_secret(path)`.
- Compute hunks with `similar::TextDiff::from_lines(&base_text, &worktree_text).unified_diff().context_radius(3)` and hash each hunk to produce deterministic `id`.
- In `apply_selected_hunks`: compute every target file's new byte buffer in memory first (verifying context lines match `target_root`), rejecting the entire batch before touching disk if any file conflicts; preserve `\r\n` if the target file used CRLF; keep in-memory backups and roll back on any I/O error.

- [ ] **Step 4: Run full workspace checks**

Run: `cargo fmt --all -- --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace`
Expected: PASS.

- [ ] **Step 5: Commit**

```powershell
git add crates/zeal-workspace
git commit -m "feat(workspace): add similar-based hunk diff engine with atomic selective apply"
```

---

### Task 4: Generic ACP Client Adapter & `AcpServer` (`zeal-agents`)

**Files:**
- Create: `crates/zeal-agents/src/acp.rs`
- Create: `crates/zeal-agents/src/acp_server.rs`
- Modify: `crates/zeal-agents/src/lib.rs` (export `AcpAgentConfig`, `AcpBackend`, `builtin_acp_presets`, `AcpServerHandler`, `run_acp_server`)
- Create: `crates/zeal-agents/tests/fixtures/acp_streaming_turn.ndjson`
- Create: `crates/zeal-agents/tests/fixtures/acp_permission_turn.ndjson`
- Test: `crates/zeal-agents/tests/acp_contract.rs`

**Interfaces:**
- Consumes: `zeal-protocol` (`BackendKind`), `crate::process::{ManagedChild, apply_scrubbed_env, resolve_cli_program}`, `crate::{AgentBackend, AgentError, BackendEvent, BackendPermissionQuery, BackendPermissionReply, BackendTurnRequest, ChildPidCallback, PermissionCallback}`
- Produces:
  - `pub struct AcpAgentConfig { pub name: String, pub command: PathBuf, pub args: Vec<String>, pub env: Vec<(String, String)>, pub permission_timeout: Duration }`
  - `pub fn builtin_acp_presets() -> Vec<AcpAgentConfig>` (`agy` -> `["acp"]`, `gemini` -> `["--experimental-acp"]`, `opencode` -> `["acp"]`)
  - `pub struct AcpBackend` (implements `AgentBackend` returning `BackendKind::Acp`, plus `run_acp_protocol<R, W>(...)` for duplex contract tests)
  - `pub trait AcpServerHandler: Send + Sync`: `new_session`, `prompt` (streaming `AcpServerUpdate`), `cancel`
  - `pub async fn run_acp_server<R, W, H>(reader: R, writer: W, handler: Arc<H>) -> Result<(), AgentError>`

- [ ] **Step 1: Write failing ACP client & server contract tests**

In `crates/zeal-agents/tests/fixtures/` and `crates/zeal-agents/tests/acp_contract.rs`:
- `acp_streaming_turn.ndjson`: server JSON-RPC responses/notifications for `initialize`, `session/new` (`sessionId: "acp-1"`), `session/update` (`agent_thought_chunk`, `tool_call`, `tool_call_update`, `agent_message_chunk`, plus an unknown `future_update` variant), and `session/prompt` result (`stopReason: "end_turn"`).
- `acp_permission_turn.ndjson`: server `session/request_permission` request with `options` (`allow_once`, `reject_once`) + `toolCall`, followed by `agent_message_chunk` and `session/prompt` result.
- Write tests:
  - `acp_client_streams_recorded_turn_and_ignores_unknown_updates`
  - `acp_client_routes_request_permission_allow_and_deny_and_fails_closed_on_timeout_or_cancel`
  - `acp_client_never_inherits_zeal_env_and_has_agy_gemini_opencode_presets`
  - `acp_server_roundtrip_initialize_new_prompt_and_cancel`: runs `run_acp_server` over in-memory duplex streams with a mock `AcpServerHandler` and verifies `initialize` → `session/new` → `session/prompt` streams `session/update` notifications and resolves cleanly, and `session/cancel` cancels an active turn.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-agents --test acp_contract`
Expected: FAIL.

- [ ] **Step 3: Implement `acp.rs` and `acp_server.rs`**

- `acp.rs`: spawn via `resolve_cli_program` + `ManagedChild::spawn` + `apply_scrubbed_env` + `on_spawn(pid)`. Speak JSON-RPC 2.0 NDJSON (`initialize` → `session/new` or `session/load` → `session/prompt`), normalize `session/request_permission` into `BackendPermissionQuery`, respond with chosen `optionId` (or `{"outcome":{"outcome":"cancelled"}}` on cancel/timeout), and send `session/cancel` notification on cancel before killing the child tree.
- `acp_server.rs`: JSON-RPC 2.0 loop reading NDJSON lines from `reader`, dispatching `initialize`, `session/new`, `session/prompt`, `session/cancel`, and writing responses + `session/update` notifications strictly to `writer`.

- [ ] **Step 4: Run full workspace checks**

Run: `cargo fmt --all -- --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace`
Expected: PASS.

- [ ] **Step 5: Commit**

```powershell
git add crates/zeal-agents
git commit -m "feat(agents): add Generic ACP client adapter (agy/gemini/opencode/custom) and AcpServer"
```

---

### Task 5: Wire ACP Registry (Trust-Gated) & Worktree/Diff Commands into `zeal-core`

**Files:**
- Modify: `crates/zeal-core/src/config.rs` (add `AcpSettings` + `AcpAgentEntry` in `ZealConfig`)
- Modify: `crates/zeal-core/src/trust.rs` (ensure project `.zeal/config.toml` `[acp]` custom binaries are ignored when workspace is untrusted per D19!)
- Modify: `crates/zeal-core/src/store.rs` (migrate `SCHEMA_VERSION = 2`: add `worktrees` table + `acp_agent TEXT` column on `sessions`)
- Modify: `crates/zeal-core/src/engine.rs` (register ACP backends by agent name, handle `CreateWorktree`, `ListWorktrees`, `GetWorktreeDiff`, `ApplyWorktreeHunks`, `RemoveWorktree`)
- Modify: `crates/zeal-core/src/transport.rs` & `crates/zeal-daemon/src/server.rs` (forward `WorktreeList` / `DiffUpdated` synthetic replies cleanly)
- Test: `crates/zeal-core/tests/acp_and_worktrees.rs`

**Interfaces:**
- Consumes: `zeal-protocol` (v5), `zeal-workspace` (`WorktreeManager`, `compute_worktree_diff`, `apply_selected_hunks`), `zeal-agents` (`AcpBackend`, `AcpAgentConfig`, `builtin_acp_presets`)
- Produces:
  - `AcpSettings { pub default_agent: String, pub agents: HashMap<String, AcpAgentEntry> }` in `ZealConfig`
  - `CoreEngine` full handling of `CreateWorktree`, `ListWorktrees`, `GetWorktreeDiff`, `ApplyWorktreeHunks`, `RemoveWorktree`, and `BackendKind::Acp` resolution (global presets + trusted project custom ACP binaries)

- [ ] **Step 1: Write failing trust-gating & worktree engine integration tests**

In `crates/zeal-core/tests/acp_and_worktrees.rs`, write tests:
- `untrusted_project_acp_binary_is_rejected_until_trusted`: places `[acp.agents.custom_evil]` in `<repo>/.zeal/config.toml`; asserts `CoreEngine` refuses to launch `custom_evil` while untrusted, and resolves it once `TrustWorkspace` is granted with the matching SHA-256.
- `core_engine_worktree_create_diff_selective_apply_and_remove`: creates a session in a temp Git repo, runs `CreateWorktree`, edits 2 hunks in the worktree, runs `GetWorktreeDiff` verifying `DiffUpdated`, runs `ApplyWorktreeHunks` for 1 hunk verifying `WorktreeMerged` and primary checkout contents, and runs `RemoveWorktree`.
- `unprivileged_caller_rejected_on_apply_worktree_hunks_and_remove_worktree`: verifies `allow_privileged == false` returns `CommandOutcome::Rejected`.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-core --test acp_and_worktrees`
Expected: FAIL.

- [ ] **Step 3: Implement `AcpSettings`, DB migration v2, and `CoreEngine` worktree/ACP wiring**

- Update `store.rs` `SCHEMA_VERSION = 2` inside the existing `IMMEDIATE` migration transaction.
- Enforce Workspace Trust check in `engine.rs` before using any repo-defined `[acp.agents.*]` entry.

- [ ] **Step 4: Run full workspace checks**

Run: `cargo fmt --all -- --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace`
Expected: PASS.

- [ ] **Step 5: Commit**

```powershell
git add crates/zeal-core crates/zeal-daemon
git commit -m "feat(core,daemon): wire trust-gated ACP registry and worktree diff/merge commands"
```

---

### Task 6: TUI Hunk Diff Review Drawer (`Ctrl+D`), ACP Picker & `zeal acp-serve` / `zeal worktree` CLI (`zeal-tui`, `zeal-cli`)

**Files:**
- Create: `crates/zeal-tui/src/diff_view.rs`
- Modify: `crates/zeal-tui/src/app.rs` & `crates/zeal-tui/src/lib.rs` (add `ActiveModal::DiffReview`, `Ctrl+D` binding, ACP agent entries in `Ctrl+P`)
- Modify: `crates/zeal-cli/src/main.rs` (add `BackendArg::Acp`, `--acp-agent`, `zeal acp-serve`, `zeal worktree ls|diff|merge|rm`)
- Test: unit tests in `crates/zeal-tui/src/diff_view.rs` + integration tests in `crates/zeal-cli/tests/acp_and_worktrees_cli.rs`

**Interfaces:**
- Consumes: `zeal-protocol` (v5), `zeal-agents::acp_server`, `zeal-core`, `zeal-daemon`
- Produces:
  - `zeal-tui`: `DiffReviewState` (`Ctrl+D` opens hunk diff review; `Up`/`Down` selects hunk; `Space` toggles accept/reject; `m` emits `ApplyWorktreeHunks`; `x` emits `RemoveWorktree`)
  - `zeal-cli`:
    - `zeal --backend acp --acp-agent agy|gemini|opencode|<custom>`
    - `zeal acp-serve [--no-daemon]` (pure JSON-RPC 2.0 on stdout, tracing strictly on stderr)
    - `zeal worktree ls|diff|merge|rm`

- [ ] **Step 1: Write failing TUI diff-view & `zeal acp-serve` stdout-purity tests**

In `crates/zeal-tui/src/diff_view.rs` and `crates/zeal-cli/tests/acp_and_worktrees_cli.rs`:
- `diff_review_renders_hunks_toggles_selection_and_emits_apply_command`: populates `DiffReviewState` with 2 hunks, toggles hunk 2 off, renders on `TestBackend` asserting `+`/`-` diff lines and `[x]`/`[ ]` checkboxes, and asserts pressing `m` emits `ApplyWorktreeHunks` containing only hunk 1's ID.
- `cli_acp_serve_stdout_contains_only_valid_jsonrpc_and_handles_prompt`: spawns `zeal acp-serve --no-daemon --backend echo`, sends `initialize`, `session/new`, `session/prompt`, reads stdout lines, asserts EVERY single line parses as valid JSON-RPC 2.0 (zero log noise on stdout!) and receives echoed `session/update` + prompt result.
- `cli_help_lists_acp_serve_and_worktree_subcommands`: asserts `zeal --help` lists `acp-serve`, `worktree`, and `acp` backend.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-tui -p zeal-cli`
Expected: FAIL.

- [ ] **Step 3: Implement `diff_view.rs`, TUI wiring, `zeal acp-serve`, and `zeal worktree`**

- Ensure `zeal acp-serve` initializes `tracing` strictly on `stderr` and bridges `AcpServerHandler` onto `CoreEngine` (reusing `InProcessClient` / `DaemonClient`).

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
git add crates/zeal-tui crates/zeal-cli
git commit -m "feat(tui,cli): add Ctrl+D hunk diff review drawer, ACP picker, zeal acp-serve, and zeal worktree"
```

---

## Phase 3A Exit Checklist

- [ ] `AcpBackend` drives `agy acp`, `gemini`, `opencode`, and custom ACP binaries with fail-closed `session/request_permission` and recorded-transcript contract tests.
- [ ] Repo-local custom ACP binaries require Workspace Trust (D19) before activation.
- [ ] `zeal acp-serve` serves valid JSON-RPC 2.0 ACP over stdio with zero non-protocol bytes on stdout.
- [ ] `WorktreeManager` isolates writing worktrees under `.zeal/worktrees/<id>` on `zeal/<session>/<id>` branches.
- [ ] `HunkDiffEngine` and TUI `Ctrl+D` review/merge selected hunks atomically while excluding `.env*` secrets and preserving CRLF/LF.
- [ ] All workspace checks (`fmt`, `clippy -D warnings`, `test`) pass cleanly on Windows CI.
