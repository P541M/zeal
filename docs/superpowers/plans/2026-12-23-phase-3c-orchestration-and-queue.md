# Phase 3C — Internal MCP Bridge, Hierarchical Delegation, Background Task Queue & Cross-Agent Review Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Implement the capability-scoped Internal MCP Bridge (D18), parent-to-child hierarchical delegation across any backend, the unattended background task queue with parked-on-permission + rate-limit fallback + native notifications, and cross-agent diff review with inline TUI findings.

**Architecture:** `zeal-protocol` (v9, bumped from v8) adds `HookStage::PreMerge`, `TaskSummary`, `SubagentSummary`, `CrossReviewSummary`, and delegation/queue/review commands & events. `zeal-core` adds `bridge.rs` (256-bit bearer-token `CapabilityRegistry` with monotonic privilege attenuation + local MCP HTTP/stdio bridge wiring live Phase 2B `code_intel.rs`, `memory.rs`, and `extensions.rs`), `orchestrator.rs` (hierarchical delegation into shared workspaces for readers and Phase 3A `WorktreeManager` + Phase 3B `SandboxPolicy` for writers), `queue.rs` (SQLite-persisted `TaskQueueScheduler` at `SCHEMA_VERSION = 5` with concurrency limits, parked-on-permission, `notify-rust`, and `RateLimitTracker` fallback), and `review.rs` (read-only cross-provider diff review + `pre_merge` gate). `zeal-tui` and `zeal-cli` add the `Ctrl+Q` queue drawer, inline review comments in `Ctrl+D`, and `zeal queue` / `zeal review` CLI commands.

**Tech Stack:** Rust 2024, `tokio`, `tokio-util`, `serde`, `serde_json`, `rand`, `subtle`, `notify-rust`, `thiserror`, `tracing`, `rusqlite` (`bundled`), `ratatui`, `crossterm`, `clap`, `anyhow`, `tempfile` (dev).

**Spec:** `docs/superpowers/specs/2026-12-23-phase-3c-design.md` and `docs/ARCHITECTURE_SPEC.md` (§7.2, §7.3, §8.2, §11.2, §12 Phase 3)

## Global Constraints

- **Language & License:** 100% Pure Rust, Rust 2024 edition, dual `Apache-2.0 OR MIT` (D17).
- **Crate Boundaries (`AGENTS.md` §2):** `zeal-core` owns capability policy, delegation, queue scheduling, and cross-review; `zeal-tui` speaks only `zeal-protocol`; no swarm/message-board topology (D11 non-goal).
- **Errors & Secrets:** `thiserror` in libraries; zero `.unwrap()`/`.expect()` outside tests; bridge capability tokens are 256-bit `OsRng` secrets never logged unredacted and verified via `subtle::ConstantTimeEq`.
- **Security Invariants (D18, D20):**
  - Every Internal MCP Bridge request MUST carry a valid per-agent `Authorization: Bearer <token>` and reject browser `Origin` headers (anti-SSRF).
  - `zeal_spawn_agent` enforces monotonic privilege attenuation (`child_permissions ⊆ parent_permissions`, `child.depth <= max_depth`, `Plan` parent cannot spawn a writing child, cannot widen autonomy mode, cannot enable plugins disabled on parent).
  - `zeal_memory_save` over the Internal MCP Bridge is strictly `workspace`-scoped (never silent `global` writes).
  - Every unattended background task runs wrapped in `SandboxRunner` (D20) and never auto-merges into the primary checkout.
