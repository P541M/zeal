# Phase 0 — Workspace Skeleton & Daemon IPC Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build Zeal's Cargo workspace, SQLite event store, authenticated local daemon IPC (Windows Named Pipe + Unix socket), `--no-daemon` in-process transport, and minimal attachable TUI so two clients mirror a live echo session in lockstep while rejecting unauthenticated or child-descendant privileged commands.

**Architecture:** `zeal-protocol` defines the versioned `Hello` handshake, `ClientCommand`, `ServerEvent`, and length-prefixed JSON framing. `zeal-core` owns `ZealPaths`, `ZealConfig`, the SQLite append-only event store (`seq: u64` replay), the Phase 0 echo session loop, and an in-process `Transport` implementation (`--no-daemon`). `zeal-daemon` wraps `zeal-core` behind an authenticated local IPC server (per-user SID DACL named pipe on Windows, `0600` Unix socket on Unix) with a 256-bit UI control token, peer-PID ancestry rejection for privileged commands, and auto-spawn lifecycle; `zeal-tui` and `zeal-cli` attach as thin clients.

**Tech Stack:** Rust 2024, `tokio`, `serde`, `serde_json`, `toml`, `thiserror`, `tracing`, `tracing-subscriber`, `rusqlite` (`bundled`), `rand`, `subtle`, `windows-sys` (Windows named pipe DACL + peer PID ancestry), `ratatui`, `crossterm`, `clap`, `tempfile` (dev).

**Spec:** `docs/ARCHITECTURE_SPEC.md` (§3, §4, §11.1–11.2, §12 Phase 0)

## Global Constraints

