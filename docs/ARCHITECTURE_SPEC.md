# Zeal — Architecture & Feature Specification

> **Name:** `zeal`  
> **Language:** 100% Pure Rust  
> **Frontends:** Interactive TUI (`ratatui`, ships first) · Headless CLI · GPUI Desktop App (`gpui`, Phase 4)  
> **Core Differentiator:** A fast, polished native Rust UI (TUI first, GPUI later) over a unified `AgentBackend` layer that treats its own native agent engine and your subscribed CLI agents (Claude Code and Codex CLI via bespoke Rust adapters; Gemini CLI, OpenCode, and custom agents via ACP) as equal, first-class peers—unifying multi-agent orchestration, Git worktree isolation, LSP/AST code intelligence, shadow checkpoints, and permissions under one roof.  
> **Audience:** The author + a small group of open-source power users / early adopters.  
> **Primary Platform:** Windows (macOS & Linux supported, CI on all three).  
> **License:** Dual Apache-2.0 / MIT.

---

## 1. Vision & Design Principles

1. **Headless Core, Thin Frontends:** All agent loops, tool execution, ACP orchestration, Git worktree management, permissions, and session persistence live in an embedded local daemon (`zeal-daemon` / `zeal-core`). The GPUI Desktop App and the `ratatui` TUI are thin clients that can attach to the **same live sessions simultaneously**.
2. **Native + External Agents as Equal Peers:** Your native Rust agent and external agents implement the exact same internal `AgentBackend` trait. Claude Code and Codex are driven by **bespoke Rust adapters** (Claude Code `stream-json` I/O, Codex `app-server` JSON-RPC); Antigravity (`agy`), experimental Gemini CLI and OpenCode presets, and any custom binary are driven through a generic **ACP adapter**. The native agent uses direct provider APIs (API keys); your subscriptions are reached only by driving the official CLI binaries. *(ACP discovery limit: `crates/zeal-agents/src/acp.rs` currently sends only `initialize`, `session/new` or `session/load`, and `session/prompt`; it does not inspect advertised model lists or send model selection / `session/set_model`, so the UI exposes one honest provider-default entry per installed ACP agent without fictional models or a reasoning slider.)*
3. **Code Intelligence Built In:** Don't rely purely on `cat` and `grep`. Bake `tree-sitter` repo maps, live LSP diagnostics injected on edit, `ripgrep`-grade in-process search, and shadow Git checkpoints directly into the core—and share them with external ACP agents via an **Internal MCP Bridge**.
4. **Safe Parallelism by Default:** Read-only agents share the workspace; parallel writing agents automatically get isolated Git worktrees and branches, funneling changes into an interactive hunk-by-hunk diff review before merge.
5. **Windows-First, Cross-Platform Rust:** Windows is the primary development and test target (named pipes, ConPTY, Job Objects); macOS and Linux are supported with CI on all three. Zero Electron/Node runtime.
6. **UI Is the Wedge:** The first thing that must be excellent is the daily-driver experience—fast, keyboard-first, calm streaming output, instant attach—before breadth of features. Every phase must leave the TUI usable as a daily driver.

### 1.1 Decision Log

| # | Decision | Rationale |
| :--- | :--- | :--- |
| D1 | **Audience:** author + small open-source power-user group | Optimize for depth and daily use, not onboarding polish or broad compatibility. |
| D2 | **First differentiator to ship:** native UI speed/polish (TUI now, GPUI in Phase 4) | The UI is what makes users switch away from vendor CLIs on day one. |
| D3 | **Native agent and external CLIs are equal peers**, both in the first usable release | Full harness control via APIs *and* access to existing subscriptions. |
| D4 | **Internal `AgentBackend` trait is the core abstraction**; ACP is one adapter (Gemini CLI, OpenCode, custom) plus `acp-serve` | Claude Code and Codex do not speak ACP natively; third-party adapters would cap fidelity. |
| D5 | **Bespoke Rust adapters** for Claude Code (`stream-json`) and Codex (`app-server`) | Full fidelity on tool events, permissions, usage, rate limits, and session resume/fork. |
| D6 | **Permission Broker is authoritative** for every backend | One safety model; external CLIs run in "ask" mode and route every prompt to the broker. |
| D7 | **Zeal event log is the display source of truth**; each CLI keeps its own native session | Avoids lossy transcript replay; rewind = filesystem restore + fresh/forked CLI session seeded with a summary. |
| D8 | **Checkpoint granularity:** per agent turn + before every shell command in non-sandboxed modes | Shell commands are the main way files change outside edit tools. |
| D9 | **Daemon from day 1**, with `--no-daemon` in-process mode | Multi-client attach is core; in-process mode keeps debugging/testing simple. |
| D10 | **Plugins = MCP servers + `@`-mention providers + skills** | Vendors already ship official MCP servers; bespoke OAuth connectors are a maintenance sink. Native Rust connectors stay on the backburner. |
| D11 | **Swarm message board cut from v1**; hierarchical delegation only | Swarms are hard to make useful; delegation + task queue cover the real workflows. |
| D12 | **Browser deferred until after GPUI**; CDP-only when built, `wry` preview is a stretch goal | Large surface, not core to the wedge; external browser MCP servers fill the gap. |
| D13 | **New multi-subscription features:** background task queue, mid-session backend handoff, cross-agent review, reactive rate-limit fallback | These lean into the unique advantage of owning several subscriptions. |
| D14 | **Rate-limit routing is best-effort and reactive** | CLIs expose quota inconsistently; no predictive quota modeling. |
| D15 | **Background tasks:** isolation/autonomy configurable per task | Different tasks warrant different risk levels. |
| D16 | **Primary OS: Windows**; repo lives outside OneDrive | OneDrive sync interferes with Git worktrees, file locks, and file watchers. |
| D17 | **License:** Apache-2.0 / MIT dual | Standard for Rust ecosystem; compatible with `gpui` (Apache-2.0). |
| D18 | **Authenticated UI Control Plane** + capability-scoped Internal MCP Bridge | Same-SID child processes (PTY tools, external CLIs, MCP servers) must never impersonate a UI client to self-approve permissions or escalate delegated subagents. |
| D19 | **Explicit Workspace Trust** + monotonic project configs | Untrusted repos cannot execute arbitrary LSPs, MCP servers, or lifecycle hooks on open, nor weaken global safety rules. |
| D20 | **Baseline OS sandboxing wraps full child process trees** before unattended background tasks (Phase 3) | Cooperative CLI prompts and regex command allowlists are insufficient once tasks run unattended; sandboxing must wrap external CLIs and `stdio` MCP servers, not just the native PTY tool. |

### 1.2 Non-Goals (for v1)
- Swarm / shared message board topologies.
- Integrated browser (until after GPUI) and the `wry` native webview preview.
- Bespoke native Rust OAuth connectors for third-party services (MCP covers them).
- Predictive quota modeling for subscriptions.
- Using consumer subscription OAuth tokens from the native agent (see §5.2).
- Remote/SSH daemon attach (design should not preclude it).

---

## 2. High-Level System Architecture

```mermaid
flowchart TB
    subgraph Frontends["Frontends (Thin Clients)"]
        GPUI["GPUI Desktop App\n(3-Pane Mission Control)"]
        TUI["Interactive TUI\n(ratatui)"]
        CLI["Headless CLI\n(zeal run / pipes)"]
    end

    subgraph IPC["Local IPC Layer"]
        SOCK["Unix Socket / Windows Named Pipe\n(Typed ClientCommand <-> ServerEvent)"]
    end

    subgraph Daemon["zeal-daemon (Auto-spawned Embedded Daemon)"]
        CORE["zeal-core\nSession Manager · Side Chat · Compaction · Memory · Hooks"]
        PERM["Unified Permission Broker\nPlan / Supervised / Auto-Workspace / YOLO"]
        ORCH["Multi-Agent Orchestrator\nDelegation · Task Queue · Handoff · Cross-Review · Rate-Limit Fallback"]
        WS["zeal-workspace\nSmart Git Worktrees · Shadow Checkpoints · Diffs"]
        BROW["zeal-browser (Phase 5)\nCDP Automation · Screenshots · Console/Network"]
        MCP_BRIDGE["Internal MCP Bridge\nExposes spawn, message, memory, LSP, repo-map"]
        ACP_SRV["ACP Server Mode\n(For Zed / JetBrains / External Hosts)"]
    end

    subgraph Backends["Unified AgentBackend Trait"]
        NATIVE["Native Rust Agent\nzeal-llm (Anthropic / OpenAI / Gemini)\nzeal-tools (Edit, Ripgrep, PTY, LSP, Tree-sitter)"]
        EXT1["Claude Code\n(Rust adapter · stream-json)"]
        EXT2["Codex CLI\n(Rust adapter · app-server)"]
        EXT3["Gemini CLI / OpenCode / Custom\n(Generic ACP adapter)"]
    end

    subgraph Storage["Persistence & External"]
        DB["SQLite + FTS5\n(Sessions, Events, Memory, Tasks)"]
        EXT_MCP["External MCP Servers\n(stdio / Streamable HTTP)"]
    end

    GPUI <--> SOCK
    TUI <--> SOCK
    CLI <--> SOCK
    SOCK <--> CORE

    CORE <--> PERM
    CORE <--> ORCH
    CORE <--> WS
    CORE <--> BROW
    CORE <--> DB
    CORE <--> EXT_MCP

    ORCH <--> NATIVE
    ORCH <--> EXT1
    ORCH <--> EXT2
    ORCH <--> EXT3

    EXT1 -.->|MCP callbacks| MCP_BRIDGE
    EXT2 -.->|MCP callbacks| MCP_BRIDGE
    EXT3 -.->|MCP callbacks| MCP_BRIDGE
    MCP_BRIDGE <--> CORE
    ACP_SRV <--> CORE
```

---

## 3. Cargo Workspace & Crate Boundaries

```text
zeal/
├── Cargo.toml                  # Workspace root + shared dependency versions
├── docs/
│   └── ARCHITECTURE_SPEC.md    # This document
├── crates/
│   ├── zeal-protocol/       # Shared IPC types, ClientCommand, ServerEvent, ACP JSON-RPC types
│   ├── zeal-process/        # Child processes: environment scrubbing, program lookup, process-tree cleanup
│   ├── zeal-llm/            # Direct LLM providers (Anthropic, OpenAI, Gemini), streaming, token accounting
│   ├── zeal-sandbox/        # Limits for process trees: job objects, Seatbelt, bubblewrap (D20)
│   ├── zeal-tools/          # File read/edit/patch, ripgrep search, PTY shell, LSP client, tree-sitter, sandbox
│   ├── zeal-browser/        # CDP browser automation, DOM/console/network capture, live screencast stream
│   ├── zeal-workspace/      # Git worktree manager, shadow git checkpoints, unified/hunk diff engine
│   ├── zeal-mcp/            # MCP client (stdio + HTTP); Internal MCP Bridge server (Phase 3C)
│   ├── zeal-update/         # Signed release check, download and installation (no Zeal dependencies)
│   ├── zeal-plugins/        # Plugin manifest loader (MCP server + @-mention provider + skills), keychain auth, @-mention resolver
│   ├── zeal-agents/         # AgentBackend trait, Claude Code & Codex Rust adapters, generic ACP adapter, acp-serve, health/rate-limit monitor
│   ├── zeal-core/           # Native agent loop, orchestrator (delegation, task queue, handoff, cross-review), permissions, hooks, memory, SQLite
│   ├── zeal-daemon/         # Local IPC server, auto-spawn lifecycle, event fan-out to attached clients
│   ├── zeal-tui/            # Full-featured ratatui interactive TUI
│   ├── zeal-gui/            # Pure Rust GPUI desktop application
│   └── zeal-cli/            # Unified binary entrypoint (`zeal` -> GUI/TUI/daemon/run/acp-serve)
```

### Recommended Rust Crate Stack