- **Zero Warnings:** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace` must pass at every task boundary.

## Review Focus

1. **Privilege escalation through recursive delegation or forged bridge token (D18)** — A `Plan`-mode parent (or cross-reviewer) calling `zeal_spawn_agent` requesting `AutoWorkspace` or `Yolo`, a child exceeding `max_depth`, or an unauthenticated/browser-`Origin` request to the bridge must be rejected with a typed auth/attenuation error (pinned in Task 2).
2. **Parked queued task starving the rest of the queue** — When task #1 hits `PermissionRequested` (`Ask`) in `Supervised` mode, task #1 must transition to `TaskStatus::Parked`, release its concurrency slot so task #2 starts and finishes immediately, and resume task #1 cleanly once approved (pinned in Task 4).
3. **Unattended queued task hitting rate limit mid-run** — When a queued task running on backend A emits `RateLimitHit`, `TaskQueueScheduler` must record the cooldown, build a Phase 3B handoff bundle, and re-dispatch on the next available fallback backend in the same worktree without losing progress (pinned in Task 4).
4. **Cross-agent reviewer mutating files or reviewing with the same provider** — `RequestCrossReview` must force `AutonomyMode::Plan` (read-only) with an attenuated token so the reviewer cannot write files or spawn writing children, and default `auto` reviewer selection must pick a *different* backend than the author when another is available (pinned in Task 5).
5. **Bridge token lifetime & orphan subagent cleanup on parent cancel** — Cancelling a parent turn must propagate cancellation to all active child subagents and immediately revoke their Internal MCP Bridge capability tokens (pinned in Task 2 & Task 3).

---

### Task 1: Protocol v9 Extensions for Delegation, Task Queue & Cross-Review (`zeal-protocol`)

**Files:**
- Modify: `crates/zeal-protocol/src/lib.rs`
- Modify: exhaustive match sites in `crates/zeal-core`, `crates/zeal-tui`, `crates/zeal-cli`
- Test: `crates/zeal-protocol/tests/protocol_roundtrip.rs`

**Interfaces:**
- Consumes: `zeal-protocol` (v8 on `main`)
- Produces:
  - `pub const PROTOCOL_VERSION: u32 = 9;`
  - `HookStage::PreMerge` (`as_str() -> "pre_merge"`)
  - `pub enum TaskIsolation { Worktree, Local }` (`Default` = `Worktree`)
  - `pub enum TaskStatus { Queued, Running, Parked, Done, Failed, Cancelled }`
  - `pub struct TaskSummary { pub id: String, pub workspace_root: String, pub prompt: String, pub backend: Option<BackendKind>, pub acp_agent: Option<String>, pub isolation: TaskIsolation, pub autonomy_mode: AutonomyMode, pub status: TaskStatus, pub session_id: Option<String>, pub worktree_id: Option<String>, pub error: Option<String>, pub created_at: i64, pub finished_at: Option<i64> }`
  - `pub struct SubagentSummary { pub agent_id: String, pub parent_agent_id: Option<String>, pub session_id: String, pub backend: BackendKind, pub worktree_id: Option<String>, pub branch: Option<String>, pub autonomy_mode: AutonomyMode, pub status: String }`
  - `pub enum ReviewSeverity { Info, Warning, Critical }`
  - `pub struct ReviewFinding { pub file: String, pub line: Option<u32>, pub severity: ReviewSeverity, pub comment: String }`
  - `pub struct CrossReviewSummary { pub id: String, pub session_id: String, pub worktree_id: String, pub author_backend: BackendKind, pub reviewer_backend: BackendKind, pub status: String, pub findings: Vec<ReviewFinding>, pub created_at: i64 }`
  - New `ClientCommand` variants: `SpawnAgent { session_id, prompt, backend, model, acp_agent, read_only }`, `EnqueueTask { workspace_root, prompt, backend, model, acp_agent, isolation, autonomy_mode, verification_gate }`, `ListTasks`, `CancelTask { task_id }`, `RequestCrossReview { session_id, worktree_id, reviewer_backend, reviewer_model }`, `AddressReviewFindings { session_id, review_id }`
  - `ClientCommand::is_privileged`: `EnqueueTask` with `AutonomyMode::AutoWorkspace | Yolo` or `CancelTask`? Keep `EnqueueTask` checking `allow_privileged` if requesting elevated autonomy; `ApprovePermission`/`DenyPermission`/`SetAutonomyMode`/`ApplyWorktreeHunks`/`RemoveWorktree`/`TrustWorkspace`/`UpdateSettings` remain privileged.
  - New `ServerEvent` variants: `SubagentUpdated { agent: SubagentSummary }`, `TaskQueueUpdated { tasks: Vec<TaskSummary> }`, `CrossReviewCompleted { review: CrossReviewSummary }`

- [x] **Step 1: Write failing protocol v9 roundtrip tests**

In `crates/zeal-protocol/tests/protocol_roundtrip.rs`, add `roundtrip_phase_3c_orchestration_queue_and_review_types`.

- [x] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-protocol`
Expected: FAIL.