- **Language & License:** 100% Pure Rust, dual `Apache-2.0 OR MIT` (D17).
- **Primary Platform:** Windows-first (`windows-latest` CI from Phase 0); macOS/Linux supported (D16).
- **Crate Names:** `zeal-protocol`, `zeal-core`, `zeal-daemon`, `zeal-tui`, `zeal-cli`; binary name `zeal`.
- **Daemon & In-Process Parity (D9):** `--no-daemon` links `zeal-core` directly over an in-memory channel transport implementing the exact same `ClientCommand` / `ServerEvent` protocol.
- **IPC Control-Plane Security (D18):** Windows Named Pipe created with `FILE_FLAG_FIRST_PIPE_INSTANCE` and per-user SID DACL (`0600` directory/socket on Unix); 256-bit random UI control token in protected state file; peer PID ancestry check (`GetNamedPipeClientProcessId` / `SO_PEERCRED` / `LOCAL_PEERPID`) rejects privileged commands (`ApprovePermission`, `SetAutonomyMode`, `TrustWorkspace`, `UpdateSettings`) from any descendant of a daemon-spawned process.
- **Storage Security (§11.1):** `zeal.db` and control token state files created with `0600` / per-user SID ACLs.
- **Zero Warnings:** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace` must pass at every task boundary.

## Review Focus

1. **Oversized or truncated IPC frames** — A buggy or malicious peer sending a 4 GiB length prefix or disconnecting mid-frame must return a structured `ProtocolError` and close the connection cleanly without panicking or exhausting memory (pinned in Task 1).
2. **Stale or incompatible protocol version / wrong control token** — Connecting with a mismatched `protocol_version` or invalid `control_token` must receive a structured `HelloRejected` response and immediate disconnect before any `ClientCommand` is processed (pinned in Task 5).
3. **Pipe squatting / stale daemon state on Windows** — Creating the named pipe without `FILE_FLAG_FIRST_PIPE_INSTANCE` or failing to handle an already-bound pipe must fail fast instead of silently hijacking or double-binding (pinned in Task 5).
4. **Out-of-order or duplicate replay on reconnect** — A client re-subscribing with `last_seen_seq` while live events are being appended must receive every missed event exactly once in strict `seq` order with no gaps or duplicates (pinned in Task 3 & Task 5).
5. **Corrupt or missing `config.toml` and non-existent state directories** — First launch on a clean machine must create state/config directories automatically with default config; invalid TOML must surface a clear error naming the file path rather than panicking (pinned in Task 2).

---

### Task 1: Protocol Wire Types & Length-Prefixed Framing (`zeal-protocol`)

**Files:**
- Modify: `crates/zeal-protocol/Cargo.toml`
- Create: `crates/zeal-protocol/src/lib.rs`
- Create: `crates/zeal-protocol/src/frame.rs`
- Test: `crates/zeal-protocol/tests/protocol_roundtrip.rs`

**Interfaces:**
- Consumes: none (leaf crate)
- Produces:
  - `pub const PROTOCOL_VERSION: u32 = 1;`
  - `pub const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;`
  - `pub enum ClientKind { Tui, Gui, Cli, Test }`
  - `pub struct Hello { pub protocol_version: u32, pub client_kind: ClientKind, pub control_token: String }`
  - `pub enum HelloResponse { Accepted { daemon_pid: u32 }, Rejected { reason: String } }`
  - `pub enum AutonomyMode { Plan, Supervised, AutoWorkspace, Yolo }`
  - `pub enum ClientCommand { CreateSession { workspace_root: String, title: Option<String> }, SubscribeSession { session_id: String, last_seen_seq: u64 }, SendMessage { session_id: String, content: String }, CancelTurn { session_id: String }, ApprovePermission { request_id: String }, SetAutonomyMode { session_id: String, mode: AutonomyMode }, TrustWorkspace { workspace_id: String }, UpdateSettings { raw_toml: String } }`
  - `impl ClientCommand { pub fn is_privileged(&self) -> bool }`
  - `pub struct EventEnvelope { pub session_id: String, pub seq: u64, pub event: ServerEvent }`
  - `pub enum ServerEvent { SessionCreated { session_id: String, title: String }, SessionUpdated { session_id: String, autonomy_mode: AutonomyMode }, UserMessage { content: String }, AgentStateChanged { state: String }, TokenDelta { text: String }, TurnCompleted, CommandRejected { reason: String } }`
  - `pub async fn write_frame<W, T>(writer: &mut W, value: &T) -> Result<(), ProtocolError>`
  - `pub async fn read_frame<R, T>(reader: &mut R) -> Result<Option<T>, ProtocolError>`

- [x] **Step 1: Write failing protocol & framing tests**

In `crates/zeal-protocol/tests/protocol_roundtrip.rs`, write tests:
- `roundtrip_hello_and_commands`: serializes and deserializes `Hello`, `HelloResponse`, `ClientCommand::CreateSession`, `ClientCommand::SendMessage`, and `EventEnvelope` over an in-memory `tokio::io::duplex` stream using `write_frame` / `read_frame`.
- `privileged_command_classification`: asserts `is_privileged()` returns `true` for `ApprovePermission`, `SetAutonomyMode`, `TrustWorkspace`, `UpdateSettings`, and `false` for `CreateSession`, `SubscribeSession`, `SendMessage`, `CancelTurn`.
- `rejects_oversized_frame_without_allocating`: writes a 4-byte big-endian length header of `(MAX_FRAME_BYTES as u32) + 1` to a duplex stream and asserts `read_frame` returns `Err(ProtocolError::FrameTooLarge { .. })`.
- `clean_eof_and_truncated_frame`: asserts EOF at frame boundary returns `Ok(None)`, while EOF mid-payload returns `Err(ProtocolError::UnexpectedEof)`.

- [x] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-protocol`
Expected: FAIL (missing types/functions).

- [x] **Step 3: Implement protocol types and framing**

Implement `crates/zeal-protocol/src/lib.rs` and `crates/zeal-protocol/src/frame.rs`:
- 4-byte big-endian length prefix (`u32`) followed by UTF-8 JSON payload.
- Validate `len as usize <= MAX_FRAME_BYTES` *before* allocating the buffer.
- Derive `Debug, Clone, PartialEq, Eq, Serialize, Deserialize` on all wire types with `#[serde(tag = "type", rename_all = "snake_case")]` on enums.

- [x] **Step 4: Run tests and clippy**

Run: `cargo test -p zeal-protocol; cargo clippy -p zeal-protocol --all-targets -- -D warnings`
Expected: PASS (4 tests green, 0 warnings).

- [x] **Step 5: Commit**

```powershell
git add crates/zeal-protocol
git commit -m "feat(protocol): add wire types, privilege classification, and framed codec"
```

---

### Task 2: Config Loader, State Paths & File ACLs (`zeal-core`)

**Files:**
- Modify: `crates/zeal-core/Cargo.toml`
- Create: `crates/zeal-core/src/paths.rs`
- Create: `crates/zeal-core/src/config.rs`
- Create: `crates/zeal-core/src/acl.rs`
- Modify: `crates/zeal-core/src/lib.rs`
- Test: `crates/zeal-core/tests/config_and_paths.rs`

