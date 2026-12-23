# Phase 1A Design — Daily-Driver TUI, Permission Broker & Claude Code Adapter

**Date:** 2026-12-23
**Status:** Complete
**Architecture Spec:** `docs/ARCHITECTURE_SPEC.md` (§5, §7.1, §8.1, §9.2, §11.2, §12 Phase 1A)

---

## 1. Intent & Exit Criteria

Phase 1A transitions Zeal from the Phase 0 echo shell into a usable daily-driver terminal client driving a real Claude Code subscription on this repository, with every tool action mediated by Zeal's authoritative Permission Broker, plus a scriptable headless `zeal run` CLI.

**Exit Criteria:**
1. Interactive `zeal` TUI drives a live Claude Code session on this repo with streaming Markdown, auto-folding tool activity tree, inline permission prompts, session switching, and model/mode switching.
2. Every Claude Code tool call routes through Zeal's Permission Broker (`Plan`, `Supervised`, `Auto-Workspace`), enforcing canonical path checks, hard-protected `.git`/`.zeal`/`.env*`/`<state_dir>` globs, and secret-redacted SQLite audit logging.
3. `zeal run` executes prompts headlessly (positional argument and/or piped `stdin`) with `--backend`, `--model`, `--mode`, `--session`, and `--json` (NDJSON `EventEnvelope` stream on stdout, logs on stderr).
4. Deterministic recorded-transcript contract tests verify Claude Code `stream-json` parsing, permission routing, cancel handling, and session resume in Windows CI without requiring a live subscription or API key.

---

## 2. Approaches Considered

### A. Claude Code Permission Interception
1. **Direct stdio control protocol (`--permission-prompt-tool stdio` + `--permission-mode manual`) — Selected**
   - Verified directly against installed `claude 2.1.206`: accepts `-p --verbose --input-format stream-json --output-format stream-json --include-partial-messages --permission-prompt-tool stdio --permission-mode manual`.
   - Routes `can_use_tool` `control_request` / `control_response` directly over the existing bidirectional `stream-json` stdio pipes.
   - **Trade-off:** Eliminates needing an early `zeal-mcp` server crate and extra local IPC hop in Phase 1A, while preserving 100% authoritative interception and fail-closed semantics. `zeal-mcp` (Internal MCP Bridge) is cleanly deferred to Phase 2/3 when external agents actually invoke repo-map, LSP, and delegation tools.
2. **Early minimal `zeal-mcp` bridge (`--permission-prompt-tool mcp__zeal__permission_prompt`) — Rejected for Phase 1A**
   - Adds an extra crate, per-agent bearer-token HTTP/stdio server, and `--mcp-config` plumbing solely to relay one tool call when Claude Code's native SDK control protocol already does it over stdio.

### B. Daily-Driver TUI Layout & Keymap
1. **Option A — Minimalist Single-Column + Toggleable Modals + Standard Keys + Mouse Wheel — Selected**
   - Full-width single-column reading stream (streaming Markdown + auto-folding tool activity tree + inline permission approval card), compact status bar, and multi-line bottom composer.
   - Standard typing keys (no modal Normal/Insert friction), mouse-wheel + `PgUp`/`PgDn` scrolling, `Ctrl+O` tool-tree toggle, `Ctrl+B` session drawer, `Ctrl+P` model/autonomy-mode picker, `Esc` cancel/close modal, `Ctrl+C` detach without killing daemon.
   - **Trade-off:** Stays clean across any terminal width (including split panes) and matches Zeal's Focus Mode design philosophy.
2. **Option B — Persistent 2-Pane Split + Vim Modal Keys — Rejected**
   - Cramped in narrow terminals and adds mode-switching friction for rapid prompting.

---

## 3. Component Design

### 3.1 `zeal-protocol` (v2)
- Bump `PROTOCOL_VERSION = 2`.
- Add `BackendKind { Claude, Echo }`, `PermissionScope { Once, Session }`, `PermissionDecision { AllowOnce, AllowSession, Deny }`, `SessionSummary`.
- Extend `ClientCommand`: optional `backend`/`model`/`autonomy_mode` on `CreateSession`, `ListSessions`, `ApprovePermission { request_id, scope }`, `DenyPermission { request_id, reason }`, `SetSessionBackend { session_id, backend, model }`.
- Extend `ServerEvent`: `SessionList`, `ReplayComplete`, `ThinkingDelta`, `ToolCallStarted`, `ToolCallOutput`, `ToolCallCompleted`, `PermissionRequested`, `PermissionResolved`, `UsageUpdated { input_tokens, cached_tokens, output_tokens, cost_micros }`, `Error { message }`.

