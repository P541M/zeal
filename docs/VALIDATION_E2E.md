# End-to-End Validation Report (Issue #88)

This document records the sanitized validation status for Zeal across real AI
providers, external CLI agents, ACP presets, and core desktop/terminal/CLI
workflows on Windows.

No API keys, tokens, credentials, or personal filesystem paths are recorded
here. Automated and disposable local checks are separated from live
authenticated and interactive UI checks that still require user sign-off
before closing issue #88.

## Environment

| Item | Value |
| :--- | :--- |
| **Platform** | Microsoft Windows NT 10.0.26300.0 (AMD64) |
| **Zeal version** | `zeal 0.1.0` (built from branch `chore/88-e2e-agent-validation`, base `d1c69d9`) |
| **Toolchain** | `rustc 1.97.1`, `cargo 1.97.1`, `git 2.53.0.windows.2`, `python 3.14.7` |
| **Sandbox capabilities (`zeal health --json`)** | `workspace_write` (`process_tree_kill=true`, `resource_quotas=true`, `app_container=true`, `nul_device=true`; default mode has `fs_write_isolation=false`, `network_block=false`, `network_allowlist=false`, `syscall_filter=false`) |

## Validation Matrix

Status legend:
- **Verified Automated** — Covered by deterministic unit/contract/integration tests in the workspace.
- **Verified Local Disposable** — Executed end-to-end with the built `zeal` binary in an isolated temporary directory (cleaned up afterward).
- **Pending Live Credentials** — Requires authenticated provider/CLI credentials or interactive GUI/TUI sign-off.
- **Experimental** — Preset is explicitly labeled experimental in the UI and docs until live-verified.

| Backend / Provider | Model / Preset | Agent Version | Platform | Status | Notes |
| :--- | :--- | :--- | :--- | :--- | :--- |
| `native` (Anthropic) | `anthropic/claude-sonnet-4-6` | Zeal `0.1.0` | Windows AMD64 | Verified Automated / Verified Local Disposable (missing key) / Pending Live Credentials | SSE streaming, tool use, thinking/effort, 429 retry-after, 401 redaction, and missing-key error verified. Live API call pending key. |
| `native` (OpenAI) | `openai/gpt-5.4` | Zeal `0.1.0` | Windows AMD64 | Verified Automated / Verified Local Disposable (missing key) / Pending Live Credentials | SSE streaming, tool calls, newer-GPT `reasoning_effort` handling, 429, and missing-key error verified. Live API call pending key. |
| `native` (Gemini) | `gemini/gemini-2.5-pro` | Zeal `0.1.0` | Windows AMD64 | Verified Automated / Verified Local Disposable (missing key) / Pending Live Credentials | SSE streaming, thought signatures, sequential tool replay, truncated stream error, and missing-key error verified. Live API call pending key. |
| `claude` (Claude Code CLI) | default / curated catalog | `2.1.358 (Claude Code)` | Windows AMD64 | Verified Automated / Pending Live Credentials | Read-only `--version` and `zeal health` (`ready`) checked. Contract tests verify `stream-json` and permission routing; fixed discarded stderr on early protocol error. Live turn pending user sign-off. |
| `codex` (Codex CLI) | default / curated catalog | `codex-cli 0.180.0` | Windows AMD64 | Verified Automated / Pending Live Credentials | Read-only `--version` and `zeal health` (`ready`) checked. Contract tests verify `app-server` JSON-RPC, effort forwarding, and approval routing; fixed stderr secret redaction. Live turn pending user sign-off. |
| `acp` (Antigravity) | `agy` | `1.6.4` | Windows AMD64 | Verified Automated / Pending Live Credentials | Read-only `--version` and `zeal health` (`ready`) checked. Live turn pending user sign-off. |
| `acp` (Gemini CLI) | `gemini` | not installed | Windows AMD64 | **Experimental** | Marked **Gemini CLI (Experimental)** in `zeal-gui` model catalog and documented as experimental in `README.md` and `docs/ARCHITECTURE_SPEC.md`. |
| `acp` (OpenCode) | `opencode` | `1.17.13` | Windows AMD64 | **Experimental** | Marked **OpenCode (Experimental)** in `zeal-gui` model catalog and documented as experimental in `README.md` and `docs/ARCHITECTURE_SPEC.md`. |
| `acp` (Custom ACP agent) | `mock_custom` (temp script) | Python 3.14.7 mock | Windows AMD64 | **Verified Local Disposable** | Discovered as `ready` by `zeal health --json`; completed `initialize` -> `session/new` -> `session/prompt` -> `session/request_permission` (auto-denied fail-closed in headless mode with `reject_once`) -> `end_turn`, then resumed via `session/load` on turn 2. |
| `echo` (smoke backend) | `echo` | Zeal `0.1.0` | Windows AMD64 | **Verified Local Disposable** | Headless `zeal --no-daemon --backend echo --mode plan run` and `--json` exited `0` with clean output. |