**Interfaces:**
- Consumes: `zeal-protocol`
- Produces:
  - `pub struct ZealPaths { pub config_dir: PathBuf, pub state_dir: PathBuf, pub config_file: PathBuf, pub db_file: PathBuf, pub control_token_file: PathBuf, pub ipc_endpoint: String }`
  - `impl ZealPaths { pub fn resolve() -> Result<Self, CoreError>; pub fn from_dirs(config_dir: PathBuf, state_dir: PathBuf, ipc_endpoint: String) -> Self; pub fn ensure_dirs(&self) -> Result<(), CoreError> }`
  - `pub struct ZealConfig { pub daemon: DaemonConfig, pub logging: LoggingConfig }`
  - `impl ZealConfig { pub fn load_or_default(path: &Path) -> Result<Self, CoreError> }`
  - `pub fn write_owner_only_file(path: &Path, bytes: &[u8]) -> Result<(), CoreError>`
  - `pub fn restrict_path_to_owner(path: &Path) -> Result<(), CoreError>`

- [x] **Step 1: Write failing config, path, and ACL tests**

In `crates/zeal-core/tests/config_and_paths.rs`, write tests:
- `missing_config_returns_defaults`: loading from a nonexistent path in a `TempDir` returns `ZealConfig::default()` without error.
- `valid_config_parses_overrides`: parses a TOML file overriding `daemon.idle_shutdown_secs` and `logging.level`.
- `invalid_toml_returns_error_with_path`: malformed TOML returns `Err(CoreError::ConfigParse { path, .. })` containing the file path.
- `ensure_dirs_and_owner_only_file_roundtrip`: creates nested state/config dirs, writes a secret token via `write_owner_only_file`, verifies content matches, and on Unix asserts mode `0o600` (on Windows asserts the DACL restricts access to the current user SID).

- [x] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-core --test config_and_paths`
Expected: FAIL (missing modules/types).

- [x] **Step 3: Implement `paths.rs`, `config.rs`, and `acl.rs`**

- `ZealPaths::resolve()` honors `ZEAL_CONFIG_DIR`, `ZEAL_STATE_DIR`, and `ZEAL_IPC_ENDPOINT` env overrides; otherwise uses OS-standard paths (`~/.config/zeal`, `~/.local/state/zeal`, and `\\.\pipe\zeal-daemon` on Windows or `<state_dir>/daemon.sock` on Unix).
- `acl.rs`: on Unix uses `PermissionsExt::from_mode(0o600)` (and `0o700` for dirs); on Windows uses `windows-sys` (`ConvertStringSecurityDescriptorToSecurityDescriptorW` / `SetNamedSecurityInfoW`) to set a protected DACL granting `GENERIC_ALL` solely to the current user SID.

- [x] **Step 4: Run tests and clippy**

Run: `cargo test -p zeal-core --test config_and_paths; cargo clippy -p zeal-core --all-targets -- -D warnings`
Expected: PASS.

- [x] **Step 5: Commit**

```powershell
git add crates/zeal-core
git commit -m "feat(core): add config loader, state path resolution, and owner-only ACLs"
```

---

### Task 3: SQLite Event Store & Core Echo Engine (`zeal-core`)

**Files:**
- Create: `crates/zeal-core/src/store.rs`
- Create: `crates/zeal-core/src/engine.rs`
- Modify: `crates/zeal-core/src/lib.rs`
- Test: `crates/zeal-core/tests/event_store_and_engine.rs`

**Interfaces:**
- Consumes: `zeal-protocol`, `crate::acl::restrict_path_to_owner`
- Produces:
  - `pub struct EventStore`
  - `impl EventStore { pub fn open(db_path: &Path) -> Result<Self, CoreError>; pub fn create_session(&self, workspace_root: &str, title: Option<&str>) -> Result<SessionRecord, CoreError>; pub fn append_event(&self, session_id: &str, agent_id: Option<&str>, event: &ServerEvent) -> Result<EventEnvelope, CoreError>; pub fn events_since(&self, session_id: &str, last_seen_seq: u64) -> Result<Vec<EventEnvelope>, CoreError>; pub fn list_sessions(&self) -> Result<Vec<SessionRecord>, CoreError> }`
  - `pub struct CoreEngine`
  - `impl CoreEngine { pub fn new(store: EventStore, config: ZealConfig) -> Self; pub async fn handle_command(&self, cmd: ClientCommand, allow_privileged: bool) -> Result<CommandOutcome, CoreError>; pub fn subscribe_broadcast(&self) -> tokio::sync::broadcast::Receiver<EventEnvelope> }`

- [x] **Step 1: Write failing store & engine tests**

In `crates/zeal-core/tests/event_store_and_engine.rs`, write tests:
- `events_append_with_monotonic_seq_and_replay_since`: creates a session, appends 3 events, asserts `seq` is `1, 2, 3`, asserts `events_since(id, 1)` returns `[2, 3]` in order, and asserts data survives reopening the SQLite file.
- `echo_turn_persists_and_broadcasts_events`: calls `CoreEngine::handle_command(CreateSession)` then `SendMessage { content: "hello zeal" }`, verifies `UserMessage`, `AgentStateChanged("streaming")`, `TokenDelta` chunks reconstructing `"echo: hello zeal"`, `TurnCompleted`, and `AgentStateChanged("idle")` are both broadcast and persisted in SQLite.
- `subscribe_while_appending_has_no_gaps_or_duplicates`: subscribes with `last_seen_seq = 1` while new events are appended concurrently and asserts deduplicating by `seq > last_seen_seq` yields a contiguous `2..=N` sequence with no gaps or duplicates.
- `unprivileged_caller_rejected_on_privileged_command`: calls `handle_command(SetAutonomyMode { .. }, false)` and asserts `ServerEvent::CommandRejected` is returned and no state mutation occurs.

- [x] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-core --test event_store_and_engine`
Expected: FAIL.

