# Phase 3B — Baseline OS `SandboxRunner`, Mid-Session Handoff & Reactive Rate-Limit Fallback Implementation Plan

> **Status:** Done. The work is on `main`. The checkboxes below were not updated during the work and are kept as they were. The restricted token helper was later removed, because no process ran with it.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Implement cross-platform baseline process-tree sandboxing (`zeal-sandbox`) wrapping native PTY shells and external CLIs (D20), deterministic zero-LLM mid-session backend handoff (`SwitchBackend`), and reactive rate-limit cooldown tracking with automatic fallback routing (D13, D14).

**Architecture:** `zeal-protocol` (v6) adds `SandboxMode`, `ProviderHealthEntry`, `SwitchBackend`, `HandoffCreated`, and `ProviderHealthUpdated`. A new leaf crate `zeal-sandbox` (depending only on `zeal-protocol`) implements `SandboxPolicy` and `SandboxRunner` (Windows Job Object quotas + Restricted Token + isolated temp dir; macOS Seatbelt profile; Linux `bwrap`/RLIMIT) and replaces/wraps process spawning in both `zeal-tools` and `zeal-agents`. `zeal-core` adds `handoff.rs` (zero-LLM deterministic bundle + SQLite `handoffs` table at `SCHEMA_VERSION = 3`) and `routing.rs` (`RateLimitTracker` + `RoutingConfig` fallback order); `zeal-tui` and `zeal-cli` expose handoff, health/cooldown status, and `zeal health`.

**Tech Stack:** Rust 2024, `tokio`, `tokio-util`, `serde`, `serde_json`, `thiserror`, `tracing`, `rusqlite` (`bundled`), `windows-sys` (Job Objects + `CreateRestrictedToken` + `CreateProcessAsUserW` fallback), `libc` (Unix), `ratatui`, `clap`, `anyhow`, `tempfile` (dev).

**Spec:** `docs/superpowers/specs/2026-12-23-phase-3b-design.md` and `docs/ARCHITECTURE_SPEC.md` (§7.2, §8.3, §11.2, §12 Phase 3)

## Global Constraints

- **Language & License:** 100% Pure Rust, Rust 2024 edition, dual `Apache-2.0 OR MIT` (D17).
- **Crate Boundaries (`AGENTS.md` §2):** `zeal-sandbox` depends ONLY on `zeal-protocol` (leaf crate shared by `zeal-tools`, `zeal-agents`, `zeal-core`, and later `zeal-mcp`).
- **Errors & Secrets:** `thiserror` in libraries; zero `.unwrap()`/`.expect()` outside tests; all handoff summaries must pass through `zeal_protocol::redact_secrets` before persistence or injection into another backend!
- **Security Invariants (D18, D20):**
  - `SandboxRunner` always scrubs `ZEAL_*` env vars, isolates `TEMP`/`TMP`, enforces Job Object kill-on-close + process/memory limits on Windows, and fails closed if sandbox initialization errors when `SandboxMode != Off`.
  - `SwitchBackend` is non-privileged only if `autonomy_mode` is NOT elevated; handoff must preserve (or tighten) the session's current `autonomy_mode` and never reset `WorkspaceTrustState`.
