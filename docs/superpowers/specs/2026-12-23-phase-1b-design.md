# Phase 1B Design — Native Rust Agent & Codex CLI Adapter

**Date:** 2026-12-23
**Status:** Approved
**Architecture Spec:** `docs/ARCHITECTURE_SPEC.md` (§5.1–5.4, §7.1, §12 Phase 1B)

---

## 1. Intent & Exit Criteria

Phase 1B completes Zeal's core multi-backend peer triad: **Native Rust Agent** (direct Anthropic, OpenAI, and Google Gemini APIs via OS Keychain API keys), **Claude Code** (shipped in Phase 1A), and **Codex CLI** (`codex app-server` JSON-RPC adapter)—all running behind the exact same `AgentBackend` trait, `PermissionBroker`, SQLite event log, `ratatui` TUI, and `zeal run` CLI.

**Exit Criteria:**
1. `zeal-llm` streams responses, thinking/reasoning blocks, tool calls, normalized token/cost usage, and HTTP 429 rate-limit signals across Anthropic, OpenAI, and Google Gemini using API keys resolved from OS Keychain (`keyring`) or environment variables.
2. `zeal-tools` provides surgical file reading (line-ranged + SHA-256 hash), editing (search/replace + unified patch via `similar`, stale-hash protection, CRLF/LF preservation), writing, `.gitignore`/`.zealignore`/secret-safe in-process `ripgrep` search & file listing, and a `portable-pty` ConPTY/PTY shell tool with `ZEAL_*` env scrubbing and Job Object / process-group cleanup.
3. `zeal-core` implements `NativeAgentBackend` (full tool-calling loop with parallel read tools, sequential write/shell tools, `PermissionBroker` mediation, `max_steps` guard, and multi-turn history replay from SQLite) plus hierarchical `AGENTS.md`/`CLAUDE.md`/`.zeal/rules/*.md` discovery and `SKILL.md` progressive disclosure (`load_skill`).
4. `zeal-agents` implements `CodexBackend` driving `codex app-server` over JSON-RPC 2.0 stdio with `requestApproval` routed fail-closed through `PermissionBroker`, `turn/interrupt` on cancel, token usage + rate-limit parsing, and deterministic recorded-transcript contract tests in `tests/fixtures/`.
5. Users can select `native`, `claude`, `codex`, or `echo` in both `zeal` TUI (`Ctrl+P`) and `zeal run --backend ...`, and store provider API keys in OS Keychain via `zeal auth set-key`.

---

## 2. Approaches Considered

### A. Direct LLM Provider Coverage (`zeal-llm`)
1. **All 3 direct providers (Anthropic, OpenAI, Gemini) behind one `LlmProvider` trait — Selected**
   - Shares one normalized streaming/tool-use model (`LlmRequest`, `LlmStreamEvent`, `ToolDefinition`, `SecretStore`) and one mock-HTTP SSE test harness.
   - **Trade-off:** Slightly more HTTP wire parsing upfront than Anthropic-only, but delivers full provider parity immediately and avoids refactoring the provider abstraction later.
2. **Anthropic-only in Phase 1B — Rejected**
   - Leaves OpenAI and Gemini API users unable to run the native agent until a follow-up phase.

### B. Codex CLI Integration & ACP Sequencing
1. **Bespoke `CodexBackend` (`codex app-server` JSON-RPC) in Phase 1B; Generic ACP (`agy acp`, Gemini CLI, OpenCode) deferred to Phase 1C/3 — Selected**
   - Keeps Phase 1B focused on the two remaining core peer backends (`Native` + `Codex`) without bloating the phase with a third protocol stack (`agent-client-protocol`).
   - Verified `codex app-server` uses newline-delimited JSON-RPC 2.0 over stdio (`initialize`, `thread/start`, `thread/resume`, `turn/start`, `turn/interrupt`, `item/*`, `item/*/requestApproval`, `thread/tokenUsage/updated`, `account/rateLimits/updated`).
   - **Trade-off:** Antigravity (`agy acp`) and Gemini CLI wait for a small Phase 1C (or Phase 3), while Phase 1B stays cleanly reviewable and testable.

---

## 3. Component Design

### 3.1 `zeal-protocol` (v3)
- Bump `PROTOCOL_VERSION = 3`.
- Extend `BackendKind { Native, Claude, Codex, Echo }` (`Default` = `Claude`).
- Add `LlmProviderKind { Anthropic, OpenAi, Gemini }`.
- Add `ServerEvent::RateLimitHit { backend: BackendKind, reset_at_unix: Option<i64>, message: String }`.

