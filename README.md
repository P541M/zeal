# Zeal

[![CI](https://github.com/P541M/zeal/actions/workflows/ci.yml/badge.svg)](https://github.com/P541M/zeal/actions/workflows/ci.yml)
[![License: Apache-2.0 OR MIT](https://img.shields.io/badge/license-Apache--2.0%20OR%20MIT-blue.svg)](#license)

A fast, native Rust coding agent workspace (interactive `ratatui` TUI, headless CLI, and native `gpui` desktop app) that treats its own native Rust agent engine and subscribed CLI agents (**Claude Code**, **Codex CLI**, **Gemini CLI**, **OpenCode**, and custom ACP agents) as equal, first-class peers.

> **Status:** Early development — **Phases 0–5 built** (browser automation, network policies, packaging & release are the newest); no release is published yet.

## Why Zeal?

- **Headless Daemon, Thin Clients:** All agent loops, tool execution, Git worktree management, permissions, and session persistence live in an auto-spawned local daemon (`zeal-daemon`). Multiple TUI / GUI / CLI clients attach to the exact same live session simultaneously (with `--no-daemon` in-process mode for debugging/testing).
- **Native + Subscribed CLIs as Equal Peers:** Run the native Rust agent (direct Anthropic / OpenAI / Gemini API keys) alongside bespoke Rust adapters for Claude Code (`stream-json`) and Codex (`app-server`) plus a generic ACP adapter—all behind one `AgentBackend` trait and one event log.
- **Authoritative Safety & Isolation:** Unified Permission Broker (`Plan` / `Supervised` / `Auto-Workspace` / `YOLO`), hash-pinned Workspace Trust, shadow Git checkpoints for 1-click rewind, automatic Git worktrees for parallel writers, and process-tree sandboxing.
- **Built-in Code Intelligence:** `tree-sitter` repo maps, live LSP diagnostics injected on edit, and in-process `ripgrep` search—shared with external agents via an Internal MCP Bridge.
- **Windows-First, Cross-Platform Rust:** Built and tested on Windows first (named pipes, ConPTY, Job Objects), with macOS and Linux support. Zero Electron/Node runtime.

## Install, Update, Uninstall

Packages are made for Windows on x86_64. **Linux and macOS: build from source**
(`cargo build --release -p zeal-cli`).

**Install.** Download `zeal-<version>-setup.exe` from the
[releases page](https://github.com/P541M/zeal/releases) and run it. It installs for your
user only, without administrator rights, into `%LOCALAPPDATA%\Programs\Zeal`, adds a
Start menu entry, and can add `zeal` to your `PATH`. Windows SmartScreen may warn that the
publisher is unknown, because releases are not always code signed: check the file against
`SHA256SUMS`, then choose *More info* and *Run anyway*. Until a first release is published,
build from source.

**Update.**

```bash
zeal update --check   # is there a newer version?
zeal update           # install it
```

Zeal installs a newer release only if its signature and hash are right, and keeps the old
program if replacing it fails. If turns, tasks or terminals are running, it changes nothing
and says so; `zeal update --force` interrupts them. Open windows keep the old version until
you close them. No request is made unless you ask. To be told about new versions, set the
following in `config.toml`; Zeal then asks once a day (again after an hour if that failed)
and never installs by itself.

```toml
[updates]
channel = "stable"   # default: "off"
```

`zeal daemon stop` ends the background daemon (`--force` interrupts running work).

**Uninstall.** Use *Installed apps* in the Windows settings. Your settings, sessions and
keys stay: `.config\zeal` and `.local\state\zeal` in your user folder, and the Windows
Credential Manager. Delete them yourself if you want them gone.

## Documentation

- [Security Policy](SECURITY.md) — Private vulnerability reporting, supported versions, and trust boundaries.
- [Architecture & Feature Specification](docs/ARCHITECTURE_SPEC.md) — Full design, security model, protocol, and data schema.
- [Releasing](docs/RELEASING.md) — How releases are built, signed, tested and published.
- [Engineering Guidelines](AGENTS.md) — Crate boundaries, coding conventions, Windows-first rules, and testing standards.
- [Phase 0 Implementation Plan](docs/superpowers/plans/2026-12-23-phase-0-workspace-and-daemon-ipc.md) — Completed task-by-task plan for Phase 0.
- [Phase 1A Design](docs/superpowers/specs/2026-12-23-phase-1a-design.md) & [Phase 1A Implementation Plan](docs/superpowers/plans/2026-12-23-phase-1a-tui-broker-claude.md) — Completed design and task-by-task plan for Phase 1A.
- [Phase 1B Design](docs/superpowers/specs/2026-12-23-phase-1b-design.md) & [Phase 1B Implementation Plan](docs/superpowers/plans/2026-12-23-phase-1b-native-agent-and-codex.md) — Completed design and task-by-task plan for Phase 1B.
- [Phase 2A Design](docs/superpowers/specs/2026-12-23-phase-2a-design.md) & [Phase 2A Implementation Plan](docs/superpowers/plans/2026-12-23-phase-2a.md) — Completed design and task-by-task plan for Phase 2A.
- [Phase 2B-1 Design](docs/superpowers/specs/2026-12-23-phase-2b1-design.md) & [Phase 2B-1 Implementation Plan](docs/superpowers/plans/2026-12-23-phase-2b1.md) — Completed design and task-by-task plan for Phase 2B-1 (Code Intelligence).
- [Phase 2B-2 Design](docs/superpowers/specs/2026-12-24-phase-2b2-design.md) & [Phase 2B-2 Implementation Plan](docs/superpowers/plans/2026-12-24-phase-2b2.md) — Completed design and task-by-task plan for Phase 2B-2 (Context, Memory & Usage).
- [Phase 2B-3 Design](docs/superpowers/specs/2026-12-24-phase-2b3-design.md) & [Phase 2B-3 Implementation Plan](docs/superpowers/plans/2026-12-24-phase-2b3.md) — Completed design and task-by-task plan for Phase 2B-3 (MCP, Plugins, Mentions & Side Chat).
- [Phase 3A Design](docs/superpowers/specs/2026-12-23-phase-3a-design.md) & [Phase 3A Implementation Plan](docs/superpowers/plans/2026-12-23-phase-3a-acp-and-worktrees.md) — Completed design and task-by-task plan for Phase 3A.
- [Phase 3B Design](docs/superpowers/specs/2026-12-23-phase-3b-design.md) & [Phase 3B Implementation Plan](docs/superpowers/plans/2026-12-23-phase-3b-sandbox-handoff-ratelimit.md) — Completed design and task-by-task plan for Phase 3B.
- [Phase 3C Design](docs/superpowers/specs/2026-12-23-phase-3c-design.md) & [Phase 3C Implementation Plan](docs/superpowers/plans/2026-12-23-phase-3c-orchestration-and-queue.md) — Completed design and task-by-task plan for Phase 3C.
- [Phase 4A Design](docs/superpowers/specs/2026-12-25-phase-4a-design.md) & [Phase 4A Implementation Plan](docs/superpowers/plans/2026-12-25-phase-4a-gpui-shell-and-chat.md) — Completed design and task-by-task plan for Phase 4A.
- [Phase 4B Design](docs/superpowers/specs/2026-12-25-phase-4b-design.md) & [Phase 4B Implementation Plan](docs/superpowers/plans/2026-12-25-phase-4b-mission-control-and-palette.md) — Completed design and task-by-task plan for Phase 4B (3-pane Mission Control, Side Chat, Diffs/Worktrees, Files viewer, Checkpoints, embedded PTY terminal & Command Palette).
- [Phase 4C Design](docs/superpowers/specs/2026-12-25-phase-4c-design.md) & [Phase 4C Implementation Plan](docs/superpowers/plans/2026-12-25-phase-4c-settings-heatmap-and-skills.md) — Settings hot-reload, Profile 90-day heatmap, Skills Hub & TUI Settings/heatmap parity.
- [Model Selector & Reasoning Slider Design](docs/superpowers/specs/2026-12-26-model-selector-reasoning-slider-design.md) & [Implementation Plan](docs/superpowers/plans/2026-12-26-model-selector-reasoning-slider.md) — Unified model selector popover and animated OLED dot-matrix Reasoning Effort bar.

## Roadmap

| Phase | Focus | Status |
| :--- | :--- | :--- |
| **Phase 0** | Cargo workspace skeleton, local daemon IPC (authenticated named pipe / Unix socket), `--no-daemon`, SQLite event store | Complete |
| **Phase 1A** | Daily-driver `ratatui` TUI, authoritative Permission Broker, Claude Code adapter (`stream-json`), `zeal run` | Complete |
| **Phase 1B** | Native Rust agent (`zeal-llm` + `zeal-tools`), Codex CLI adapter (`app-server`) | Complete |
| **Phase 2A** | Workspace Trust, shadow Git checkpoints & rewind, lifecycle hooks with `on_stop` verification gates | Complete |
| **Phase 2B-1** | `tree-sitter` symbol index, ranked repo map, and LSP diagnostics on edit for the native agent | Complete |
| **Phase 2B-2** | Context compaction, pinned context, FTS5 memory, usage ledger | Complete |
| **Phase 2B-3** | MCP servers, plugins, `@` mentions, skill discovery, Side Chat | Complete |
| **Phase 3A** | Generic ACP adapter (`agy acp`, Gemini CLI, OpenCode), `zeal acp-serve`, smart Git worktrees & hunk diff review | Complete |
| **Phase 3B** | Baseline OS `SandboxRunner` (D20), mid-session backend handoff, rate-limit tracking | Complete |
| **Phase 3C** | Internal MCP Bridge (D18), hierarchical delegation, background task queue, cross-agent review | Complete |
| **Phase 4A** | GPUI desktop shell (`zeal-gui`), daemon bridge, launchpad & streaming Markdown chat, FTS5 search, `@` autocomplete, Solid/Frosted themes | Complete |
| **Phase 4B** | GPUI 3-pane Mission Control (Left Pane, Right Pane Side Chat/Diffs/Files/Checkpoints/Terminal), Focus Mode & Command Palette (`Ctrl+K`) | Complete |
| **Phase 4C** | Settings hot-reload (`Ctrl+,`), Profile 90-day heatmap, Skills Hub, full Settings UI & TUI Settings/heatmap parity | Complete |
| **Phase 5** | CDP browser automation (`zeal-browser`), advanced sandbox network policies, packaging & release | Complete |

## Desktop App (`zeal gui`)

Launch the native GPU-accelerated GPUI desktop client attached to the same local `zeal-daemon` as the TUI (closing the window leaves the daemon and active turns running):

```bash
zeal gui
zeal gui --session <session-id>
zeal gui --no-daemon --backend native
```

- **Zero-Clutter Canvas & Model Selector:** Opens into a centered New-Chat launchpad (`project / session title` in the titlebar, borderless composer footer with checkout mode `Local`/`Worktree`, active Git branch, autonomy selector, and circular context gauge) and docks into a ~720px streaming Markdown reading column with auto-folding tool activity trees, inline permission approval cards, floating status toasts, and Workspace Trust banners. Includes a compact single-column grouped Model Selector popover with live search and an animated OLED dot-matrix Reasoning Effort bar.
- **3-Pane Mission Control & Focus Mode:** Softly rounded inset 3-pane shell with draggable, clamped pane splitters and Focus Mode (`Ctrl+Shift+F`):
  - **Left Pane (`Ctrl+B`):** Project folders with `+` new-chat button, `...` project menu (pin/unpin, inline rename, copy name, show in File Explorer, delete with confirmation), smooth animated expand/collapse, sticky drag-to-reorder, indented nested chats with right-click / `...` menus (Rename, Pin, Archive, **Add/Move to project**, Delete), plus background tasks/subagents.
  - **Right Pane (`Ctrl+J`):** Supports **multiple independent tabs** for **Terminal** (isolated daemon PTYs per tab), **Side Chat** (centered launchpad/chat layout with file attachments and shared Model Selector), **Files** (dedicated split-pane expandable file tree on the left with clamped drag-resize splitter + IDE syntax-highlighted code viewer on the right with `@path:start-end` line mentions), and **Review** (Diffs & Worktrees with hunk selection and inline cross-review findings), plus **History** (Checkpoints rewind timeline).
- **Command Palette & Keyboard Shortcuts:** Press `Ctrl+K` / `Cmd+K` (or click Search in the top-left titlebar) to fuzzy-search commands, sessions, settings, and workspace files. While an embedded terminal has focus, all keys (including `Ctrl+C`, `Ctrl+K`, `Tab`, and `Escape`) go directly to the shell; press `F6` at any time to leave terminal focus back to the composer.
- **Search & Mentions:** Full-text FTS5 thread search (`SearchSessions`) across titles and redacted messages, plus live `@` mention autocomplete (`ResolveMentionQuery`) across workspace files, symbols, Git diffs, and connected plugins (protected secret paths excluded).
- **Themes, Presets & Translucent Surfaces:** Supports Light, Dark, and System modes with built-in Light & Dark presets (**Default**, **Catppuccin** Mocha/Latte, **Everforest** Dark/Light, **Gruvbox Material** Dark/Light, **One Dark Pro / One Light**, **Tokyo Night / Day**, **Nord**, **Rosé Pine / Dawn**, and **Solarized**), Solid and real Windows 11 DWM Acrylic **Frosted Glass** (`WindowBackgroundAppearance::Blurred`) surfaces, and a live **Window Opacity** slider (`35%–100%`).

## Browser

Agents can open, read and operate web pages in an installed Chrome, Edge, Brave or Chromium: the native agent has the `browser_*` tools, external agents get the same as `zeal_browser_*`. The browser uses its own profile for each workspace, never yours, opens no debugging port, and sends all traffic through Zeal's proxy. Every action goes through the permission broker, by origin: Zeal asks before it opens a public page, and running JavaScript asks in Auto-Workspace mode, on local pages too. Settings are under `[browser]` in your global `config.toml`.

In the desktop app, the **Browser** tab of the Right Pane shows the page live, with its console and failed requests and a URL bar. **Take control** gives you the page, for example to sign in: your pointer and keys go to it, agents cannot act until you give it back, and pressing `Escape` twice gives it back. Frames and typed text are never stored by Zeal.

Known limits:

- A frame or script of a public site inside a **local** page can reach local servers, because the check looks at the top-level page. Browsers without local network checks behave the same. Use `blocked_origins` or a network allowlist to keep such content out.
- Subresources of an approved page can go to any public host, unless a network allowlist is set.
- An agent connected over ACP writes its own tool titles. They are stored as sent and may contain text that it typed into a page.
- An external agent may show its own permission prompt for a browser tool, and then Zeal asks again.
- Snapshots cover the main frame and same-origin frames only; closed shadow roots are missing.
- A company policy that forbids remote debugging, or Linux without user namespaces, stops the browser from starting. Zeal never passes `--no-sandbox` and never falls back to a debugging port.
- Some agents end a tool call after about 60 seconds while Zeal is still asking. The call then does nothing; "Allow for session" still counts when the agent tries again.

## Sandbox, Handoff & Rate Limits

- **Sandbox:** every shell command, external agent, `stdio` MCP server, and `verification_gate` of a queued task runs as one process tree that ends with its turn or server lifecycle, without `ZEAL_*` variables and with its own temporary directory. On Windows this limits the number of processes and, if set, the memory. By default it does **not** limit file writes or network access there. On macOS, and on Linux with `bwrap`, writes are limited to the workspace, the state of the agent in use (for agents, not MCP servers), package caches, and `extra_writable_roots`. That still includes places from which programs run later: the agent's own settings and hooks, `.git/hooks` in the workspace, and the caches. Reads are open except for Zeal's state, the temporary files of other sessions, the files of your MCP servers, `~/.ssh`, `~/.aws`, and `~/.gnupg`. `read_only` also closes the package caches, so `npx` and similar tools cannot download anything.

  ```toml
  [sandbox]
  mode = "workspace_write"   # or "read_only", "off"
  allow_network = true
  max_processes = 512
  # max_memory_mb = 8192
  # extra_writable_roots = ["/home/me/.gradle"]
  # The only hosts that sandboxed processes may reach. Here: Claude Code and two tools.
  # network_allowlist = ["api.anthropic.com", "github.com", "*.crates.io"]
  # syscall_filter = false                  # Linux; absent means on where possible
  # app_container = true                    # Windows
  # app_container_read_roots = ["C:/Users/me/.cargo", "C:/Users/me/.rustup"]
  ```

- **Handoff:** `Ctrl+H` moves an idle session to another agent. The new agent gets a summary that Zeal builds itself: the goal, recent messages, tools used, `git diff --stat`, and the last reply.
- **Rate limits:** when an agent reports a limit, the status bar counts down until it resets. Interactive switching is manual via `Ctrl+H`; the background task queue automatically falls back along `[routing].fallback_order` when a task uses `--backend auto`.

### What is enforced

A setting that the system cannot enforce is **refused**: the process does not start, and the message names the setting. `zeal health` and the desktop settings show what your system can enforce. A project's configuration cannot set any of the network or container keys.

| | Linux with `bwrap` | macOS | Windows, default | Windows, `app_container` |
| :--- | :--- | :--- | :--- | :--- |
| `allow_network = false` | Yes (network namespace, no Unix sockets) | Direct connections only (Seatbelt) | **Refused** | Yes (no network capability) |
| `network_allowlist` | Yes: only a socket to Zeal's proxy leads out | Direct connections only: Zeal's ports on `localhost` | **Refused** | Yes: only a pipe to Zeal's proxy leads out |
| Write limit | Yes | Yes | No | Yes, by file permissions |
| `read_only` | Yes | Yes | **Refused** | **Refused** |
| System call filter | Yes (x86_64, aarch64) | – | – | – |

Both network settings apply to every program that Zeal starts in the sandbox, with these limits:

- **Linux:** while the network is limited, programs cannot open Unix sockets, because a service behind one (D-Bus, Docker, `tmux`) could connect for them. Docker, `ssh-agent`, and databases that are reached through a socket file therefore do not work. This holds with `syscall_filter = false` too. On processors other than x86_64 and aarch64 a limited network is refused.
- **macOS:** a program can still ask other programs and system services to connect for it. The common ways (`open`, Apple events, `launchctl`) are blocked, but not all of them.
- CI runs the platform test suites on Ubuntu with `bwrap` installed and on macOS.

Linux without `bwrap` behaves like "Windows, default". `mode = "off"` together with a list, `app_container = true`, or `syscall_filter = true` is a configuration error.

### Network allowlist

- Entries are `host`, `host:port`, `*.host`, or an IP address. Without a port they allow 80 and 443 (every port for loopback). `*.example.com` does not match `example.com`. A host with a private address must be listed by its exact name. Non-ASCII names are written in punycode.
- List the provider's hosts of every external agent that you use, such as `api.anthropic.com` for Claude Code. Which hosts an agent needs depends on the agent and on how you signed in. A refused request gets `403` with `Zeal network policy: <host:port> is not allowed`, and the daemon logs it.
- The way out is an HTTP proxy, set through `HTTP_PROXY`, `HTTPS_PROXY`, and `ALL_PROXY`. A program that ignores these variables has no network. On macOS, sandboxed programs cannot reach other servers on your loopback ports.
- Processes that already run when a list is first set keep an open network until they end. `stdio` MCP servers restart at the next turn. A changed list applies at once to new connections of processes that already use the proxy.
- The browser uses the list too: with a list, it opens only listed hosts and local pages.

**Not covered:** hooks from `hooks.toml`, language servers, and the requests of Zeal itself (model providers of the native agent, HTTP MCP servers, the update check). The proxy sees host names, not content: a CDN that serves several hosts can carry traffic for a host that is not listed (domain fronting), and an allowed host can forward data.

### System call filter (Linux)

Sandboxed processes cannot trace other processes, mount, create namespaces, or load kernel code, among other calls. Debuggers, and browsers with a sandbox of their own, need `syscall_filter = false`. `true` refuses to start a process where the filter is not possible.

### AppContainer (Windows)

`app_container = true` runs sandboxed processes in a Windows AppContainer, which limits network and writes without administrator rights. Read this before you turn it on:

- **Git and Git Bash do not work in it on Windows 10**, because the container cannot open the `NUL` device. `zeal health` shows whether your system can.
- The terminal is refused, and so is `read_only`.
- A container has no network of its own. Without a list it still uses Zeal's proxy, which then allows every public host and no private address.
- Apart from Windows' own files, it reads only what it was given: the workspace and other writable folders, and `app_container_read_roots` for toolchains and agent programs. A drive, your user folder, `%WINDIR%`, and Zeal's state directory are not accepted.
- Zeal **changes the file permissions** of the granted folders and records each change. `zeal sandbox revoke` removes them again, and names files and folders that were replaced in the meantime, which it does not touch. The first preparation of a large folder can take a while.
- The container's own app data folder is deleted after each run.
- No external agent has been tested in a container yet.

## Orchestration, Background Queue & Cross-Agent Review

- **Internal MCP Bridge (D18):** Every external agent (`claude`, `codex`, `acp`) and delegated child receives a scoped 256-bit bearer token over a loopback HTTP/1.1 MCP endpoint (`127.0.0.1:<port>/mcp`). Tokens are stored hashed (SHA-256) and verified in constant time; browser `Origin` headers and non-loopback `Host` headers are rejected (anti-SSRF); `zeal_spawn_agent` enforces monotonic privilege attenuation (`child_permissions ⊆ parent_permissions`, max delegation depth); and `zeal_memory_save` over the bridge is restricted strictly to `workspace` scope with `external_tainted` provenance.
- **Hierarchical Delegation:** Both the native agent (`spawn_agent`) and external agents (`zeal_spawn_agent`) can delegate to any registered backend. Read-only children share the workspace; writing children automatically run in an isolated Git worktree (`WorktreeManager`) under `SandboxRunner`. Cancelling a parent turn propagates cancellation to all active children and immediately revokes their bridge tokens.
- **Background Task Queue (`Ctrl+Q` / `zeal queue`):** Unattended queued tasks run inside `SandboxRunner` (D20) with `worktree` isolation by default (never auto-merging into the primary checkout), concurrency limits (`max_concurrent`, `max_per_backend`), parked-on-permission slot release with native OS notifications (`notify-rust`, also for approvals in chats), and automatic rate-limit fallback handoffs when `--backend auto` is selected.
- **Cross-Agent Review & `pre_merge` Gate (`r`/`f` in `Ctrl+D` / `zeal review`):** Requests a strict read-only (`Plan` mode) diff review on a different provider when available, persists structured findings (`info` / `warning` / `critical`), renders them inline on `Ctrl+D` hunks, and supports 1-key **Address findings** (`f`) dispatch back to the author session. `[[pre_merge]]` hooks in `hooks.toml` (and optional `[review].require_pre_merge_review`) gate `ApplyWorktreeHunks`.

  ```toml
  [queue]
  max_concurrent = 2
  max_per_backend = 1
  notifications_enabled = true

  [review]
  # default_reviewer = "codex"
  require_pre_merge_review = false
  ```

  ```bash
  zeal queue add "Refactor auth checks" --backend auto --isolation worktree
  zeal queue ls --json
  zeal queue cancel <task-id>
  zeal review <worktree-id> --json
  ```

## Safety Net

**Rewind.** Zeal snapshots the workspace before every turn and before shell commands, in a shadow repository that never touches your own `.git`. Press `Ctrl+R` in the TUI, pick a point, and both files and conversation go back to it. The state before the rewind is saved first, so a rewind can be undone the same way. Credential files, ignored files, files over 10 MiB, and nested repositories are not covered. Requires Git 2.32 or newer; settings are in `config.toml` under `[checkpoints]` (`enabled`, `git_binary`, `max_file_mb`).

**Settings.** Press `Ctrl+,` in the TUI or the desktop app, or type `/settings` or `/profile` in the TUI. The page shows your activity of the last 90 days, turns skills on and off, stores API keys in the keychain of your system, edits `config.toml`, and removes worktrees that hold no work of their own. The desktop app also has controls for the common settings, an editor for your own skills, the audit log, and your memories. The daemon refuses a file that is invalid, contains a secret, or was changed elsewhere since you opened it. An accepted change reaches every attached client at once and applies to the next turn; the few settings that need a restart are named. If you edit `config.toml` with another program, the change takes effect the next time a settings page is opened; until an invalid file is corrected, the last valid settings stay in effect.

**Keybindings.** `preset` under `[keybindings]` in `config.toml` is `standard`, `vim`, or `emacs`. It applies at once, in the desktop app and in the TUI.

| Action of the desktop app | Name | Standard | Vim | Emacs |
| :--- | :--- | :--- | :--- | :--- |
| Settings | `settings` | `Ctrl+,` | `Ctrl+,` | `Ctrl+,` |
| Command palette | `palette` | `Ctrl+K` | `Ctrl+P` | `Ctrl+Shift+X` |
| New session | `new_session` | `Ctrl+N` | `Ctrl+T` | `Ctrl+Shift+N` |
| Left pane | `left_pane` | `Ctrl+B` | `Ctrl+H` | `Ctrl+Shift+B` |
| Right pane | `right_pane` | `Ctrl+J` | `Ctrl+L` | `Ctrl+Shift+J` |
| Focus mode | `focus_mode` | `Ctrl+Shift+F` | `Ctrl+Shift+F` | `Ctrl+Shift+F` |

| Movement, never while typing text | Vim | Emacs |
| :--- | :--- | :--- |
| Down / up | `j` / `k` | `Ctrl+N` / `Ctrl+P` |
| Page down / up | `Ctrl+D` / `Ctrl+U` | `Ctrl+V` / `Alt+V` |
| First / last | `g` / `G` | `Alt+<` / `Alt+>` |

In the TUI the movement keys work in lists and drawers, which get them before the global `Ctrl` keys; the global keys themselves are the same in every preset, and arrow and page keys always work. A letter that a list already uses keeps its meaning (`g` and `G` on the Config tab of the settings store and delete the Gemini key), and no movement key works while a permission question is shown. In the desktop app they scroll the settings page and the conversation: click the conversation, or press `Escape` in the composer, and type anything else (or press `Escape`) to go back.

Single shortcuts of the desktop app can be changed. A shortcut that is taken falls back to the one of the preset, and Settings → Keybindings says so:

```toml
[keybindings]
preset = "vim"

[keybindings.bindings]
palette = "ctrl+shift+p"
```

**Workspace Trust.** A repository can carry its own `.zeal/config.toml`, `.zeal/hooks.toml`, and `.zeal/skills`, as well as external CLI configuration (`.claude/settings.json`, `.claude/settings.local.json`, `.claude/commands/**/*.md`, `.claude/skills/**/SKILL.md`, `.codex/config.toml`, `.codex/hooks.json`, `.codex/rules/**`, and `.mcp.json`). They stay inactive, and agents stay read-only, until you have reviewed and trusted them: `Ctrl+T` in the TUI, or `zeal trust status` and `zeal trust grant --sha256 <hash>`. Any change to the files needs a new review. Project `.zeal/config.toml` can only tighten your own settings.

**Hooks.** Defined in `hooks.toml` in your Zeal config directory (all workspaces) or in a trusted repository's `.zeal/hooks.toml`:

```toml
# Exit code 0 means no objection. Anything else blocks the tool call.
[[pre_tool]]
name = "no-force-push"
command = ["python", "scripts/check_command.py"]
tools = ["shell"]            # tool names, or read, search, edit, shell, external

# Runs after each successful edit. Failures are reported, not undone.
[[post_edit]]
name = "format"
command = ["cargo", "fmt", "--all"]

# The turn completes only when this passes. Failures go back to the agent.
[[on_stop]]
name = "tests"
command = ["cargo", "test"]
timeout_secs = 900
max_attempts = 3
```

Hooks run in the workspace root without a shell and receive the event as one JSON object on stdin.

## Code Intelligence

**Repository Map & Symbol Tools.** The native agent starts each turn with a compact, ranked `tree-sitter` map of Rust, Python, and TypeScript symbols in the repository (`[repo_map] enabled`, `max_chars`), and can call `symbol_search` and `ast_outline` in any mode, including Plan mode and untrusted workspaces. Ignored files, protected paths, and links outside the workspace are excluded.

**Language Servers.** The native agent attaches newly introduced compiler diagnostics to edit results and checks once more before ending a turn that edited files. Rust support is built in using `rust-analyzer` (install with `rustup component add rust-analyzer`). By default, `rust-analyzer` runs in a static profile with build scripts, proc macros, and `cargo check` disabled so repository code is never executed automatically.

To allow build scripts, proc macros, `cargo check`, or additional language servers, set `run_project_code = true` under `[lsp]` in your global `config.toml` or in a trusted project's `.zeal/config.toml`:

```toml
[lsp]
enabled = true
run_project_code = true

[lsp.servers.python]
command = ["pyright-langserver", "--stdio"]
extensions = ["py"]
language_id = "python"
```

Project `[lsp]` settings remain inert until reviewed and trusted via Workspace Trust, and a project cannot enable language servers if you disabled them globally.

## Extensions & Context

**MCP Servers.** The native agent can use tools from MCP servers. Define them in your global `config.toml`, or in a repository's `.zeal/config.toml`, where they stay inactive until you trust the repository:

```toml
[mcp.servers.docs]
command = ["npx", "-y", "some-mcp-server"]
env_from = { DOCS_TOKEN = "secret:docs" }   # or "env:NAME"

[mcp.servers.tracker]
url = "https://example.com/mcp"
bearer_from = "secret:tracker"

[permissions]
mcp_allowlist = ["mcp__docs__search"]       # global only: run without asking
mcp_denylist = ["mcp__tracker__delete_*"]
```

Store a secret with `zeal auth set-secret docs`. It is kept in the OS keychain, and project servers cannot read it. MCP tools ask for permission by default and are not available in Plan mode. `/mcp` shows the servers, and `/mcp restart <name>` restarts one. A server is a program that runs with your user rights, so add only servers that you trust.

**Plugins.** A plugin adds an MCP server and `@` mentions. GitHub is built in, read-only, and off by default. To use it, run `zeal auth set-secret github` with a personal access token and set:

```toml
[plugins.github]
enabled = true
```

Your own plugins go in `plugins/<id>/plugin.toml` in the Zeal config directory. `/plugins` and `/skills` list what was found.

**Mentions.** Type these in a TUI message to attach content for that turn:

| Mention | Attaches |
| :--- | :--- |
| `@src/lib.rs`, `@src/lib.rs:10-40`, `@"a b.rs"` | A file, or some of its lines |
| `@src/` | File list and symbol outline |
| `@symbol:Name` | Definitions with that name |
| `@git-diff`, `@git-staged`, `@git-branch`, `@commit:<sha>` | A diff |
| `@github:pr/123`, `@github:issue/45` | A pull request or an issue of the `origin` repository |

A plugin mention contacts its server without another prompt, because you typed it. Protected files are never attached.

**Side Chat.** `/side <question>` asks a quick question while a turn runs, without tools and without changing the main conversation. `/side add` passes the answer to your next message, `/side new` starts afresh, and `/side stop` cancels. It needs an API key; choose a model with `model` under `[side_chat]`.

## Development

### Prerequisites

- **Rust** (stable toolchain via `rustup`, edition 2024)
- **Git** 2.32 or newer

### Common Commands

```bash
# Build all workspace crates
cargo build --workspace

# Run formatting, lints, and tests
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

CI runs Clippy and workspace tests on Windows, Ubuntu and macOS.
Windows also checks formatting.
Four parallel jobs build and test the frontend, the slow engine suites, the rest
of the backend and the remaining crates.
Each runs up to four executables at once and checks doctests with Cargo.
Pull requests that only touch `README.md`, `AGENTS.md`,
or Markdown under `docs/` take the docs-only fast path. Every push to `main` runs
the full checks.

For a quick local check, use `cargo test -p <crate>` or select an integration
suite with `cargo test -p zeal-core --test engine_turns`. See the
[testing guidelines](AGENTS.md#6-testing--verification) for where to add cases.

### Defender alerts during AppContainer tests

The Windows suite copies its test executable to a temporary `launcher.exe` to
exercise AppContainer permissions. Defender can quarantine it with a
`Trojan:Win32/Bearfoos.A!ml` alert, causing OS error 225. Check Windows Security
protection history and verify the path and time. Leave the file quarantined and
keep protection enabled. Do not add an exclusion.

Use the **Test platform (windows-latest)** CI job for the same commit, or run
`cargo test -p zeal-sandbox --test appcontainer` from a clean checkout in a
disposable Windows VM with updated Defender. If the detection recurs, stop and
report the commit, detection and intelligence version in [#65](https://github.com/P541M/zeal/issues/65).

## License

Dual-licensed under either of:

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or http://www.apache.org/licenses/LICENSE-2.0)
- MIT License ([LICENSE-MIT](LICENSE-MIT) or http://opensource.org/licenses/MIT)

at your option.