- [x] **Step 3: Implement protocol v9 types and update workspace match sites**

Update `crates/zeal-protocol/src/lib.rs` and minimal exhaustive matches in `zeal-core`, `zeal-tui`, and `zeal-cli`.

- [x] **Step 4: Run full workspace checks**

Run: `cargo fmt --all -- --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace`
Expected: PASS.

- [x] **Step 5: Commit**

```powershell
git add crates/zeal-protocol crates/zeal-core crates/zeal-tui crates/zeal-cli
git commit -m "feat(protocol): bump protocol to v9 with delegation, task queue, and cross-review events"
```

---

### Task 2: Capability-Scoped Internal MCP Bridge (`zeal-core`)

**Files:**
- Create: `crates/zeal-core/src/bridge.rs`
- Modify: `crates/zeal-core/src/lib.rs`
- Test: `crates/zeal-core/tests/internal_mcp_bridge.rs`

**Interfaces:**
- Consumes: `zeal-protocol`, `crate::code_intel`, `crate::memory` (`normalize_memory`, `MemoryScope::Workspace`), `crate::extensions::Extensions`, `subtle`, `rand`
- Produces:
  - `pub struct AgentCapability { pub agent_id: String, pub session_id: String, pub workspace_root: PathBuf, pub worktree_path: Option<PathBuf>, pub autonomy_mode: AutonomyMode, pub depth: u8, pub max_depth: u8, pub enabled_plugins: HashSet<String> }`
  - `pub struct BridgeToken(String)` (redacted `Debug`, 256-bit `OsRng` hex)
  - `pub struct CapabilityRegistry`: `issue(cap: AgentCapability) -> BridgeToken`, `verify(&self, token: &str) -> Option<AgentCapability>` (constant-time), `revoke(&self, agent_id: &str)`, `attenuate(parent: &AgentCapability, requested_mode: AutonomyMode, requested_plugins: &HashSet<String>) -> Result<AgentCapability, CoreError>`
  - `pub trait BridgeDispatcher: Send + Sync`: handles `zeal_spawn_agent`, `zeal_message_agent`, `zeal_repo_map`, `zeal_lsp_diagnostics`, `zeal_memory_search`, `zeal_memory_save` (enforcing `workspace`-only scope!), and `zeal_plugin_*`
  - `pub struct InternalMcpBridge`: binds `127.0.0.1:0` loopback JSON-RPC/MCP HTTP server requiring `Authorization: Bearer <token>`, rejecting any request carrying an `Origin` header (anti-SSRF), returning `endpoint_url()` and shutting down cleanly on `CancellationToken`

- [x] **Step 1: Write failing capability attenuation, token-auth, anti-SSRF & memory-scope tests**

In `crates/zeal-core/tests/internal_mcp_bridge.rs`, write tests:
- `attenuate_prevents_privilege_escalation_and_depth_overflow`: asserts `Plan` parent cannot request `Supervised`/`AutoWorkspace`, `Supervised` parent cannot request `Yolo`, child cannot enable plugins absent from parent, and `depth >= max_depth` fails.
- `bridge_rejects_missing_wrong_revoked_token_and_browser_origin_header`: starts `InternalMcpBridge` on `127.0.0.1:0`, verifies missing/invalid bearer token returns `401`, valid token with `Origin: http://evil.example` returns `403`, valid token succeeds on `tools/list` and `tools/call`, and after `revoke(agent_id)` the same token returns `401`.
- `bridge_memory_save_rejects_global_scope`: invokes `zeal_memory_save` with `scope: "global"` and asserts rejection (only `workspace` scope permitted over bridge).

