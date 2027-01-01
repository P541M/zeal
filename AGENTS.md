# AGENTS.md — Zeal Engineering Guidelines

This file defines the permanent engineering rules, crate boundaries, and safety invariants for contributors and coding agents working on **Zeal**.

Before investigation, changes or review, read [CODEBASE.md](CODEBASE.md#start) through its task index. Limit the first guide read to `Get-Content CODEBASE.md -First 48` or `head -n 48 CODEBASE.md`. A full read can truncate the output. Open the relevant sections by ID, then verify the affected code and tests. Use the inventory before broad searches. Follow the maintenance checklist in `[MAINTAIN]` in the same change whenever paths, contracts, defaults, behavior or project decisions change.

Always consult [docs/ARCHITECTURE_SPEC.md](docs/ARCHITECTURE_SPEC.md) for system design and the active phase plan under `docs/superpowers/plans/` before starting implementation work.

---

## 1. Core Principles

Before designing, changing or reviewing any new or existing desktop or terminal UI, read the [Zeal UI style guide](docs/UI_STYLE.md). Apply the relevant surface pattern and [review checklist](docs/UI_STYLE.md#review-checklist). Inspect the rendered result, fix visible defects in scope and report which states you saw. If rendering is blocked, identify the unverified states.

- **Pure Rust, zero Node/Electron runtime.** Keep dependencies lean and avoid C/C++ build chains where pure Rust or bundled crates exist (e.g., `rusqlite` with `bundled`, `similar` for diffs).
- **Headless core, thin frontends.** Business logic, permissions, persistence, and orchestration belong in `zeal-core` / `zeal-daemon`, never in `zeal-tui` or `zeal-gui`.
- **Every phase leaves the TUI usable as a daily driver (D2).** Never merge changes that break interactive TUI attach or streaming.
- **TDD and small commits.** Write a failing test first, implement the minimal change to pass it, verify `fmt` + `clippy` + `test`, and commit logical units.
- **No AI or tool attribution.** Never add `Co-Authored-By` trailers, "Generated with" lines or any other AI or tool credit to commit messages, branch names, PR titles or bodies, code or documents. This overrides any default your tool applies.

## 2. Crate Boundaries

Respect strict one-way dependencies across the workspace:

- `zeal-protocol` — Wire types (`ClientCommand`, `ServerEvent`, `Hello`, framing). Zero dependency on `zeal-core`, `zeal-daemon`, `rusqlite`, or UI crates.
- `zeal-process` — Child processes: environment scrubbing, program lookup, process-tree cleanup. Depends on no other Zeal crate.
- `zeal-llm` — Direct SSE LLM providers (Anthropic, OpenAI, Google Gemini), token/cost accounting, and OS keychain secret storage. Depends only on `zeal-protocol`.
- `zeal-sandbox` — Limits for process trees (job objects, Seatbelt, `bwrap`), network rules, forward proxy, system call filter, AppContainer, isolated temp directories. Depends only on `zeal-protocol`.
- `zeal-tools`, `zeal-agents` — depend only on `zeal-protocol`, `zeal-process`, and `zeal-sandbox`.
- `zeal-mcp` — MCP client (`stdio` and HTTP), server lifecycle. Depends only on `zeal-protocol`, `zeal-process`, and `zeal-sandbox`.
- `zeal-plugins` — Plugin manifests, built-in presets, and plugin mentions. Depends only on `zeal-mcp` and `zeal-protocol`.
- `zeal-browser` — CDP client, browser processes. Depends only on `zeal-protocol`, `zeal-process`, and `zeal-sandbox`.
- `zeal-update` — Signed update check and installation. Depends on no other Zeal crate.
- `zeal-core` — Session state machine, SQLite event store, config loader, permission broker, orchestrator, native agent loop. Depends on `zeal-protocol`, `zeal-llm`, `zeal-tools`, `zeal-workspace`, `zeal-agents`, `zeal-sandbox`, `zeal-mcp`, `zeal-plugins`, `zeal-browser`, and `zeal-update`. Never depends on `zeal-daemon`, `zeal-tui`, or `zeal-gui`.
- `zeal-workspace` — Shadow Git checkpoints: snapshot, restore, and the isolated `git` runner. Depends on no other Zeal crate.
- `zeal-daemon` — Local IPC server/client, auto-spawn lifecycle, control-token auth, peer-PID ancestry checks, event fan-out. Depends on `zeal-protocol` and `zeal-core`.
- `zeal-tui` — `ratatui` thin client speaking only `zeal-protocol` (via daemon IPC or `--no-daemon` in-process transport).
- `zeal-gui` — `gpui` thin client speaking only `zeal-protocol` (via daemon IPC or `--no-daemon` in-process transport), with headless state/reducer/parser unit tests for GPU-less CI.
- `zeal-cli` — Thin binary entrypoint (`zeal`) wiring CLI flags (`clap`) to `zeal-daemon`, `zeal-tui`, `zeal-gui` (running GPUI directly on the main OS thread), `zeal-browser`, `zeal-update`, and `zeal-core` (`--no-daemon`). It also depends on `zeal-agents`, `zeal-llm`, `zeal-sandbox`, and `zeal-protocol` to set up backends, API keys, and sandbox commands. Behavior still belongs in those crates.

## 3. Rust Coding Standards

- **Edition:** Rust 2024 (workspace-inherited version, license `Apache-2.0 OR MIT`, repository metadata).
- **Formatting & Lints:** All code must pass `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets -- -D warnings`.
- **Errors:** Use `thiserror` for typed library errors (`zeal-protocol`, `zeal-core`, `zeal-daemon`); reserve `anyhow` for the top-level binary (`zeal-cli`) if needed. Never use `.unwrap()` or `.expect()` in library code outside tests.
- **Logging:** Use `tracing` (`info!`, `warn!`, `error!`, `debug!`). Never write diagnostics to `stdout` when running TUI or `--json` modes; write logs to file or `stderr`.
- **Secrets:** Never log, persist unredacted, or print API keys, OAuth tokens, or the daemon UI control token.

## 4. Windows-First Engineering Rules (D16)

Windows is the primary development and test target; macOS and Linux are supported.

- **Paths:** Never assume `/` separators or case-sensitive filesystems. Use `std::path::Path` / `PathBuf` and handle Windows long paths (`\\?\`) cleanly.
- **IPC:** Use Windows Named Pipes (`\\.\pipe\zeal-daemon` or test-scoped pipe names) with `FILE_FLAG_FIRST_PIPE_INSTANCE` and an explicit per-user SID DACL on Windows; `0600` Unix domain sockets on Unix.
- **Line Endings:** Preserve existing file line endings when editing user files; keep repo source files LF (`.gitattributes` or editor defaults).
- **File Locks & Temp Dirs:** In tests, always use isolated temporary state/config directories (`tempfile::TempDir`) and unique pipe/socket names so parallel tests never collide on Windows file locks.
- **Process Trees:** Spawned shells and external CLIs must be cleaned up reliably (Job Objects on Windows, process groups on Unix) and must have `ZEAL_*` control environment variables scrubbed.

## 5. Security Invariants (Non-Negotiable)

- **D18 — Authenticated Control Plane:** `zeal-daemon` requires a 256-bit random UI control token in `Hello` and checks peer PID ancestry, rejecting privileged `ClientCommand`s (`ApprovePermission`, `DenyPermission`, `SetAutonomyMode`, `SetSessionBackend`, `SwitchBackend`, `TrustWorkspace`, `RevokeWorkspaceTrust`, `RestoreCheckpoint`, `ApplyWorktreeHunks`, `RemoveWorktree`, `GetSessionChanges`, `GetBranchChanges`, `ListCheckoutBranches`, `SwitchCheckoutBranch`, `CreateWorktree` with a `base` branch, `CreateSession` with an `account`, `SetSessionPull`, `GetSessionPulls`, `SetPullDiscovery`, `GetGitHubAccounts`, `ConfigureGitHubAccount`, `SetGitHubWriteRepos`, `ForgetGitHubAccount`, `GetGitPreferences`, `SetRepoPullDiscovery`, `GetPullTab`, `GetPullReviewDetails`, `GetPullJobLogExcerpt`, `PreviewReviewFeedback`, `SendReviewFeedback`, `BuildPullDraft`, `PreparePullMutation`, `CancelPullMutation`, `ConfirmPullMutation`, `ReconcilePullMutation`, `GetToolCallOutput`, `GetSettings`, `UpdateSettings`, `ToggleSkill`, `SaveSkill`, `SetProviderApiKey`, `DeleteProviderApiKey`, `GetAuditLog`, `CleanupOrphanWorktrees`, `CompactSession`, `PinContext`, `UnpinContext`, `SaveMemory`, `ApproveMemory`, `DeleteMemory`, `SendPrompt`, `RetryTurn`, `SendSideChatMessage`, `PromoteSideChatToMain`, `GetConnections`, `CheckConnectionSetup`, `UpdateConnection`, `RestartMcpServer`, `SpawnAgent`, `ListSubagents`, `CancelAgent`, `EnqueueTask`, `CancelTask`, `RequestCrossReview`, `AddressReviewFindings`, `RenameSession`, `PinSession`, `ArchiveSession`, `MoveSessionWorkspace`, `DeleteSession`, `StartTerminal`, `RunTerminalInput`, `ResizeTerminal`, `CloseTerminal`, `GetTerminalInfo`, `SetWindowFocus`, `BrowserNavigate`, `OpenBrowserTab`, `SearchBrowser`, `BrowserUserInput`, `BrowserTakeover`, `WatchBrowser`, `ResizeBrowser`, `CloseBrowser`, `ClearBrowserProfile`, `GetBrowserInfo`, `GetBrowserHistory`, `DeleteBrowserHistoryEntry`, `ClearBrowserHistory`, `CheckForUpdate`, `StartProviderLogin`, `GetProviderLoginPrompt`, `CancelProviderLogin`, `SignOutProvider`, `CheckCliUpdates`, `StartProviderSetup`, `ShutdownDaemon`) from any descendant of a daemon-spawned child process.
- **D19 — Explicit Workspace Trust:** Repo-local executable configs (`.zeal/config.toml` executable overrides, `.zeal/hooks.toml`, project MCP servers over `stdio` or HTTP, `.zeal/skills/**`, and external CLI configs under `.claude/**`, `.codex/**`, and `.mcp.json`) remain inert until hash-pinned user trust is granted. Project configs may only *tighten*, never loosen, global policy.
- **D6 — Authoritative Permission Broker:** External CLIs (Claude Code, Codex, ACP) never run in bypass/YOLO mode by default; every permission prompt routes through Zeal's broker, and adapters fail closed if permission interception cannot be verified.
- **Protected Paths:** `.git/**`, `.zeal/**`, `.env*`, and `~/.local/state/zeal/**` are protected from silent agent reads/writes.

## 6. Testing & Verification

- **Before every commit / PR:**
  ```powershell
  cargo fmt --all -- --check
  cargo clippy --workspace --all-targets -- -D warnings
  cargo test --workspace
  ```
- **External CLI Adapters (Phase 1A+):** Must include recorded-transcript contract tests in `tests/fixtures/` so CI verifies parsing and permission routing deterministically without requiring live API keys or subscriptions.
- **No flaky timing tests:** Prefer event/channel synchronization over `sleep` in async tests.
- **Keep the test suite small and fast.** CI once took about 30 minutes, which slowed all work. Add a test only when it protects behavior that could realistically break: a bug fix, a security invariant, a public contract or non-trivial logic. Before adding one, check whether an existing test covers the behavior or can be extended. Do not test the same behavior at several layers, trivial code or the behavior of dependencies. Avoid real waits, extra processes and new test executables where a cheaper test proves the same thing. When a change makes a test redundant, remove it in the same change and say what still covers the behavior. Never drop the only coverage of a behavior, or any security check, to save time.
- **Test at the layer that owns the behavior.** Use unit tests for local logic and integration tests for behavior across public boundaries, such as daemon attach, protocol handling, and frontend updates from daemon events.
- **Reuse integration-test executables.** Add related regression cases to an existing suite. Group related files under one `tests/<suite>/main.rs` when they can share a process. Keep suites with incompatible process-wide state in separate executables. For example, run `cargo test -p zeal-core --test engine_turns` for the grouped turn suites.
- **Windows CI.** Formatting and Clippy run alongside workspace tests. The test job builds once, runs up to four test executables concurrently, and runs Cargo doctests. Use isolated state across suites as well as across cases. PRs that only change `README.md`, `AGENTS.md`, or Markdown under `docs/` use a docs-only check. Every push to `main` runs all three checks.