- [x] **Step 3: Implement `store.rs` and `engine.rs`**

- `EventStore::open`: enables WAL mode and `foreign_keys = ON`, applies `restrict_path_to_owner(db_path)`, creates `workspaces`, `sessions`, and `events` tables matching §11.2 (`PRIMARY KEY (session_id, seq)`).
- `append_event`: runs inside an immediate transaction computing `COALESCE(MAX(seq), 0) + 1` for the session so `seq` is strictly monotonic.
- `CoreEngine`: protects DB writes cleanly (e.g., `tokio::sync::Mutex<EventStore>` or `spawn_blocking`) and broadcasts every persisted `EventEnvelope` on a `tokio::sync::broadcast::Sender<EventEnvelope>` *after* committing to SQLite.

- [x] **Step 4: Run tests and clippy**

Run: `cargo test -p zeal-core; cargo clippy -p zeal-core --all-targets -- -D warnings`
Expected: PASS.

- [x] **Step 5: Commit**

```powershell
git add crates/zeal-core
git commit -m "feat(core): add SQLite event store and Phase 0 echo engine"
```

---

### Task 4: In-Process `--no-daemon` Transport (`zeal-core`)

**Files:**
- Create: `crates/zeal-core/src/transport.rs`
- Modify: `crates/zeal-core/src/lib.rs`
- Test: `crates/zeal-core/tests/in_process_transport.rs`

**Interfaces:**
- Consumes: `zeal-protocol`, `crate::engine::CoreEngine`
- Produces:
  - `#[async_trait] pub trait ZealClientTransport: Send + Sync { async fn send_command(&self, cmd: ClientCommand) -> Result<(), CoreError>; async fn next_event(&mut self) -> Result<Option<EventEnvelope>, CoreError>; }` (or concrete `ClientHandle` with `send(&self, ClientCommand)` and `recv(&mut self) -> Option<EventEnvelope>`)
  - `pub struct InProcessClient`
  - `impl InProcessClient { pub async fn connect(engine: Arc<CoreEngine>) -> Result<Self, CoreError> }`

- [x] **Step 1: Write failing in-process transport test**

In `crates/zeal-core/tests/in_process_transport.rs`, write `in_process_client_runs_echo_session`:
- Creates a `CoreEngine` backed by a temp SQLite DB, connects `InProcessClient`, sends `CreateSession`, `SubscribeSession { last_seen_seq: 0 }`, and `SendMessage { content: "ping" }`, and asserts the client receives the full echo event stream ending in `TurnCompleted`.