- **Zero Warnings:** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace` must pass at every task boundary.

## Review Focus

1. **Sandbox failure silently falling back to unsandboxed execution** — When `SandboxMode::WorkspaceWrite` is requested and OS sandbox creation fails (e.g., invalid policy or Job Object failure), `SandboxRunner::spawn` must return `Err(SandboxError::SetupFailed(_))` rather than silently spawning unsandboxed (pinned in Task 2).
2. **Sandbox breaking Windows dev tools or leaking `ZEAL_*` env** — A sandboxed child process on Windows must successfully run basic commands inside the workspace, observe zero `ZEAL_*` env vars, observe `TEMP` inside the sandbox temp directory, and have its entire child tree killed on drop (pinned in Task 2 & Task 3).
3. **Handoff bundle leaking secrets or including superseded/rewound turns** — `build_handoff_bundle` must ignore events superseded by an earlier Phase 2A rewind (`superseded_by_checkpoint_id IS NOT NULL`) and run `redact_secrets` over the entire Markdown bundle so API keys or tokens from one backend are never handed to another provider (pinned in Task 4).
4. **Rate-limit fallback loop when ALL backends are cooling down** — When every backend in `fallback_order` is rate-limited, `RateLimitTracker::resolve_available_backend` must return `Err`/`None` with the earliest `reset_at_unix` rather than looping infinitely or picking a rate-limited backend (pinned in Task 5).
5. **Mid-session handoff racing with an active turn** — Calling `SwitchBackend` while a turn is mid-stream must cancel the active turn first (or reject cleanly while busy) so two backends never write to the same workspace/session concurrently (pinned in Task 4).

---

### Task 1: Protocol v6 Extensions for Sandbox, Handoff & Provider Health (`zeal-protocol`)

**Files:**
- Modify: `crates/zeal-protocol/src/lib.rs`
- Modify: exhaustive match sites in `crates/zeal-core`, `crates/zeal-tui`, `crates/zeal-cli`
- Test: `crates/zeal-protocol/tests/protocol_roundtrip.rs`

**Interfaces:**
- Consumes: `zeal-protocol` (v5 from Phase 3A)
- Produces:
  - `pub const PROTOCOL_VERSION: u32 = 6;`
  - `pub enum SandboxMode { Off, WorkspaceWrite, ReadOnly }` (`Default` = `WorkspaceWrite`)
  - `pub enum ProviderHealthStatus { Ready, RateLimited { reset_at_unix: Option<i64> }, Unavailable { reason: String } }`
  - `pub struct ProviderHealthEntry { pub backend: BackendKind, pub acp_agent: Option<String>, pub status: ProviderHealthStatus, pub last_checked_at: i64 }`
  - New `ClientCommand` variants: `SwitchBackend { session_id: String, target_backend: BackendKind, target_model: Option<String>, target_acp_agent: Option<String>, reason: Option<String> }`, `CheckProviderHealth`
  - New `ServerEvent` variants: `HandoffCreated { handoff_id: String, session_id: String, from_backend: BackendKind, to_backend: BackendKind, reason: String, summary_md: String }`, `ProviderHealthUpdated { providers: Vec<ProviderHealthEntry> }`

- [ ] **Step 1: Write failing protocol v6 roundtrip tests**

In `crates/zeal-protocol/tests/protocol_roundtrip.rs`, add `roundtrip_phase_3b_handoff_and_health_types` verifying serialization/deserialization of `SandboxMode`, `SwitchBackend`, `CheckProviderHealth`, `HandoffCreated`, and `ProviderHealthUpdated`.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-protocol`
Expected: FAIL.

- [ ] **Step 3: Implement protocol v6 types and update workspace match sites**

Update `crates/zeal-protocol/src/lib.rs` and minimal exhaustive matches in `zeal-core`, `zeal-tui`, and `zeal-cli`.

- [ ] **Step 4: Run full workspace checks**

Run: `cargo fmt --all -- --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace`
Expected: PASS.

- [ ] **Step 5: Commit**

```powershell
git add crates/zeal-protocol crates/zeal-core crates/zeal-tui crates/zeal-cli
git commit -m "feat(protocol): bump protocol to v6 with SandboxMode, SwitchBackend, and ProviderHealthUpdated"
```

---

### Task 2: Cross-Platform Baseline `SandboxRunner` (`zeal-sandbox`)

**Files:**
- Modify: `Cargo.toml` (add `"crates/zeal-sandbox"` to workspace members and `[workspace.dependencies]`)
- Create: `crates/zeal-sandbox/Cargo.toml`
- Create: `crates/zeal-sandbox/src/lib.rs`
- Create: `crates/zeal-sandbox/src/policy.rs`
- Create: `crates/zeal-sandbox/src/windows.rs`
- Create: `crates/zeal-sandbox/src/unix.rs`
- Test: `crates/zeal-sandbox/tests/sandbox_runner.rs`