- [x] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-core --test internal_mcp_bridge`
Expected: FAIL.

- [x] **Step 3: Implement `crates/zeal-core/src/bridge.rs`**

- Implement lightweight HTTP/1.1 JSON-RPC 2.0 MCP endpoint over `tokio::net::TcpListener` (`127.0.0.1:0`) with strict request size cap, header parsing (`Authorization`, `Origin`), `tools/list` + `tools/call` dispatch, and constant-time bearer verification.

- [x] **Step 4: Run full workspace checks**

Run: `cargo fmt --all -- --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace`
Expected: PASS.

- [x] **Step 5: Commit**

```powershell
git add crates/zeal-core
git commit -m "feat(core): add capability-scoped Internal MCP Bridge with monotonic attenuation (D18)"
```

---

### Task 3: Hierarchical Parent-to-Child Delegation (`zeal-core`, `zeal-agents`)

**Files:**
- Create: `crates/zeal-core/src/orchestrator.rs`
- Modify: `crates/zeal-core/src/store.rs` (migrate `SCHEMA_VERSION = 5` from v4: add `agents`, `tasks`, and `cross_reviews` tables matching §11.2)
- Modify: `crates/zeal-agents/src/lib.rs`, `claude.rs`, `codex.rs`, `acp.rs` (accept optional `bridge_endpoint: Option<BridgeEndpointConfig>` on `BackendTurnRequest` to inject MCP bridge into spawned external CLIs)
- Modify: `crates/zeal-core/src/native_agent.rs` (add `spawn_agent` tool to Native agent's toolset!)
- Modify: `crates/zeal-core/src/engine.rs` (wire `Orchestrator`, handle `ClientCommand::SpawnAgent`, propagate parent cancel -> child cancel + token revoke)
- Test: `crates/zeal-core/tests/hierarchical_delegation.rs`

**Interfaces:**
- Consumes: `crate::bridge::{CapabilityRegistry, InternalMcpBridge}`, `zeal-workspace::WorktreeManager`, `zeal-sandbox::SandboxPolicy`, `crate::engine::CoreEngine`
- Produces:
  - `pub struct DelegationRequest { pub parent_session_id: String, pub parent_agent_id: Option<String>, pub prompt: String, pub backend: BackendKind, pub model: Option<String>, pub acp_agent: Option<String>, pub read_only: bool }`
  - `pub struct DelegationResult { pub agent_id: String, pub summary: String, pub worktree_id: Option<String>, pub branch: Option<String>, pub diff_stat: Option<String> }`
  - `pub struct Orchestrator`: `spawn_child(req, parent_cap, parent_cancel) -> Result<DelegationResult, CoreError>`

- [x] **Step 1: Write failing hierarchical delegation & cancel-propagation tests**

In `crates/zeal-core/tests/hierarchical_delegation.rs`, write tests:
- `read_only_child_shares_workspace_while_writing_child_gets_isolated_worktree`: spawns a read-only child (asserts `worktree_id.is_none()` and runs in primary workspace) and a writing child (asserts `WorktreeManager` creates an isolated worktree under `.zeal/worktrees/` and `agents` SQLite row records `worktree_path` + `branch_name` + `SubagentUpdated` events).
- `parent_cancel_propagates_to_active_child_and_revokes_bridge_token`: cancels parent's `CancellationToken` while child turn is running; asserts child cancels promptly and its `BridgeToken` is revoked immediately.
- `plan_parent_cannot_delegate_writing_child`: asserts `spawn_child` with `read_only: false` from a `Plan` parent fails with privilege-attenuation error.

- [x] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-core --test hierarchical_delegation`
Expected: FAIL.