### 3.2 `zeal-llm` (New Crate)
- Depends only on `zeal-protocol`.
- `SecretString` (redacted `Debug`/`Display`), `SecretStore` trait (`KeyringSecretStore` via `keyring` with env-var fallback `ANTHROPIC_API_KEY` / `OPENAI_API_KEY` / `GEMINI_API_KEY`; `InMemorySecretStore` for tests).
- `LlmProvider` trait + `AnthropicProvider`, `OpenAiProvider`, and `GeminiProvider`, all supporting configurable `base_url` for local mock-HTTP SSE contract tests in CI.
- Captures normalized `input_tokens`, `cached_tokens`, `output_tokens`, `cost_micros`, and HTTP 429 `Retry-After` rate-limit signals.

### 3.3 `zeal-tools` (New Crate)
- Depends only on `zeal-protocol`.
- Tools:
  - `read_file`: line-ranged read with byte/line caps (64 KiB / 800 lines) + SHA-256 content hash for stale-edit protection.
  - `edit_file`: exact search/replace (`old_text`/`new_text`, rejects ambiguous matches unless `replace_all: true`) OR unified diff patch (`similar`), optional `expected_sha256` stale-hash check, CRLF/LF line-ending preservation.
  - `write_file`: atomic-style write with parent dir creation, optional `expected_sha256` check, CRLF preservation on existing CRLF files.
  - `search_files`: in-process `ripgrep` (`ignore` + `grep-searcher` + `grep-regex`) respecting `.gitignore`/`.zealignore` and hard-excluding `.git/`, `.zeal/`, and `.env*` secret globs.
  - `list_files`: fast `.gitignore`/`.zealignore`/secret-safe directory walk with glob filter and result cap.
  - `run_shell`: `portable-pty` ConPTY/PTY shell with live output streaming, timeout, `CancellationToken`, `ZEAL_*` env scrubbing, Windows Job Object / Unix process-group cleanup, and `on_spawn(pid)` hook for daemon D18 child-PID registration.

### 3.4 `zeal-agents` — `CodexBackend`
- Adds `BackendEvent::RateLimitHit { reset_at_unix: Option<i64>, message: String }`.
- Implements `CodexBackend` over `codex app-server` JSON-RPC 2.0 stdio using `ManagedChild` + `apply_scrubbed_env` + `on_spawn(pid)`.
- Always configures `approvalPolicy: "on-request"` (never `"never"` bypass); routes `item/commandExecution/requestApproval` and `item/fileChange/requestApproval` through `PermissionCallback` with fail-closed timeout/cancel handling.
- Deterministic recorded-transcript contract tests in `crates/zeal-agents/tests/fixtures/codex_*.ndjson`.

### 3.5 `zeal-core` — Instructions/Skills Loader & `NativeAgentBackend`
- `instructions.rs`: discovers `AGENTS.md`, `CLAUDE.md`, and `.zeal/rules/*.md` from workspace root; indexes `SKILL.md` frontmatter (`name`, `description`) from `.zeal/skills/`, `.agents/skills/`, `.claude/skills/`, and `<config_dir>/skills/` for progressive disclosure (`load_skill` tool loads full body on demand).
- `native_agent.rs`: implements `AgentBackend` (`BackendKind::Native`) over `LlmProvider` + `zeal-tools` + `EventStore` history reconstruction:
  - Parallel execution for read-only tools (`read_file`, `search_files`, `list_files`, `load_skill`); sequential execution for mutating/shell tools (`edit_file`, `write_file`, `run_shell`).
  - Every tool invocation passes through `PermissionCallback` → `PermissionBroker` (generalized `classify_tool` handling Claude, Codex, and Native tool names uniformly).
  - Enforces `max_steps` (default 25) and `CancellationToken`.

### 3.6 `zeal-tui` & `zeal-cli`
- `Ctrl+P` picker in `zeal-tui` supports switching between `Claude`, `Codex`, `Native`, and `Echo`, plus common model presets, and surfaces `RateLimitHit` cleanly in the transcript/status bar.
- `zeal` & `zeal run` accept `--backend native|claude|codex|echo` and `--model <provider/model-or-model>`.
- `zeal auth set-key <anthropic|openai|gemini>` / `zeal auth status` manages OS Keychain API keys without printing secrets or touching `config.toml`.