**Interfaces:**
- Consumes: `zeal-protocol` (`SandboxMode`)
- Produces:
  - `pub enum SandboxError` (`thiserror`: `InvalidPolicy(String)`, `SetupFailed(String)`, `Io(std::io::Error)`)
  - `pub struct SandboxCapabilities { pub process_tree_kill: bool, pub resource_quotas: bool, pub restricted_token: bool, pub fs_write_isolation: bool }`
  - `pub struct SandboxPolicy { pub mode: SandboxMode, pub workspace_root: PathBuf, pub temp_dir: PathBuf, pub extra_writable_roots: Vec<PathBuf>, pub denied_read_paths: Vec<PathBuf>, pub allow_network: bool, pub max_memory_bytes: Option<u64>, pub max_processes: Option<u32> }`
  - `pub struct SandboxedChild` (RAII kill-on-drop wrapper with `id() -> Option<u32>`, `child_mut() -> &mut tokio::process::Child`, `kill_tree()`, `wait()`)
  - `pub struct SandboxRunner`
    - `pub fn capabilities() -> SandboxCapabilities`
    - `pub fn validate_policy(policy: &SandboxPolicy) -> Result<(), SandboxError>`
    - `pub fn build_env(policy: &SandboxPolicy, base_env: Vec<(String, String)>) -> Vec<(String, String)>` (scrubs `ZEAL_*`, sets `TEMP`/`TMP`/`TMPDIR` to `policy.temp_dir`)
    - `pub fn spawn(cmd: &mut tokio::process::Command, policy: &SandboxPolicy) -> Result<SandboxedChild, SandboxError>`
    - `pub fn build_seatbelt_profile(policy: &SandboxPolicy) -> String` (unit-testable on every OS including Windows!)
    - `pub fn build_bwrap_args(policy: &SandboxPolicy, program: &str, args: &[String]) -> Vec<String>` (unit-testable on every OS!)

- [ ] **Step 1: Write failing sandbox policy, profile, env-scrubbing, and Windows execution tests**