- [x] **Step 3: Implement `orchestrator.rs`, DB migration v5, and bridge injection**

- Always use `parent_cancel.child_token()` for child runs and revoke the child's `BridgeToken` in an RAII drop guard on exit.

- [x] **Step 4: Run full workspace checks**

Run: `cargo fmt --all -- --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace`
Expected: PASS.

- [x] **Step 5: Commit**

```powershell
git add crates/zeal-core crates/zeal-agents
git commit -m "feat(core,agents): add hierarchical delegation with worktree isolation and bridge injection"
```

---

### Task 4: Unattended Background Task Queue (`zeal-core`)

**Files:**
- Create: `crates/zeal-core/src/queue.rs`
- Modify: `crates/zeal-core/src/config.rs` (add `QueueConfig { max_concurrent, max_per_backend, notifications_enabled }`)
- Modify: `crates/zeal-core/src/engine.rs` (wire `TaskQueueScheduler` and `EnqueueTask`, `ListTasks`, `CancelTask`)
- Modify: `Cargo.toml` & `crates/zeal-core/Cargo.toml` (add `notify-rust`)
- Test: `crates/zeal-core/tests/task_queue.rs`

**Interfaces:**
- Consumes: `crate::store::EventStore`, `crate::routing::RateLimitTracker`, `crate::handoff`, `zeal-workspace::WorktreeManager`, `zeal-sandbox::SandboxPolicy`
- Produces:
  - `QueueConfig { pub max_concurrent: usize, pub max_per_backend: usize, pub notifications_enabled: bool }` (defaults: `2`, `1`, `true`)
  - `pub trait Notifier: Send + Sync { fn notify(&self, title: &str, body: &str); }` (`OsNotifier` using `notify-rust` + `NoopNotifier` for headless/CI tests!)
  - `pub struct TaskQueueScheduler`: `enqueue`, `list`, `cancel`, `on_permission_requested(session_id)` (parks task & releases concurrency slot), `on_permission_resolved(session_id)` (unparks task), background dispatch loop with `RateLimitHit` -> handoff -> fallback backend retry!

- [x] **Step 1: Write failing queue concurrency, parked-on-permission & rate-limit-fallback tests**

In `crates/zeal-core/tests/task_queue.rs`, write tests (using `NoopNotifier` + mock backends):
- `enforces_concurrency_limits_and_completes_tasks_in_isolated_worktrees`: queues 3 tasks with `max_concurrent = 2` in a temp Git repo; asserts at most 2 run simultaneously, all 3 finish `TaskStatus::Done` with distinct `worktree_id`s, and primary checkout is untouched (never auto-merged!).
- `parked_task_releases_slot_for_next_task_and_resumes_on_approval`: queues 2 tasks with `max_concurrent = 1`; task 1 triggers `PermissionRequested` -> transitions to `TaskStatus::Parked` -> task 2 runs to `Done` while task 1 is parked -> user sends `ApprovePermission` -> task 1 resumes and finishes `Done`!
- `rate_limited_queued_task_automatically_falls_back_to_next_backend`: queues a task with `backend: None` (`auto`); backend A emits `RateLimitHit`; asserts scheduler records cooldown, creates a handoff, and completes the task on backend B cleanly!
- `cancel_task_stops_queued_or_running_task`: cancels both a `Queued` task and a `Running` task, verifying `TaskStatus::Cancelled`.

