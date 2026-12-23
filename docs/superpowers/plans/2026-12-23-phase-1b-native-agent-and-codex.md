# Phase 1B — Native Rust Agent & Codex CLI Adapter Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Implement Zeal's Native Rust Agent (`zeal-llm` with Anthropic/OpenAI/Gemini direct SSE providers + `zeal-tools` with surgical file editing, in-process ripgrep, and ConPTY/PTY shell + native agent loop with `AGENTS.md`/`CLAUDE.md`/`SKILL.md` discovery) and the bespoke Codex CLI (`codex app-server`) adapter so Native, Claude Code, and Codex run as equal peers behind one `PermissionBroker`, TUI, and `zeal run` CLI.

**Architecture:** `zeal-protocol` (v3) adds `BackendKind::Native`, `BackendKind::Codex`, `LlmProviderKind`, and `ServerEvent::RateLimitHit`. Two new leaf-adjacent crates—`zeal-llm` (direct SSE providers + OS Keychain `SecretStore`) and `zeal-tools` (`read_file`, `edit_file`, `write_file`, `search_files`, `list_files`, `run_shell` over `portable-pty`)—depend only on `zeal-protocol`. `zeal-agents` adds `CodexBackend` (`codex app-server` JSON-RPC 2.0 with recorded-transcript contract tests). `zeal-core` wires project instructions/skills discovery, `NativeAgentBackend` (implementing `AgentBackend`), generalized `PermissionBroker::classify_tool`, and `BackendRegistry::default_all`. `zeal-tui` and `zeal-cli` expose all backends plus `zeal auth` keychain management.

**Tech Stack:** Rust 2024, `tokio`, `tokio-util`, `reqwest` (`rustls-tls`, `stream`), `eventsource-stream`, `futures-util`, `keyring`, `ignore`, `grep-searcher`, `grep-regex`, `similar`, `portable-pty`, `sha2`, `serde`, `serde_json`, `toml`, `thiserror`, `tracing`, `rusqlite` (`bundled`), `windows-sys`, `ratatui`, `crossterm`, `clap`, `anyhow`, `tempfile` (dev).

**Spec:** `docs/superpowers/specs/2026-12-23-phase-1b-design.md` and `docs/ARCHITECTURE_SPEC.md` (§5.1–5.4, §7.1, §12 Phase 1B)

## Global Constraints

- **Language & License:** 100% Pure Rust (prefer `reqwest` with `rustls-tls` to avoid OpenSSL C build chains on Windows), Rust 2024 edition, dual `Apache-2.0 OR MIT` (D17).
- **Crate Boundaries (`AGENTS.md` §2):**
  - `zeal-protocol` has zero dependency on `zeal-llm`, `zeal-tools`, `zeal-agents`, `zeal-core`, `zeal-daemon`, `rusqlite`, or UI crates.
  - `zeal-llm`, `zeal-tools`, and `zeal-agents` depend only on `zeal-protocol` (never on `zeal-core`, `zeal-daemon`, `zeal-tui`, or `zeal-gui`).
  - `zeal-core` depends on `zeal-protocol`, `zeal-llm`, `zeal-tools`, and `zeal-agents` (never on `zeal-daemon`, `zeal-tui`, or `zeal-gui`).
  - `zeal-tui` speaks only `zeal-protocol` via `ClientConnection`.