In `crates/zeal-sandbox/tests/sandbox_runner.rs`, write tests:
- `rejects_empty_or_nonexistent_workspace_policy_fail_closed`: asserts `SandboxRunner::validate_policy` fails when `workspace_root` does not exist and `mode != SandboxMode::Off`.
- `build_env_scrubs_zeal_vars_and_isolates_temp_dir`: verifies `ZEAL_CONTROL_TOKEN` and `zeal_state_dir` are stripped while `TEMP`/`TMP` point inside `policy.temp_dir`.
- `seatbelt_and_bwrap_generators_scope_writes_and_deny_secret_paths`: tests generated Seatbelt profile and `bwrap` argv include `workspace_root` as writable, deny `~/.ssh` / `<state_dir>`, and gate network when `allow_network == false`.
- `spawn_enforces_job_object_quotas_and_kills_process_tree_on_drop`: spawns a live command inside `SandboxRunner::spawn` in a temp workspace, verifies exit 0 + scrubbed env + isolated `TEMP`, and verifies dropping a long-running child terminates its process tree promptly.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-sandbox`
Expected: FAIL.

- [ ] **Step 3: Implement `zeal-sandbox`**

- `windows.rs`: RAII `JobObjectGuard` setting `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`, optional `JOB_OBJECT_LIMIT_JOB_MEMORY` and `JOB_OBJECT_LIMIT_ACTIVE_PROCESS`, plus restricted-token capability support (`OpenProcessToken` + `CreateRestrictedToken(DISABLE_MAX_PRIVILEGE)` using aligned buffers & RAII handle guards); fails closed on any Job Object setup error!
- `unix.rs`: `process_group(0)` + `SIGKILL` to `-pgid` on drop, macOS `sandbox-exec -p <profile>` wrapping when `mode != Off`, Linux `bwrap` wrapping when installed + `setrlimit` memory cap.

- [ ] **Step 4: Run full workspace checks**

Run: `cargo fmt --all -- --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace`
Expected: PASS.

- [ ] **Step 5: Commit**

```powershell
git add Cargo.toml Cargo.lock crates/zeal-sandbox
git commit -m "feat(sandbox): add cross-platform baseline SandboxRunner crate (D20)"
```

---

### Task 3: Wrap `zeal-tools` Shell & `zeal-agents` Subprocesses with `SandboxRunner`

**Files:**
- Modify: `crates/zeal-tools/Cargo.toml` & `crates/zeal-tools/src/shell.rs`
- Modify: `crates/zeal-agents/Cargo.toml`, `crates/zeal-agents/src/process.rs`, `crates/zeal-agents/src/lib.rs`, `crates/zeal-agents/src/claude.rs`, `crates/zeal-agents/src/codex.rs`, `crates/zeal-agents/src/acp.rs`
- Modify: `crates/zeal-core/src/config.rs` (add `SandboxSettings` in `ZealConfig`)
- Test: `crates/zeal-tools/tests/native_tools.rs`, `crates/zeal-agents/tests/claude_contract.rs`

**Interfaces:**
- Consumes: `zeal-sandbox` (`SandboxPolicy`, `SandboxRunner`, `SandboxedChild`)
- Produces:
  - `SandboxSettings { pub mode: SandboxMode, pub allow_network: bool, pub max_memory_mb: Option<u64>, pub max_processes: Option<u32> }` in `ZealConfig`
  - `BackendTurnRequest.sandbox_policy: Option<SandboxPolicy>` (passed by `CoreEngine` to Claude, Codex, ACP, and Native `run_shell`)
  - `zeal-agents::process::ManagedChild::spawn_sandboxed(cmd, policy)` delegating to `SandboxRunner::spawn`
  - `zeal-tools::shell::run_shell` applying `SandboxPolicy` (scrubbed env, isolated `TEMP`, Job Object / process-group quotas)

- [ ] **Step 1: Write failing sandbox-integration tests in `zeal-tools` and `zeal-agents`**

- In `crates/zeal-tools/tests/native_tools.rs`: add `run_shell_respects_sandbox_policy_temp_dir_and_quotas` verifying a shell run with `SandboxPolicy` sees `TEMP` inside the sandbox temp dir and never sees `ZEAL_*` env vars.
- In `crates/zeal-agents/tests/claude_contract.rs`: add `managed_child_spawn_sandboxed_applies_policy_and_fails_closed_on_invalid_root`.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-tools -p zeal-agents`
Expected: FAIL.

- [ ] **Step 3: Wire `SandboxRunner` into `zeal-tools`, `zeal-agents`, and `ZealConfig`**

- Keep `ManagedChild::spawn` working as a convenience wrapper over `SandboxMode::Off` for existing tests while `ClaudeCodeBackend`, `CodexBackend`, `AcpBackend`, and `NativeAgentBackend` use `req.sandbox_policy` whenever set!

- [ ] **Step 4: Run full workspace checks**

Run: `cargo fmt --all -- --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace`
Expected: PASS.

- [ ] **Step 5: Commit**

```powershell
git add crates/zeal-tools crates/zeal-agents crates/zeal-core
git commit -m "feat(tools,agents): wrap PTY shell and external CLI process trees in SandboxRunner"
```

---

### Task 4: Deterministic Zero-LLM Mid-Session Backend Handoff (`zeal-core`)

**Files:**
- Create: `crates/zeal-core/src/handoff.rs`
- Modify: `crates/zeal-core/src/store.rs` (migrate `SCHEMA_VERSION = 3`: add `handoffs` table matching §11.2 + `handoff_seed_md TEXT` on `sessions`)
- Modify: `crates/zeal-core/src/engine.rs` (handle `ClientCommand::SwitchBackend`, cancel/reject active turn cleanly, inject `handoff_seed_md` on next turn and clear once delivered)
- Modify: `crates/zeal-core/src/lib.rs`
- Test: `crates/zeal-core/tests/backend_handoff.rs`

**Interfaces:**
- Consumes: `zeal-protocol` (v6, `redact_secrets`), `zeal-workspace::GitBinary`, `crate::store::EventStore`
- Produces:
  - `pub struct HandoffRecord { pub id: String, pub session_id: String, pub from_backend: BackendKind, pub to_backend: BackendKind, pub reason: String, pub summary_md: String, pub created_at: i64 }`
  - `pub fn build_handoff_bundle(session: &SessionRecord, active_events: &[EventEnvelope], git_diff_stat: Option<&str>, reason: &str) -> String`
  - `EventStore::record_handoff`, `EventStore::list_handoffs`, `EventStore::set_handoff_seed`, `EventStore::take_handoff_seed`

