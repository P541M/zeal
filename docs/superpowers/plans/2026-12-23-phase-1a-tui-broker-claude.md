# Phase 1A — Daily-Driver TUI, Permission Broker & Claude Code Adapter Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Deliver Zeal's first daily-driver `ratatui` TUI, authoritative Permission Broker with redacted SQLite audit logging, bespoke Claude Code (`stream-json` + `--permission-prompt-tool stdio`) adapter with recorded-transcript contract tests, and headless `zeal run` CLI.

**Architecture:** `zeal-protocol` (v2) adds tool-call, thinking, permission, session-list, usage, and replay-complete wire events. A new leaf-adjacent crate `zeal-agents` defines the `AgentBackend` trait, `EchoBackend`, and `ClaudeCodeBackend` (driving `claude` over bidirectional `stream-json` stdio with `--permission-prompt-tool stdio`, `ZEAL_*` env scrubbing, and Windows Job Object / Unix process-group cleanup). `zeal-core` implements `PermissionBroker` (canonical path & junction checks, protected `.git`/`.zeal`/`.env*`/`<state_dir>` globs, redacted `permission_audit` table) and async per-session turn orchestration wired to `zeal-daemon`'s `ChildPidRegistry`; `zeal-tui` implements the Option A single-column daily-driver TUI (streaming Markdown, auto-folding tool tree, inline approvals, mouse-wheel scroll, `Ctrl+B`/`Ctrl+P` modals) and `zeal-cli` adds `zeal run`.

**Tech Stack:** Rust 2024, `tokio`, `tokio-util`, `serde`, `serde_json`, `toml`, `thiserror`, `tracing`, `rusqlite` (`bundled`), `windows-sys` (Job Objects on Windows), `ratatui`, `crossterm` (with mouse capture), `clap`, `anyhow`, `tempfile` (dev).

**Spec:** `docs/superpowers/specs/2026-12-23-phase-1a-design.md` and `docs/ARCHITECTURE_SPEC.md` (§5, §7.1, §8.1, §9.2, §11.2, §12 Phase 1A)

## Global Constraints

- **Language & License:** 100% Pure Rust, Rust 2024 edition, dual `Apache-2.0 OR MIT` (D17).
- **Crate Boundaries (`AGENTS.md` §2):**
  - `zeal-protocol` has zero dependency on `zeal-agents`, `zeal-core`, `zeal-daemon`, `rusqlite`, or UI crates.
  - `zeal-agents` depends only on `zeal-protocol` (never `zeal-core`, `zeal-daemon`, or UI crates).
  - `zeal-core` depends on `zeal-protocol` and `zeal-agents` (never `zeal-daemon`, `zeal-tui`, or `zeal-gui`).
  - `zeal-tui` speaks only `zeal-protocol` via `ClientConnection` (no SQLite or broker logic in `zeal-tui`).