- **Errors & Secrets:** `thiserror` in all library crates; `anyhow` only in `zeal-cli`; zero `.unwrap()` / `.expect()` in library code outside tests; API keys live only in OS Keychain / env vars (never written to `config.toml` or logs; `SecretString` redacts `Debug`/`Display`).
- **Windows-First (D16):** Preserve CRLF/LF line endings when editing files; handle Windows `\\?\` paths cleanly; wrap spawned shells and `codex app-server` in Windows Job Objects (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`) / Unix process groups with all `ZEAL_*` env vars scrubbed.
- **Security Invariants (D6, D18):** `CodexBackend` never uses `"never"` approval bypass; every native tool and Codex approval routes through `PermissionBroker` and fails closed on timeout/cancel; spawned shell and `codex` PIDs invoke `on_spawn(pid)` so `zeal-daemon` blocks them in `ChildPidRegistry`.
- **CI Determinism:** All tests run cleanly on `windows-latest` without live API keys, Keychain prompts, or installed `codex` binary (using mock local HTTP SSE servers, `InMemorySecretStore`, and recorded JSON-RPC fixtures).
- **Zero Warnings:** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace` must pass at every task boundary.

## Review Focus

1. **Stale file edit & CRLF corruption on Windows** — Editing a CRLF file must preserve `\r\n`, and passing a mismatched `expected_sha256` after an external modification must fail with `ToolError::StaleFile` rather than silently overwriting changes (pinned in Task 3).
2. **Ripgrep search leaking `.env*` / `.git` / `.zeal` secrets** — `search_files` and `list_files` must exclude `.git/**`, `.zeal/**`, and `.env*` secret files even when not listed in `.gitignore` (pinned in Task 3).
3. **API key leakage & malformed SSE / HTTP 429 handling** — `SecretString` must never expose raw keys in `Debug`/`Display`/errors; HTTP 429 with `Retry-After` must emit `LlmStreamEvent::RateLimited`; truncated or malformed SSE streams must return typed `LlmError` without panicking (pinned in Task 2).
4. **Codex `app-server` unapproved execution, unknown notifications & cancel/timeout fail-closed** — `CodexBackend` must send `approvalPolicy: "on-request"` (never `"never"`), ignore unknown JSON-RPC notifications, decline on permission timeout/cancel, and clean up the child process tree (pinned in Task 4).
5. **Native agent infinite tool loop & write-tool concurrency safety** — `NativeAgentBackend` must enforce `max_steps`, never execute a denied tool, run read-only tools concurrently while serializing mutating/shell tools, and reconstruct multi-turn history from SQLite across turns (pinned in Task 6).

---

### Task 1: Protocol v3 Extensions (`zeal-protocol` + workspace call sites)

**Files:**
- Modify: `crates/zeal-protocol/src/lib.rs`
- Modify: `crates/zeal-core/src/store.rs`, `crates/zeal-tui/src/app.rs`, `crates/zeal-cli/src/main.rs` (minimal exhaustive match updates)
- Test: `crates/zeal-protocol/tests/protocol_roundtrip.rs`

**Interfaces:**
- Consumes: existing `zeal-protocol`
- Produces:
  - `pub const PROTOCOL_VERSION: u32 = 3;`
  - `pub enum BackendKind { Native, #[default] Claude, Codex, Echo }` (`as_str()` returns `"native"`, `"claude"`, `"codex"`, `"echo"`)
  - `pub enum LlmProviderKind { Anthropic, OpenAi, Gemini }` (`as_str()` returns `"anthropic"`, `"openai"`, `"gemini"`)
  - `ServerEvent::RateLimitHit { backend: BackendKind, reset_at_unix: Option<i64>, message: String }`

- [x] **Step 1: Write failing protocol v3 tests**

In `crates/zeal-protocol/tests/protocol_roundtrip.rs` and `crates/zeal-protocol/src/lib.rs`:
- Update `protocol_version_is_nonzero` to assert `PROTOCOL_VERSION == 3`.
- Add `roundtrip_phase_1b_backends_and_rate_limit`: roundtrips `BackendKind::Native`, `BackendKind::Codex`, `LlmProviderKind::{Anthropic, OpenAi, Gemini}`, and `ServerEvent::RateLimitHit { backend: BackendKind::Codex, reset_at_unix: Some(1_760_000_000), message: "quota reached".into() }` through `write_frame` / `read_frame`.

- [x] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-protocol`
Expected: FAIL.

- [x] **Step 3: Implement protocol v3 additions and update exhaustive matches**

- Add `Native` and `Codex` to `BackendKind`, add `LlmProviderKind`, add `ServerEvent::RateLimitHit`, bump `PROTOCOL_VERSION = 3`.
- Update match arms in `zeal-core/src/store.rs` (`backend_kind_to_str` / `str_to_backend_kind`), `zeal-core/src/engine.rs`, `zeal-tui/src/app.rs`, and `zeal-cli/src/main.rs` so the entire workspace compiles cleanly.

- [x] **Step 4: Run full workspace checks**

Run: `cargo fmt --all -- --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace`
Expected: PASS.

- [x] **Step 5: Commit**

```powershell
git add crates/zeal-protocol crates/zeal-core crates/zeal-tui crates/zeal-cli
git commit -m "feat(protocol): bump protocol to v3 with Native/Codex backends and RateLimitHit"
```

---

### Task 2: Direct LLM Providers, SSE Streaming & Keychain Secret Store (`zeal-llm`)

**Files:**
- Modify: `Cargo.toml` (add `"crates/zeal-llm"` to workspace members and add `reqwest`, `eventsource-stream`, `futures-util`, `keyring` to `[workspace.dependencies]`)
- Create: `crates/zeal-llm/Cargo.toml`
- Create: `crates/zeal-llm/src/lib.rs`
- Create: `crates/zeal-llm/src/secrets.rs`
- Create: `crates/zeal-llm/src/anthropic.rs`
- Create: `crates/zeal-llm/src/openai.rs`
- Create: `crates/zeal-llm/src/gemini.rs`
- Test: `crates/zeal-llm/tests/provider_streaming.rs`

**Interfaces:**
- Consumes: `zeal-protocol` (`LlmProviderKind`)
- Produces:
  - `pub enum LlmError` (`thiserror`: `MissingApiKey(LlmProviderKind)`, `Keyring(String)`, `Http(reqwest::Error)`, `ApiStatus { status: u16, body: String }`, `RateLimited { retry_after_secs: Option<u64>, message: String }`, `StreamParse(String)`, `Cancelled`)
  - `pub struct SecretString(String)` (`expose_secret(&self) -> &str`, manual `Debug` and `Display` printing `"<redacted>"`)
  - `pub trait SecretStore: Send + Sync`: `get_api_key(&self, provider: LlmProviderKind) -> Result<Option<SecretString>, LlmError>`, `set_api_key(&self, provider: LlmProviderKind, key: &SecretString) -> Result<(), LlmError>`, `delete_api_key(&self, provider: LlmProviderKind) -> Result<(), LlmError>`
  - `pub struct KeyringSecretStore` (checks `keyring::Entry::new("zeal", provider_key_name)` with fallback to `ANTHROPIC_API_KEY` / `OPENAI_API_KEY` / `GEMINI_API_KEY` env vars; env var takes precedence or keychain-first — document clearly: env var overrides keychain for CI/dev convenience, keychain is default store)
  - `pub struct InMemorySecretStore` (for deterministic tests)
  - `pub enum MessageRole { User, Assistant }`
  - `pub enum ContentBlock { Text { text: String }, Thinking { text: String, signature: Option<String> }, ToolUse { id: String, name: String, input: serde_json::Value }, ToolResult { tool_use_id: String, content: String, is_error: bool } }`
  - `pub struct LlmMessage { pub role: MessageRole, pub content: Vec<ContentBlock> }`
  - `pub struct ToolDefinition { pub name: String, pub description: String, pub input_schema: serde_json::Value }`
  - `pub struct LlmRequest { pub model: String, pub system: Option<String>, pub messages: Vec<LlmMessage>, pub tools: Vec<ToolDefinition>, pub max_tokens: u32, pub reasoning_effort: Option<String>, pub prompt_caching: bool }`
  - `pub struct TokenUsage { pub input_tokens: Option<u64>, pub cached_tokens: Option<u64>, pub output_tokens: Option<u64>, pub cost_micros: Option<u64> }`
  - `pub enum LlmStreamEvent { ThinkingDelta(String), ThinkingSignature(String), TextDelta(String), ToolUseComplete { id: String, name: String, input: serde_json::Value }, Usage(TokenUsage), RateLimited { reset_at_unix: Option<i64>, message: String }, Done }`
  - `pub trait LlmProvider: Send + Sync`: `fn kind(&self) -> LlmProviderKind;`, `fn stream<'a>(&'a self, req: LlmRequest, tx: tokio::sync::mpsc::Sender<LlmStreamEvent>, cancel: CancellationToken) -> Pin<Box<dyn Future<Output = Result<(), LlmError>> + Send + 'a>>;`
  - `AnthropicProvider::new(api_key: SecretString, base_url: Option<String>)`
  - `OpenAiProvider::new(api_key: SecretString, base_url: Option<String>)`
  - `GeminiProvider::new(api_key: SecretString, base_url: Option<String>)`
  - `pub fn infer_provider_from_model(model: &str) -> LlmProviderKind` (`claude*` -> Anthropic, `gemini*` -> Gemini, `gpt*`/`o1*`/`o3*`/`o4*`/`codex*` -> OpenAi, plus explicit `"anthropic/..."`, `"openai/..."`, `"gemini/..."` prefix stripping via `parse_provider_and_model(&str) -> (LlmProviderKind, String)`)

- [x] **Step 1: Write failing mock-HTTP SSE & secret-redaction tests**

In `crates/zeal-llm/tests/provider_streaming.rs`, spin up an in-process `tokio::net::TcpListener` serving deterministic SSE responses and write tests:
- `secret_string_redacts_debug_and_display`: verifies `format!("{s:?}")` and `format!("{s}")` output `"<redacted>"` and never contain the raw key.
- `anthropic_streams_thinking_text_tool_use_and_usage`: asserts request carries `x-api-key`, `anthropic-version`, `cache_control` when `prompt_caching: true`, and SSE stream emits `ThinkingDelta`, `TextDelta`, `ToolUseComplete`, `Usage` (with `cached_tokens`), and `Done`.
- `openai_streams_text_tool_calls_and_usage`: asserts `Authorization: Bearer ...` header, accumulates chunked `delta.tool_calls` JSON arguments, and emits `TextDelta`, `ToolUseComplete`, `Usage`, and `Done`.
- `gemini_streams_thought_text_function_call_and_usage`: asserts `x-goog-api-key` header and SSE `candidates[].content.parts` (`thought: true`, `text`, `functionCall`) + `usageMetadata` map cleanly to `ThinkingDelta`, `TextDelta`, `ToolUseComplete`, `Usage`, and `Done`.
- `http_429_with_retry_after_emits_rate_limited_and_malformed_sse_errors_cleanly`: tests HTTP 429 with `Retry-After: 42` emitting `LlmStreamEvent::RateLimited` (and returning `Err(LlmError::RateLimited { retry_after_secs: Some(42), .. })`), and tests truncated/malformed JSON SSE payload returning `Err(LlmError::StreamParse(_))` without panicking.

- [x] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-llm`
Expected: FAIL.

- [x] **Step 3: Implement `zeal-llm` (`secrets.rs`, `anthropic.rs`, `openai.rs`, `gemini.rs`, `lib.rs`)**

- Use `reqwest` with `default-features = false, features = ["rustls-tls", "json", "stream"]` so Windows CI needs zero OpenSSL toolchain.
- Race `stream.next()` against `cancel.cancelled()` in every provider so `CancelTurn` aborts in-flight HTTP streams immediately.
- Estimate `cost_micros` using a clean best-effort table for known Claude/OpenAI/Gemini models (returning `None` for unknown models rather than guessing).

- [x] **Step 4: Run full workspace checks**

Run: `cargo fmt --all -- --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace`
Expected: PASS.

- [x] **Step 5: Commit**

```powershell
git add Cargo.toml Cargo.lock crates/zeal-llm
git commit -m "feat(llm): add Anthropic, OpenAI, and Gemini SSE providers and Keychain secret store"
```

---

### Task 3: Native File, Ripgrep Search & ConPTY/PTY Shell Tools (`zeal-tools`)

**Files:**
- Modify: `Cargo.toml` (add `"crates/zeal-tools"` to workspace members and add `ignore`, `grep-searcher`, `grep-regex`, `similar`, `portable-pty`, `sha2` to `[workspace.dependencies]`)
- Create: `crates/zeal-tools/Cargo.toml`
- Create: `crates/zeal-tools/src/lib.rs`
- Create: `crates/zeal-tools/src/fs_tools.rs`
- Create: `crates/zeal-tools/src/search.rs`
- Create: `crates/zeal-tools/src/shell.rs`
- Test: `crates/zeal-tools/tests/native_tools.rs`

**Interfaces:**
- Consumes: `zeal-protocol`
- Produces:
  - `pub enum ToolError` (`thiserror`: `Io`, `InvalidArgs(String)`, `StaleFile { path: PathBuf, expected: String, actual: String }`, `EditMismatch(String)`, `PatchFailed(String)`, `Search(String)`, `Shell(String)`, `Timeout(Duration)`, `Cancelled`)
  - `pub const MAX_READ_BYTES: usize = 64 * 1024;`
  - `pub const MAX_READ_LINES: usize = 800;`
  - `pub struct ReadFileArgs { pub path: String, pub start_line: Option<usize>, pub end_line: Option<usize> }`
  - `pub struct ReadFileOutput { pub path: PathBuf, pub sha256: String, pub start_line: usize, pub end_line: usize, pub total_lines: usize, pub truncated: bool, pub content: String }`
  - `pub fn read_file(workspace_root: &Path, args: &ReadFileArgs) -> Result<ReadFileOutput, ToolError>`
  - `pub struct EditFileArgs { pub path: String, pub old_text: Option<String>, pub new_text: Option<String>, pub patch: Option<String>, pub replace_all: bool, pub expected_sha256: Option<String> }`
  - `pub struct EditFileOutput { pub path: PathBuf, pub sha256: String, pub replacements: usize, pub unified_diff: String }`
  - `pub fn edit_file(workspace_root: &Path, args: &EditFileArgs) -> Result<EditFileOutput, ToolError>`
  - `pub struct WriteFileArgs { pub path: String, pub content: String, pub expected_sha256: Option<String> }`
  - `pub fn write_file(workspace_root: &Path, args: &WriteFileArgs) -> Result<EditFileOutput, ToolError>`
  - `pub struct SearchFilesArgs { pub query: String, pub path: Option<String>, pub regex: bool, pub case_insensitive: bool, pub max_results: Option<usize> }`
  - `pub struct SearchMatch { pub path: String, pub line_number: u64, pub line_text: String }`
  - `pub fn search_files(workspace_root: &Path, args: &SearchFilesArgs) -> Result<Vec<SearchMatch>, ToolError>`
  - `pub struct ListFilesArgs { pub path: Option<String>, pub max_results: Option<usize> }`
  - `pub fn list_files(workspace_root: &Path, args: &ListFilesArgs) -> Result<Vec<String>, ToolError>`
  - `pub struct RunShellArgs { pub command: String, pub cwd: Option<String>, pub timeout_secs: Option<u64> }`
  - `pub struct ShellOutput { pub exit_code: Option<i32>, pub output: String, pub timed_out: bool }`
  - `pub type OutputChunkCallback = Arc<dyn Fn(String) + Send + Sync>;`
  - `pub type SpawnPidHook = Arc<dyn Fn(u32) + Send + Sync>;`
  - `pub async fn run_shell(workspace_root: &Path, args: &RunShellArgs, on_output: Option<OutputChunkCallback>, on_spawn: Option<SpawnPidHook>, cancel: CancellationToken) -> Result<ShellOutput, ToolError>`

- [x] **Step 1: Write failing file, ripgrep, and PTY shell tool tests**

In `crates/zeal-tools/tests/native_tools.rs`, write tests (all inside isolated `TempDir`s):
- `read_and_edit_file_preserves_crlf_and_rejects_stale_sha256`: writes a CRLF file `"line1\r\nline2\r\nline3\r\n"`, reads it via `read_file` getting `sha256`, edits `line2 -> LINE2` with `expected_sha256: Some(sha256)`, verifies raw bytes still contain `\r\n` (no `\n`-only corruption), then attempts a second edit with the old `sha256` and asserts `Err(ToolError::StaleFile { .. })`.
- `edit_file_supports_unified_diff_patch_and_rejects_ambiguous_replace`: tests applying a unified diff `patch` with fuzzy context, and verifies `old_text` appearing twice without `replace_all: true` returns `Err(ToolError::EditMismatch(_))`.
- `search_and_list_respect_gitignore_zealignore_and_exclude_secrets`: creates `.gitignore` (ignoring `ignored.txt`), `.zealignore` (ignoring `zeal_ignored.txt`), `.env`, `.env.local`, `.git/config`, `.zeal/config.toml`, and `src/lib.rs`, all containing `"NEEDLE"`; asserts `search_files` and `list_files` return ONLY `src/lib.rs` (zero matches from `.env*`, `.git`, `.zeal`, or ignored files!).
- `run_shell_streams_output_scrubs_zeal_env_and_enforces_timeout_or_cancel`:
  - Runs a shell command printing an env check (confirming `ZEAL_CONTROL_TOKEN` / `ZEAL_TEST_SECRET` set in parent or scrubbed env is absent in child output!) and a known marker string, verifying `on_output` receives chunks and `on_spawn` receives a non-zero PID.
  - Runs a long-sleeping command with `timeout_secs: Some(1)` (or cancelled `CancellationToken`) and asserts it terminates promptly without hanging or leaving an orphan process.

- [x] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-tools`
Expected: FAIL.

- [x] **Step 3: Implement `fs_tools.rs`, `search.rs`, `shell.rs`, and `lib.rs`**

- `fs_tools.rs`: normalize line endings internally to `\n` for search/replace and unified patch application, detect whether original file used `\r\n`, and restore `\r\n` before writing back; compute unified diff via `similar::TextDiff::from_lines`.
- `search.rs`: use `ignore::WalkBuilder::new(search_root)` with `.add_custom_ignore_filename(".zealignore")`, `.hidden(false)` + explicit `.filter_entry(...)` blocking `.git`, `.zeal`, and any filename starting with `.env` (`.env`, `.env.*`) or ending in `.pem`/`.key`.
- `shell.rs`: run command via `portable-pty::native_pty_system().openpty(...)` spawning `cmd.exe /C <command>` (or `powershell.exe -NoProfile -Command` — prefer `cmd.exe /C` on Windows for POSIX-free fast startup and standard shell semantics, `sh -c` on Unix) after clearing and copying scrubbed env vars (removing every `ZEAL_*` case-insensitively), invoking `on_spawn(pid)`, streaming PTY reader chunks on a blocking thread via `mpsc`, and killing the process tree (Windows Job Object / Unix process group kill + `child.kill()`) on timeout or `cancel.cancelled()`.

- [x] **Step 4: Run full workspace checks**

Run: `cargo fmt --all -- --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace`
Expected: PASS.

- [x] **Step 5: Commit**

```powershell
git add Cargo.toml Cargo.lock crates/zeal-tools
git commit -m "feat(tools): add surgical file tools, ripgrep search, and ConPTY/PTY shell tool"
```

---

### Task 4: Codex CLI `app-server` JSON-RPC Adapter & Contract Tests (`zeal-agents`)

**Files:**
- Create: `crates/zeal-agents/src/codex.rs`
- Modify: `crates/zeal-agents/src/lib.rs` (add `BackendEvent::RateLimitHit`, export `CodexBackend`, `CodexConfig`)
- Create: `crates/zeal-agents/tests/fixtures/codex_streaming_turn.ndjson`
- Create: `crates/zeal-agents/tests/fixtures/codex_approval_turn.ndjson`
- Test: `crates/zeal-agents/tests/codex_contract.rs`

**Interfaces:**
- Consumes: `zeal-protocol` (`BackendKind`), `crate::process::{ManagedChild, apply_scrubbed_env}`, `crate::{AgentBackend, AgentError, BackendEvent, BackendPermissionQuery, BackendPermissionReply, BackendTurnRequest, ChildPidCallback, PermissionCallback}`
- Produces:
  - `BackendEvent::RateLimitHit { reset_at_unix: Option<i64>, message: String }`
  - `pub struct CodexConfig { pub binary: PathBuf, pub extra_args: Vec<String>, pub permission_timeout: Duration }` (`Default`: `binary: "codex"`, `permission_timeout: Duration::from_secs(300)`)
  - `pub struct CodexBackend` (implements `AgentBackend` returning `BackendKind::Codex`, plus `run_jsonrpc_protocol<R, W>(...)` for deterministic duplex-stream contract tests and `build_args(&self) -> Vec<String>`)

- [x] **Step 1: Write failing Codex JSON-RPC contract tests**

In `crates/zeal-agents/tests/fixtures/` and `crates/zeal-agents/tests/codex_contract.rs`:
- `codex_streaming_turn.ndjson`: server responses/notifications for `initialize` result, `thread/start` result (`thread.id = "thr_123"`), `turn/start` result, `item/reasoning/summaryTextDelta`, `item/started` (command execution), `item/commandExecution/outputDelta`, `item/completed`, `item/agentMessage/delta`, an unknown future notification (`{"jsonrpc":"2.0","method":"future/unknownEvent","params":{}}`), `thread/tokenUsage/updated`, `account/rateLimits/updated` (with exhausted/reset timestamp), and `turn/completed`.
- `codex_approval_turn.ndjson`: server requests `item/commandExecution/requestApproval` (with JSON-RPC `id`, `command`, `cwd`) and `item/fileChange/requestApproval` (with `changes` file paths), followed by `item/agentMessage/delta` and `turn/completed`.
- Write tests:
  - `parses_recorded_codex_streaming_turn_and_ignores_unknown_notifications`: runs `run_jsonrpc_protocol` over duplex stream, asserts client sends `initialize` → `initialized` → `thread/start` (with `approvalPolicy: "on-request"`, NEVER `"never"`) → `turn/start`, and emits `ExternalSessionId("thr_123")`, `ThinkingDelta`, `ToolCallStarted`, `ToolCallOutput`, `ToolCallCompleted`, `TokenDelta`, `UsageUpdated`, `RateLimitHit`, and `TurnCompleted`.
  - `resumes_existing_codex_thread_when_external_session_id_set`: verifies `thread/resume` is sent instead of `thread/start` when `req.external_session_id == Some("thr_123")`.
  - `routes_command_and_file_approvals_and_writes_jsonrpc_decisions`: tests both `Allow` (`{"decision":"accept"}`) and `Deny` (`{"decision":"decline"}`) responses for `item/commandExecution/requestApproval` and `item/fileChange/requestApproval`, verifying exact JSON-RPC `id` matching.
  - `fails_closed_on_codex_approval_timeout_or_cancel`: asserts timeout writes `{"decision":"decline"}` and cancel sends `turn/interrupt` + returns `Err(AgentError::Cancelled)` without hanging.
  - `build_codex_args_uses_app_server_without_bypass`: verifies `CodexBackend::build_args` starts with `["app-server"]` and never includes `--dangerously-bypass-approvals-and-sandbox` or `never`.

- [x] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-agents --test codex_contract`
Expected: FAIL.

- [x] **Step 3: Implement `crates/zeal-agents/src/codex.rs`**

- Spawn `codex app-server` via `ManagedChild::spawn` with `apply_scrubbed_env` and `on_spawn(pid)`.
- Send JSON-RPC 2.0 `initialize` (`clientInfo: { name: "zeal", version }`), await response, send `initialized` notification, send `thread/start` (with `cwd`, `model`, `approvalPolicy: "on-request"`) or `thread/resume` (with `threadId`), then `turn/start` (with `threadId`, `input: [{ type: "text", text: prompt }]`).
- Normalize `item/commandExecution/requestApproval` into `BackendPermissionQuery { tool_name: "Bash", input: { "command": ..., "cwd": ... } }` and `item/fileChange/requestApproval` into `BackendPermissionQuery { tool_name: "Edit", input: { "paths": [...], "changes": ... } }` so `PermissionBroker` evaluates them uniformly!
- Tolerate unknown notification methods and unknown JSON fields cleanly (debug-logged, never aborting).

- [x] **Step 4: Run full workspace checks**

Run: `cargo fmt --all -- --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace`
Expected: PASS.

- [x] **Step 5: Commit**

```powershell
git add crates/zeal-agents
git commit -m "feat(agents): add Codex CLI app-server JSON-RPC adapter and contract tests"
```

---

### Task 5: Project Instructions (`AGENTS.md`/`CLAUDE.md`/Rules) & `SKILL.md` Progressive Disclosure Loader (`zeal-core`)

**Files:**
- Create: `crates/zeal-core/src/instructions.rs`
- Modify: `crates/zeal-core/src/lib.rs`
- Test: `crates/zeal-core/tests/instructions_and_skills.rs`

**Interfaces:**
- Consumes: `crate::CoreError`
- Produces:
  - `pub struct InstructionFile { pub source: PathBuf, pub content: String }`
  - `pub struct SkillMeta { pub name: String, pub description: String, pub path: PathBuf, pub scope: String }`
  - `pub struct ProjectContext { pub instructions: Vec<InstructionFile>, pub skills: Vec<SkillMeta> }`
  - `impl ProjectContext`:
    - `pub fn discover(workspace_root: &Path, config_dir: &Path) -> Result<Self, CoreError>`
    - `pub fn render_system_prompt(&self, workspace_root: &Path) -> String` (includes discovered `AGENTS.md` / `CLAUDE.md` / `.zeal/rules/*.md` content capped cleanly, plus ONLY the progressive-disclosure skill catalog: `name` + `description` + instruction to call `load_skill`, never dumping full `SKILL.md` bodies upfront!)
    - `pub fn load_skill_body(&self, name: &str) -> Result<Option<String>, CoreError>` (reads full `SKILL.md` body on demand for a discovered skill by exact name)

- [x] **Step 1: Write failing instructions & progressive-disclosure skill tests**

In `crates/zeal-core/tests/instructions_and_skills.rs`, write tests:
- `discovers_agents_claude_and_zeal_rules_in_deterministic_order`: creates `AGENTS.md`, `CLAUDE.md`, and `.zeal/rules/01-rust.md` in a temp workspace, calls `ProjectContext::discover`, and verifies all three appear in `render_system_prompt` in deterministic order.
- `progressive_disclosure_lists_skill_metadata_without_inlining_body`: creates `.zeal/skills/demo/SKILL.md` with YAML frontmatter (`name: demo-skill`, `description: Handles demo tasks`) and body `"SECRET_BODY_ONLY_WHEN_LOADED"`, plus a global skill in `<config_dir>/skills/global-skill/SKILL.md` and a project override with the same name; asserts `render_system_prompt` includes `demo-skill` and `Handles demo tasks` and does NOT include `SECRET_BODY_ONLY_WHEN_LOADED`, project skill overrides global skill of the same name, and `load_skill_body("demo-skill")` returns the full body.
- `malformed_skill_frontmatter_is_skipped_gracefully`: verifies a broken `SKILL.md` missing frontmatter doesn't crash discovery for other valid skills.

- [x] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-core --test instructions_and_skills`
Expected: FAIL.

- [x] **Step 3: Implement `crates/zeal-core/src/instructions.rs`**

- Discover instruction files: `<workspace>/AGENTS.md`, `<workspace>/CLAUDE.md`, sorted `<workspace>/.zeal/rules/*.md`.
- Discover skills (project precedence over global): `<workspace>/.zeal/skills/*/SKILL.md`, `<workspace>/.agents/skills/*/SKILL.md`, `<workspace>/.claude/skills/*/SKILL.md`, `<config_dir>/skills/*/SKILL.md`.
- Parse minimal YAML frontmatter between leading `---` markers (`name:` and `description:`, supporting single-line or folded `>`/`>-` descriptions) without pulling in a heavy YAML crate.

- [x] **Step 4: Run full workspace checks**

Run: `cargo fmt --all -- --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace`
Expected: PASS.

- [x] **Step 5: Commit**

```powershell
git add crates/zeal-core
git commit -m "feat(core): add AGENTS.md/CLAUDE.md/rules discovery and SKILL.md progressive loader"
```

---

### Task 6: Native Rust Agent Loop (`NativeAgentBackend`) & Generalized Permission Classification (`zeal-core`)

**Files:**
- Modify: `crates/zeal-core/Cargo.toml` (add `zeal-llm`, `zeal-tools`, `futures-util`)
- Modify: `crates/zeal-core/src/config.rs` (add `LlmConfig` + `CodexSettings` to `ZealConfig`)
- Modify: `crates/zeal-core/src/permissions.rs` (add generalized `classify_tool` supporting Claude, Codex, and Native tool names including `read_file`, `edit_file`, `write_file`, `search_files`, `list_files`, `run_shell`, `load_skill`, and `paths: [...]` arrays from Codex)
- Create: `crates/zeal-core/src/native_agent.rs`
- Modify: `crates/zeal-core/src/engine.rs` (handle `BackendEvent::RateLimitHit`, use `classify_tool`, add `BackendRegistry::default_all`)
- Modify: `crates/zeal-core/src/lib.rs`
- Test: `crates/zeal-core/tests/native_agent_loop.rs`

**Interfaces:**
- Consumes: `zeal-protocol`, `zeal-llm`, `zeal-tools`, `zeal-agents`, `crate::instructions::ProjectContext`, `crate::permissions::PermissionBroker`, `crate::store::EventStore`
- Produces:
  - `LlmConfig` in `ZealConfig`: `pub default_model: String` (default `"claude-sonnet-4-20250514"`), `pub max_tokens: u32` (default `8192`), `pub max_steps: usize` (default `25`), `pub prompt_caching: bool` (default `true`), `pub anthropic_base_url: Option<String>`, `pub openai_base_url: Option<String>`, `pub gemini_base_url: Option<String>`
  - `pub struct NativeAgentBackend` (implements `AgentBackend` returning `BackendKind::Native`):
    - `pub fn new(store: Arc<EventStore>, config: LlmConfig, config_dir: PathBuf, secrets: Arc<dyn SecretStore>) -> Self`
    - `pub fn with_provider_override(store: Arc<EventStore>, config: LlmConfig, config_dir: PathBuf, provider: Arc<dyn LlmProvider>) -> Self` (clean hook for deterministic mock-LLM tests!)
  - `PermissionBroker::classify_tool(tool_name: &str, input: &serde_json::Value, workspace_root: &Path) -> (ToolActionKind, Vec<PathBuf>, Option<String>)` (keeps `classify_claude_tool` delegating to it for backwards compatibility!)
  - `BackendRegistry::default_all(store: Arc<EventStore>, config: &ZealConfig, config_dir: PathBuf, claude_config: ClaudeCodeConfig, codex_config: CodexConfig, secrets: Arc<dyn SecretStore>) -> Self`
  - `CoreEngine::with_shared_store(store: Arc<EventStore>, config: ZealConfig, state_dir: PathBuf, backends: BackendRegistry, default_backend: BackendKind) -> Self` (so `zeal-cli` shares one `Arc<EventStore>` between `NativeAgentBackend` and `CoreEngine` without opening `zeal.db` twice)

- [x] **Step 1: Write failing native agent loop & generalized permission classification tests**

In `crates/zeal-core/tests/native_agent_loop.rs`, write tests using a deterministic scripted mock `LlmProvider` wired through `CoreEngine`:
- `native_agent_reads_edits_file_and_completes_through_permission_broker`:
  - Turn 1: scripted LLM requests `read_file` on `hello.txt` (auto-allowed in `Supervised` mode), then receives content + `sha256`, then requests `edit_file` (triggers `PermissionRequested` in `Supervised` mode!), test sends `ApprovePermission { scope: Once }`, file is edited on disk, LLM emits final answer + `UsageUpdated` + `TurnCompleted`.
- `native_agent_feeds_permission_denial_back_to_llm_without_executing_tool`:
  - Scripted LLM requests `write_file` on `blocked.txt`; test sends `DenyPermission`; asserts `blocked.txt` is NEVER created on disk and the second LLM call receives `ToolResult { is_error: true, content: "...denied..." }`.
- `native_agent_loads_skill_on_demand_and_enforces_max_steps`:
  - Verifies `load_skill` returns the `SKILL.md` body without needing user approval (read-only), and verifies a looping mock LLM requesting `list_files` forever stops cleanly at `max_steps` with a clear error/completion instead of looping infinitely.
- `native_agent_reconstructs_conversation_history_on_second_turn`:
  - Sends two `SendMessage` turns on the same session and asserts the second LLM request's `messages` includes Turn 1's user prompt and assistant reply from `EventStore`.
- `classify_tool_handles_native_claude_and_codex_paths`:
  - Asserts `classify_tool` maps `read_file`/`load_skill` -> `Read`, `search_files`/`list_files` -> `Search`, `edit_file`/`write_file` -> `Edit`, `run_shell` -> `Shell`, and extracts Codex `paths: [".env", "src/lib.rs"]` arrays into `target_paths`.

- [x] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-core --test native_agent_loop`
Expected: FAIL.

- [x] **Step 3: Implement `native_agent.rs`, `classify_tool`, and `CoreEngine` updates**

- Define the 7 native `ToolDefinition` JSON schemas (`read_file`, `edit_file`, `write_file`, `search_files`, `list_files`, `run_shell`, `load_skill`).
- Loop up to `config.max_steps`:
  1. Stream from resolved `LlmProvider` forwarding `ThinkingDelta`, `TextDelta`, `Usage`, and `RateLimited` into `BackendEvent`.
  2. If no `ToolUse` blocks arrived, emit `TurnCompleted` and return `Ok(())`.
  3. Partition/check tool calls: if all tool calls in the batch are read-only (`read_file`, `search_files`, `list_files`, `load_skill`), evaluate permissions and execute them concurrently (`join_all`); if any mutating/shell tool is present, execute tool calls sequentially in order so file edits and shell commands never race!
  4. For every tool call, call `on_permission` first; if `Deny { message }`, skip execution and push `ContentBlock::ToolResult { is_error: true, content: message }`. If `Allow`, emit `ToolCallStarted`, execute tool (forwarding `run_shell` output chunks as `ToolCallOutput` and PID via `on_spawn`), emit `ToolCallCompleted`, and push `ContentBlock::ToolResult`.
- In `engine.rs`, map `BackendEvent::RateLimitHit` to persisted & broadcast `ServerEvent::RateLimitHit`.

- [x] **Step 4: Run full workspace checks**

Run: `cargo fmt --all -- --check; cargo clippy --workspace --all-targets -- -D warnings; cargo test --workspace`
Expected: PASS.

- [x] **Step 5: Commit**

```powershell
git add crates/zeal-core
git commit -m "feat(core): implement NativeAgentBackend loop and generalized tool permission classification"
```

---

### Task 7: Multi-Backend TUI Picker, CLI `--backend` & Keychain `zeal auth` Subcommand (`zeal-tui`, `zeal-cli`)

**Files:**
- Modify: `crates/zeal-tui/src/app.rs`
- Modify: `crates/zeal-tui/src/lib.rs`
- Modify: `crates/zeal-cli/Cargo.toml` (add `zeal-llm`)
- Modify: `crates/zeal-cli/src/main.rs`
- Test: unit tests in `crates/zeal-tui/src/app.rs` and integration tests in `crates/zeal-cli/tests/cli_modes.rs`

**Interfaces:**
- Consumes: `zeal-protocol` (`BackendKind`, `LlmProviderKind`, `ServerEvent::RateLimitHit`), `zeal-llm` (`KeyringSecretStore`, `SecretStore`, `SecretString`), `zeal-core` (`BackendRegistry::default_all`), `zeal-agents` (`ClaudeCodeConfig`, `CodexConfig`)
- Produces:
  - `zeal-tui`:
    - `Ctrl+P` `ModelMode` modal lists all 3 autonomy modes (`Plan`, `Supervised`, `AutoWorkspace`) AND all backends (`Claude`, `Codex`, `Native`, `Echo`) with clean `SetSessionBackend` selection.
    - `TuiApp::apply_event` renders `ServerEvent::RateLimitHit` as a clear system notice and tracks `rate_limit_notice` in the status bar.
  - `zeal-cli`:
    - `BackendArg` accepts `native`, `claude`, `codex`, `echo`.
    - `build_engine` wires `BackendRegistry::default_all(...)` with `KeyringSecretStore::new()`.
    - New `zeal auth` subcommand:
      - `zeal auth status`: prints which providers (`anthropic`, `openai`, `gemini`) have a key configured (env or keychain) without ever printing any key bytes!
      - `zeal auth set-key <anthropic|openai|gemini>`: reads key from piped stdin (trimmed) or prompts on stderr, saves to OS Keychain via `KeyringSecretStore`.
      - `zeal auth clear-key <anthropic|openai|gemini>`: deletes key from OS Keychain.

- [x] **Step 1: Write failing TUI multi-backend & CLI `auth` / `--backend` tests**

In `crates/zeal-tui/src/app.rs` and `crates/zeal-cli/tests/cli_modes.rs`:
- `tui_model_mode_modal_switches_between_claude_codex_native_and_renders_rate_limit`: asserts `Ctrl+P` modal lists `Claude`, `Codex`, `Native`, `Echo`, selecting `Native` / `Codex` emits `SetSessionBackend`, and `ServerEvent::RateLimitHit` renders cleanly in the transcript/status bar.
- `cli_help_lists_native_codex_backends_and_auth_subcommand`: asserts `zeal --help` lists `auth` and `native`/`codex` backend values.
- `cli_auth_status_reports_env_key_without_leaking_secret`: runs `zeal auth status` with `ANTHROPIC_API_KEY=sk-ant-test-supersecret-12345`, asserts exit 0, stdout shows `anthropic: configured`, and stdout/stderr NEVER contain `sk-ant-test-supersecret-12345`.
- `cli_run_native_backend_against_mock_http_sse_server`: starts a local mock Anthropic SSE HTTP server in the test, sets `ZEAL_CONFIG_DIR` with `anthropic_base_url` pointing to the mock server + `ANTHROPIC_API_KEY=test-key`, runs `zeal run --no-daemon --backend native --model claude-sonnet-4-20250514 --json "say hi"`, and asserts exit 0 with streamed `TokenDelta`s and `TurnCompleted`!

- [x] **Step 2: Run test to verify it fails**

Run: `cargo test -p zeal-tui -p zeal-cli`
Expected: FAIL.

- [x] **Step 3: Implement multi-backend TUI picker, `RateLimitHit` display, and `zeal auth` CLI**

- Update `zeal-tui/src/app.rs` and `zeal-tui/src/lib.rs` for `Native`/`Codex` backend selection in `Ctrl+P` and `RateLimitHit` rendering.
- Update `zeal-cli/src/main.rs` with `BackendArg::{Native, Claude, Codex, Echo}`, `BackendRegistry::default_all`, and `Commands::Auth { Status | SetKey | ClearKey }`.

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
git commit -m "feat(tui,cli): wire Native/Codex backend selection, RateLimitHit display, and zeal auth"
```

---

## Phase 1B Exit Checklist

- [x] `zeal-llm` streams responses, thinking, tool calls, usage, and 429 rate limits for Anthropic, OpenAI, and Gemini with OS Keychain + env-var `SecretStore` and mock-HTTP SSE tests.
- [x] `zeal-tools` provides `read_file` (line-ranged + SHA-256), `edit_file` (search/replace + unified patch, stale-hash check, CRLF/LF preservation), `write_file`, secret-safe `.gitignore`/`.zealignore` `search_files` & `list_files`, and scrubbed ConPTY/PTY `run_shell` with process-tree cleanup.
- [x] `NativeAgentBackend` runs the full tool-calling loop with `AGENTS.md`/`CLAUDE.md`/rules discovery, `SKILL.md` progressive disclosure (`load_skill`), parallel read / sequential write execution, and `PermissionBroker` mediation.
- [x] `CodexBackend` drives `codex app-server` JSON-RPC with fail-closed `requestApproval` routing, thread resume, usage/rate-limit parsing, and recorded-transcript contract tests.
- [x] Native, Claude Code, Codex, and Echo backends are selectable peers in `zeal` TUI and `zeal run`, with `zeal auth` for Keychain API keys.
- [x] All workspace checks (`fmt`, `clippy -D warnings`, `test`) pass cleanly on Windows CI.