- [ ] **Step 1: Write failing handoff bundle & engine switch tests**

In `crates/zeal-core/tests/backend_handoff.rs`, write tests:
- `handoff_bundle_is_deterministic_redacts_secrets_and_skips_superseded_events`: creates a session with a turn containing a secret string (`sk-ant-...`), rewinds one turn (marking later events superseded), runs `SwitchBackend` from `Claude` to `Codex` with reason `"rate limit"`, and asserts:
  - `HandoffCreated` event is persisted & broadcast,
  - `summary_md` includes surviving goal/turns + `git diff --stat`, omits rewound turns, and redacts `sk-ant-...`,
  - `external_session_id` is reset,
  - The very next `SendMessage` delivers the handoff bundle as prompt prefix to `Codex`, and the turn *after* that does not re-inject it.
- `switch_backend_while_turn_running_rejects_or_cancels_without_race`: starts a slow mock turn, invokes `SwitchBackend`, and asserts no two backends run concurrently on the same session.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-core --test backend_handoff`
Expected: FAIL.

- [ ] **Step 3: Implement `handoff.rs`, DB migration v3, and `SwitchBackend` in `engine.rs`**

- Query ONLY non-superseded events (`superseded_by_checkpoint_id IS NULL`) when building the handoff bundle.
- Cap bundle size cleanly (e.g., 16 KiB) and always pass the final Markdown through `zeal_protocol::redact_secrets`.

- [ ] **Step 4: Run full workspace checks**

Run: `cargo fmt --all -- --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace`
Expected: PASS.

- [ ] **Step 5: Commit**

```powershell
git add crates/zeal-core
git commit -m "feat(core): add deterministic zero-LLM mid-session backend handoff (SwitchBackend)"
```

---

### Task 5: Reactive Rate-Limit Tracker & Fallback Router (`zeal-core`)

**Files:**
- Create: `crates/zeal-core/src/routing.rs`
- Modify: `crates/zeal-core/src/config.rs` (add `RoutingConfig { fallback_order, default_cooldown_secs }`)
- Modify: `crates/zeal-core/src/engine.rs` (record cooldown on `BackendEvent::RateLimitHit`, broadcast `ProviderHealthUpdated`, handle `ClientCommand::CheckProviderHealth`)
- Modify: `crates/zeal-core/src/lib.rs`
- Test: `crates/zeal-core/tests/rate_limit_routing.rs`

**Interfaces:**
- Consumes: `zeal-protocol` (`BackendKind`, `ProviderHealthEntry`, `ProviderHealthStatus`)
- Produces:
  - `RoutingConfig { pub fallback_order: Vec<BackendKind>, pub default_cooldown_secs: u64 }` (default `[Claude, Codex, Native, Acp]`, cooldown `300s`)
  - `pub struct RateLimitTracker`
    - `pub fn record_rate_limit(&self, backend: BackendKind, reset_at_unix: Option<i64>, now_unix: i64)`
    - `pub fn status(&self, backend: BackendKind, now_unix: i64) -> ProviderHealthStatus`
    - `pub fn resolve_available(&self, preferred: Option<BackendKind>, available: &[BackendKind], now_unix: i64) -> Result<BackendKind, Option<i64>>` (returns first non-rate-limited backend along `[preferred] + fallback_order`, or `Err(earliest_reset_at)` if all are rate-limited)
    - `pub fn snapshot(&self, available: &[BackendKind], now_unix: i64) -> Vec<ProviderHealthEntry>`

- [ ] **Step 1: Write failing rate-limit tracking & fallback routing tests**

In `crates/zeal-core/tests/rate_limit_routing.rs`, write tests:
- `rate_limit_marks_backend_cooling_down_and_auto_expires`: records a rate limit until `t = 1000`, verifies `status(Claude, 950)` is `RateLimited { reset_at_unix: Some(1000) }` and `status(Claude, 1001)` is `Ready`.
- `resolve_available_skips_rate_limited_and_errors_cleanly_when_all_limited`: verifies fallback skips `Claude` -> selects `Codex`, and when every backend is limited returns `Err(Some(earliest_reset))` cleanly without looping.
- `core_engine_broadcasts_provider_health_updated_on_rate_limit_hit`: mock backend emits `BackendEvent::RateLimitHit`, asserts `CoreEngine` updates `RateLimitTracker` and broadcasts `ServerEvent::ProviderHealthUpdated`.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-core --test rate_limit_routing`
Expected: FAIL.