- [x] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-core --test in_process_transport`
Expected: FAIL.

- [x] **Step 3: Implement `transport.rs`**

- `InProcessClient` spawns a background task bridged by `tokio::sync::mpsc` channels so `zeal-tui` and `zeal-cli` consume the exact same `ClientCommand` / `EventEnvelope` interface whether running against `zeal-daemon` or `--no-daemon`.
- On `SubscribeSession { session_id, last_seen_seq }`, subscribes to the broadcast channel *before* querying `events_since`, forwards backlog events, then forwards live events with `seq > high_water_mark` to prevent gaps or duplicates.

- [x] **Step 4: Run tests and clippy**

Run: `cargo test -p zeal-core; cargo clippy -p zeal-core --all-targets -- -D warnings`
Expected: PASS.

- [x] **Step 5: Commit**

```powershell
git add crates/zeal-core
git commit -m "feat(core): add in-process --no-daemon transport"
```

---

### Task 5: Authenticated Local IPC Server, Peer-PID Ancestry Check & Client (`zeal-daemon`)

**Files:**
- Modify: `crates/zeal-daemon/Cargo.toml`
- Create: `crates/zeal-daemon/src/auth.rs`
- Create: `crates/zeal-daemon/src/ipc.rs`
- Create: `crates/zeal-daemon/src/server.rs`
- Create: `crates/zeal-daemon/src/client.rs`
- Create: `crates/zeal-daemon/src/lib.rs`
- Test: `crates/zeal-daemon/tests/daemon_ipc.rs`

**Interfaces:**
- Consumes: `zeal-protocol`, `zeal-core` (`ZealPaths`, `ZealConfig`, `EventStore`, `CoreEngine`, `write_owner_only_file`)
- Produces:
  - `pub struct ControlToken(String)` — 256-bit random hex token with constant-time `verify(&self, candidate: &str) -> bool` via `subtle::ConstantTimeEq`
  - `pub struct ChildPidRegistry` — tracks daemon-spawned child PIDs and checks whether a peer PID is a descendant (via Windows `CreateToolhelp32Snapshot` parent-PID walk; Linux `/proc/<pid>/stat`; macOS `proc_pidinfo`)
  - `pub struct DaemonServer` — `bind(paths: ZealPaths, engine: Arc<CoreEngine>) -> Result<Self, DaemonError>`, `serve(self, shutdown: CancellationToken) -> Result<(), DaemonError>`, `child_registry(&self) -> Arc<ChildPidRegistry>`
  - `pub struct DaemonClient` — `connect(paths: &ZealPaths, kind: ClientKind) -> Result<Self, DaemonError>`, `connect_or_spawn(paths: &ZealPaths, exe_path: &Path, kind: ClientKind) -> Result<Self, DaemonError>`, `send_command(&self, cmd: ClientCommand)`, `recv_event(&mut self) -> Result<Option<EventEnvelope>, DaemonError>`

- [x] **Step 1: Write failing daemon IPC & security tests**

In `crates/zeal-daemon/tests/daemon_ipc.rs`, write tests:
- `two_clients_mirror_live_echo_session_in_lockstep`: starts `DaemonServer` on a unique test pipe/socket in a `TempDir`, connects Client A and Client B, Client A creates a session, both subscribe, Client A sends `"hello from A"`, and asserts both Client A and Client B receive the exact same `seq`-ordered `EventEnvelope` stream.
- `late_client_replays_missed_events_and_joins_live`: Client A sends a message, then Client B connects and subscribes with `last_seen_seq = 0`, receives the missed events, and receives a subsequent live message without duplicates.
- `rejects_invalid_token_and_wrong_protocol_version`: connects raw IPC stream with wrong `control_token` and with `protocol_version = 999`; asserts `HelloResponse::Rejected` and closed connection.
- `rejects_privileged_command_from_registered_child_descendant`: registers the test process's own PID (or a spawned child helper's PID) in `ChildPidRegistry`, connects with a valid token, sends `SetAutonomyMode`, and asserts `ServerEvent::CommandRejected` is returned while non-privileged `SubscribeSession` still works.
- `windows_first_pipe_instance_prevents_squatting` (`#[cfg(windows)]`): attempts to bind a second `DaemonServer` on the exact same named pipe path and asserts it returns an error rather than hijacking the pipe.