- [x] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-core --test task_queue`
Expected: FAIL.

- [x] **Step 3: Implement `crates/zeal-core/src/queue.rs` and wire into `CoreEngine`**

- Every unattended queued task always passes a non-`Off` `SandboxPolicy` (D20) unless explicitly configured otherwise in global config.
- Emit `ServerEvent::TaskQueueUpdated` on every state transition and fire `Notifier::notify` on `Done`, `Failed`, or `Parked`.

- [x] **Step 4: Run full workspace checks**

Run: `cargo fmt --all -- --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace`
Expected: PASS.

- [x] **Step 5: Commit**

```powershell
git add Cargo.toml Cargo.lock crates/zeal-core
git commit -m "feat(core): add background TaskQueueScheduler with parking, notifications, and fallback"
```

---

### Task 5: Cross-Agent Review & `pre_merge` Gate (`zeal-core`)

**Files:**
- Create: `crates/zeal-core/src/review.rs`
- Modify: `crates/zeal-core/src/hooks.rs` (support `HookStage::PreMerge` from `[[pre_merge]]` in `hooks.toml`)
- Modify: `crates/zeal-core/src/config.rs` (add `ReviewConfig { default_reviewer, require_pre_merge_review }`)
- Modify: `crates/zeal-core/src/engine.rs` (handle `RequestCrossReview`, `AddressReviewFindings`, and run `pre_merge` hooks + optional review gate in `ApplyWorktreeHunks`)
- Test: `crates/zeal-core/tests/cross_agent_review.rs`

**Interfaces:**
- Consumes: `zeal-workspace::compute_worktree_diff`, `crate::hooks`, `crate::orchestrator`, `crate::store::EventStore`
- Produces:
  - `ReviewConfig { pub default_reviewer: Option<BackendKind>, pub require_pre_merge_review: bool }`
  - `pub fn select_reviewer_backend(author: BackendKind, configured: Option<BackendKind>, available: &[BackendKind]) -> Option<BackendKind>` (prefers a *different* backend from `author`)
  - `pub fn parse_review_findings(raw_output: &str) -> Vec<ReviewFinding>` (extracts JSON array of `{ file, line, severity, comment }` with graceful fallback to a single `Info` finding on freeform text)
  - `CoreEngine` handling of `RequestCrossReview` (strict `AutonomyMode::Plan` read-only reviewer, persists `cross_reviews` row, emits `CrossReviewCompleted`), `AddressReviewFindings` (formats findings and dispatches a turn on the author session/worktree), and `HookStage::PreMerge` execution before `ApplyWorktreeHunks`

- [x] **Step 1: Write failing cross-review, parser & `pre_merge` gate tests**

In `crates/zeal-core/tests/cross_agent_review.rs`, write tests:
- `cross_review_runs_on_different_provider_in_strict_plan_mode_and_parses_findings`: verifies `select_reviewer_backend` chooses `Codex` when author is `Claude`, executes the reviewer in `AutonomyMode::Plan` (rejecting any attempted edit), parses structured JSON findings into `CrossReviewCompleted`, and persists them in `cross_reviews`.
- `address_review_findings_dispatches_prompt_to_author_session`: sends `AddressReviewFindings` and verifies the author backend receives a structured prompt referencing each file, line, and comment.
- `pre_merge_hook_blocks_apply_worktree_hunks_on_nonzero_exit`: configures a failing `[[pre_merge]]` hook in a trusted workspace and asserts `ApplyWorktreeHunks` fails without modifying primary checkout.

- [x] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-core --test cross_agent_review`
Expected: FAIL.

- [x] **Step 3: Implement `review.rs`, `HookStage::PreMerge`, and `CoreEngine` wiring**

- Pass redacted unified diff to the reviewer prompt; cap diff size cleanly if huge with file summary.

- [x] **Step 4: Run full workspace checks**

Run: `cargo fmt --all -- --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace`
Expected: PASS.

- [x] **Step 5: Commit**

```powershell
git add crates/zeal-core
git commit -m "feat(core): add Cross-Agent Review, inline finding parser, and pre_merge gate"
```

---

### Task 6: TUI Queue Drawer (`Ctrl+Q`), Inline Review Findings in `Ctrl+D`, and `zeal queue` / `zeal review` CLI (`zeal-tui`, `zeal-cli`)