## Disposable Local E2E Results

All local checks ran against `target/debug/zeal.exe` with isolated temporary
`ZEAL_STATE_DIR`, `ZEAL_CONFIG_DIR`, `ZEAL_IPC_ENDPOINT`, and a disposable Git
repository outside the workspace. Provider API key environment variables were
cleared for the shell session. All temporary directories were deleted afterward.

1. **CLI version & auth status (`zeal --version`, `zeal auth status`)**
   - `zeal 0.1.0`
   - `anthropic: not configured`, `openai: not configured`, `gemini: not configured`
2. **Provider health (`zeal --no-daemon health --json`)**
   - `native`: `unavailable (no LLM provider API key configured)`
   - `claude`: `ready`
   - `codex`: `ready`
   - `acp:agy`: `ready`
   - `acp:gemini`: `unavailable (program not found on PATH outside the workspace)`
   - `acp:opencode`: `ready`
   - `acp:mock_custom` (when configured in temp `config.toml`): `ready`
3. **Missing-credential checks (headless `zeal --no-daemon --backend native --mode plan run "say ok"`)**
   - `anthropic/claude-sonnet-4-6`: exit `1` — `Error: agent backend unavailable: missing API key for 'anthropic' (set env var or run \`zeal auth set-key anthropic\`)`
   - `openai/gpt-5.4`: exit `1` — `Error: agent backend unavailable: missing API key for 'openai' (set env var or run \`zeal auth set-key openai\`)`
   - `gemini/gemini-2.5-pro`: exit `1` — `Error: agent backend unavailable: missing API key for 'gemini' (set env var or run \`zeal auth set-key gemini\`)`
4. **Headless CLI smoke checks**
   - `zeal --no-daemon --backend echo --mode plan run "smoke check"`: exit `0`, printed `echo: smoke check`
   - `zeal --no-daemon --backend echo --mode plan run --json "json check"`: exit `0`, emitted `7` valid NDJSON envelopes
5. **Custom ACP agent round-trip & session resume**
   - Turn 1 (`zeal --no-daemon --backend acp --acp-agent mock_custom --mode supervised run --json "verify custom acp"`): exit `0`, emitted `thinking_delta`, `tool_call_started`, `permission_requested`, `tool_call_completed`, `token_delta`, and `turn_completed`. Headless mode denied the edit request fail-closed (`reject_once`).
   - Turn 2 (`zeal --no-daemon --session <sid> --backend acp --acp-agent mock_custom --mode supervised run --json "follow-up check"`): exit `0`, emitted `7` events and resumed the stored external session ID.
   - Mock protocol log confirmed: `initialize`, `session/new`, `session/prompt`, `perm_outcome:reject_once`, followed on turn 2 by `initialize`, `session/load:custom-acp-session-1`, `session/prompt`.

## Audit Findings (7 Referenced Files)

| File | Finding | Action |
| :--- | :--- | :--- |
| `crates/zeal-core/src/native_agent.rs` | `resolve_provider` returns clear missing-key errors, `run_turn` forwards `reasoning_effort`, emits `RateLimitHit`, and preserves `LlmError` status/messages (redacted downstream). | No bug found. |
| `crates/zeal-cli/src/main.rs` | `build_engine` registers all backends with `LiveConfig` overlays and defaults to `BackendKind::Claude`. `run_headless` requires workspace trust (unless `--mode plan`), fails closed on `PermissionRequested`, emits NDJSON for `--json`, and exits non-zero on `ServerEvent::Error`. | No bug found. |
| `crates/zeal-agents/src/claude.rs` | **Bug fixed:** `run_turn` discarded `stderr_task` when `run_stdio_protocol` returned `AgentError::Protocol(_)` (for example, early exit or auth error before a `result` event), hiding diagnostic stderr. | Extracted shared `with_redacted_stderr` helper in `crates/zeal-agents/src/lib.rs` and wired `claude.rs`, `codex.rs`, and `acp.rs` to use it. |
| `crates/zeal-agents/src/codex.rs` | **Bug fixed (adjacent parity):** `run_turn` appended raw `stderr` without redacting secrets on `AgentError::Protocol(_)`. | Switched to shared `with_redacted_stderr` helper. |
| `crates/zeal-llm/src/lib.rs` | `parse_provider_and_model` handles explicit prefixes and bare-model inference; `start_stream` retries transient 408/500/502/503/504/529 before stream commit, emits `RateLimited` on 429 with `Retry-After`, and `sanitize_error_body` redacts provider key prefixes. | No bug found. Added unit/integration regression test for HTTP 401 non-retry and secret redaction. |
| `crates/zeal-gui/src/views/chat.rs` | Renders trust banners, thinking/streaming Markdown blocks, tool groups, system notices, handoff dividers, and inline permission cards (`Allow once`, `Allow session`, `Deny`). | No bug found (interactive rendering pending live check). |
| `crates/zeal-gui/src/views/mod.rs` | `submit_composer` preserves composer text and attachments when `SendPrompt` fails to send, handles slash commands and worktree creation cleanly, and passes backend/model/reasoning on `CreateSession`. | No bug found (interactive check pending). |
| `crates/zeal-tui/src/lib.rs` | Subscribes cleanly without duplicating `SessionCreated`. **Known limitation:** TUI does not expose a reasoning-effort control; `CreateSession`, `SetSessionBackend`, and `SwitchBackend` pass `reasoning_effort: None` (which clears any GUI-selected reasoning effort on switch, matching `SetSessionBackend` contract). | Documented; no code change. |