| Subsystem | Recommended Crates | Notes |
| :--- | :--- | :--- |
| **Async & Serialization** | `tokio`, `serde`, `serde_json`, `toml`, `thiserror`, `tracing` | Structured async runtime & logging |
| **Local IPC** | `interprocess` (or `tokio::net::UnixStream` + Windows Named Pipes) | Cross-platform local daemon IPC |
| **HTTP / Streaming** | `reqwest`, `eventsource-stream`, `futures-util` | Direct SSE streaming for Anthropic/OpenAI/Gemini |
| **Code Search & AST** | `ignore`, `grep-searcher`, `grep-regex`, `tree-sitter` (+ language grammars) | In-process `ripgrep` speed + AST repo maps |
| **LSP Integration** | `lsp-types` + lightweight JSON-RPC `stdio` client | Warm background `rust-analyzer`, `tsserver`, `pyright`, etc. |
| **Git & Diffs** | System `git` CLI (`GIT_DIR`/`GIT_WORK_TREE` + `git worktree`), `similar`, `gix` *(optional read-only)* | Reliable Windows/CRLF/worktree handling via `git`; pure-Rust hunk diff/patch via `similar` |
| **Terminal / PTY** | `portable-pty`, `vt100` (or `alacritty_terminal`) | Interactive shell tool & embedded GPUI terminal |
| **Agent Adapters** | `tokio::process`, `serde_json`, `agent-client-protocol` (ACP Rust SDK) | Bespoke Claude Code / Codex adapters + generic ACP client & server |
| **Browser / CDP** | Own small CDP client over pipes (no CDP library) | Agent browser control + screencast (`wry` preview is a stretch goal) |
| **Testing** | `insta`, `cargo-nextest`, recorded CLI transcript fixtures | Adapter contract tests, protocol tests, TUI snapshot tests |
| **Persistence & Memory** | `rusqlite` (bundled + FTS5) | Zero-config single-file DB for sessions, events, memory, usage |
| **Secrets & OS Integration** | `keyring`, `oauth2`, `notify-rust`, `rodio` (optional) | OS keychain for API keys/OAuth tokens, PKCE loopback auth, native notifications & chimes |
| **Desktop GUI** | `gpui`, `lucide-static-svg` | 120fps GPU-rendered native Rust desktop app with zero-dependency pure-Rust code syntax highlighter |
| **TUI & CLI** | `ratatui`, `crossterm`, `clap` | Daily-driver TUI + headless CLI |

---

## 4. Embedded Daemon & Client IPC Protocol