### 3.2 `zeal-core` — Permission Broker & Async Turn Orchestration
- **`PermissionBroker`:**
  - Enforces §8.1 matrix across `Plan`, `Supervised`, `AutoWorkspace`, and `Yolo`.
  - Canonicalizes target file paths (`std::fs::canonicalize` on existing paths or nearest existing ancestor for new files, normalizing `\\?\` prefixes) so symlinks and Windows junctions cannot escape workspace root.
  - Hard-protects control paths (`.git/**`, `.zeal/**`, `.claude/**`, `.agents/**`, `.mcp.json`) from auto-writes even in `AutoWorkspace`/`Yolo`, and blocks auto-reads/writes on secret & state globs (`.env*`, `*.pem`, `*.key`, `~/.ssh/**`, `~/.aws/**`, `<state_dir>/**`).
  - Redacts secret patterns (API keys, bearer tokens, private key headers, hex tokens) before inserting into SQLite `permission_audit`.
  - Supports session-scoped allow grants (`AllowSession`) without ever overriding hard-protected control/secret paths.
- **`CoreEngine`:**
  - Accepts a `BackendRegistry` (mapping `BackendKind` to `Arc<dyn AgentBackend>`) and an optional `ChildPidRegistrar` hook (implemented by `zeal-daemon`'s `ChildPidRegistry`).
  - Spawns each active turn as a per-session cancellable tokio task (`CancellationToken`), never holding `write_lock` across backend streaming or pending permission waits.
  - Persists `external_session_id`, `active_backend`, and `model` on `sessions` so subsequent turns automatically pass `--resume <external_session_id>` to Claude Code.
  - `SubscribeSession` emits `ReplayComplete { session_id, last_seq }` after backlog replay, eliminating timing-based drain heuristics in `zeal run` / `zeal send`.

### 3.3 `zeal-agents` — Unified `AgentBackend` & Claude Code Adapter
- New crate depending only on `zeal-protocol` (never `zeal-core` or `zeal-daemon`).
- `AgentBackend` trait + `BackendTurnRequest`, `BackendEvent`, `PermissionEvaluator` async callback trait.
- `ClaudeCodeBackend`:
  - Spawns `claude` with `-p --verbose --input-format stream-json --output-format stream-json --include-partial-messages --permission-prompt-tool stdio --permission-mode manual` (+ `--resume`, `--model`, `--effort` when set).
  - Scrubs all `ZEAL_*` env vars from child process environment.
  - Assigns spawned process to a Windows Job Object (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`) on Windows (or process group on Unix) so cancel/drop tears down the entire process tree.
  - Parses NDJSON `stdout` tolerantly (unknown message types logged and ignored), handles `system` (`init` with `session_id`), `stream_event` (text & thinking deltas), `assistant` (`tool_use`), `user` (`tool_result`), `control_request` (`can_use_tool` → invokes `PermissionEvaluator` → writes `control_response` to `stdin`, failing closed on timeout/error), and `result` (usage + completion).
  - Includes `EchoBackend` for deterministic testing and `--backend echo`.
  - Ships recorded NDJSON fixtures in `crates/zeal-agents/tests/fixtures/` for CI contract tests.

### 3.4 `zeal-tui` — Daily-Driver Shell
- Pure reducer + renderer in `crates/zeal-tui/src/app.rs` + Markdown helper in `crates/zeal-tui/src/markdown.rs` + event loop in `crates/zeal-tui/src/lib.rs`.
- Enables crossterm mouse capture (`EnableMouseCapture`) in `TerminalGuard` and always disables it in `Drop`.
- Renders streaming Markdown, auto-folding tool activity tree (auto-collapses once assistant text resumes after tool calls; `Ctrl+O` toggles), inline permission approval card (`y` / `a` / `n`), wrapped display-line scrolling with clamped offset, multi-line composer, and `Ctrl+B` / `Ctrl+P` modal overlays.

### 3.5 `zeal-cli` — `zeal run` & TUI Flags
- Adds `zeal run [PROMPT]` with `--backend`, `--model`, `--mode`, `--session`, `--json` (NDJSON `EventEnvelope` stream), reading piped `stdin` when non-TTY.
- Adds `--backend`, `--model`, `--mode` options to default interactive `zeal` launch.

---

## 4. Deferred to Later Phases

- **Native Rust Agent (`zeal-llm`, `zeal-tools`) & Codex CLI adapter:** Phase 1B.
- **Generic ACP Adapter (`agy acp`, Gemini CLI, OpenCode, custom ACP) & `zeal acp-serve`:** Currently Phase 3 (candidate to pull into Phase 1B alongside Codex/Native if desired).
- **Internal MCP Bridge (`zeal-mcp`), Workspace Trust (D19), Shadow Checkpoints, LSP, Tree-sitter:** Phase 2.
