# Phase 3B Design — Baseline OS `SandboxRunner`, Mid-Session Handoff & Reactive Rate-Limit Fallback

**Date:** 2026-12-23
**Status:** Ready for Implementation (after Phase 3A)
**Architecture Spec:** `docs/ARCHITECTURE_SPEC.md` (§7.2 #3 & #5, §8.3, §11.2, §12 Phase 3, D13, D14, D20)
**Depends On:** Phase 3A (for `BackendKind::Acp` + worktree paths). Zero dependency on Phase 2B.

---

## 1. Intent & Exit Criteria

Phase 3B adds the OS-level containment boundary required before unattended background execution (D20) and unlocks two multi-subscription continuity workflows: seamless mid-session backend handoff (`SwitchBackend`) and reactive rate-limit tracking + automatic fallback routing.

**Exit Criteria:**
1. New leaf crate `zeal-sandbox` provides cross-platform `SandboxRunner` wrapping **both** native PTY shells (`zeal-tools`) and external CLI backends (`claude`, `codex`, `acp` in `zeal-agents`) with OS process-tree containment, workspace-scoped temp directories, `ZEAL_*` env scrubbing, memory/process quotas, and OS write-path restrictions (Windows Job Objects + Restricted Token / workspace ACL enforcement; macOS Seatbelt `sandbox-exec`; Linux `bubblewrap`/Landlock fallback).
2. `SwitchBackend` moves a live session from one backend to another (e.g., Claude Code → Codex or Native) by deterministically generating a zero-LLM handoff bundle (goal, recent non-superseded user turns, files touched, `git diff --stat`, last assistant summary), persisting it in SQLite `handoffs`, emitting `HandoffCreated`, and seeding the target backend in the same workspace/worktree.
3. `RateLimitTracker` records per-backend cooldown timestamps (`rate_limited_until`) reactively from `RateLimitHit` events, broadcasts `ProviderHealthUpdated`, renders live cooldown countdowns in the TUI status bar, and resolves `auto` backend routing along user-configured `[routing].fallback_order`.

---

## 2. Approaches Considered

### A. Where `SandboxRunner` Lives in the Crate Graph
1. **Dedicated leaf crate `crates/zeal-sandbox` depending only on `zeal-protocol` — Selected**
   - Both `zeal-tools` (`run_shell`) and `zeal-agents` (`claude`, `codex`, `acp`)—and later `zeal-mcp` (`stdio` MCP servers)—need `SandboxRunner`, while none of those crates should depend on each other (`AGENTS.md` §2).
   - Keeping `zeal-sandbox` as a focused leaf crate prevents circular dependencies and centralizes all Win32 / macOS / Linux sandbox FFI and policy auditing in one place.
2. **Duplicating sandbox wrappers inside `zeal-tools` and `zeal-agents` — Rejected**
   - Splits security-critical FFI across two crates and invites drift.

### B. Windows Baseline Sandbox Enforcement (D20)
1. **Layered Job Object + Restricted Token + Workspace-Scoped Temp/Env + Honest Capability Reporting — Selected**
   - Every sandboxed child runs in a Windows Job Object enforcing `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`, active process count limit (`JOB_OBJECT_LIMIT_ACTIVE_PROCESS`), and job memory limit (`JOB_OBJECT_LIMIT_JOB_MEMORY`), plus `ZEAL_*` env scrubbing and `TEMP`/`TMP` redirected inside `<worktree>/.zeal/tmp` (or isolated per-run temp dir).
   - Applies a Windows Restricted Token (`CreateRestrictedToken` stripping elevated/admin privileges and adding `DISABLE_MAX_PRIVILEGE`) so child processes run with least privilege while keeping standard dev toolchains (`git`, `cargo`, `node`, `python`) fully functional on Windows without requiring admin elevation or breaking developer drives.
   - Reports exact `SandboxCapabilities` (`process_tree_kill`, `resource_quotas`, `restricted_token`, `fs_write_isolation`) honestly so the UI and unattended task queue know whether strict filesystem isolation is active on the current OS (and fails closed for unattended `AutoWorkspace`/`YOLO` tasks if sandbox setup itself fails!).
2. **Mandatory AppContainer on Windows in Phase 3B — Deferred to Phase 5**
   - AppContainer breaks stock `cargo`/`git`/`claude`/`codex` installations under `%USERPROFILE%` without extensive per-toolchain SID ACL provisioning; Phase 5 handles hardened AppContainer + WFP network policies.

---

## 3. Component Design

### 3.1 `zeal-protocol` (v6)
- Bump `PROTOCOL_VERSION = 6`.
- Add `SandboxMode { Off, WorkspaceWrite, ReadOnly }`.
- Add `ProviderHealthStatus { Ready, RateLimited { reset_at_unix: Option<i64> }, Unavailable { reason: String } }` and `ProviderHealthEntry { backend: BackendKind, acp_agent: Option<String>, status: ProviderHealthStatus, last_checked_at: i64 }`.
- Add `ClientCommand::SwitchBackend { session_id, target_backend, target_model, target_acp_agent, reason }` and `ClientCommand::CheckProviderHealth`.
- Add `ServerEvent::HandoffCreated { handoff_id, session_id, from_backend, to_backend, reason, summary_md }` and `ServerEvent::ProviderHealthUpdated { providers: Vec<ProviderHealthEntry> }`.

### 3.2 `zeal-sandbox` (New Crate)
- `SandboxPolicy { mode: SandboxMode, workspace_root: PathBuf, extra_writable_roots: Vec<PathBuf>, denied_read_paths: Vec<PathBuf>, allow_network: bool, max_memory_bytes: Option<u64>, max_processes: Option<u32> }`.
- `SandboxRunner::spawn_command(cmd, policy)` / `SandboxRunner::build_seatbelt_profile(policy)` / `SandboxRunner::build_bwrap_args(policy)` returning a `SandboxedChild` (RAII process-tree killer + PID accessor).
- Unified `scrubbed_env_with_sandbox_tmp` stripping `ZEAL_*` and pointing `TEMP`/`TMP` to an isolated sandbox temp dir.
- Wired into `zeal-agents` (`process.rs` / `ManagedChild`) and `zeal-tools` (`shell.rs`).

### 3.3 `zeal-core` — Deterministic Handoff & Reactive Rate-Limit Fallback
- `crates/zeal-core/src/handoff.rs`:
  - `build_handoff_bundle(session, events, git_diff_stat)` constructs a bounded Markdown handoff document deterministically with zero API calls (goal from initial user prompt, last N non-superseded user turns, recent tool/file edits, `git diff --stat`, and last assistant response, passed through `redact_secrets`).
  - Persists row into SQLite `handoffs` table (`SCHEMA_VERSION = 3`) and marks `handoff_seed_pending = true` on `sessions` so the target backend's next turn receives the handoff bundle as context in the same workspace/worktree.
- `crates/zeal-core/src/routing.rs`:
  - `RoutingConfig { fallback_order: Vec<BackendKind>, default_cooldown_secs: u64 }` in `ZealConfig`.
  - `RateLimitTracker` records `rate_limited_until` per `BackendKind`, automatically clears expired entries, emits `ProviderHealthUpdated`, and provides `resolve_available_backend(preferred: Option<BackendKind>) -> Option<BackendKind>` skipping rate-limited backends along `fallback_order`.

### 3.4 `zeal-tui` & `zeal-cli`
- TUI `Ctrl+H` (or entry inside `Ctrl+P`) triggers `SwitchBackend` handoff to another backend with a crisp `HandoffCreated` divider in the transcript.
- TUI status bar shows live rate-limit cooldown badges (e.g., `claude: 4m12s`) when `ProviderHealthUpdated` reports a cooling-down backend.
- `zeal health` CLI subcommand checks installed/ready/rate-limited status of Native, Claude, Codex, and configured ACP presets.
