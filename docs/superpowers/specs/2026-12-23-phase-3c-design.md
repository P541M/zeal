# Phase 3C Design — Internal MCP Bridge, Hierarchical Delegation, Background Task Queue & Cross-Agent Review

**Date:** 2026-12-25 (refreshed against `main` `70dd4cd` after Phases 2B & 3B)
**Status:** Ready for Implementation
**Architecture Spec:** `docs/ARCHITECTURE_SPEC.md` (§7.2 #1/#2/#4, §7.3, §8.2 `pre_merge`, §11.2, §12 Phase 3, D11, D13, D15, D18, D20)
**Depends On:** Phases 2B-1/2B-2/2B-3 (`code_intel.rs`, `memory.rs`, `extensions.rs`, `zeal-mcp`, `zeal-plugins`), Phase 3A (`WorktreeManager`, `HunkDiffEngine`), and Phase 3B (`zeal-sandbox`, `handoff.rs`, `routing.rs`) — all merged on `main`.

---

## 1. Intent & Exit Criteria

Phase 3C completes Zeal's multi-subscription orchestration engine, bringing together Phases 2B, 3A, and 3B so your Native agent, Claude Code, Codex, and ACP agents can delegate to each other safely, execute unattended background queues in sandboxed worktrees with automatic rate-limit fallback, and cross-review each other's diffs before merge.

**Exit Criteria:**
1. **Internal MCP Bridge (D18):** Every spawned external agent (`claude`, `codex`, `acp`) receives a scoped 256-bit cryptographic capability bearer token bound to `(agent_id, session_id, worktree_path, autonomy_mode, enabled_plugins, depth)` over a private loopback/stdio MCP endpoint. Unauthenticated or mismatched-token requests are rejected; `zeal_spawn_agent` enforces monotonic privilege attenuation (`child_permissions ⊆ parent_permissions`) and max delegation depth.
2. **Hierarchical Delegation:** Both the Native agent (via built-in `spawn_agent` / `message_agent` tools) and external agents (via `zeal_spawn_agent` / `zeal_message_agent` on the Internal MCP Bridge) can delegate to any target backend. Read-only children share the workspace; writing children automatically get an isolated Git worktree (`WorktreeManager`) and run inside `SandboxRunner`.
3. **Background Task Queue:** `zeal queue add/ls/cancel` + TUI Queue drawer (`Ctrl+Q`) runs queued tasks unattended with per-task isolation (`worktree` default or `local`), autonomy mode, backend (`auto` fallback via `RateLimitTracker`), verification gate, concurrency limits, parked-on-permission state + native OS notifications (`notify-rust`), and lands results as reviewable worktree diffs (never auto-merging).
4. **Cross-Agent Review & `pre_merge` Gate:** `RequestCrossReview` (manual or automatic `pre_merge` hook/gate) sends a worktree diff to a different provider running in strict read-only (`Plan`) mode, parses structured inline findings (`file`, `line`, `severity`, `comment`), renders them inline on the Phase 3A `Ctrl+D` hunk review UI, and provides 1-click "Address findings" dispatch back to the author agent.
5. **Phase 3 Full Exit Scenario:** Queue 3 tasks across 3 different backends in isolated worktrees under `SandboxRunner`; one hits a rate limit and falls back automatically; each result is cross-reviewed by a different provider; selected hunks are merged from the TUI.

---

## 2. Approaches Considered

### A. Internal MCP Bridge Transport & Auth (D18)
1. **Per-daemon local MCP Streamable HTTP endpoint (`127.0.0.1:<ephemeral-port>`) + mandatory per-agent 256-bit `Authorization: Bearer <token>` + `Host`/`Origin` validation — Selected**
   - Supported natively by Claude Code (`--mcp-config`), Codex (`app-server` MCP servers), and ACP (`session/new` `mcpServers`), AND allows lightweight `zeal-mcp-bridge` stdio shim for CLIs that only speak stdio MCP.
   - Constant-time bearer-token lookup maps every tool call to its immutable `AgentCapability` struct—unauthenticated localhost processes and browser SSRF requests are rejected with `401 Unauthorized` / `403 Forbidden` (checking `Origin` header absent or rejected).
2. **Unauthenticated localhost HTTP server — Rejected**
   - Violates D18: any local process or malicious webpage via SSRF could invoke `zeal_spawn_agent` or `zeal_memory_save`.

### B. Phase 2B Capability Integration into Internal MCP Bridge
1. **Clean `BridgeToolProviders` trait bundle in `zeal-core` — Selected**
   - `zeal_repo_map`, `zeal_lsp_diagnostics`, `zeal_memory_search`, `zeal_memory_save` (workspace-scoped only; never silent `global` writes!), and `zeal_plugin_*` plug into the Internal MCP Bridge through explicit trait objects wired at daemon startup.
   - Guarantees zero circular crate dependencies (`zeal-mcp` stays focused on MCP protocol framing; `zeal-core` owns policy, capability attenuation, and provider dispatch).

---

## 3. Component Design

### 3.1 `zeal-protocol` (v9)
- Bump `PROTOCOL_VERSION = 9` (from v8 on `main`).
- Add `HookStage::PreMerge`.
- Add `TaskIsolation { Worktree, Local }`, `TaskStatus { Queued, Running, Parked, Done, Failed, Cancelled }`, `TaskSummary { id, workspace_root, prompt, backend, acp_agent, isolation, autonomy_mode, status, session_id, worktree_id, error, created_at, finished_at }`.
- Add `ReviewSeverity { Info, Warning, Critical }`, `ReviewFinding { file, line, severity, comment }`, `CrossReviewSummary { id, session_id, worktree_id, author_backend, reviewer_backend, status, findings, created_at }`.
- Add `SubagentSummary { agent_id, parent_agent_id, session_id, backend, worktree_id, branch, autonomy_mode, status }`.
- Add `ClientCommand`: `SpawnAgent`, `EnqueueTask`, `ListTasks`, `CancelTask`, `RequestCrossReview`, `AddressReviewFindings`.
- Add `ServerEvent`: `SubagentUpdated`, `TaskQueueUpdated`, `CrossReviewCompleted`.

### 3.2 Internal MCP Bridge (`zeal-core::bridge` + `zeal-mcp`)
- `AgentCapability { token_hash, agent_id, session_id, workspace_root, worktree_path, autonomy_mode, depth, max_depth, allow_write, enabled_plugins }`.
- `CapabilityRegistry`: issues 256-bit `OsRng` tokens, verifies in constant time (`subtle::ConstantTimeEq`), revokes immediately when agent turn exits, and enforces `attenuate(parent, requested) -> Result<AgentCapability, CoreError>` (child autonomy mode `<= parent`, `depth = parent.depth + 1 <= max_depth`, `enabled_plugins ⊆ parent.enabled_plugins`, `Plan`/read-only parent cannot grant write).
- Exposed MCP tools: `zeal_spawn_agent`, `zeal_message_agent`, `zeal_repo_map`, `zeal_lsp_diagnostics`, `zeal_memory_search`, `zeal_memory_save` (enforces `scope = workspace` and tags provenance!).

### 3.3 Hierarchical Delegation (`crates/zeal-core/src/orchestrator.rs`)
- Persists child agent rows in SQLite `agents` table (§11.2, `SCHEMA_VERSION = 5`, migrating from v4 on `main`).
- Read-only child (`AutonomyMode::Plan`) shares parent workspace; writing child (`Supervised` / `AutoWorkspace`) creates an isolated worktree via `WorktreeManager` (Phase 3A) and runs under `SandboxRunner` (Phase 3B).
- Returns structured summary + `worktree_id` + `diff --stat` to parent agent.

### 3.4 Background Task Queue (`crates/zeal-core/src/queue.rs`)
- Persists tasks in SQLite `tasks` table (§11.2, `SCHEMA_VERSION = 5`).
- `TaskQueueScheduler` enforces `[queue]` `max_concurrent` (default 2) and `max_per_backend` (default 1).
- Resolves `backend = None` (`auto`) via `RateLimitTracker::resolve_available` (Phase 3B); if a running task hits `RateLimitHit`, automatically creates a Phase 3B handoff and retries on the next fallback backend!
- If a queued task triggers `PermissionRequested` (`Ask`), transitions task to `TaskStatus::Parked`, fires a native OS notification (`notify-rust`, suppressible in tests/config), releases the worker slot for other queued tasks, and resumes automatically once the user approves/denies!
- Runs every unattended task inside `SandboxRunner` (D20) and `Worktree` isolation by default; completed tasks land in `Ctrl+D` review queue (never auto-merged).

### 3.5 Cross-Agent Review (`crates/zeal-core/src/review.rs`)
- Persists reviews in SQLite `cross_reviews` table (§11.2, `SCHEMA_VERSION = 5`).
- Runs reviewer on a *different* backend in strict `AutonomyMode::Plan` (read-only attenuated capability token) with the worktree unified diff and a strict JSON-schema prompt returning `Vec<ReviewFinding>` (with graceful fallback to a single summary finding if an external CLI outputs freeform Markdown).
- Wires `HookStage::PreMerge` and optional automatic `pre_merge` cross-review gate into `ApplyWorktreeHunks`.
- TUI `Ctrl+D` hunk review renders inline review badges/comments on matching `(file, line)` hunks and adds `f` ("Address findings") dispatching `AddressReviewFindings` to the author session/worktree.