- [ ] **Step 3: Implement `routing.rs` and wire into `CoreEngine`**

- Wire `RateLimitTracker` inside `CoreEngine` and expose `engine.rate_limits()` for Phase 3C's background task queue.

- [ ] **Step 4: Run full workspace checks**

Run: `cargo fmt --all -- --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace`
Expected: PASS.

- [ ] **Step 5: Commit**

```powershell
git add crates/zeal-core
git commit -m "feat(core): add reactive RateLimitTracker, fallback router, and ProviderHealthUpdated"
```

---

### Task 6: TUI Handoff Shortcut, Cooldown Status Badges & `zeal health` CLI (`zeal-tui`, `zeal-cli`)

**Files:**
- Modify: `crates/zeal-tui/src/app.rs` & `crates/zeal-tui/src/lib.rs`
- Modify: `crates/zeal-cli/src/main.rs`
- Test: unit tests in `crates/zeal-tui/src/app.rs` + integration tests in `crates/zeal-cli/tests/cli_modes.rs`

**Interfaces:**
- Consumes: `zeal-protocol` (v6: `SwitchBackend`, `CheckProviderHealth`, `HandoffCreated`, `ProviderHealthUpdated`), `zeal-sandbox::SandboxRunner::capabilities`
- Produces:
  - `zeal-tui`: `Ctrl+H` opens Handoff target picker (emits `SwitchBackend`), renders `HandoffCreated` divider banner in transcript, and shows active rate-limit countdown badges in the status bar.
  - `zeal-cli`: `zeal health [--json]` prints sandbox capabilities + readiness/rate-limit status for Native, Claude, Codex, and ACP presets.

- [ ] **Step 1: Write failing TUI handoff/cooldown & `zeal health` tests**

- In `crates/zeal-tui/src/app.rs`: `tui_renders_handoff_banner_and_provider_cooldown_badge`.
- In `crates/zeal-cli/tests/cli_modes.rs`: `cli_health_json_reports_providers_and_sandbox_capabilities`.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-tui -p zeal-cli`
Expected: FAIL.

- [ ] **Step 3: Implement TUI handoff/cooldown rendering and `zeal health`**

- Wire `Ctrl+H` in `handle_terminal_event`, handle `HandoffCreated` & `ProviderHealthUpdated` in `TuiApp::apply_event`, and add `Commands::Health { json }` in `zeal-cli`.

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
git commit -m "feat(tui,cli): add Ctrl+H backend handoff UI, rate-limit badges, and zeal health"
```

---

## Phase 3B Exit Checklist

- [ ] `zeal-sandbox` wraps native PTY shells and external CLI backends (`claude`, `codex`, `acp`) with OS process-tree containment, `ZEAL_*` env scrubbing, isolated `TEMP`, and fail-closed setup (D20).
- [ ] `SwitchBackend` generates a zero-LLM redacted handoff bundle skipping superseded events, persists it in SQLite `handoffs`, and seeds the target backend in the same workspace/worktree.
- [ ] `RateLimitTracker` tracks per-backend cooldowns, broadcasts `ProviderHealthUpdated`, and resolves fallback routing along `[routing].fallback_order` (D14).
- [ ] TUI renders `Ctrl+H` handoffs and live rate-limit cooldown badges; `zeal health` inspects provider + sandbox status.
- [ ] All workspace checks (`fmt`, `clippy -D warnings`, `test`) pass cleanly on Windows CI.