**Files:**
- Create: `crates/zeal-tui/src/queue_view.rs`
- Modify: `crates/zeal-tui/src/diff_view.rs` (render inline `ReviewFinding` comments on matching `(file, line)` hunks + `r` request cross-review / `f` address findings hotkeys)
- Modify: `crates/zeal-tui/src/app.rs` & `crates/zeal-tui/src/lib.rs` (wire `Ctrl+Q` Queue drawer + `SubagentUpdated` / `TaskQueueUpdated` / `CrossReviewCompleted`)
- Modify: `crates/zeal-cli/src/main.rs` (add `zeal queue add|ls|cancel` and `zeal review <worktree-id>`)
- Test: unit tests in `crates/zeal-tui/src/queue_view.rs` & `diff_view.rs` + end-to-end Phase 3 scenario test in `crates/zeal-cli/tests/orchestration_cli.rs`

**Interfaces:**
- Consumes: `zeal-protocol` (v9), `zeal-core`, `zeal-daemon`
- Produces:
  - `zeal-tui`: `Ctrl+Q` Task Queue & Subagents drawer (view statuses `queued`/`running`/`parked`/`done`/`failed`, `c` cancel task, `Enter` attach to task session/diff); inline `ReviewFinding` annotations in `Ctrl+D` diff view (`r` cross-review, `f` address findings)
  - `zeal-cli`:
    - `zeal queue add "<prompt>" [--backend auto|claude|codex|native|acp] [--isolation worktree|local] [--mode ...] [--json]`
    - `zeal queue ls [--json]`
    - `zeal queue cancel <task-id>`
    - `zeal review <worktree-id> [--reviewer claude|codex|native|acp] [--json]`

- [x] **Step 1: Write failing TUI queue/review & CLI orchestration tests**

- In `crates/zeal-tui/src/queue_view.rs` & `diff_view.rs`:
  - `queue_drawer_renders_task_statuses_and_emits_cancel`
  - `diff_view_renders_inline_review_findings_and_emits_address_findings`
- In `crates/zeal-cli/tests/orchestration_cli.rs`:
  - `cli_queue_add_ls_and_cancel_roundtrip_against_daemon`: runs `zeal queue add --backend echo`, `zeal queue ls --json`, and verifies task completion and reviewable worktree diff via daemon IPC.
  - `cli_help_lists_queue_and_review_subcommands`.

- [x] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-tui -p zeal-cli`
Expected: FAIL.

- [x] **Step 3: Implement `queue_view.rs`, inline review comments in `diff_view.rs`, and `zeal queue` / `zeal review` CLI**

- Keep `zeal-tui` strictly thin over `zeal-protocol` events/commands.

- [x] **Step 4: Run full workspace verification**

Run:
```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```
Expected: All tests pass, 0 clippy warnings, formatting clean.

- [x] **Step 5: Commit**

```powershell
git add crates/zeal-tui crates/zeal-cli
git commit -m "feat(tui,cli): add Ctrl+Q task queue drawer, inline review comments, and zeal queue/review CLI"
```

---

## Phase 3C Exit Checklist

- [x] Internal MCP Bridge authenticates every external agent via 256-bit constant-time bearer tokens, blocks SSRF `Origin` headers, enforces monotonic privilege attenuation (D18), and restricts `zeal_memory_save` to workspace scope.
- [x] Hierarchical delegation spawns read-only children in shared workspace and writing children in isolated worktrees under `SandboxRunner`, propagating parent cancel cleanly.
- [x] Background Task Queue enforces concurrency limits, parks permission-blocked tasks with OS notifications (`notify-rust`), auto-falls back on `RateLimitHit`, and lands results as reviewable worktree diffs (never auto-merging).
- [x] Cross-Agent Review runs in strict `Plan` mode on a different provider, surfaces inline findings on `Ctrl+D` hunks, supports 1-click "Address findings", and enforces `[[pre_merge]]` hooks.
- [x] All workspace checks (`fmt`, `clippy -D warnings`, `test`) pass cleanly on Windows CI.