- **Errors & Logging:** `thiserror` in all library crates; `anyhow` only in `zeal-cli`; zero `.unwrap()` / `.expect()` in library code outside tests; never log diagnostics to `stdout`; never log/persist unredacted secrets or `control_token`.
- **Windows-First (D16):** Paths use `Path`/`PathBuf` with `\\?\` normalization; spawned `claude` processes use Windows Job Objects (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`) on Windows and process groups on Unix, with all `ZEAL_*` env vars scrubbed.
- **Security Invariants (D6, D18):** External CLIs never run in bypass/YOLO mode by default; every Claude Code tool prompt routes through `PermissionBroker` via `--permission-prompt-tool stdio` and fails closed on channel error/timeout; spawned external CLI PIDs are registered in `zeal-daemon`'s `ChildPidRegistry` so neither `claude` nor its child shells can send privileged IPC commands (`ApprovePermission`, `SetAutonomyMode`, `TrustWorkspace`, `UpdateSettings`).
- **CI Determinism:** All tests run cleanly on `windows-latest` without live API keys or Claude subscriptions (using recorded NDJSON fixtures + fake scriptable child-process/stdio harnesses).
- **Zero Warnings:** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace` must pass at every task boundary.

## Review Focus

1. **Symlink / Windows junction escape & protected-path bypass** — An agent reading `.env.local`, `~/.ssh/id_rsa`, `<state_dir>/zeal.db`, or writing `.git/hooks/pre-commit`, `.zeal/config.toml`, or a symlink/junction pointing outside workspace root must never be auto-allowed even in `Auto-Workspace` mode, and secrets in tool arguments must be redacted before inserting into `permission_audit` (pinned in Task 2).
2. **Claude Code subprocess failure, unknown events, cancel & orphan process cleanup** — Unknown NDJSON lines must be ignored without aborting the turn; unexpected EOF, `CancelTurn`, or a dropped turn while waiting on `can_use_tool` must fail closed, terminate the child process tree cleanly, and transition the session back to `idle` without leaking tasks or processes (pinned in Task 3 & Task 4).
3. **No deadlock during pending permission approval** — While an active turn awaits `ApprovePermission` / `DenyPermission`, `CoreEngine` must not hold `write_lock`, so approval commands, `CancelTurn`, and a second client's `SubscribeSession` proceed immediately (pinned in Task 4).
4. **Spawned external CLI cannot self-approve permissions over daemon IPC (D18)** — Registering the spawned backend PID in `zeal-daemon`'s `ChildPidRegistry` must cause `ApprovePermission` from that PID (or its child) to be rejected with `ServerEvent::CommandRejected` (pinned in Task 4).
5. **TUI terminal restoration, mouse-wheel clamping & wrapped Markdown rendering** — Mouse-wheel up/down past ends must clamp cleanly against wrapped display lines (never requiring N inverse scrolls to recover), and `TerminalGuard::drop` must always disable mouse capture, raw mode, and alternate screen (pinned in Task 5 & Task 6).

---

### Task 1: Phase 1A Wire Protocol Extensions (`zeal-protocol`)

**Files:**
- Modify: `crates/zeal-protocol/src/lib.rs`
- Test: `crates/zeal-protocol/tests/protocol_roundtrip.rs`

**Interfaces:**
- Consumes: existing `zeal-protocol` (`frame`, `Hello`, `HelloResponse`, `AutonomyMode`, `ClientCommand`, `ServerEvent`, `EventEnvelope`)
- Produces:
  - `pub const PROTOCOL_VERSION: u32 = 2;`
  - `pub enum BackendKind { Claude, Echo }` (with `as_str(&self) -> &'static str` and `Default` = `Claude`)
  - `pub enum PermissionScope { Once, Session }` (`Default` = `Once`)
  - `pub enum PermissionDecision { AllowOnce, AllowSession, Deny }`
  - `pub struct SessionSummary { pub session_id: String, pub title: String, pub workspace_root: String, pub autonomy_mode: AutonomyMode, pub active_backend: BackendKind, pub model: Option<String>, pub created_at: i64 }`
  - Updated `ClientCommand`:
    - `CreateSession { workspace_root: String, title: Option<String>, #[serde(default)] backend: Option<BackendKind>, #[serde(default)] model: Option<String>, #[serde(default)] autonomy_mode: Option<AutonomyMode> }`
    - `ListSessions`
    - `SubscribeSession { session_id: String, last_seen_seq: u64 }`
    - `SendMessage { session_id: String, content: String }`
    - `CancelTurn { session_id: String }`
    - `ApprovePermission { request_id: String, #[serde(default)] scope: PermissionScope }`
    - `DenyPermission { request_id: String, reason: Option<String> }`
    - `SetAutonomyMode { session_id: String, mode: AutonomyMode }`
    - `SetSessionBackend { session_id: String, backend: BackendKind, model: Option<String> }`
    - `TrustWorkspace { workspace_id: String }`
    - `UpdateSettings { raw_toml: String }`
  - Updated `ClientCommand::is_privileged(&self) -> bool`: returns `true` for `ApprovePermission`, `DenyPermission`, `SetAutonomyMode`, `TrustWorkspace`, `UpdateSettings`; `false` for `CreateSession`, `ListSessions`, `SubscribeSession`, `SendMessage`, `CancelTurn`, `SetSessionBackend`.
  - Updated `ServerEvent`:
    - Existing: `SessionCreated { session_id, title }`, `SessionUpdated { session_id, autonomy_mode, active_backend, model }`, `UserMessage { content }`, `AgentStateChanged { state }`, `TokenDelta { text }`, `TurnCompleted`, `CommandRejected { reason }`
    - New: `SessionList { sessions: Vec<SessionSummary> }`, `ReplayComplete { session_id: String, last_seq: u64 }`, `ThinkingDelta { text: String }`, `ToolCallStarted { call_id: String, tool_name: String, input_summary: String }`, `ToolCallOutput { call_id: String, chunk: String, is_error: bool }`, `ToolCallCompleted { call_id: String, is_error: bool, summary: String }`, `PermissionRequested { request_id: String, session_id: String, tool_name: String, summary: String, detail: String }`, `PermissionResolved { request_id: String, decision: PermissionDecision, decided_by: String }`, `UsageUpdated { input_tokens: Option<u64>, cached_tokens: Option<u64>, output_tokens: Option<u64>, cost_micros: Option<u64> }`, `Error { message: String }`
- **Note on workspace compilation:** Because `ClientCommand::CreateSession`, `ApprovePermission`, and `ServerEvent::SessionUpdated` gain fields, update existing match/construction sites in `zeal-core`, `zeal-daemon`, `zeal-tui`, and `zeal-cli` minimally in this task so `cargo test --workspace` stays green.

- [x] **Step 1: Write failing protocol tests for Phase 1A wire types**

In `crates/zeal-protocol/tests/protocol_roundtrip.rs`, add tests:
- `roundtrip_phase_1a_commands_and_events`: roundtrips `ListSessions`, `ApprovePermission { scope: PermissionScope::Session }`, `DenyPermission`, `SetSessionBackend`, `SessionList`, `ReplayComplete`, `ThinkingDelta`, `ToolCallStarted`, `ToolCallOutput`, `ToolCallCompleted`, `PermissionRequested`, `PermissionResolved`, `UsageUpdated`, and `Error` through `write_frame` / `read_frame`.
- Update `privileged_command_classification` to assert `DenyPermission` is privileged and `ListSessions` / `SetSessionBackend` are non-privileged.
- Update `protocol_version_is_nonzero` to assert `PROTOCOL_VERSION == 2`.

- [x] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-protocol`
Expected: FAIL (missing variants/types).

- [x] **Step 3: Implement Phase 1A wire types and minimal workspace call-site updates**

- Update `crates/zeal-protocol/src/lib.rs` with all new types and variants, keeping `Debug, Clone, PartialEq, Eq, Serialize, Deserialize` and `#[serde(tag = "type", rename_all = "snake_case")]`.
- Update existing `CreateSession`, `ApprovePermission`, and `ServerEvent::SessionUpdated` pattern matches in `zeal-core`, `zeal-daemon`, `zeal-tui`, and `zeal-cli` cleanly so the whole workspace compiles and passes existing tests.

- [x] **Step 4: Run full workspace checks**

Run: `cargo fmt --all -- --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace`
Expected: PASS (0 warnings, all tests green).

- [x] **Step 5: Commit**

```powershell
git add crates/zeal-protocol crates/zeal-core crates/zeal-daemon crates/zeal-tui crates/zeal-cli
git commit -m "feat(protocol): bump protocol to v2 with Phase 1A tool, permission, and session events"
```

---

### Task 2: Authoritative Permission Broker, Canonical Path Guard & Redacted Audit Log (`zeal-core`)

**Files:**
- Modify: `crates/zeal-core/src/config.rs`
- Create: `crates/zeal-core/src/permissions.rs`
- Modify: `crates/zeal-core/src/store.rs`
- Modify: `crates/zeal-core/src/lib.rs`
- Test: `crates/zeal-core/tests/permission_broker.rs`