### 4.1 Lifecycle
- Running `zeal` (GUI or TUI) checks for an active daemon socket (`~/.local/state/zeal/daemon.sock` on Unix, `\\.\pipe\zeal-daemon` on Windows).
- If no daemon is running, the client automatically spawns `zeal daemon --background` and connects once ready.
- Closing a TUI or GPUI window does **not** kill running agents or queued tasks; re-opening either client re-attaches cleanly to live streams.
- Optional idle shutdown timer when zero clients are attached and zero agents (or queued tasks) are actively running.
- **`--no-daemon` In-Process Mode:** `zeal --no-daemon` (and `zeal run --no-daemon`) links `zeal-core` directly into the client process over an in-memory channel transport implementing the same `ClientCommand` / `ServerEvent` protocol—used for debugging, profiling, and tests. Multi-client attach is unavailable in this mode.
- **IPC Control-Plane Security & Squatting Protection (D18):**
  - **Windows Named Pipe Hardening:** Created with `FILE_FLAG_FIRST_PIPE_INSTANCE` and an explicit per-user SID DACL (`0600` directory/socket permissions on Unix) to prevent pipe squatting and cross-user access. All paths are handled as long-path-safe (`\\?\` prefix where needed).
  - **Client Authentication & Child-Process Rejection:** Because agent PTY commands, external CLIs, and `stdio` MCP servers run under the same user SID, SID-only ACLs are not enough to stop a child process from connecting as a client and sending `ApprovePermission` or `SetAutonomyMode`. On startup, `zeal-daemon` writes a 256-bit random **UI control token** to a protected state file (never exported into spawned PTY, external CLI, or MCP child environments, which have `ZEAL_*` control variables scrubbed) and checks peer PID ancestry (`GetNamedPipeClientProcessId` / `SO_PEERCRED` / `LOCAL_PEERPID`), rejecting privileged `ClientCommand`s (`ApprovePermission`, `SetAutonomyMode`, `SetSessionBackend`, `SwitchBackend`, `TrustWorkspace`, `RevokeWorkspaceTrust`, `RestoreCheckpoint`, `CompactSession`, `PinContext`, `UnpinContext`, `SaveMemory`, `ApproveMemory`, `DeleteMemory`, `UpdateSettings`) from any descendant of a daemon-spawned tool or agent process. **Known limits:** ancestry cannot be followed for a process that another service starts on request (WMI or the Task Scheduler on Windows, a user service manager such as `systemd-run` on Linux) or for one that a Linux agent detaches with `setsid` after its parent ended. Such a process still needs the control token, whose file is a protected path.

### 4.2 Event-Sourced Sync Model
- Every session maintains an append-only event sequence (`seq: u64`) stored in SQLite.
- On attach, a client sends `SubscribeSession { session_id, last_seen_seq }` and receives any missed events followed by live streaming deltas.
- This guarantees **exact state parity** when both the GPUI Desktop App and the TUI are attached to the same workspace/session at the same time.

### 4.3 Core Protocol Primitives

Unprivileged callers can create sessions and send messages with an autonomy ceiling of
`Supervised`. The ceiling applies to both requested and default modes at session creation,
and to the effective autonomy of each message when its turn starts.

- **`ClientCommand`:** `CreateSession`, `ListSessions`, `RenameSession` *(privileged)*, `PinSession` *(privileged)*, `ArchiveSession` *(privileged)*, `MoveSessionWorkspace` *(privileged)*, `DeleteSession` *(privileged)*, `SubscribeSession`, `ResyncSession`, `SearchSessions`, `SendMessage`, `SendPrompt` *(privileged; the only command whose `@` mentions are resolved)*, `RetryTurn` *(privileged; runs the last stored prompt again)*, `SendSideChatMessage` *(privileged)*, `CancelSideChat`, `PromoteSideChatToMain` *(privileged)*, `ListExtensions`, `GetConnections` *(privileged; read-only discovery before first chat)*, `CheckConnectionSetup` *(privileged)*, `UpdateConnection` *(privileged; revision-checked plugin toggle or global MCP removal)*, `RestartMcpServer` *(privileged)*, `CancelTurn`, `ApprovePermission` *(privileged)*, `DenyPermission` *(privileged)*, `TrustWorkspace` *(privileged)*, `RevokeWorkspaceTrust` *(privileged)*, `SetAutonomyMode` *(privileged)*, `SetSessionBackend` *(privileged)*, `PinContext` *(privileged)*, `UnpinContext` *(privileged)*, `ListPins`, `CompactSession` *(privileged)*, `SaveMemory` *(privileged)*, `ApproveMemory` *(privileged)*, `DeleteMemory` *(privileged)*, `ListMemories`, `GetUsage`, `GetProfileStats`, `RestoreCheckpoint` *(privileged)*, `GetBranchChanges` *(privileged)*, `ListCheckoutBranches` *(privileged)*, `SwitchCheckoutBranch` *(privileged)*, `CreateWorktree` *(privileged when it names a base branch)*, `SpawnAgent` *(privileged)*, `EnqueueTask` *(privileged)*, `CancelTask` *(privileged)*, `SwitchBackend` *(privileged)*, `CheckProviderHealth`, `RequestCrossReview` *(privileged)*, `AddressReviewFindings` *(privileged)*, `ApplyWorktreeHunks` *(privileged)*, `RemoveWorktree` *(privileged)*, `ListWorkspaceFiles`, `ReadWorkspaceFile`, `StartTerminal` *(privileged)*, `RunTerminalInput` *(privileged)*, `ResizeTerminal` *(privileged)*, `CloseTerminal` *(privileged)*, `BrowserNavigate` / `OpenBrowserTab` / `SearchBrowser` / `BrowserUserInput` / `BrowserTakeover` / `WatchBrowser` / `ResizeBrowser` / `CloseBrowser` / `ClearBrowserProfile` / `GetBrowserInfo`, `GetBrowserHistory`, `DeleteBrowserHistoryEntry`, `ClearBrowserHistory` *(all privileged)*, `GetGitHubAccounts` / `ConfigureGitHubAccount` / `SetGitHubWriteRepos` / `ForgetGitHubAccount` / `GetGitPreferences` / `SetRepoPullDiscovery` / `GetPullReviewDetails` / `GetPullJobLogExcerpt` / `PreviewReviewFeedback` / `SendReviewFeedback` / `BuildPullDraft` / `PreparePullMutation` / `CancelPullMutation` / `ConfirmPullMutation` / `ReconcilePullMutation` *(all privileged)*, `ToggleSkill` *(privileged)*, `SaveSkill` *(privileged)*, `SetProviderApiKey` *(privileged)*, `DeleteProviderApiKey` *(privileged)*, `GetAuditLog` *(privileged)*, `CleanupOrphanWorktrees` *(privileged)*, `ResolveMentionQuery`, `GetSettings` *(privileged)*, `UpdateSettings` *(privileged)*, `CheckForUpdate` *(privileged)*, `CheckCliUpdates` *(privileged; the only request to the npm registry)*, `StartProviderSetup` *(privileged; installs or updates Claude Code or Codex when the sent command still matches the one core proposes)*, `StartProviderLogin` *(privileged)*, `GetProviderLoginPrompt` *(privileged, owner-only)*, `CancelProviderLogin` *(privileged)*, `SignOutProvider` *(privileged)*, `ShutdownDaemon` *(privileged)*.
- **`ServerEvent`:** `SessionUpdated`, `AgentStateChanged`, `TokenDelta`, `ThinkingDelta`, `SideChatQuestion`, `SideChatAnswer`, `SideChatPromoted`, `ContextAttached`, `ExtensionNotice`, `ExtensionList`, `ConnectionsSnapshot` *(privileged, direct reply)*, `ConnectionSetupChecked` *(privileged, direct reply)*, `ConnectionUpdated` *(privileged, direct reply)*, `ConnectionActionFailed` *(privileged, direct reply)*, `ToolCallStarted`, `ToolCallOutput`, `ToolCallCompleted`, `PermissionRequested`, `CheckpointCreated`, `DiffUpdated`, `BranchChanges` *(direct reply)*, `WorktreeStatusChanged`, `TaskQueueUpdated`, `TurnSummary`, `TurnInterrupted`, `TurnQueued`, `HandoffCreated`, `CrossReviewCompleted`, `RateLimitHit`, `BrowserStatus` / `BrowserFrame` / `BrowserConsoleEvent` / `BrowserInfo` / `BrowserHistory` *(privileged, live only: never stored, `seq` 0, not replayed)*, `GitHubAccounts` / `PullReviewDetails` / `PullJobLogExcerpt` / `ReviewFeedbackPreview` / `ReviewFeedbackSent` / `PullDraftBuilt` / `PullMutationPrepared` / `PullMutationCancelled` / `PullMutationResult` *(privileged, requester-only, never stored, `seq` 0, not replayed)*, `MentionSuggestions`, `PluginStatusChanged`, `ProviderHealthUpdated`, `ProviderLoginUpdated` *(privileged, never stored)*, `ProviderLoginPrompt` *(privileged, requester-only, never stored)*, `ProviderModelsUpdated` *(privileged, never stored)*, `UsageUpdated`, `ModelReported`, `ContextCompacted`, `ContextCompactionFailed`, `ContextTainted`, `PinnedContext`, `MemoryList`, `MemoryChanged`, `UsageReport`, `SettingsReloaded`, `UpdateStatus`.
- **Protocol Versioning & Auth Handshake:** Every connection opens with `Hello { protocol_version, client_kind, control_token }` (currently `PROTOCOL_VERSION = 44`); the daemon verifies the UI control token (and peer PID non-descendant status) and rejects incompatible or unauthenticated clients before accepting commands.

---

## 5. Native Rust Agent Engine

### 5.1 Agent Loop State Machine
```text
Idle -> Thinking -> Streaming -> [ToolCalls?]
                                    ├── No  -> Run OnStop Hooks -> Idle
                                    └── Yes -> Permission Check -> Execute Tools (parallel where safe)
                                                    -> Inject LSP Diagnostics & PostEdit Hooks
                                                    -> Append Tool Results -> Thinking
```

### 5.2 Direct LLM Providers (`zeal-llm`)
First-class direct adapters behind a unified `LlmProvider` trait:
- **Anthropic** (Messages API, prompt caching headers, extended thinking blocks, streaming tool use)
- **OpenAI** (Responses / Chat Completions API, reasoning effort controls, structured tool calls)
- **Google Gemini** (GenerateContent streaming API, thought signatures, function calling)

Each provider reports normalized token usage (input, cached input, output, reasoning) and estimated cost per turn.

**Model lists:** For each configured, enabled provider, the daemon reads the model-list endpoint with the API key and `[llm] *_base_url` that turns use (`GET`, no redirects or retries, size and time limits). The lists travel in `ProviderModelsUpdated` beside the CLI lists, keyed by `llm_provider`, and are never stored. They refresh on a privileged `CheckProviderHealth`, an API key change and a settings change. A list belongs to one key and base URL and is dropped when either changes. Listed models are not confirmed access, and no test prompt is sent. Fixed suggestions remain where no list is available.

> **Auth constraint:** The native agent authenticates with **API keys only** (stored in the OS keychain). It does not reuse consumer subscription OAuth tokens (e.g., Claude Pro/Max)—Anthropic's terms prohibit this for third-party clients. Subscriptions are consumed exclusively by driving the official CLIs through their adapters (§7.1). Phase 1 provider priority: Anthropic first, then OpenAI, then Gemini.

### 5.3 Code Intelligence & Tools (`zeal-tools`)
1. **Surgical File Editing:**
   - Supports both **exact search/replace blocks** and **unified diff patches** with fuzzy-context fallback and line-ending preservation.
   - Prevents stale edits via file content hashes (detects if a user or another process edited the file mid-turn).
2. **Automatic LSP Diagnostics on Edit:**
   - `LspManager` lazily starts language servers per workspace root (`rust-analyzer`, `typescript-language-server`, `pyright`, `gopls`, etc.).
   - After any file write/edit tool completes, Zeal sends `didChange`, waits briefly (configurable, e.g., 300–800ms) for `publishDiagnostics`, and appends newly introduced errors/warnings directly to the tool output so the agent self-corrects immediately.
3. **Tree-sitter AST Repo Map & Structural Search:**
   - Parses tracked project files with `tree-sitter` to build a compact symbol index (modules, structs, traits, functions, signatures, call sites) ranked by graph centrality / recent edits.
   - Exposed both as an auto-injected context summary and as a `symbol_search` / `ast_outline` tool.
4. **Fast Search & File Inspection:**
   - In-process `ripgrep` (`ignore` + `grep-searcher`) respecting `.gitignore` and `.zealignore`.
   - Line-ranged file reading with byte/line caps to protect the context window.
5. **Interactive PTY Shell:**
   - Runs commands inside a real PTY (`portable-pty`) with live streaming output, timeout controls, and clean process-tree teardown.
   - *Postponed:* moving a long command to the background. For now, a command finishes, times out, or is cancelled.

### 5.4 Context, Memory & Extensibility
- **Project & Skill Conventions:**
  - Automatically discovers `AGENTS.md`, `CLAUDE.md`, and `.zeal/rules/*.md` hierarchically from repo root to active directory.
  - Supports `SKILL.md` progressive disclosure (lists skill names/descriptions in system prompt; loads full `SKILL.md` body only when triggered).
- **Aggressive Auto-Compaction with Pinned Context:**
  - Tracks live token budget per session. Users can **pin** specific files, decisions, or rules so they are *never* dropped during compaction.
  - Automatically summarizes older tool outputs and turns when approaching threshold (or on manual `/compact`), preserving pinned items, active plan, and recent diffs.
- **Cross-Session Persistent Memory:**
  - SQLite + FTS5 memory store scoped by `global` and `workspace`.
  - Records verified repo facts (e.g., build/test commands, architecture quirks, user style preferences) with provenance and manual edit/delete controls in the UI.
  - **Anti-Poisoning Guardrail:** Agents may propose `workspace`-scoped memories automatically (tagged with `source_session_id` and untrusted provenance if external content was ingested in-turn), but writing to `global` cross-repository memory always requires explicit user approval (or manual creation) so indirect prompt injection in one repo cannot poison future sessions elsewhere.
- **Full MCP Client (`zeal-mcp`):**
  - Connects to external MCP servers over `stdio` and Streamable HTTP. The older HTTP+SSE transport is not supported.
  - Offers discovered MCP tools to the native agent as `mcp__<server>__<tool>`, subject to the Unified Permission Broker. Not in Plan mode or an untrusted workspace. Resources, prompts, sampling, and elicitation come later.

### 5.5 Side Chat / Quick Questions (Zero-Pollution Ask)
Inspired by Antigravity's side-chat workflow, **Side Chat** lets you ask quick questions, explore ideas, or clarify code/diffs **without polluting the main agent's context window or interrupting an active multi-agent run**:
- **Context-Aware, Read-Only by Default:** Can optionally attach a snapshot of the main thread summary, currently highlighted code lines, a specific diff hunk, terminal error output, or the active Browser tab's DOM/console errors.
- **Fast Model Routing:** Configurable to use a low-latency model (e.g., Haiku / Flash / Mini) independently of the heavy reasoning model driving the main thread.
- **Per-Thread Target & API-Only Routes:** Each side thread carries its own model and reasoning effort independently of the main session. Side chat runs on API models only; non-API routes (Claude Code, Codex, ACP) or disabled providers are refused with an explanation instead of falling back silently. When a client omits an explicit target, the engine uses `[side_chat] model`, then a Native session's model, then `[llm] default_model`, and records the resolved target on `SideChatQuestion`.
- **Promote or Discard:** Keep side chats ephemeral, save them as a linked Q&A thread attached to the session, or click **"Send to Main Thread"** / **"Turn into Task"** to hand an insight directly to the primary agent. *"Turn into Task" is postponed;* `EnqueueTask` starts a background task by hand.
- **First version (Phase 2B-3, TUI):** `/side <question>` sends one request without tools, with recent main conversation and local mentions as context. The answer arrives whole. `/side add` attaches it to the next main message once. Streaming, plugin mentions, and "Turn into Task" follow later.
- **Available Everywhere:** Dedicated **Side Chat** tab in the GPUI Right Pane (and a quick toggleable split/modal in the TUI).

### 5.6 Integrated Browser & Agent Web Automation (`zeal-browser`) — *Phase 5, built in Phase 5A*
> **Status:** the CDP engine, the tools behind the permission broker, the Live View with direct user input and Settings → Browser are built ([Phase 5A design](superpowers/specs/2026-12-26-phase-5a-design.md)). Not built: the `wry` Interactive Preview Mode below (a stretch goal: native child-window overlays on GPUI are fragile, especially on Windows, and `wry` is not pure Rust). Running JavaScript asks in Auto-Workspace mode, on local pages too, because a script can send data to any public host.
>
> **Known limits:** a frame or script of a public site inside a *local* page can reach local servers, because the gate looks at top-level pages; subresources of an approved page can go to any public host unless a network allowlist is set; an agent connected over ACP writes its own tool titles, which are stored as sent and may contain typed text; an external agent may show its own prompt for a browser tool, and then Zeal asks again; only the main frame and same-origin frames are in snapshots, and closed shadow roots are missing; a policy that forbids remote debugging, or Linux without user namespaces, stops the launch (never `--no-sandbox`, never a debugging port); a bridge call that an agent ends while Zeal asks does nothing.

**Browsing history** (`[browser] save_history`, default off, and `history_retention_days`, 1 to 365, default 30; global only): when a page of a browser with a stored profile finishes loading, the daemon keeps its origin and title under the canonical workspace path in the local database. Paths, queries, fragments and titles that repeat the page's address or file name are dropped, and temporary profiles record nothing. Nothing is read from a personal browser. History is searched by title or host, deleted per entry or per workspace, and expired at daemon start, on record and on listing. Deleting history never touches the profile, and clearing the profile never touches the history.

**Browsing preferences** (`[browser]`, global only): `open_links`, `search_provider`, `new_tab_url` and `zoom_percent`. The daemon decides whether a session has no page before it loads the new-tab page (`OpenBrowserTab`), builds the search address (`SearchBrowser`), fits desktop pages to the desktop pane's logical size and display scale (`ResizeBrowser`, defaulting to 1280×800 until measured, while Mobile stays 390×844@3), and applies zoom as a smaller CSS viewport with a larger device scale, at once and to agent pages too. The client decides between address and search, and where a clicked link opens. A public new-tab page keeps local pages closed to the other sessions of the workspace, like any public page.

The design combines **Chrome DevTools Protocol (CDP)** for agent automation with a dual-mode viewport in the Right Pane:
- **Agent Browser Engine (CDP):**
  - Launches a dedicated Chromium-based browser instance (Chrome, Edge, Brave, or managed Chromium) using an **isolated per-workspace `--user-data-dir` profile** (never attaching to the user's primary daily browser profile/cookie jar by default) and communicates via **CDP over stdio pipes (`--remote-debugging-pipe`)** rather than an exposed localhost TCP `--remote-debugging-port` wherever supported.
  - Exposes structured tools to the native agent (and external ACP agents via the Internal MCP Bridge): `browser_open`, `browser_click`, `browser_type`, `browser_scroll`, `browser_screenshot`, `browser_dom_snapshot`, `browser_eval_js`, `browser_console_logs`, and `browser_network_requests`.
  - Automatically captures uncaught page exceptions, failed HTTP requests, and console errors so agents can verify frontend changes end-to-end (`dev server → browser → console/DOM → fix`).
- **Dual-Mode GPUI Right-Pane Viewport:**
  1. **Agent Live View (CDP Screencast Canvas):** Streams live frames from the agent-controlled browser straight into a native GPUI canvas, complete with visual click/cursor overlays, console/network sub-tabs, and direct user input (clicking, scrolling, or typing pauses agent automation automatically, with a **"Resume agent"** pill or double-`Escape` to hand control back).
  2. **Interactive Preview Mode (Native OS WebView via `wry`):** Embeds a lightweight native OS WebView child window synced to the Right Pane's bounds for crisp 60fps local app preview (`localhost:3000`, documentation, Storybooks) with URL bar, viewport presets (Desktop / Tablet / Mobile), reload, and element-picker-to-chat.
- **Browser Safety:** Respects origin allowlists/denylists, isolates browser profiles per workspace (or ephemeral incognito profiles), and routes sensitive actions (e.g., navigating outside `localhost` or submitting external forms) through the Unified Permission Broker.

### 5.7 Unified `@` Mention & Workspace Context Engine
> **Status (Phase 2B-3):** Typed mentions of files, line ranges, folders, `@symbol`, Git diffs, and commits, plus plugin items, are resolved when the turn starts, for one turn. The search palette, live environment mentions, and pinning a mention follow later.

Typing `@` anywhere in the **Main Chat** or **Side Chat** composer (in both GPUI and `ratatui` TUI) opens a single fast fuzzy-search palette scoped to the **active thread's selected workspace/worktree**—unifying local repository context with connected external plugins:

- **Local Workspace & Repo Mentions (Instant, `.gitignore`-Aware Index):**
  - **`@file` (Direct Fuzzy File Search):** Typing `@composer` or `@src/llm` immediately matches files in the active workspace/worktree (powered by `ignore` + fast fuzzy matcher like `nucleo-matcher`, ranked by git recency and open tabs).
  - **Line-Range Mentions (`@path/to/file.rs:42-95`):** Attach an exact slice of a file (or select lines in the Right Pane Code Viewer and press a shortcut to drop a `@file:L42-L95` pill straight into Main Chat or Side Chat).
  - **`@folder` (`@crates/zeal-agents/`):** Attaches a compact directory tree & `tree-sitter` outline of all files inside that folder without blowing up the context window.
  - **`@symbol` (`@symbol:AgentLoop`):** Fuzzy-searches the `tree-sitter` AST symbol index across the repo to attach a specific struct, trait, function, or class definition directly.
  - **Git Mentions:** `@git-diff` (working tree changes), `@git-staged`, `@git-branch` (diff against `main`), and `@commit:<sha>` (fuzzy commit picker).
  - **Live Environment Mentions:** `@terminal` (recent PTY output/errors), `@diagnostics` (current LSP compiler/type errors), `@browser` (active Right-Pane page DOM, console errors, or screenshot), and `@thread` (reference a summary from another session).
- **Connected Plugin Mentions:** `@github`, `@figma`, `@gdrive`, `@linear`, `@notion`, `@slack`, etc. (detailed in §10.3) appear in the exact same `@` menu so there is one unified mental model.
- **Smart Context Pills & Token Guardrails:**
  - Each resolved mention renders as a clickable pill (with language/source icon and estimated token badge, e.g., `composer.rs · 1.4k`).
  - Supports **One-Turn Attach** (default) vs. **Pin to Session** (persists across auto-compaction).
  - Large files/folders automatically degrade gracefully (e.g., passing line-numbered excerpts or AST outlines + full path so the agent can read remaining lines on demand), and mentions also work cleanly when dispatching to external ACP agents (serialized as relative workspace paths or structured context blocks).

---

## 6. Workspace Isolation, Diffs & Time-Travel Checkpoints

### 6.1 Shadow Git Checkpoints
- Maintains a hidden shadow Git repository per workspace (stored under `~/.local/state/zeal/shadows/<workspace-hash>/`, never touching the project's real `.git/` history or staging area). Driven via system `git` (`GIT_DIR=<shadow>` + `GIT_WORK_TREE=<workspace>`) rather than `libgit2`/`gix` to avoid Windows CRLF, symlink, and index-lock quirks.
- **Secret Exclusion & State Protection:** Shadow staging explicitly excludes protected secret globs (`.env*`, `*.pem`, `*.key`, credentials files) and `.zealignore` patterns so local secrets are never permanently committed into shadow history. All paths under `~/.local/state/zeal/` (`shadows/`, `zeal.db`, IPC state) are hardcoded onto the global read/write deny list for agent file/search tools.
- **Granularity (D8):** Before every agent turn, the daemon snapshots the working tree into a shadow commit linked to the conversation's `turn_id`. In non-sandboxed modes, an **additional snapshot is taken before every shell command**, since shell commands can mutate files outside the edit tools' view. Snapshots are deduplicated (no-op when the tree is unchanged).
- **Backend-Agnostic:** Snapshots apply equally to Claude Code, Codex, and ACP agents—adapters emit turn-start and tool-call events that trigger snapshots, so checkpoints never depend on a backend's own undo features.
- **1-Click Time Travel:** Rewinding to any prior turn restores both the conversation state **and** the exact filesystem state (with an automatic safety snapshot taken right before rewinding so even a rewind can be undone).
- **Rewind Semantics per Backend (D7):**
  - **Native agent:** the conversation is truncated to the target turn and the filesystem is restored—an exact rewind.
  - **External CLIs (Claude Code, Codex, ACP):** each CLI owns its own transcript. Rewind restores the filesystem, marks later Zeal events as `superseded`, and starts a **new or forked CLI session** (using the CLI's native fork/resume where supported) seeded with a generated summary of the conversation up to the target turn. The Zeal event log remains the source of truth for what the UI displays.

### 6.2 Smart Git Worktrees
- **Default Policy:**
  - **Read-only agents** (researchers, code reviewers, planners) share the primary workspace with zero overhead.
  - **Parallel writing agents** automatically receive an isolated `git worktree` under `.zeal/worktrees/<agent-id>` on a dedicated branch (`zeal/<session>/<agent>`).
- **Location:** `[worktrees] root` (global config only) puts new worktrees under `<root>/<repo name>-<hash of repo path>/<id>` instead. Existing worktrees stay where they are and are removed by their recorded path. The root must be an existing, writable folder outside every Git repository and Zeal's private folders, with no `.mcp.json`, `opencode.json(c)` or `bunfig.toml` above it that is not also above the workspace. If it cannot be used, creation fails; nothing is made elsewhere. A worktree whose path leads through a link is refused.
- **Interactive Hunk-by-Hunk Diff Review:**
  - Computes unified diffs between a worktree branch and the base branch.
  - Users can inspect diffs side-by-side, accept or reject **individual hunks**, and apply/merge accepted changes back into the primary workspace cleanly.

---

## 7. Multi-Agent Orchestration

Unifying your native Rust engine and your external subscribed CLIs behind one trait, one Permission Broker, and one event log.

### 7.1 Unified `AgentBackend` Trait & Adapters (`zeal-agents`)
Every agent—native or external—conforms to the same internal Rust trait (`start_session`, `resume_session`, `fork_session`, `send_prompt`, `cancel`, `respond_permission`, `stream_events`, `capabilities`). ACP is **not** the universal wire; it is one adapter among several (D4). Each adapter normalizes its backend's stream into Zeal events (text/thinking deltas, tool calls, permission requests, usage, rate-limit signals, session ids).

- **Native Rust Agent:** Runs in-process inside `zeal-core` as a first-class peer.
- **Claude Code Adapter (bespoke Rust):** Spawns the official `claude` binary with `--input-format stream-json --output-format stream-json` (headless/print mode), parses the event stream, resumes sessions by id, and routes permission prompts to the Zeal broker via `--permission-prompt-tool` pointing at the Internal MCP Bridge.
- **Codex Adapter (bespoke Rust):** Drives `codex app-server` over JSON-RPC (threads/turns, streamed items, approval requests, token usage, and rate-limit snapshots), answering approval requests from the Zeal broker.
- **Generic ACP Adapter:** For Gemini CLI, OpenCode, and any ACP-compliant binary (via the `agent-client-protocol` Rust crate).
- **Adapter Contract Tests & Fail-Closed Handshake:** Each bespoke adapter ships recorded transcript fixtures and a CI job that runs against pinned CLI versions. On startup, the adapter verifies that its permission-interception hook (e.g., Claude Code `--permission-prompt-tool` round-trip or Codex `app-server` approval channel) is active; if an unverified CLI update alters or breaks permission routing, the backend **fails closed** (refusing `Auto-Workspace`/unattended execution and surfacing an explicit warning) rather than running unbrokered.
- **Optional Spin-off:** The Claude Code and Codex adapters may later be published as standalone ACP binaries for other tools.
- **Generic Custom ACP Registry:** Users can register any future ACP-compliant binary in `config.toml` (`command`, `args`, `env`, `capabilities`).
- **Subscription & Provider Health Monitor:**
  - Periodically checks (and tracks on-demand) whether each CLI is installed, authenticated, active, or currently rate-limited—surfaced cleanly in the GPUI sidebar and TUI status bar so you know which subscriptions are ready to dispatch.
  - **Status:** Only rate limits are tracked, as the backends report them. *Postponed:* the periodic check of whether each CLI is installed and signed in. Until then, a signed-out CLI is noticed when a turn fails.

### 7.2 Collaboration Topologies
1. **Hierarchical Delegation (Parent → Child):**
   - Any lead agent (your Native Rust agent, or an external ACP agent via the Internal MCP Bridge) can spawn a child subagent targeting a specific provider/model (e.g., Native/Claude plans → delegates implementation to Codex CLI → delegates security review to Gemini CLI).
   - Child runs in its own clean context window (and isolated worktree if writing) and returns a structured summary + diff reference to the parent.
2. **Background Task Queue:**
   - Queue prompts (`zeal queue add`, TUI/GPUI queue panel) that run unattended against a chosen backend, with native notifications on completion, failure, or permission requests.
   - **Per-task configuration (D15):** isolation (`worktree` default, or `local`), autonomy mode, backend (or `auto` routing), verification gate, and max concurrency. Permission requests **park** the task and notify instead of blocking others.
   - Completed tasks land as reviewable worktree diffs (§6.2) rather than auto-merging.
3. **Mid-Session Backend Handoff:**
   - `SwitchBackend` moves a live session to another backend (e.g., Claude Code hits a rate limit → continue on Codex). Zeal generates a structured **handoff bundle** (goal, recent user turns, files touched, `git diff --stat`, current plan/todos, last assistant message) and seeds a fresh session on the target backend in the same workspace/worktree.
   - **Zero-LLM Default:** The structured handoff bundle is assembled deterministically from the Zeal event log + Git state with zero extra API calls (crucial when the user has no direct API key configured or is rate-limited), with optional fast-model polishing when a native API key is available.
   - Handoffs are recorded as events so the timeline shows exactly where a session changed hands.
4. **Cross-Agent Review:**
   - Before merge (or on demand), send an agent's diff to a **different provider** for review. Configurable as manual, or automatic as a `pre_merge` gate.
   - Review findings render as inline comments on the hunk review UI; the author agent can be asked to address them in one click.
5. **Rate-Limit-Aware Routing (Best-Effort, D14):**
   - Adapters parse rate-limit signals reactively (Codex `app-server` rate-limit snapshots; Claude Code limit errors/messages; HTTP 429s for native providers) and record the reset time.
   - Rate-limited backends show a countdown in the status bar; `auto` routing and queued tasks skip them and fall back along a user-defined order. No predictive quota modeling.
- A provider listed in `[providers] disabled` takes no new chat, task, review or subagent; existing chats and running work continue, and queued tasks that need it wait. Turning a provider off never moves automatic work to the billed Native API unless a cooldown would have led there with every provider on.
   - **Status (Phase 3B):** Limits are recorded and shown, and `RateLimitTracker::resolve_available` picks a fallback. Nothing switches by itself yet; the task queue (Phase 3C) will.

> **Non-goal (D11):** Swarm / shared message board topologies are cut from v1. Delegation + task queue cover the target workflows; swarms may be revisited later.

### 7.3 Internal MCP Bridge
When `zeal-daemon` spawns an external agent (Claude Code, Codex, or ACP), it automatically injects a connection to the daemon's **Internal MCP Bridge**, exposing:
- `zeal_spawn_agent` / `zeal_message_agent` (cross-provider delegation)
- `zeal_repo_map` / `zeal_lsp_diagnostics` (gives external agents your Rust AST/LSP superpowers!)
- `zeal_permission_prompt` (the permission-prompt tool used by the Claude Code adapter to route approvals to the broker)
- `zeal_browser_*` (lets external agents inspect localhost previews, read console errors, and take screenshots; the same permission check as the native tools, and only the root agent of an interactive turn may be asked)
- `zeal_plugin_*` (optionally shares connected Plugins—Figma, GitHub, Google Workspace, Linear, etc.—with external ACP agents when enabled by the user)
- `zeal_memory_search` / `zeal_memory_save` (shared cross-agent project memory)

#### Bridge Capability Tokens & Monotonic Privilege Attenuation (D18)
- **Per-Agent Scoped Auth:** Every spawned external agent connects to the Internal MCP Bridge over a private `stdio`/named-pipe channel or presents a one-time cryptographic bearer token bound to its `agent_id`, `session_id`, `worktree_path`, `autonomy_mode`, and enabled plugin subset. Unauthenticated localhost processes (and browser SSRF requests) cannot invoke bridge tools.
- **No Delegation Escalation:** `zeal_spawn_agent` and `zeal_message_agent` enforce **monotonic privilege attenuation** (`child_permissions ⊆ parent_permissions`). A `Plan` (read-only) or `Cross-Review` agent cannot spawn a writing child (`Auto-Workspace` / `YOLO`), widen command allowlists, access plugins disabled on the parent, or write to `global` memory.

### 7.4 ACP Server Mode
Running `zeal acp-serve` exposes Zeal's native Rust agent as a standard **ACP Server** over JSON-RPC `stdio`, allowing editors like **Zed** or **JetBrains** (or other orchestrators) to drive your Rust agent natively.

---

## 8. Safety, Permissions, Hooks & OS Sandboxing

### 8.1 Unified Permission Broker & Workspace Trust
All tool calls—whether from the Native Rust agent, an MCP server, or an external CLI/ACP agent—route through a single policy engine before reaching the UI:

| Mode | In-Workspace Reads / Search *(non-protected)* | Protected / Out-of-Workspace Reads | File Edits (In Workspace) | Control-File Edits (`.git/`, `.zeal/`, etc.) | Shell Commands | External / Destructive Actions |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **Plan** | Auto-allow | Ask user (or Denied for secrets) | Denied (strict read-only) | Denied | Denied | Denied |
| **Supervised** | Auto-allow | Ask user | Ask user | Ask user | Ask user | Ask user |
| **Auto-Workspace** | Auto-allow | Ask user | Auto-allow (inside workspace/worktree) | **Ask user (immutable by default)** | Allowlisted only; else Ask | Ask user |
| **YOLO** | Auto-allow | Ask user (for global secrets/state) | Auto-allow | **Ask user** | Auto-allow (unless denylisted) | Ask for MCP tools, unless in `mcp_allowlist`; else Auto-allow |

- **Canonical Path & Symlink/Junction Enforcement:** All filesystem reads, searches (`ripgrep`, `@file`, `tree-sitter`), and edits resolve final canonical handles (`GetFinalPathNameByHandleW` on Windows / `openat` + `canonicalize` on Unix) at access time so unprivileged Windows directory junctions (`mklink /J`) or Git symlinks inside a repo cannot escape the workspace root or suffer TOCTOU swaps.
- **Hard-Protected Control & Secret Paths:**
  - **Immutable Control Paths:** `.git/**` (including `.git/hooks` and `.git/config`), `.zeal/**` (`config.toml`, `hooks.toml`), `.claude/**`, `.codex/**`, `.agent/**`, `.agents/**`, `.gemini/**`, `.opencode/**`, `.mcp.json`, `opencode.json(c)`, and `bunfig.toml` are write-protected even in `Auto-Workspace` and `YOLO` modes so an agent cannot convert a file-edit grant into RCE by modifying hooks, MCP servers, or Git config.
  - **Protected Secret & State Globs:** `.env*`, `~/.ssh/**`, `~/.aws/**`, cloud credential stores, and `~/.local/state/zeal/**` (`zeal.db`, `shadows/`) block **both auto-reads and writes** across all modes, mitigating indirect prompt-injection exfiltration when untrusted `@github`/`@slack`/web content is in context.
- **Workspace Trust & Monotonic Project Configs (D19):**
  - Opening a new or modified repository starts in **Untrusted Workspace** state (`Plan` / safe inspection only): repo-local executable configs (`<repo>/.zeal/config.toml` LSP binary overrides, project MCP servers over `stdio` or HTTP, custom ACP binaries, `.zeal/hooks.toml` commands, `.zeal/skills/**/SKILL.md`, and external CLI configs under `.claude/settings*.json`, `.claude/commands/**/*.md`, `.claude/skills/**/SKILL.md`, `.codex/config.toml`, `.codex/hooks.json`, `.codex/rules/**`, `.mcp.json`, `opencode.json(c)`, `bunfig.toml`, and the settings, hooks, policies, commands, skills, and plugins under `.agent/`, `.agents/`, `.gemini/`, and `.opencode/`) are **inert** until the user explicitly grants Workspace Trust, pinning the SHA-256 hash of those config files (any later modification re-prompts). ACP has no option that keeps an agent from loading these files, so ACP agents do not start in a restricted workspace, or if a `.env` file of the workspace or a directory above it sets variables that choose programs or servers (the review does not show `.env`).
  - **Monotonic Policy Merge:** Project-level `.zeal/config.toml` can *tighten* permissions (add denylists, add protected globs, lower default autonomy), never *loosen* global security policy (cannot silently elevate to `Auto-Workspace`/`YOLO` or inject auto-approved shell allowlists without explicit user confirmation).
- **Authoritative for External Agents (D6):** Claude Code, Codex, and ACP agents are launched in their own "ask" permission modes, and every prompt is routed to the broker (Claude Code via `--permission-prompt-tool` → Internal MCP Bridge; Codex via `app-server` approval requests; ACP via `session/request_permission`). The broker applies the same mode table and lists, then either auto-answers or surfaces a unified approval card. Backends are never launched in their own bypass/YOLO modes by default.
- **Audit Log (with Secret Redaction):** Every decision (auto or manual) is recorded with backend, tool, redacted arguments, and rule matched. This includes queued tasks, subagents, and reviewers. `pre_tool` hooks run for them too. A subagent or reviewer that would need an answer is denied, because nobody watches it. A queued task waits for its answer without a time limit.
- **Deleted Sessions:** Deleting a session first stops its turn, subagents, and task. It removes the conversation, checkpoints, reviews, and handoffs. The audit log, usage, and activity counters stay. Its worktrees are removed if they hold no work of their own; the others stay on disk and in the list that worktree cleanup shows. An empty row in `sessions` with `deleted_at` keeps these references valid.

### 8.2 Deterministic Lifecycle Hooks
Configured in `.zeal/hooks.toml` (active only in **Trusted Workspaces** with hash-pinned approval) or `~/.config/zeal/hooks.toml`:
- `pre_tool`: Inspect or block a tool call before execution (e.g., block `git push --force` or edits to locked files).
- `post_edit`: Triggered after file modifications (e.g., auto-run `cargo fmt`, `prettier`, or fast linters).
- `pre_merge`: Run checks before merging an agent's Git worktree into the main workspace.
- `on_stop`: **Verification gate**—run a configured command (e.g., `cargo check` or unit tests); if it fails, feed the failure back into the agent loop so it cannot declare the task complete until green.

### 8.3 OS-Level Process-Tree Sandboxing (Baseline in Phase 3, Hardened in Phase 5)
Cross-platform `SandboxRunner` abstraction wrapping **both** native PTY shell commands **and** external CLI backend / `stdio` MCP server process trees (D20), closing the gap where regex command allowlists or cooperative external CLI prompts could be bypassed:

> **Status (Phase 5B, [design](superpowers/specs/2026-12-26-phase-5b-design.md)):** Shells, external agents, `stdio` MCP servers, and the `verification_gate` of queued tasks are covered; lifecycle hooks and language servers are not. Built: a network allowlist (`[sandbox] network_allowlist`) that the OS enforces by leaving Zeal's proxy as the only way out, a Linux system call filter, and an **experimental** Windows AppContainer as an explicit choice (`app_container = true`; combinations with external agents are unverified). By default Windows limits processes and memory via Job Objects, but does **not** limit file writes or network access. macOS uses Seatbelt and Linux uses `bwrap` if it is installed; in a linked worktree, Git needs its main repository in `extra_writable_roots`. A limit that cannot be enforced is refused with actionable remediation guidance, and `zeal health`, the TUI, and the GUI settings show what can be enforced. Not built: Landlock, Restricted Tokens and firewall rules.
>
> **Known limits:** The active agent can write its own settings and hooks, `.git/hooks` of the workspace, and shared package caches, which can make programs run later outside the sandbox. An MCP server of a trusted repository has no access to the directory of the user's servers, but shares the `npx`/`uvx` caches with them. The user's own and plugin servers share one directory and are not separated from each other. Reads are open except for the state directory, the temporary directories of other sessions, the files of the user's MCP servers, `~/.ssh`, `~/.aws`, and `~/.gnupg`. ACP agents share access to each other's state. On macOS, `~/.claude.json` is not writable if it is a link. A cache or agent directory from an environment variable is ignored if its path contains `..` or a link that a sandboxed process could have made. The network list does not cover hooks, language servers or the requests of Zeal itself; the proxy sees host names, not content, so domain fronting and forwarding by an allowed host are possible. Processes that run when a list is first set keep an open network until they end. Windows AppContainer is **experimental**: on Windows 10, Git and Git Bash do not work in one (no `NUL` device), the interactive terminal and `read_only` mode are refused, and all AppContainer + external-agent combinations are unverified. On Linux, programs cannot open Unix sockets while the network is limited (no Docker, `ssh-agent` or D-Bus). On macOS a limited network holds back direct connections; other programs and system services may still connect on request, although the common ways are blocked. CI runs the workspace tests on Ubuntu and macOS as well as Windows.

- **Windows:** Job Objects (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` + process/memory quotas). On request (experimental), an AppContainer without network capability, with file access by one capability per granted folder and a named pipe to the proxy.
- **macOS:** Seatbelt (`sandbox-exec` profile restricting write paths to workspace/worktree + temp dirs, blocking protected home-dir credential paths, and allowing only the ports of the proxy when a list is set).
- **Linux:** `bubblewrap` mount and network namespaces, a `seccomp` deny list, a rule against Unix sockets while the network is limited, and `zeal sandbox-exec` inside the namespace to relay to the proxy socket.
- **Child-Process Credential Isolation:** All spawned subprocesses remove `ZEAL_*` control variables (case-insensitively) and preserve non-Unicode `OsString` keys/values. Ordinary tool subprocesses—agent shell commands, integrated terminals, lifecycle hooks, `verification_gate` commands, language servers, and the browser host—also strip known provider API credentials (`ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN`, `OPENAI_API_KEY`, `GEMINI_API_KEY`, `GOOGLE_API_KEY`, `GOOGLE_GENAI_API_KEY`, `OPENROUTER_API_KEY`, `AZURE_OPENAI_API_KEY`, `XAI_API_KEY`, `MISTRAL_API_KEY`, `DEEPSEEK_API_KEY`, `GROQ_API_KEY`) by default. Intentional credential inheritance is scoped to callers that require it:
  - **Native agent:** reads its configured provider key directly inside the Zeal process via OS Keychain or the daemon/CLI environment (`ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `GEMINI_API_KEY`); child tools never receive it.
  - **Claude Code CLI:** inherits only `ANTHROPIC_API_KEY` and `ANTHROPIC_AUTH_TOKEN` (other known provider keys and `ZEAL_*` are stripped).
  - **Codex CLI:** inherits only `OPENAI_API_KEY` and `AZURE_OPENAI_API_KEY`.
  - **ACP agents:** the `gemini` preset inherits only `GEMINI_API_KEY`, `GOOGLE_API_KEY`, and `GOOGLE_GENAI_API_KEY`; multi-provider and custom ACP agents (`opencode`, `agy`, custom) inherit known provider keys and apply explicit `config.env` overrides (still stripping `ZEAL_*` and `NoDefaultCurrentDirectoryInExePath`).
  - **MCP `stdio` servers:** strip `ZEAL_*`, known provider keys, and variables matching `TOKEN`, `SECRET`, `PASSWORD`, or `_KEY` from the ambient environment; only explicitly configured `env` and `env_from` values are passed through. Project MCP servers may not reference `ZEAL_*` or known provider credential names in `env_from`.

---

## 9. Frontend Specifications

### 9.1 GPUI Desktop App (`zeal-gui`)
Built in pure Rust with `gpui` for 120fps scrolling, instant startup, and native GPU-accelerated rendering—featuring a calm, softly rounded inset 3-pane shell, built-in Light & Dark theme presets (**Default**, **Catppuccin** Mocha/Latte, **Everforest** Dark/Light, **Gruvbox Material** Dark/Light, **One Dark Pro / One Light**, **Tokyo Night / Day**, **Nord**, **Rosé Pine / Dawn**, **Solarized**), a **Solid** or real Windows 11 DWM Acrylic **Frosted Glass** (`WindowBackgroundAppearance::Blurred`) window surface, and a live **Window Opacity** slider (`35%–100%`).

#### Top Chrome & Collapsible 3-Pane Mission Control
- **Minimal Top Titlebar:**
  - **Left:** `[Left Pane Toggle]` · `←` `→` thread history navigation · `🔍` **Search / Command Palette** (`Ctrl/Cmd+K`) · breadcrumb `project / session title` (double-click to rename inline).
  - **Right:** `[Right Pane Toggle]` + integrated OS window controls on Windows/Linux.
- **Left Sidebar:** Project folders with `+` new-chat button, `...` project menu (pin/unpin, rename, copy name, show in File Explorer, delete with confirmation), smooth animated expand/collapse, sticky drag-to-reorder, indented nested chats with right-click / `...` menus (Rename, Pin, Archive, Add/Move to project, Delete), background tasks/subagents, and Settings footer.
- **Multi-Tab Right Pane:** Supports multiple independent tabs for **Terminal** (isolated daemon PTYs per tab), **Side Chat** (centered launchpad/chat layout with file attachments and shared Model Selector), **Files** (dedicated split-pane expandable file tree on the left with clamped drag-resize splitter + IDE syntax-highlighted code viewer on the right with `@path:start-end` line mentions), and **Review** (Diffs & Worktrees with hunk selection and inline cross-review findings), plus **History** (Checkpoints).
- **Minimalist Focus Mode:** Both Left and Right panes slide out smoothly on demand (`Ctrl+Shift+F`); with both collapsed, the app defaults to an ultra-clean centered reading/composer canvas.

```text
┌───────────────────┬───────────────────────────────────────┬─────────────────────────────────┐
│  LEFT PANE        │  [◧] ← → + 🔍 Session Title repo@host │                       [◨]       │
│  (Slide-in)       ├───────────────────────────────────────┼─────────────────────────────────┤
│  • Workspaces     │  Centered Reading Column (~720px)     │  RIGHT PANE (Slide-in)          │
│  • Threads        │   • User Pill Bubble (right-aligned)  │  Tabs:                          │
│  • Active Tasks   │   • Collapsible Activity Tree         │  [Side Chat] [Diffs] [Files]    │
│    & Subagents    │     > Ran 1 cmd · read 5 files        │  [Worktrees] [Checkpoints]      │
│  • Provider / ACP │   • Smooth 120fps Streaming Markdown  │  [Terminal] [Browser (Ph. 5)]   │
│    Health Badges  │   • Inline Permission Approval Cards  │                                 │
│  • Settings ⚙     │   • Task Queue · Subagents View       │  • Side Chat (Quick Ask + Pin)  │
│                   │  ───────────────────────────────────  │  • Split/Hunk Diff Review       │
│                   │  [ Do anything...   ✦ Model · High ·  │  • File Tree & Code Viewer      │
│                   │                     200K  📎  (●)   ] │  • Checkpoints & Embedded PTY   │
│                   │  📁 Local checkout   ⎇ main      ◔    │  • Browser Live View (Phase 5)  │
└───────────────────┴───────────────────────────────────────┴─────────────────────────────────┘
```

#### Centered Initial New-Chat State (Zero-Clutter Launch)
When starting a fresh session (before the first message is sent), the center canvas presents a vertically & horizontally centered launchpad (`max-width: ~720px`):
```text
                    📁 zeal  @ personal-metal
        ┌───────────────────────────────────────────────────┐
        │ Do anything...         ✦ Model · High · 200K 📎 ⬆ │
        └───────────────────────────────────────────────────┘
          📁 Local checkout   ⎇ main                    ◔
```
- **Workspace & Device Header:** Shows the active folder/repo name alongside the dimmed host device slug (`@ <hostname>`, extensible to remote daemon/SSH hosts later).
- **Inline Composer Controls:** `@` mention autocomplete (`@files`, `@plugins`), `/` slash commands, inline **Provider + Model + Reasoning Mode + Context Window** selector pill (e.g., `Claude Opus · High · 200K` or an ACP backend badge), attachment clip, and circular Send/Stop button.
- **Subtle Composer Footer Strip:**
  - **Checkout Mode Selector:** `Local checkout` vs. `Worktree` (auto-creates an isolated Git worktree if chosen).
  - **Git Branch Selector:** Displays the active branch (`main`) with quick branch switching.
  - **Context Window Gauge Ring (`◔`):** Compact radial ring showing live context utilization (hover for token breakdown, click to `/compact`).
- **Smooth Dock Transition:** Submitting the first prompt smoothly animates the composer down to the bottom of the center column while transitioning the canvas into the live conversation stream.

#### Signature Streaming Text & Collapsible Tool Activity Tree
- **120fps Incremental Streaming Reveal:**
  - Tokens stream into a clean, generous reading column with live incremental Markdown parsing (headings, bold lead-ins, accent-colored numbered lists, inline code, syntax-highlighted code blocks) so formatting settles in real time with zero layout jitter.
  - Newly arrived trailing text runs use a subtle per-span GPU alpha reveal (~120–180ms ease-in) so the stream feels fluid and calm rather than choppy line jumps.
  - A subtle live status indicator (`✦ Thinking... 5s` / `Pondering... 10s`) sits beneath active output with an elapsed timer and disappears cleanly upon completion.
- **Auto-Folding Activity Tree (Tool Grouping):**
  - While tools execute, they stream live inside a hairline tree-indented group (`├` / `└`) with a dynamic summary header (e.g., `v Ran 1 command · read 5 files · searched 1 time`):
    - **`Read` rows:** Soft pill badge with language/file-type icon (`composer.rs`, `shell.rs`)—clickable to open directly in the Right Pane File Viewer.
    - **`Search` rows:** Magnifying glass + query pattern & scope.
    - **`Run` rows:** Terminal icon + exact command (expandable to inspect live output).
    - **`Plugin` / `Browser` / `Subagent` rows:** Uniformly styled pills for `@figma`, `@github`, CDP actions, and delegated ACP subagents.
  - **Auto-Fold on Response:** As soon as the agent finishes its tool batch and begins writing its answer, the tree **automatically collapses** into a single crisp disclosure row (`> Ran 1 command · read 5 files · searched 1 time`), keeping the conversation spotless while staying one click away to inspect.

- **Keyboard-First Command Palette (`Ctrl/Cmd+K`):** Quick-switch sessions, open Side Chat with selected text, open a URL in the Browser tab, spawn an ACP agent, toggle autonomy mode, rewind a checkpoint, open Settings (`Ctrl/Cmd+,`), or jump to any file/diff.

### 9.2 Interactive TUI (`zeal-tui`) & Headless CLI (`zeal-cli`)
- **Daily-Driver TUI (`ratatui`) — the Phase 1 product and the project's wedge (D2):**
  - Target budgets: fast attach to a running daemon (sub-100ms), input latency under one frame, flicker-free streaming on Windows Terminal / ConPTY.
  - Full functional parity with the core workflows: streaming chat, syntax-highlighted diffs, Side Chat split/popup, inline permission prompts, task queue/subagent status drawer, rate-limit countdowns, checkpoint rewind, Settings screen, and Vim-style navigation (`j/k`, `Ctrl+d/u`, leader keys).
  - Connects to the same `zeal-daemon` so you can watch or steer an agent you kicked off in GPUI (and vice versa).
- **Headless CLI Mode:**
  - `zeal run "fix failing tests in crate X" --agent native --mode auto-workspace --json`
  - Supports piping stdin (`git diff | zeal run "review this"`), exit codes tied to verification gates, and scriptable automation.
  - Background queue: `zeal queue add "..." --agent codex --isolation worktree --mode auto-workspace`, `zeal queue ls`, `zeal queue cancel <id>`.

---

## 10. Settings & Skills Manager Architecture

Settings are accessible via `Ctrl/Cmd+,` (GPUI full settings view or TUI settings modal), persisted cleanly to `~/.config/zeal/config.toml` (global) and `<repo>/.zeal/config.toml` (project overrides), with **instant hot-reload** broadcast from `zeal-daemon` to all attached clients.

> **Status (Phase 4C):** Only the global `config.toml` is edited here. Settings that are read at start (such as `logging.level` and `daemon.*`) are named as needing a restart. Hooks are shown but edited in `hooks.toml`. Each keybinding preset has its own shortcuts in the desktop app and movement keys in both clients; single shortcuts of the desktop app can be changed. Usage is copied to the clipboard as CSV or JSON. Session export, retention limits, and a visual hook editor come later.

### 10.1 Settings Sections

| Section | What You Can Configure & Inspect |
| :--- | :--- |
| **1. Profile & Activity** | Personal developer activity dashboard: **GitHub-style 90-day daily token heatmap**, total token breakdown per agent backend & per model, and lifetime/90-day counters for **Skill calls**, **Subagent calls**, and **MCP calls** (detailed in §10.4 below). |
| **2. General** | Startup behavior (auto-spawn daemon, restore last workspace, idle shutdown timeout), default shell, default new-session workspace behavior, diff style (split vs. unified), diagnostics/log level. |
| **3. Appearance & Themes** | **Mode:** Light / Dark / System. **Theme Presets:** Built-in Light & Dark palettes (Default, Catppuccin Mocha/Latte, Everforest Dark/Light, Gruvbox Material Dark/Light, One Dark Pro / One Light, Tokyo Night / Day, Nord, Rosé Pine / Dawn, Solarized) via a compact floating preset dropdown. **Window Surface:** Solid (default) vs. **Frosted Glass** (real Windows 11 DWM Acrylic / OS vibrancy blur via `WindowBackgroundAppearance::Blurred`) + interactive **Window Opacity** slider (`35%–100%`). Plus circular accent color swatches, UI & monospace font sizes, UI density (Compact / Comfortable), and reduced-motion toggle. |
| **4. Notifications & Sounds** | Native OS notifications (`notify-rust`) per trigger: agent finished, permission requested, queued task finished/parked, cross-review completed, verification gate failed, rate-limit hit; optional subtle audio chimes; focus-aware suppression (mute when window is active); Do Not Disturb schedule. *(Built: finished and failed background tasks, and permission requests of tasks and chats. The other triggers, sounds, focus-aware suppression, and the schedule are postponed.)* |
| **5. Models & Providers** | API key management backed by **OS Keychain** (`keyring` crate—never written in plaintext to `config.toml`), default model per role (**Main Agent**, **Side Chat / Quick Ask**, **Compaction / Summarizer**, **Commit Messages**), reasoning effort defaults, prompt caching toggle, custom base URLs / proxy settings. |
| **6. Agents & Subscriptions** | Enable/disable backends (Claude Code & Codex via Rust adapters with binary path + verified-version check; Gemini CLI, OpenCode & custom via ACP), rate-limit fallback order, default cross-review provider, task queue concurrency, register custom ACP binaries (`command`, `args`, `env`), live auth & health check button, subscription rate-limit status, default isolation mode (Shared vs. Worktree), default delegation preferences. *(Built: a switch for each provider and ACP agent that takes it out of new chats and automatic work, `[providers] disabled`.)* |
| **7. Skills Hub (Manager)** | Full visual manager for installed skills (detailed in §10.2 below). |
| **8. Plugins & Connections** | Connect external accounts (Figma, Google Workspace, GitHub, Linear, Notion, Slack, etc.), manage OAuth/multi-account labels, configure `@` mention providers, and install/toggle plugin bundles (detailed in §10.3 below). |
| **9. MCP Servers** | Add/edit/remove custom external MCP servers (`stdio` or Streamable HTTP), live connection indicator, inspect every tool/resource each server exposes, per-tool auto-approve vs. ask overrides, toggle which capabilities are exposed on the **Internal MCP Bridge**. |
| **10. Permissions, Safety & Sandbox** | Default autonomy mode (`Plan` / `Supervised` / `Auto-Workspace` / `YOLO`), visual editor for global & project command allowlists/denylists, protected file globs (`.env*`, `~/.ssh/**`), OS sandbox policy (restrict writes to workspace, toggle shell network access), recent permission audit log. |
| **11. Hooks & Verification Gates** | Visual editor for `pre_tool`, `post_edit`, `pre_merge`, and `on_stop` hooks—enable/disable switches, timeout settings, "Test Hook" button, and live stdout/stderr history from recent runs. |
| **12. Context, Memory & LSP** | Auto-compaction trigger threshold (e.g., 80% context window), default auto-pinned files/rules, `AGENTS.md`/`CLAUDE.md` discovery toggle, **Memory Browser** (search, edit, delete persistent global & workspace facts), LSP language server paths & diagnostic wait timeout. |
| **13. Browser & Preview** *(Phase 5)* | Detected Chromium/Chrome/Edge/Brave binary selector, default viewport preset (Desktop/Mobile), headless vs. interactive mode, link target, search engine, new-tab page, default zoom, allowed/blocked origin rules, auto-attach console errors toggle, clear ephemeral browser profile cache. |
| **14. Usage, Quotas & Billing** | Cost & budget controls: soft spend alerts & daily/monthly caps, prompt-cache hit rate & dollars saved, per-workspace cost export (CSV/JSON), and external ACP CLI rate-limit activity log. *(Spend alerts and daily or monthly caps are postponed: no setting and no check exist.)* |
| **15. Keybindings & Shortcuts** | Preset selector (Standard, Vim-first, Emacs-friendly), searchable shortcut table covering both GPUI and TUI (pane toggles, Side Chat, Command Palette, approvals, checkpoint rewind), custom binding overrides with conflict detection. *(Phase 5C: preset from `config.toml`, the shortcuts and movement keys of the active preset, and conflicts are shown; search and TUI bindings are not.)* |
| **16. Data, Storage & Backup** | Disk usage breakdown (SQLite DB, shadow Git repos, active worktrees, browser cache), shadow checkpoint retention policy (max days / max GB), one-click orphan worktree cleanup, export/import settings & session transcripts (JSON/Markdown). |
| **17. About & Updates** | Version, channel, build metadata and install source of this build, a copyable summary without paths, release notes, the update-check setting (Off or Stable) and the result of the last signed check. Installation stays with `zeal update` or the package manager. |

### 10.2 Skills Hub (Built into Settings & Command Palette)
A dedicated **Skills Hub** that makes managing reusable agent workflows effortless and interoperable across tools:
- **Multi-Source Discovery:** Automatically indexes skills from:
  - Global Zeal skills (`~/.config/zeal/skills/*/SKILL.md`)
  - Project skills (`<repo>/.zeal/skills/*/SKILL.md`)
  - Interoperable directories (`.agents/skills/`, `.claude/skills/`, custom paths) so existing skills work immediately with zero migration.
- **Precedence:** If several skills share a name, the global one wins, then the plugin's, then the project's, so a repository cannot replace a user's skill. Project skills load only in a trusted workspace.
- **Rich Inspection & Editing:**
  - Card/list view showing skill name, scope badge (`Global` / `Project` / `External`), trigger description, estimated token footprint, and enabled/disabled switch (global or per-workspace).
  - Built-in split **SKILL.md viewer/editor** with YAML frontmatter validation and live preview of bundled scripts/references.
- **Install, Create & Share:**
  - **"New Skill" wizard** generating a clean `SKILL.md` scaffold.
  - **Import from Git URL or Local Folder** (clones/copies and pins version/commit with one-click update check).
- **Session Telemetry:** Shows which skills were actually triggered and loaded inside any session, helping you prune noisy skills and tune trigger descriptions.

### 10.3 Plugins, Connections & `@` Mentionable Context (`zeal-plugins`)
A unified **Plugins & Connections** system lets users connect external services once and pull them straight into any chat—both **Main Chat** and **Side Chat**—using `@` mentions.

> **Status (Phase 2B-3 / #21):** Plugins are read only from `<config_dir>/plugins/<id>/plugin.toml`, never from a repository, because a plugin mention runs without a prompt. A repository can define plain MCP servers, which need trust. The built-in GitHub preset is off by default and uses GitHub's server in read-only mode with a stored token. The desktop **Plugins & Connections** popup (`GetConnections`, `CheckConnectionSetup`, `UpdateConnection`) provides inert pre-chat discovery, prerequisite rechecks, and revision-checked connect/disconnect/removal flows, while Settings shows linked global entries only. OAuth, multiple accounts, live search, Git installs, and other presets follow later.
>
> **GitHub Review & PR Management (#116, V2):** Core adds an isolated GitHub.com REST client (`zeal-core/src/github.rs` + `engine/pull_requests.rs`) separate from the read-only MCP preset. Read and write credentials use distinct OS keychain service entries, reject token reuse, require matching verified GitHub logins, and scope writes to explicitly granted repositories. Private details, job log excerpts (unauthenticated allowlisted redirects, bounded and sanitized), feedback previews, drafts, and single-use 60-second mutation previews are returned strictly to the authenticated requester and never persisted to SQLite, replayed, or exposed to agent tools. Ambiguous mutations surface `OutcomeUnknown` with explicit read-only reconciliation before any retry.

#### How a Plugin Works
> **Decision (D10):** A plugin is an **MCP server + `@`-mention provider + optional skills/commands**. There are no bespoke native Rust API connectors in v1; they remain on the backburner for services where MCP proves inadequate.

Each plugin is defined by a lightweight `plugin.toml` bundle (built-in preset or user-installed from a Git URL / local path) combining up to 4 capabilities:
1. **Authentication & Multi-Account Support:** Implements **MCP's standard OAuth 2.1 / PKCE client flow** (localhost loopback `127.0.0.1`) for remote Streamable HTTP MCP servers—plus PAT/API key support for `stdio` MCP servers—persisted securely in the **OS Keychain** (`keyring`). One standard auth implementation covers GitHub, Linear, Figma, Sentry, Notion, etc., with multi-account labels (e.g., `work`, `personal`).
2. **Tool & Resource Backend:** Backed by a managed MCP server (`stdio` / Streamable HTTP, using MCP's OAuth flow for remote servers), automatically governed by the Unified Permission Broker (e.g., default **Read-Only** vs. **Ask Before Write** when posting a Slack message or creating a PR).
3. **`@` Mention Provider (Live Composer Autocomplete):**
   - Typing `@` in the GPUI or TUI composer opens a unified picker showing local context (`@file`, `@folder`, `@symbol`, `@git-diff`) **alongside every connected plugin**.
   - Selecting a plugin (e.g., `@figma`, `@github`, `@gdrive`, `@linear`) switches into live fuzzy search against that service (e.g., `@github:pr/142`, `@figma:Checkout-Modal`, `@gdrive:Architecture-Doc`, `@linear:ENG-204`).
   - Picking an item attaches a compact, structured context pill to the prompt (fetched & bounded in tokens, or passed as an addressable URI so the agent can drill deeper via tools).
   - You can also `@mention` a plugin broadly (e.g., `"@figma turn this frame into GPUI components and open a draft @github PR"`) to explicitly activate that plugin's tools and skills for the turn.
4. **Optional Bundled Skills & Slash Commands:** A plugin can ship its own `SKILL.md` best practices and `/commands`, and users can toggle whether external ACP agents (Claude Code, Codex, Gemini CLI) can access that plugin through the **Internal MCP Bridge**.

#### Curated Starter Catalog (MCP-Backed Presets)
Each entry is a preset `plugin.toml` pointing at the vendor's official MCP server where one exists (remote Streamable HTTP with OAuth preferred, otherwise `stdio`), plus a mention provider. Entries without a solid official MCP server are lower priority.

| Category | Plugin | `@` Mention(s) | What It Pulls & Does in Chat |
| :--- | :--- | :--- | :--- |
| **Code & Issues** | **GitHub** | `@github` | Search/attach PRs, issues, review comments, CI workflow logs; create branches, PRs, and reviews. |
| **Code & Issues** | **Linear** | `@linear` | Attach issues, cycles, and project specs (`@linear:ENG-123`); update statuses and post progress comments. |
| **Code & Issues** | **Jira** | `@jira` | Pull ticket descriptions, acceptance criteria, and sprint context; transition issues and log comments. |
| **Design & Docs** | **Figma** | `@figma` | Pull design files, frames/nodes, layout/CSS tokens, and visual snapshots for pixel-accurate UI builds. |
| **Design & Docs** | **Google Workspace** | `@gdrive`, `@gdocs`, `@gsheets`, `@gmail`, `@gcal` | Single Google OAuth connection with per-app toggles: search Drive files, read Docs/Sheets specs, pull email threads, check Calendar context. |
| **Design & Docs** | **Notion** | `@notion` | Search and attach wiki pages, product specs, and database rows; append or update engineering docs. |
| **Communication** | **Slack** | `@slack` | Pull channel discussions, bug report threads, and pasted stack traces; draft/send status updates (approval-gated). |
| **Communication** | **Discord** | `@discord` | Pull dev server threads, community bug reports, and release channels. |
| **Cloud & Infra** | **Vercel** | `@vercel` | Inspect deployments, build/runtime error logs, preview URLs, and project environment configs. |
| **Cloud & Infra** | **Cloudflare** | `@cloudflare` | Inspect Workers, Pages, D1/KV/R2 bindings, and live deployment logs. |
| **Databases** | **Supabase** | `@supabase` | Inspect Postgres schemas, RLS policies, migrations, Edge Functions, and query/error logs. |
| **Observability** | **Sentry** | `@sentry` | Attach live error groups, full stack traces, breadcrumbs, and release regressions directly to debug prompts. |

### 10.4 Profile & Activity Heatmap (Local-First Developer Stats)
Lives as the top **Profile** section inside Settings (100% locally computed from SQLite—nothing leaves your machine) and renders natively in both GPUI and the `ratatui` TUI:

```text
  Tokens Used — Last 90 Days (14.8M total · 19-day streak)
  Mon  ░ ▒ ▓ █ ▒ ░ ▓ █ █ ▒ ▓ ▓ █
  Wed  ▒ ▓ █ ▓ ░ ▒ █ █ ▓ ▒ ░ █ █       Less ░ ▒ ▓ █ More
  Fri  ░ ▒ ▒ ▓ ▒ ▓ █ ▓ ▒ ▓ █ ▓ ▒

  ┌──────────────────┐  ┌──────────────────┐  ┌──────────────────┐
  │  Skill Calls     │  │  Subagent Calls  │  │  MCP Tool Calls  │
  │     342          │  │      189         │  │     1,204        │
  └──────────────────┘  └──────────────────┘  └──────────────────┘
```

- **GitHub-Style 90-Day Token Contribution Heatmap:**
  - A 7×13 calendar grid (Mon–Sun rows across the past 90 days) colored in 5 intensity levels (adaptive to your active Light/Dark accent theme).
  - Hovering any square shows a crisp tooltip with **date, total tokens (input / cached / output), top agent/model used, and session count**; clicking a day filters the breakdown below to that day.
- **Total Token Usage by Agent & Model:**
  - Toggleable **By Agent Backend** (Native Rust Agent, Claude Code, Codex CLI, Gemini CLI, OpenCode, custom ACP) and **By Model** (`claude-opus`, `gpt-5`, `gemini-pro`, etc.) with horizontal proportion bars, exact token totals, cache hit %, and time-range filter (`7d` / `30d` / `90d` / `All Time`).
  - **Graceful ACP Fallback:** Native providers, Claude Code (`stream-json`), and Codex (`app-server`) report exact token counts; for generic ACP backends that omit token usage, the ledger records `turn_count` (and marks tokens as nullable/estimated) so activity still appears cleanly on the 90-day heatmap.
- **Zeal Invocation Counters (with Drill-Downs):**
  - **Skill Calls:** Total skill activations + top most-used skills.
  - **Subagent Calls:** Total delegated subagent spawns & queued tasks + breakdown by target backend.
  - **MCP Calls:** Total MCP tool invocations + breakdown across external MCP servers, connected Plugins (`@figma`, `@github`, etc.), and the Internal MCP Bridge.

---

## 11. Configuration & Data Model

### 11.1 Configuration Hierarchy
1. Global: `~/.config/zeal/config.toml` (providers, ACP registry presets, global hooks, UI theme/keybinds, global allowlists, browser & notification prefs)
2. Project: `<repo>/.zeal/config.toml` (monotonic safety rules; executable fields such as project LSP overrides, verification gates/hooks, and project `stdio` MCP servers require hash-pinned **Workspace Trust**)
3. Secrets: OS Keychain via `keyring` (API keys, MCP auth tokens, UI control token fallback); `zeal.db` stored with `0600`/per-user SID file ACLs and automatic high-entropy token/secret-pattern scrubbing on persisted `events` and `permission_audit.args_json` Answer and thinking text is scrubbed as a stream, so a key split over two events is found too. Text that the user types is stored as typed: it is needed to resume and rewind a conversation.
4. Instructions & Skills: `AGENTS.md`, `CLAUDE.md`, `.zeal/skills/*/SKILL.md`, `.agents/skills/*/SKILL.md`

### 11.2 SQLite Schema Overview (`zeal.db`)
- `workspaces` (`id`, `root_path`, `shadow_repo_path`, `trusted`, `trusted_config_sha256`, `trusted_at`, `created_at`)
- `sessions` (`id`, `workspace_id`, `title`, `autonomy_mode`, `active_backend`, `pinned_context_json`, `created_at`, `deleted_at` *(set for a deleted session, whose row is empty)*)
- `events` (`session_id`, `seq`, `agent_id`, `event_type`, `payload_json`, `superseded_by_checkpoint_id`, `created_at`)
- Side Chat has no table of its own: questions, answers, and promotions are rows in `events`, so rewind covers them.
- `checkpoints` (`id`, `session_id`, `turn_seq`, `shadow_commit_oid`, `summary`, `created_at`)
- `session_pull_discovery` (`session_id`, `enabled`, `updated_at`) and `repo_pull_discovery` (`owner`, `repo`, `enabled`, `updated_at`; schema 16). Branch discovery of a chat: a repository set to off wins, then the choice of the chat, then a repository set to on.
- `agents` (`id`, `session_id`, `parent_agent_id`, `backend_type`, `model`, `acp_agent`, `external_session_id`, `cli_version`, `worktree_path`, `branch_name`, `status`, `rate_limited_until`)
- `tasks` (`id`, `workspace_id`, `prompt`, `backend`, `isolation`, `autonomy_mode`, `verification_gate`, `status` [`queued` | `running` | `parked` | `done` | `failed` | `cancelled`], `session_id`, `created_at`, `finished_at`)
- `handoffs` (`id`, `session_id`, `from_agent_id`, `to_agent_id`, `reason`, `summary_md`, `created_at`)
- `cross_reviews` (`id`, `session_id`, `author_agent_id`, `reviewer_backend`, `diff_ref`, `findings_json`, `status`, `created_at`)
- `permission_audit` (`id`, `session_id`, `agent_id`, `tool`, `args_json`, `decision`, `rule_matched`, `decided_by`, `created_at`)
- `memories` (`rowid`, `id`, `scope`, `workspace_key`, `content`, `provenance` [`user` | `verified_turn` | `external_tainted`], `approved_at`, `source_session_id`, `created_at`, `updated_at`) + `memories_fts` (FTS5 virtual table)
- `usage_ledger` (`id`, `session_id`, `workspace_id`, `agent_backend`, `provider`, `model`, `input_tokens` *(nullable)*, `cached_tokens` *(nullable)*, `output_tokens` *(nullable)*, `cost_micros` *(nullable)*, `turn_count`, `incomplete`, `created_at`)
- `activity_events` (`id`, `session_id`, `workspace_id`, `kind` [`skill_call` | `subagent_call` | `mcp_call`], `target_name`, `agent_backend`, `day_bucket`, `created_at`)
- `skills_state` (`skill_id`, `scope`, `workspace_id`, `source_path`, `enabled`, `last_triggered_at`)
- `plugin_connections` (`plugin_id`, `account_id`, `label`, `auth_kind`, `scopes_json`, `permission_level`, `expose_to_external_agents`, `enabled`, `last_synced_at`)

---

## 12. Phased Implementation Roadmap

> Every phase must leave the TUI usable as a daily driver (D2). The current CI workflow runs on Windows. macOS and Linux coverage remains a design goal.

CI runs formatting and Clippy alongside the full workspace test suite.
Four parallel jobs build and test the frontend, the slow engine suites, the rest
of the backend and the remaining crates.
Each runs up to four executables at once and checks doctests with Cargo.
Markdown-only PRs in the documented paths use the docs-only check. See the
[testing guidelines](../AGENTS.md#6-testing--verification) for test placement.

### Phase 0 — Workspace Skeleton & Daemon IPC
- Set up the Cargo workspace (`zeal-protocol`, `zeal-core` stub, `zeal-daemon`, `zeal-cli`, `zeal-tui` stub).
- Cross-platform local IPC (Windows named pipe with `FILE_FLAG_FIRST_PIPE_INSTANCE` + user-SID DACL first, `0600` Unix socket second) with auto-spawn daemon, `Hello` version + **UI control-token & peer-PID ancestry handshake (D18)**, and typed `ClientCommand` / `ServerEvent` streaming.
- `--no-daemon` in-process transport implementing the same protocol.
- SQLite event store (`0600`/user-SID ACLs, `seq` replay on attach) + basic `config.toml` loader + `tracing` logs.
- **Exit Criteria:** Two TUI clients attach to the same daemon session and mirror a live echo session in lockstep; unauthenticated or child-descendant processes attempting privileged `ClientCommand`s are rejected; the same flow works with `--no-daemon`.

### Phase 1A — First Daily-Driver TUI + Claude Code Adapter + Permission Broker
- `zeal-tui` daily-driver shell: streaming markdown, collapsible tool activity tree, inline permission prompts, session list, backend/model picker, status bar.
- `zeal-agents`: `AgentBackend` trait + **Claude Code adapter** (`stream-json`, session resume, `--permission-prompt-tool`, fail-closed permission handshake) with recorded-transcript contract tests.
- **Authoritative Permission Broker** (`Plan` / `Supervised` / `Auto-Workspace`), canonical path + symlink/junction checks, hard-protected `.git`/`.zeal`/secret globs, secret-redacted audit log, and minimal Internal MCP Bridge (`zeal_permission_prompt` with per-agent bearer token).
- `zeal run` headless CLI with `--json` and stdin piping.
- **Exit Criteria:** You use the TUI daily on this repo driving your Claude Code subscription, with every permission prompt flowing through the broker UI.

### Phase 1B — Native Rust Agent + Codex Adapter
- `zeal-llm` (Anthropic first, then OpenAI, Gemini) + core `zeal-tools` (file read, search/replace + diff patch edit with stale-hash protection, in-process ripgrep, ConPTY/PTY shell with scrubbed `ZEAL_*` control env vars).
- `zeal-core` native agent loop + `AGENTS.md`/`CLAUDE.md`/`SKILL.md` loader wired through the same Permission Broker.
- `zeal-agents`: **Codex adapter** (`app-server`, approvals, usage, rate-limit snapshots) with recorded-transcript contract tests.
- **Exit Criteria:** All three core backends (Native Rust Agent, Claude Code, Codex) run seamlessly as equal peers in the same TUI and headless CLI under one Permission Broker.

### Phase 2A — Safety Net
- **Workspace Trust gate (D19)** with SHA-256 pinning for repo-local `.zeal/config.toml`, `.zeal/hooks.toml`, and external CLI configuration (`.claude/**`, `.codex/**`, `.mcp.json`) + monotonic policy merging and CLI isolation while untrusted.
- Shadow Git checkpoints (per turn + pre-shell in non-sandboxed modes, excluding `.env*`/secret globs) and rewind for all backends (exact for native; filesystem restore + fresh session seeded with the remaining conversation for external CLIs).
- Lifecycle hooks (`pre_tool`, `post_edit`, `on_stop` verification gate).
- **Exit Criteria:** Untrusted repos prompt before activating project hooks; rewind works for every backend; `on_stop` gates block completion until green.

### Phase 2B — Code Intelligence & Context
- `tree-sitter` repo map & symbol search; background `LspManager` injecting diagnostics into edit results (gated on Workspace Trust for custom project LSP paths).
- Context compaction with pinned context; SQLite FTS5 memory (with `global`-write user confirmation & provenance tagging); usage ledger.
- Side Chat (fast model routing, promote-to-main).
- MCP client + plugin manifests (MCP + `@`-mention providers) + local `@file` / `@folder` / `@symbol` / `@git-*` mentions; Skills Hub backend discovery.
- **Exit Criteria:** Native agent self-corrects compiler errors via LSP on edit; untrusted repos prompt before activating project MCP servers; `@github:pr/123` attaches context via an MCP-backed plugin.

### Phase 3 — Multi-Subscription Orchestration & Baseline Process-Tree Sandboxing
- **Baseline `SandboxRunner` (D20):** filesystem write-scoping to active workspace/worktree + Job Object/process-tree containment wrapping native PTY shells, external CLI backends, and `stdio` MCP servers before unattended tasks run.
- Smart Git worktrees + hunk-by-hunk diff review and merge.
- Hierarchical delegation (native or external parent → any backend child), exposed via the Internal MCP Bridge (`zeal_spawn_agent`, `zeal_message_agent`, repo-map, LSP, memory, plugins) with **per-agent capability tokens and monotonic privilege attenuation**.
- **Background task queue** with per-task isolation/autonomy/backend, parked-on-permission behavior, and notifications.
- **Mid-session backend handoff** with generated handoff summaries.
- **Cross-agent review** (manual or as a `pre_merge` gate) with inline findings on hunks.
- **Reactive rate-limit detection & fallback routing.**
- Generic ACP adapter (Gemini CLI, OpenCode, custom) + `zeal acp-serve`.
- **Exit Criteria:** Queue three tasks across three different backends in isolated worktrees under `SandboxRunner`; one hits a rate limit and falls back automatically; each result is cross-reviewed by a different provider; you merge selected hunks from the TUI.

### Phase 4 — GPUI Desktop App
- `zeal-gui` (`gpui` + `gpui-component`) wired to the same daemon.
- Collapsible 3-pane Mission Control (Left: workspaces/threads/tasks/health; Center: streaming markdown, activity tree, inline approvals, `@` autocomplete; Right: Side Chat, Diffs, Files, Worktrees, Checkpoints, Terminal, Task Queue) + Focus Mode + Command Palette.
- Full Settings UI (all sections incl. Profile & heatmap, Skills Hub, Plugins, MCP Servers, Usage, keychain API keys, Solid / Frosted surfaces, hot-reload) with TUI settings parity.
- **Exit Criteria:** GPUI and TUI attached to the same live sessions simultaneously with full parity of core workflows on Windows.

### Phase 5 — Browser, Advanced Sandbox Network Policies & Release
- `zeal-browser` CDP automation (isolated per-workspace `--user-data-dir` over `--remote-debugging-pipe`) + screencast into the GPUI Right Pane (+ "Take Control"); `zeal_browser_*` on the Internal MCP Bridge. `wry` preview only if overlay issues are solved. *Status (5A): built, except the `wry` preview.*
- Advanced `SandboxRunner` hardening (fine-grained network allowlists/proxy gating on Windows/macOS/Linux, `seccomp`/AppContainer tightening). *Status (5B): built, see §8.3.*
- Packaging: `zeal.exe` as one file and a per-user Windows installer, built by a release workflow that stops at a signed draft. `zeal update` installs only a newer version whose Ed25519-signed manifest and SHA-256 hash are right; the daemon only checks, and only with `[updates] channel = "stable"`. Linux and macOS are built from source. See [RELEASING.md](RELEASING.md). *Status (5C): built; no release is published by the workflow on its own.*
- Performance profiling, keybinding & theme polish. *Status (5C): performance budgets, keybinding presets and readable text for every accent of the user are built.*
- *(Backburner)* Native Rust connectors for services where MCP proves inadequate; remote/SSH daemon attach; revisit swarms.

---

## 13. Risks & Open Questions

### 13.1 Key Risks
| Risk | Impact | Mitigation |
| :--- | :--- | :--- |
| **CLI protocol churn** — Claude Code `stream-json` and Codex `app-server` change frequently | Adapters break on CLI updates | Recorded-transcript contract tests, pinned "verified" CLI versions, health monitor warns on unverified versions, tolerant parsing of unknown event types. |
| **Scope** — native-agent parity *and* multi-backend orchestration *and* two frontends | Nothing reaches daily-driver quality | Strict phase exit criteria; the TUI must stay usable every phase; non-goals list (§1.2) is enforced. |
| **Native agent quality vs. vendor CLIs** (D3) | Native agent feels worse than Claude Code/Codex | Lean on harness-unique advantages (LSP-on-edit, repo map, checkpoints); benchmark against the same tasks on all backends. |
| **Subscription vs. API key economics** | Native agent costs real money per token; subscriptions only usable via CLIs | Clear cost display per turn; default heavy work to subscription-backed backends where appropriate. |
| **Permission routing gaps** — a CLI may perform actions without emitting a prompt | Broker is bypassed | Never launch CLIs in bypass modes; fail-closed permission-hook startup check; pre-shell checkpoints; worktree isolation for writers; Phase 3 baseline `SandboxRunner` wrapping the entire external CLI process tree. |
| **Prompt injection & untrusted repos** — malicious PRs, issues (`@github`), or repo configs attempt RCE or exfiltration | Secret exfiltration or silent RCE on repo open | Hash-pinned Workspace Trust before loading repo hooks/LSP/MCP; immutable `.git`/`.zeal` paths; handle-canonicalized read/write checks blocking `.env*` and out-of-workspace reads; monotonic child delegation tokens; user confirmation for `global` memory writes. |
| **Rewind fidelity for external CLIs** | Forked session lacks nuance of original context | High-quality summary generation; prefer native fork/resume where the CLI supports it. |
| **Windows specifics** — ConPTY quirks, long paths, file locking, AV scanning of worktrees | Flaky shell/worktree behavior | Windows-first CI, long-path handling, repo outside OneDrive, retry-on-lock for Git operations. |
| **GPUI maturity on Windows** | Phase 4 slips | TUI-first plan means the product is usable regardless. |

### 13.2 Open Questions (to refine next)
- **Native agent tool design:** exact tool set, edit format (search/replace vs. patch default), parallel tool execution rules, and system prompt strategy.
- **TUI layout & keymap:** pane model, how the activity tree and approvals render in a terminal, leader-key scheme.
- **Config format:** concrete `config.toml` / `plugin.toml` / `hooks.toml` schemas and project-vs-global merge rules.
- **Handoff summary polish:** exact deterministic template structure and when to invoke optional fast-model summarization.
- **Cross-review defaults:** which provider reviews which, and whether review is blocking by default.
- **Task queue concurrency:** global vs. per-backend limits, and interaction with rate-limit fallback.