- [x] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-daemon --test daemon_ipc`
Expected: FAIL.

- [x] **Step 3: Implement `auth.rs`, `ipc.rs`, `server.rs`, and `client.rs`**

- `ipc.rs`:
  - Windows: `tokio::net::windows::named_pipe::ServerOptions::new().first_pipe_instance(true)` with a `SECURITY_ATTRIBUTES` DACL restricting access to the current user SID; read peer PID via `GetNamedPipeClientProcessId`.
  - Unix: `tokio::net::UnixListener` inside a `0700` dir with socket chmod `0600`; read peer PID via `peer_cred().pid()`.
- `server.rs`: generates a 256-bit `ControlToken` on bind, writes it via `write_owner_only_file(&paths.control_token_file, ...)`, verifies `Hello` before accepting commands, computes `allow_privileged = !child_registry.is_descendant(peer_pid)`, and fans out `EventEnvelope`s per subscribed session.
- `client.rs`: `connect_or_spawn` tries `connect`; if not running, spawns `<exe> daemon --background` (detached) and polls with short exponential backoff up to 3s.

- [x] **Step 4: Run tests and clippy**

Run: `cargo test -p zeal-daemon; cargo clippy -p zeal-daemon --all-targets -- -D warnings`
Expected: PASS.

- [x] **Step 5: Commit**

```powershell
git add crates/zeal-daemon
git commit -m "feat(daemon): add authenticated local IPC server, peer-PID check, and client"
```

---

### Task 6: Minimal Attachable TUI & `zeal` CLI (`zeal-tui`, `zeal-cli`)

**Files:**
- Modify: `crates/zeal-tui/Cargo.toml`
- Create: `crates/zeal-tui/src/lib.rs`
- Create: `crates/zeal-tui/src/app.rs`
- Modify: `crates/zeal-cli/Cargo.toml`
- Create: `crates/zeal-cli/src/main.rs`
- Test: `crates/zeal-cli/tests/cli_modes.rs`

**Interfaces:**
- Consumes: `zeal-protocol`, `zeal-core`, `zeal-daemon`
- Produces:
  - `zeal-tui`: `pub struct TuiApp` (pure state reducer `apply_event(&mut self, EventEnvelope)` + `render(&self, &mut Frame)` testable via `ratatui::backend::TestBackend`) and `pub async fn run_tui(...) -> Result<(), TuiError>`
  - `zeal-cli` binary `zeal`:
    - `zeal` — auto-spawns/connects to daemon and launches TUI (optional `--session <id>`)
    - `zeal --no-daemon` — runs TUI against `InProcessClient`
    - `zeal daemon [--background]` — runs the daemon IPC server
    - `zeal send --session <id> "<message>"` (helper subcommand for scripted/two-client verification)

- [x] **Step 1: Write failing TUI reducer & CLI integration tests**

In `crates/zeal-tui/src/app.rs` (unit tests) and `crates/zeal-cli/tests/cli_modes.rs`:
- `tui_app_renders_streamed_echo_events`: feeds `UserMessage`, `TokenDelta("echo: hi")`, `TurnCompleted` into `TuiApp`, renders onto `ratatui::backend::TestBackend`, and asserts the buffer contains `"echo: hi"` and the session header.
- `cli_daemon_and_no_daemon_smoke`: runs `zeal --help` and verifies `--no-daemon`, `daemon`, and `--session` flags parse cleanly; verifies a headless round-trip against both `zeal daemon` and `--no-daemon`.

- [x] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-tui -p zeal-cli`
Expected: FAIL.

- [x] **Step 3: Implement `zeal-tui` and `zeal-cli`**

- `TuiApp` renders a clean 3-region `ratatui` layout: status bar (connection mode `daemon` vs `in-process`, session ID, state), scrollable message transcript, and single-line input box (`Enter` sends `SendMessage`, `Esc`/`Ctrl+C` detaches without killing the daemon).
- `zeal-cli` initializes `tracing` (file/stderr only), resolves `ZealPaths`, and dispatches subcommands cleanly.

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
git commit -m "feat(tui,cli): add minimal attachable ratatui shell and zeal entrypoint"
```

---

## Phase 0 Exit Checklist

- [x] Two `zeal` TUI clients attach to the same daemon session and mirror a live echo session in lockstep.
- [x] Closing a TUI client leaves the daemon and session alive; re-attaching replays missed events.
- [x] Unauthenticated clients and daemon-spawned child descendants attempting privileged `ClientCommand`s are rejected.
- [x] `zeal --no-daemon` mirrors the same echo flow in-process.
- [x] GitHub Actions Windows CI (`fmt`, `clippy`, `test`) is green on `main`.