**Interfaces:**
- Consumes: `zeal-protocol` (`AutonomyMode`, `PermissionDecision`), `crate::store::EventStore`, `crate::config::ZealConfig`, `crate::CoreError`
- Produces:
  - `PermissionsConfig` added to `ZealConfig` (`#[serde(default)] pub permissions: PermissionsConfig`):
    - `pub default_mode: AutonomyMode` (default `Supervised`)
    - `pub shell_allowlist: Vec<String>` (command prefix patterns like `"cargo test"`, `"cargo check"`, `"git status"`, `"git diff"`)
    - `pub shell_denylist: Vec<String>` (patterns like `"rm -rf /"`, `"git push --force"`, `"git reset --hard"`)
    - `pub extra_protected_globs: Vec<String>`
  - `pub enum ToolActionKind { Read, Search, Edit, Shell, External }`
  - `pub struct ToolPermissionRequest { pub session_id: String, pub agent_id: Option<String>, pub backend: String, pub tool_name: String, pub action: ToolActionKind, pub target_paths: Vec<PathBuf>, pub command: Option<String>, pub raw_args_json: String }`
  - `pub enum BrokerVerdict { Allow { rule_matched: String }, Deny { reason: String, rule_matched: String }, Ask { summary: String, detail: String, rule_matched: String } }`
  - `pub struct PermissionBroker`
    - `pub fn new(config: PermissionsConfig, state_dir: PathBuf) -> Self`
    - `pub fn evaluate(&self, mode: AutonomyMode, workspace_root: &Path, req: &ToolPermissionRequest) -> BrokerVerdict`
    - `pub fn grant_session_allow(&self, session_id: &str, tool_name: &str, action: ToolActionKind)`
    - `pub fn clear_session_grants(&self, session_id: &str)`
    - `pub fn classify_claude_tool(tool_name: &str, input: &serde_json::Value, workspace_root: &Path) -> (ToolActionKind, Vec<PathBuf>, Option<String>)`
  - `pub fn redact_secrets(input: &str) -> String` (redacts `sk-ant-...`, `sk-...`, `ghp_...`, `AIza...`, `Bearer ...`, `-----BEGIN ... PRIVATE KEY-----`, and 64-char hex tokens)
  - `EventStore`: adds `permission_audit` table (§11.2) + `record_permission_audit(&self, entry: &PermissionAuditRecord) -> Result<(), CoreError>` + `list_permission_audit(&self, session_id: &str) -> Result<Vec<PermissionAuditRecord>, CoreError>`

- [x] **Step 1: Write failing Permission Broker, path escape, and redaction tests**

In `crates/zeal-core/tests/permission_broker.rs`, write tests:
- `mode_matrix_enforces_plan_supervised_auto_workspace`: tests `Read`, `Edit`, `Shell` (allowlisted vs non-allowlisted vs denylisted), and `External` inside a temp workspace across `Plan`, `Supervised`, and `AutoWorkspace` matching §8.1.
- `hard_protected_control_and_secret_paths_never_auto_approve`: verifies that even in `AutoWorkspace` (and `Yolo`), writing `.git/hooks/pre-commit`, `.zeal/config.toml`, `.claude/settings.json`, or `.mcp.json` returns `Ask` (never `Allow`); reading or writing `.env`, `.env.local`, `keys/server.pem`, or `<state_dir>/zeal.db` returns `Ask`/`Deny` (never `Allow`).
- `canonical_path_blocks_workspace_escape_and_symlink_or_junction`: creates a file outside the temp workspace root, tests both direct `../outside.txt` traversal and a symlink/Windows junction inside the workspace pointing outside (skipping symlink creation only if OS privilege unavailable, while always testing `..` and junction/canonical escape), asserting `Read` and `Edit` return `Ask` (never `Allow` in `AutoWorkspace`).
- `session_grant_allows_subsequent_non_protected_calls_but_never_protected_paths`: calls `grant_session_allow(sid, "Edit", ToolActionKind::Edit)`, verifies a normal workspace edit in `Supervised` mode becomes `Allow`, while editing `.git/config` or `.env` still returns `Ask`.
- `audit_log_persists_with_secret_redaction`: records an audit entry whose `raw_args_json` contains an Anthropic-style key (`sk-ant-api03-secretvalue1234567890`), a `Bearer eyJ...` token, and a 64-hex token; asserts `list_permission_audit` returns the entry with all three replaced by `[REDACTED]` and none of the raw secrets present.