## Automated Regression Coverage Added / Checked

Existing workspace suites already cover:
- Multi-file native tool loop (`read_file`, `edit_file`, `search_files`), approve/deny routing, rewind truncation, and cancellation (`zeal-core --test engine_turns`).
- External-to-native handoff, secret redaction, rewind clearing stale handoff seeds, and failed-turn preservation (`zeal-core --test agents`).
- Custom ACP contract, `allow_once` enforcement, untrusted workspace refusal, and `zeal acp-serve` (`zeal-agents --test acp_contract`, `zeal-cli --test commands`).
- Rate limits (HTTP 429 + `Retry-After`), malformed/truncated SSE streams, overload retries, idle timeout, and cancellation (`zeal-llm --test provider_streaming`).
- Headless CLI (`zeal run`, `--json`, stdin piping, session reuse) (`zeal-cli --test cli_modes`).

Targeted additions in this branch:
- `zeal-llm/tests/provider_streaming.rs`: `http_401_fails_without_retry_and_redacts_secret` (covers expired/invalid auth).
- `zeal-agents/src/lib.rs`: `with_redacted_stderr_attaches_sanitized_context_for_protocol_errors` (covers Claude/Codex/ACP protocol error stderr formatting and secret redaction).
- `zeal-gui/src/models.rs`: extended `dynamic_acp_agents_appear_when_available` to assert experimental display names and descriptions for `gemini` and `opencode`.

## Remaining Live Validation Checklist (User Sign-Off)

Complete these checks in a disposable Git repository before closing issue #88:

1. **Authenticated CLI agents**
   - [ ] `codex`: run a multi-file task (read, search, edit, shell) in `zeal` and `zeal gui`, approve one tool request and deny another, verify both outcomes, cancel a running turn, send a follow-up, close Zeal, and resume the same session.
   - [ ] `claude`: repeat the same multi-file, approve/deny, cancel, follow-up, and close/resume flow.
   - [ ] `agy` (ACP): run a turn and verify streaming, tool activity, and permission routing.
2. **Authenticated native API providers**
   - [ ] Configure Anthropic, OpenAI, and Gemini keys via `zeal auth set-key <provider>` (never commit or paste keys).
   - [ ] Verify streaming, model switching, and supported reasoning levels (`Off`/`Low`/`Med`/`High`/`XHigh` where supported) in `zeal gui`.
   - [ ] Verify a native multi-file task with read, search, edit, and shell tool calls.
3. **Failure modes & handoff**
   - [ ] Test an invalid/expired API key (confirm HTTP 401 message is actionable and redacted).
   - [ ] Confirm rate-limit cooldown banner/countdown behavior if a 429 occurs.
   - [ ] Verify an external-to-native handoff (`Ctrl+H` in TUI or model/backend switch in GUI) carries context into the follow-up turn.
4. **Normal headless CLI prompt**
   - [ ] Run `zeal --backend <ready-backend> --mode plan run "Summarize this repository without editing files."` and confirm exit code `0` and clean `stdout`.
5. **Interactive GUI & TUI sanity**
   - [ ] Confirm streaming readability, model selector search/grouping, reasoning slider visibility/clamping, and experimental badges on Gemini CLI / OpenCode (if installed).
   - [ ] Confirm `zeal` TUI attach, streaming, `Ctrl+C`/quit, and reattach work cleanly.
   - [ ] Record final pass/fail results for each live combination in this table before merging PR #88.