- [x] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-core --test permission_broker`
Expected: FAIL.

- [x] **Step 3: Implement `permissions.rs`, `PermissionsConfig`, and `permission_audit` in `store.rs`**

- Canonicalize target paths by resolving the path itself if it exists, or walking up to the nearest existing ancestor, canonicalizing that ancestor, and re-attaching the remaining non-existent components (normalizing Windows `\\?\` extended prefixes before comparing against canonicalized `workspace_root` and `state_dir`).
- Check hard-protected secret globs (`.env`, `.env.*`, `*.pem`, `*.key`, `~/.ssh/**`, `~/.aws/**`, `<state_dir>/**`) and immutable control paths (`.git/**`, `.zeal/**`, `.claude/**`, `.agents/**`, `.mcp.json`) *before* checking `AutoWorkspace`, `Yolo`, or session allow grants.
- Shell matching: split/trim command, reject denylist matches first, check allowlist prefixes (rejecting shell chaining operators `&&`, `||`, `;`, `|`, `$(`, `` ` ``, `>`, `<` from auto-allow in `AutoWorkspace` so an allowlisted `cargo test && rm -rf ...` always falls through to `Ask`!).
- Always run `redact_secrets` inside `EventStore::record_permission_audit` before inserting `args_json`.

- [x] **Step 4: Run full workspace checks**

Run: `cargo fmt --all -- --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace`
Expected: PASS.

- [x] **Step 5: Commit**

```powershell
git add crates/zeal-core
git commit -m "feat(core): add authoritative PermissionBroker, canonical path guard, and redacted audit log"
```

---

### Task 3: `AgentBackend` Trait, `EchoBackend`, and Claude Code Adapter (`zeal-agents`)

**Files:**
- Modify: `Cargo.toml` (add `"crates/zeal-agents"` to workspace members and `[workspace.dependencies]`)
- Create: `crates/zeal-agents/Cargo.toml`
- Create: `crates/zeal-agents/src/lib.rs`
- Create: `crates/zeal-agents/src/echo.rs`
- Create: `crates/zeal-agents/src/process.rs`
- Create: `crates/zeal-agents/src/claude.rs`
- Create: `crates/zeal-agents/tests/fixtures/claude_streaming_turn.ndjson`
- Create: `crates/zeal-agents/tests/fixtures/claude_permission_turn.ndjson`
- Create: `crates/zeal-agents/tests/claude_contract.rs`

**Interfaces:**
- Consumes: `zeal-protocol` (`BackendKind`, `PermissionDecision`)
- Produces:
  - `pub enum AgentError` (`thiserror`, covering `SpawnFailed`, `Io`, `Protocol`, `PermissionTimeout`, `Cancelled`, `ProcessExited { code: Option<i32>, stderr: String }`, `Unavailable(String)`)
  - `pub struct BackendTurnRequest { pub session_id: String, pub workspace_root: PathBuf, pub prompt: String, pub external_session_id: Option<String>, pub model: Option<String>, pub effort: Option<String> }`
  - `pub struct BackendPermissionQuery { pub request_id: String, pub tool_name: String, pub input: serde_json::Value }`
  - `pub enum BackendPermissionReply { Allow { updated_input: Option<serde_json::Value> }, Deny { message: String } }`
  - `pub enum BackendEvent { ExternalSessionId(String), ThinkingDelta(String), TokenDelta(String), ToolCallStarted { call_id: String, tool_name: String, input_summary: String }, ToolCallOutput { call_id: String, chunk: String, is_error: bool }, ToolCallCompleted { call_id: String, is_error: bool, summary: String }, UsageUpdated { input_tokens: Option<u64>, cached_tokens: Option<u64>, output_tokens: Option<u64>, cost_micros: Option<u64> }, TurnCompleted }`
  - `pub type PermissionCallback = Arc<dyn Fn(BackendPermissionQuery) -> Pin<Box<dyn Future<Output = BackendPermissionReply> + Send>> + Send + Sync>;`
  - `pub type ChildPidCallback = Arc<dyn Fn(u32) + Send + Sync>;`
  - `pub trait AgentBackend: Send + Sync`:
    - `fn kind(&self) -> BackendKind;`
    - `fn run_turn<'a>(&'a self, req: BackendTurnRequest, event_tx: tokio::sync::mpsc::Sender<BackendEvent>, on_permission: PermissionCallback, on_spawn: Option<ChildPidCallback>, cancel: CancellationToken) -> Pin<Box<dyn Future<Output = Result<(), AgentError>> + Send + 'a>>;`
  - `pub struct EchoBackend;` (implements `AgentBackend`, producing the `"echo: {prompt}"` stream)
  - `pub struct ClaudeCodeConfig { pub binary: PathBuf, pub extra_args: Vec<String>, pub permission_timeout: Duration }` (`Default`: `binary: "claude"`, `permission_timeout: Duration::from_secs(300)`)
  - `pub struct ClaudeCodeBackend` (implements `AgentBackend`, plus public `parse_stream_line(line: &str) -> Result<Option<ParsedClaudeLine>, AgentError>` and `run_stdio_protocol<R, W>(...)` so contract tests exercise the exact state machine deterministically over duplex streams without needing live `claude.exe`!)

- [x] **Step 1: Write failing recorded-transcript contract tests & process-scrubbing tests**

In `crates/zeal-agents/tests/claude_contract.rs` and fixtures:
- `claude_streaming_turn.ndjson`: recorded Claude Code `stream-json` sequence containing `system` (`init` with `session_id`), `stream_event` (`thinking_delta` + `text_delta`), `assistant` (`tool_use`), `user` (`tool_result`), an unknown future event type (`{"type":"rate_limit_info","future":true}`), and `result` (with `usage` + `total_cost_usd`).
- `claude_permission_turn.ndjson`: recorded sequence containing a `control_request` (`subtype: "can_use_tool"`, `request_id`, `tool_name: "Bash"`, `input: {"command": "cargo test"}`) followed by `assistant` text and `result`.
- Write tests:
  - `parses_recorded_streaming_turn_and_ignores_unknown_events`: feeds `claude_streaming_turn.ndjson` through `run_stdio_protocol`, asserts `ExternalSessionId`, `ThinkingDelta`, `TokenDelta`, `ToolCallStarted`, `ToolCallCompleted`, `UsageUpdated`, and `TurnCompleted` are emitted in order and unknown event types do not error.
  - `routes_can_use_tool_control_request_and_writes_allow_or_deny_response`: feeds `claude_permission_turn.ndjson` over an in-memory duplex stream; tests both `Allow` and `Deny` replies from `on_permission` and asserts the exact `control_response` JSON written back to stdin (`{"type":"control_response","response":{"subtype":"success","request_id":...,"response":{"behavior":"allow","updatedInput":...}}}` and `{"behavior":"deny","message":...}`).
  - `fails_closed_when_permission_callback_times_out_or_cancelled`: verifies that if `on_permission` stalls past `permission_timeout` or `cancel` fires, a deny `control_response` is written (or the turn exits with `Cancelled`/`PermissionTimeout`) and never hangs or auto-allows.
  - `build_claude_args_never_uses_bypass_and_scrubs_zeal_env`: verifies `ClaudeCodeBackend::build_args` includes `-p`, `--verbose`, `--input-format`, `stream-json`, `--output-format`, `stream-json`, `--include-partial-messages`, `--permission-prompt-tool`, `stdio`, `--permission-mode`, `manual`, `--resume` when `external_session_id` is `Some`, never includes `--dangerously-skip-permissions` or `bypassPermissions`, and `scrubbed_child_env` strips every `ZEAL_*` variable.
  - `job_object_terminates_spawned_child_tree_on_drop`: spawns a short-lived idle subprocess (`cmd /C ping ...` or `powershell` / `sleep`) wrapped in `ManagedChild` (`process.rs`), drops/cancels it, and verifies the child exits promptly without hanging.

- [x] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-agents`
Expected: FAIL.

- [x] **Step 3: Implement `zeal-agents` (`lib.rs`, `echo.rs`, `process.rs`, `claude.rs`)**

- `process.rs`: `ManagedChild` wrapping `tokio::process::Child`; scrubs all `ZEAL_*` env vars before spawn; on Windows creates a Job Object (`CreateJobObjectW` + `SetInformationJobObject(JobObjectExtendedLimitInformation)` with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`) and assigns the child handle (`AssignProcessToJobObject`) using RAII handle guards; on Unix spawns in its own process group (`process_group(0)`) and sends `SIGKILL` to `-pgid` on cancel/drop.
- `claude.rs`:
  - Sends initial user prompt JSON frame on `stdin` (`{"type":"user","message":{"role":"user","content":"..."}}`) followed by newline (keeping `stdin` open until `result` or EOF so `control_response` frames can be written!).
  - Reads NDJSON lines from `stdout` in a loop racing against `cancel.cancelled()`.
  - Handles `control_request` (`subtype == "can_use_tool"`): invokes `on_permission` bounded by `permission_timeout` and `cancel`; writes `control_response` back to `stdin` and flushes. On timeout, fails closed by writing `{"behavior":"deny","message":"permission request timed out"}`.
  - Calls `on_spawn(pid)` immediately after spawning `claude` (before sending prompt!).

- [x] **Step 4: Run full workspace checks**

Run: `cargo fmt --all -- --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace`
Expected: PASS.

- [x] **Step 5: Commit**

```powershell
git add Cargo.toml Cargo.lock crates/zeal-agents
git commit -m "feat(agents): add AgentBackend trait, EchoBackend, and Claude Code stream-json adapter"
```

---

### Task 4: Async Turn Orchestration, Permission Routing, Session Resume & Daemon Child-PID Registration (`zeal-core`, `zeal-daemon`)

**Files:**
- Modify: `crates/zeal-core/Cargo.toml` (add `zeal-agents`, `tokio-util`)
- Modify: `crates/zeal-core/src/store.rs` (store `active_backend`, `model`, `external_session_id` on `sessions` + `list_session_summaries` + `update_session_backend` + `update_external_session_id`)
- Modify: `crates/zeal-core/src/engine.rs` (wire `BackendRegistry`, `PermissionBroker`, pending permission map, per-session async turn runner + `CancelTurn`, `ListSessions`, `ApprovePermission`, `DenyPermission`, `SetSessionBackend`, `ChildPidCallback`)
- Modify: `crates/zeal-core/src/transport.rs` (emit `ReplayComplete` after backlog replay; forward `SessionList` synthetic envelope)
- Modify: `crates/zeal-daemon/src/server.rs` (wire `ChildPidRegistry` into `CoreEngine`, emit `ReplayComplete`, forward `SessionList`)
- Test: `crates/zeal-core/tests/turn_orchestration.rs`
- Test: `crates/zeal-daemon/tests/daemon_ipc.rs` (add test for `ReplayComplete` + spawned child PID blocked from `ApprovePermission`)

**Interfaces:**
- Consumes: `zeal-protocol`, `zeal-agents` (`AgentBackend`, `EchoBackend`, `ClaudeCodeBackend`, `BackendEvent`, `BackendPermissionQuery`, `BackendPermissionReply`), `crate::permissions::PermissionBroker`
- Produces:
  - `SessionRecord` updated with `workspace_root: String`, `active_backend: BackendKind`, `model: Option<String>`, `external_session_id: Option<String>`; `EventStore::get_session(&self, session_id: &str) -> Result<SessionRecord, CoreError>`, `list_session_summaries`, `update_session_backend`, `update_external_session_id`
  - `pub struct BackendRegistry` (`register(Arc<dyn AgentBackend>)`, `get(BackendKind) -> Option<Arc<dyn AgentBackend>>`, `default_with_claude_and_echo(ClaudeCodeConfig)`)
  - `CoreEngine::with_backends(store: EventStore, config: ZealConfig, state_dir: PathBuf, backends: BackendRegistry) -> Self` (and `CoreEngine::new` continues working using default registry + temp/default state_dir so all Phase 0 tests keep passing!)
  - `CoreEngine::set_child_pid_hook(&self, hook: ChildPidCallback)` (called by `DaemonServer::bind` to auto-register every spawned backend PID in `ChildPidRegistry`)
  - `CommandOutcome`: add `Sessions(Vec<SessionSummary>)` alongside `Accepted`, `Replay`, `Rejected`

- [x] **Step 1: Write failing orchestration, permission-approval, and D18 tests**

In `crates/zeal-core/tests/turn_orchestration.rs`, write tests using a mock `AgentBackend`:
- `supervised_tool_call_pauses_for_approval_without_deadlocking_other_commands`: mock backend invokes `on_permission` for `Edit` on a workspace file; test asserts `PermissionRequested` is broadcast, a concurrent `ListSessions` / `SubscribeSession` succeeds immediately while pending, sending `ApprovePermission { request_id, scope: PermissionScope::Once }` unblocks the backend with `Allow`, emits `PermissionResolved`, writes a redacted `permission_audit` row, and finishes with `TurnCompleted`.
- `deny_permission_and_cancel_turn_unblock_pending_prompt`: verifies both `DenyPermission` (delivers `Deny` to backend) and `CancelTurn` (cancels token and returns session to `idle`) cleanly unblock a pending permission prompt.
- `session_persists_external_session_id_and_resumes_on_second_turn`: mock backend emits `BackendEvent::ExternalSessionId("claude-sess-42")`; verifies the second `SendMessage` receives `req.external_session_id == Some("claude-sess-42")` and switching backend via `SetSessionBackend` resets `external_session_id`.
- In `crates/zeal-daemon/tests/daemon_ipc.rs`:
  - `subscribe_emits_replay_complete_after_backlog`: asserts `ServerEvent::ReplayComplete { session_id, last_seq }` arrives right after replayed events.
  - `registered_child_pid_cannot_approve_pending_permission`: verifies `ApprovePermission` from a registered child PID returns `CommandRejected` and leaves the permission unresolved.

- [x] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-core --test turn_orchestration; cargo test -p zeal-daemon --test daemon_ipc`
Expected: FAIL.

- [x] **Step 3: Implement async turn orchestration, broker wiring, and daemon hook**

- `store.rs`: add `model TEXT` and `external_session_id TEXT` columns on `sessions` (with `ALTER TABLE` migration guard if opening an existing Phase 0 `zeal.db` so existing DBs upgrade seamlessly!).
- `engine.rs`:
  - Per-session active turn state (`HashMap<String, CancellationToken>`) and pending permissions (`HashMap<String, PendingPermission>` holding a `tokio::sync::oneshot::Sender<PermissionDecision>` + metadata for audit logging and session grants).
  - Never hold `write_lock` across `backend.run_turn(...)` or `oneshot::Receiver::await`; acquire `write_lock` only for each SQLite persist + broadcast step!
  - Inside `on_permission`: classify the tool via `PermissionBroker::classify_claude_tool`, evaluate via `broker.evaluate(mode, &workspace_root, &req)`:
    - `Allow` → record audit row (`decided_by: "broker:auto"`), return `BackendPermissionReply::Allow`.
    - `Deny` → record audit row (`decided_by: "broker:policy"`), return `BackendPermissionReply::Deny`.
    - `Ask` → create `request_id = Uuid::new_v4()`, insert oneshot into `pending_permissions`, persist & broadcast `ServerEvent::PermissionRequested`, await oneshot racing with `cancel.cancelled()`, record audit row (`decided_by: "user"` or `"cancelled"`), persist & broadcast `ServerEvent::PermissionResolved`, and return `Allow` / `Deny` (failing closed on cancel/drop!).
- `DaemonServer::bind` registers `child_registry.register_child(pid)` via `engine.set_child_pid_hook(...)` (and cleans up or tracks spawned PIDs).

- [x] **Step 4: Run full workspace checks**

Run: `cargo fmt --all -- --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace`
Expected: PASS.

- [x] **Step 5: Commit**

```powershell
git add crates/zeal-core crates/zeal-daemon
git commit -m "feat(core,daemon): wire async turn orchestration, PermissionBroker routing, and ReplayComplete"
```

---

### Task 5: TUI Markdown Renderer, Activity Tree, Inline Approval Card & Modal State (`zeal-tui`)

**Files:**
- Create: `crates/zeal-tui/src/markdown.rs`
- Modify: `crates/zeal-tui/src/app.rs`
- Modify: `crates/zeal-tui/src/lib.rs`
- Test: unit tests in `crates/zeal-tui/src/markdown.rs` and `crates/zeal-tui/src/app.rs`

**Interfaces:**
- Consumes: `zeal-protocol` (`AutonomyMode`, `BackendKind`, `EventEnvelope`, `PermissionDecision`, `PermissionScope`, `ServerEvent`, `SessionSummary`), `ratatui`
- Produces:
  - `zeal-tui/src/markdown.rs`: `pub fn render_markdown_lines(input: &str) -> Vec<ratatui::text::Line<'static>>` (handles ATX headings `#`/`##`/`###`, fenced code blocks ```` ```lang ````, bullet/numbered lists, inline `` `code` ``, and `**bold**` cleanly during partial streaming without panicking on unclosed fences/backticks).
  - `zeal-tui/src/app.rs`:
    - `pub enum ActiveModal { None, Sessions { selected: usize }, ModelMode { selected: usize } }`
    - `pub struct PendingApproval { pub request_id: String, pub tool_name: String, pub summary: String, pub detail: String }`
    - `TuiApp` updates:
      - Tracks `autonomy_mode`, `active_backend`, `model`, `usage` (`input_tokens`, `output_tokens`), `sessions: Vec<SessionSummary>`, `active_modal: ActiveModal`, `pending_approval: Option<PendingApproval>`, `tool_tree_expanded: bool` (auto-expands while tools run, auto-folds when assistant `TokenDelta` arrives after tools, toggled via `toggle_tool_tree()`), multi-line `input` (`insert_newline()`), and wrapped display-line scroll clamping (`scroll_up_by(lines)`, `scroll_down_by(lines)`, clamped against computed wrapped height using `Paragraph::line_count(width)`!).
      - Helper methods: `pending_approval(&self) -> Option<&PendingApproval>`, `active_modal(&self) -> &ActiveModal`, `open_sessions_modal()`, `open_model_mode_modal()`, `close_modal()`, `modal_move_up()`, `modal_move_down()`.

- [x] **Step 1: Write failing Markdown, activity tree, approval card, modal, and scroll-clamping tests**

In `crates/zeal-tui/src/markdown.rs` and `crates/zeal-tui/src/app.rs`:
- `markdown_renders_headings_code_blocks_bold_and_unclosed_fence`: asserts headings, inline bold/code, fenced code blocks, and a half-streamed unclosed ```` ```rust ```` block render cleanly without panic.
- `tool_activity_tree_auto_folds_on_assistant_text_and_toggles`: feeds `ToolCallStarted`, `ToolCallCompleted`, asserts expanded tree row appears while running, then feeds `TokenDelta("Done.")`, asserts collapsed summary row (`> 1 tool call` / `Ran 1 tool`) renders, then calls `toggle_tool_tree()` and asserts detailed tool row reappears.
- `inline_permission_card_renders_and_clears_on_resolution`: feeds `PermissionRequested`, asserts rendered buffer shows tool name, summary, and `[y] Allow once  [a] Allow session  [n] Deny`; feeds `PermissionResolved`, asserts card disappears.
- `scroll_offset_clamps_to_wrapped_height_and_recovers_on_single_scroll_down`: feeds long wrapping content, calls `scroll_up_by(500)` on an 80×24 `TestBackend`, renders, calls `scroll_down_by(1)`, and asserts the offset moves immediately rather than needing 500 down-scrolls.
- `sessions_and_model_mode_modals_render_and_navigate`: opens `Sessions` and `ModelMode` modals, navigates selection, asserts overlay titles and selected rows render cleanly.

- [x] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-tui`
Expected: FAIL.

- [x] **Step 3: Implement `markdown.rs` and upgraded `TuiApp` in `app.rs`**

- Implement Option A minimalist single-column layout:
  1. Top status bar (1 line): `Zeal | <backend>[/<model>] | <mode> | <session> | <state> | <tokens>`
  2. Center scrollable transcript (Markdown + collapsible tool activity tree)
  3. Conditional inline permission approval card (only rendered when `pending_approval.is_some()`)
  4. Multi-line bottom composer (grows 3..=6 lines based on newlines; hint strip shows `Enter: send | Alt+Enter: newline | Ctrl+O: tools | Ctrl+B: sessions | Ctrl+P: mode | Ctrl+C: detach`)
  5. Centered modal overlay (`Clear` + bordered list) when `active_modal != ActiveModal::None`.
- Use `ratatui`'s `Paragraph::line_count(inner_width)` to compute accurate wrapped scroll height and clamp `scroll_from_bottom` inside `Cell<u16>` or before render.

- [x] **Step 4: Run full workspace checks**

Run: `cargo fmt --all -- --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace`
Expected: PASS.

- [x] **Step 5: Commit**

```powershell
git add crates/zeal-tui
git commit -m "feat(tui): add Markdown renderer, auto-folding tool tree, inline approvals, and modals"
```

---

### Task 6: Interactive TUI Event Loop, Mouse Wheel Scrolling & Drawer Wiring (`zeal-tui`)

**Files:**
- Modify: `crates/zeal-tui/src/lib.rs`
- Modify: `crates/zeal-cli/src/main.rs` (minimal call-site update for `TuiLaunchOptions`)
- Test: unit tests in `crates/zeal-tui/src/lib.rs`

**Interfaces:**
- Consumes: `crate::app::{ActiveModal, ConnectionMode, TuiApp}`, `zeal-protocol`, `crossterm::event::{EnableMouseCapture, DisableMouseCapture, MouseEventKind}`
- Produces:
  - `pub struct TuiLaunchOptions { pub session_id: Option<String>, pub workspace_root: String, pub backend: Option<BackendKind>, pub model: Option<String>, pub autonomy_mode: Option<AutonomyMode> }`
  - `pub async fn run_tui(conn: ClientConnection, opts: TuiLaunchOptions) -> Result<(), TuiError>`
  - Pure key/mouse dispatcher helper `pub fn handle_terminal_event(app: &mut TuiApp, event: crossterm::event::Event) -> UiAction` (making keyboard shortcuts, mouse-wheel scrolling, approval hotkeys `y`/`a`/`n`, `Ctrl+O`, `Ctrl+B`, `Ctrl+P`, `Shift+Enter`/`Alt+Enter`, `Esc` cancel/close, and `Ctrl+C` detach 100% unit-testable without a real TTY!)

- [x] **Step 1: Write failing interactive event-handling tests**

In `crates/zeal-tui/src/lib.rs` (`#[cfg(test)]`), write tests:
- `mouse_wheel_scrolls_transcript_and_ctrl_o_toggles_tool_tree`: sends `Event::Mouse(ScrollUp)` / `ScrollDown` and `Ctrl+O` through `handle_terminal_event` and verifies scroll offset changes and tool-tree toggle flips.
- `approval_hotkeys_emit_approve_or_deny_commands_when_card_active`: when `app.pending_approval()` is `Some`, pressing `y` emits `ApprovePermission { scope: Once }`, `a` emits `ApprovePermission { scope: Session }`, and `n` emits `DenyPermission`; when no approval is pending, `y`/`a`/`n` type normally into the composer!
- `modals_and_esc_precedence`: pressing `Ctrl+B` opens Sessions modal (emitting `ListSessions`), `Esc` closes modal without quitting; pressing `Esc` while `agent_state != "idle"` emits `CancelTurn` without quitting; `Ctrl+C` emits `UiAction::Quit`.
- `shift_enter_and_alt_enter_insert_newline_while_enter_sends`: verifies `Shift+Enter` and `Alt+Enter` insert `\n` into the composer while bare `Enter` returns `UiAction::SendCommand(SendMessage { .. })`.

- [x] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-tui`
Expected: FAIL.

- [x] **Step 3: Implement `EnableMouseCapture`/`DisableMouseCapture` in `TerminalGuard`, `handle_terminal_event`, and `run_tui`**

- Update `TerminalGuard::enter()` to execute `EnterAlternateScreen` + `EnableMouseCapture` (rolling back cleanly on error) and `TerminalGuard::drop()` to execute `DisableMouseCapture` + `LeaveAlternateScreen` + `disable_raw_mode()`.
- Wire `Ctrl+B` (request `ListSessions`, pick existing session or `+ New session` to send `SubscribeSession` / `CreateSession`), `Ctrl+P` (switch `AutonomyMode`: `Plan` / `Supervised` / `AutoWorkspace` or backend/model), `y`/`a`/`n` inline approval actions, `PgUp`/`PgDn`/mouse-wheel scroll (3 lines per wheel notch), and `Esc` cancel-turn.

- [x] **Step 4: Run full workspace checks**

Run: `cargo fmt --all -- --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace`
Expected: PASS.

- [x] **Step 5: Commit**

```powershell
git add crates/zeal-tui crates/zeal-cli
git commit -m "feat(tui): wire mouse-wheel scroll, inline approvals, modals, and cancel handling"
```

---

### Task 7: Headless `zeal run` CLI (`--json`, stdin piping, backend/mode flags) & End-to-End Verification (`zeal-cli`)

**Files:**
- Modify: `crates/zeal-cli/src/main.rs`
- Test: `crates/zeal-cli/tests/cli_modes.rs`

**Interfaces:**
- Consumes: `zeal-protocol`, `zeal-core`, `zeal-daemon`, `zeal-tui`, `zeal-agents` (`ClaudeCodeConfig`)
- Produces:
  - `zeal` CLI:
    - Top-level flags: `--no-daemon`, `--session <id>`, `--backend <claude|echo>`, `--model <name>`, `--mode <plan|supervised|auto-workspace>`
    - `zeal` (default): connects to daemon (or `--no-daemon`) and opens daily-driver TUI with `TuiLaunchOptions`.
    - `zeal daemon [--background]`: binds `DaemonServer` with `CoreEngine::with_backends(...)` (registering `ClaudeCodeBackend` + `EchoBackend` and hooking `ChildPidRegistry`).
    - `zeal run [PROMPT]` with `--json` (streams newline-delimited JSON `EventEnvelope`s to `stdout`), `--backend <claude|echo>`, `--model <name>`, `--mode <plan|supervised|auto-workspace>`, `--session <id>`:
      - Reads `stdin` automatically when `stdin` is not a terminal (`!std::io::stdin().is_terminal()`), combining piped stdin + optional positional `PROMPT`.
      - Waits deterministically for `ReplayComplete` when attaching to an existing session (eliminating the Phase 0 50ms `REPLAY_DRAIN_WINDOW` heuristic!).
      - Fails closed on `PermissionRequested` in non-interactive `zeal run` by sending `DenyPermission { reason: Some("non-interactive zeal run cannot prompt for approval") }` and returning a non-zero exit code on `ServerEvent::Error` or `CommandRejected`.
    - Keep `zeal send` working (or delegate through the deterministic `ReplayComplete` path with `--backend echo` default so Phase 0 tests remain green).

- [x] **Step 1: Write failing `zeal run` integration tests**

In `crates/zeal-cli/tests/cli_modes.rs`, add tests:
- `cli_help_lists_run_and_phase_1a_flags`: verifies `zeal --help` and `zeal run --help` list `run`, `--json`, `--backend`, `--model`, `--mode`, `--no-daemon`, `--session`.
- `cli_run_json_streams_ndjson_envelopes_and_clean_stdout`: executes `zeal run --no-daemon --backend echo --json "hello json"`, verifies exit 0, parses every stdout line as `zeal_protocol::EventEnvelope`, and asserts `TokenDelta`s reconstruct `"echo: hello json"` and `TurnCompleted` is present (with zero tracing log noise on stdout).
- `cli_run_reads_piped_stdin_and_combines_with_prompt`: pipes `"diff line 1\ndiff line 2"` to `zeal run --no-daemon --backend echo "review this"`, verifies exit 0 and stdout includes both `"review this"` and `"diff line 1"`.
- `cli_run_against_daemon_reuses_session_via_replay_complete`: runs two consecutive `zeal run --backend echo` invocations against a live `zeal daemon` (passing `--session <id>` on the second), verifying deterministic replay handling and second turn output.

- [x] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-cli`
Expected: FAIL.

- [x] **Step 3: Implement `zeal run` and Phase 1A CLI/daemon wiring in `crates/zeal-cli/src/main.rs`**

- Wire `CoreEngine::with_backends` in both `connect_client` (`--no-daemon`) and `run_daemon` using `BackendRegistry::default_with_claude_and_echo(...)`.
- Remove the 50ms `REPLAY_DRAIN_WINDOW` heuristic in favor of waiting for `ServerEvent::ReplayComplete`.
- In `run_headless`: support `--json` (printing `serde_json::to_string(&envelope)?` per line to stdout) and plain text mode (streaming `TokenDelta` text cleanly to stdout), and fail closed if `PermissionRequested` arrives in non-interactive mode.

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
git add crates/zeal-cli
git commit -m "feat(cli): add headless zeal run with --json, stdin piping, and deterministic replay"
```

---

## Phase 1A Exit Checklist

- [x] `zeal` launches the daily-driver Option A `ratatui` TUI (streaming Markdown, auto-folding tool tree, inline permission approval card, mouse-wheel scroll, `Ctrl+B` sessions modal, `Ctrl+P` mode/model modal).
- [x] `zeal-agents` drives `claude` via `stream-json` + `--permission-prompt-tool stdio` + `--permission-mode manual`, with `ZEAL_*` env scrubbing, Windows Job Object process-tree cleanup, and deterministic recorded-transcript contract tests.
- [x] `PermissionBroker` enforces `Plan` / `Supervised` / `Auto-Workspace`, blocks canonical symlink/junction escapes and hard-protected `.git`/`.zeal`/`.env*`/`<state_dir>` paths, and persists secret-redacted audit logs in SQLite.
- [x] Spawned external CLI PIDs are registered in `zeal-daemon`'s `ChildPidRegistry`, rejecting privileged IPC commands from child descendants (D18).
- [x] `zeal run` supports positional prompts, piped `stdin`, `--backend`, `--model`, `--mode`, `--session`, and `--json` NDJSON output.
- [x] All workspace checks (`fmt`, `clippy -D warnings`, `test`) pass cleanly on Windows.
