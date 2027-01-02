<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/brand/zeal-mark-light.svg">
    <img src="assets/brand/zeal-mark.svg" alt="Zeal logo" width="96">
  </picture>
</p>

# Zeal

[![CI](https://github.com/P541M/zeal/actions/workflows/ci.yml/badge.svg)](https://github.com/P541M/zeal/actions/workflows/ci.yml)
[![License: Apache-2.0 OR MIT](https://img.shields.io/badge/license-Apache--2.0%20OR%20MIT-blue.svg)](#license)

Zeal is a fast, local-first coding assistant workspace written in pure Rust. It gives you a native desktop app (`zeal gui`), an interactive terminal UI (`zeal`), and a scriptable CLI (`zeal run`) backed by one local session engine—so you can use Zeal's built-in Rust coding agent or your existing subscribed CLI agents (**Claude Code**, **Codex CLI**, **Gemini CLI**, **OpenCode**, **Antigravity**, or custom ACP agents) with unified permissions, rewindable checkpoints, and shared session history.

> **Status:** Early development — **Phases 0–5 built** (browser automation, network policies, packaging & release are the newest); no prebuilt release is published yet. Until the first release is tagged, [build from source](#build-from-source-linux-macos-or-windows).

## Product Gallery & Walkthrough

The screenshots below are real captures of the desktop app (`zeal gui`) and terminal UI (`zeal`) running against a local demo repository (`pulse`).

![Zeal desktop workspace showing a prompt-to-diff workflow with the Review pane open](docs/images/desktop-prompt-diff.png)

### 1. Onboarding & Provider Selection

On first launch, Zeal guides you through connecting an existing subscribed coding-agent CLI (**Claude Code**, **Codex CLI**, or an ACP agent) or saving a direct API key for the built-in native agent. Local checks verify installed CLIs without making paid requests.

![Zeal desktop onboarding showing Coding agent and API key provider selection](docs/images/desktop-onboarding.png)

### 2. Supervised Permission Approval

In **Supervised** mode (the default), read-only file inspection runs automatically while file edits and shell commands pause at Zeal's Permission Broker. The inline approval card names the tool, target path, scope, and arguments so you can **Review full request**, **Allow once**, **Allow session**, or **Deny**.

![Zeal inline permission approval card for edit_file in Supervised mode](docs/images/desktop-permission.png)

### 3. Prompt-to-Diff & Activity

Once approved, Zeal applies the edit, streams the summary, and updates the **Review** tab with the unified diff alongside the conversation (shown at the top of this section). Click the **Activity** icon in the title bar to inspect live turn status, checkout and branch, changed-file counts, Terminal, **Link PR**, and session context usage. *(Pull-request tracking requires a live GitHub remote and account, so it is omitted from these offline captures.)*

![Zeal Activity popover showing checkout, branch, changed files, and context usage](docs/images/desktop-activity.png)

### 4. Checkpoint Recovery

Before modifying files, Zeal records a shadow Git checkpoint. Open **History** in the right pane (or run `/rewind` / `Ctrl+R` in the TUI) to inspect checkpoints and **Rewind** the workspace to a previous state.

![Zeal History pane showing a shadow Git checkpoint with Rewind action](docs/images/desktop-checkpoints.png)

### 5. Terminal UI (`zeal`)

Because the desktop app and TUI are thin clients of the same local `zeal-daemon`, you can attach `zeal` in any terminal to the exact same live session—with full transcript history, collapsed tool summaries, token/cost totals, and checkpoint IDs.

![Zeal interactive ratatui TUI attached to the same live daemon session](docs/images/tui-session.png)

## 5-Minute Quickstart

### 1. Supported Systems & Prerequisites

| Platform | Architecture | Installation method |
| :--- | :--- | :--- |
| **Windows 10 (1903+) / 11** | `x86_64` | Prebuilt per-user installer (`zeal-<version>-setup.exe`) or standalone binary (`zeal-<version>-x86_64-pc-windows-msvc.exe`) from [Releases](https://github.com/P541M/zeal/releases), or build from source |
| **Linux** | `x86_64` | Prebuilt desktop/CLI tarballs, standalone binary, or `.deb` from [Releases](https://github.com/P541M/zeal/releases) (see [Linux Distribution](docs/LINUX_DISTRIBUTION.md)), or build from source (`aarch64`: source only) |
| **macOS** | Apple Silicon (`aarch64`) / Intel (`x86_64`) | Prebuilt Apple Silicon `.dmg`, `.app`, standalone binary, CLI tarball, and Homebrew cask template (see [macOS Distribution](docs/MACOS_DISTRIBUTION.md)); Intel builds from source |

#### Supported Windows versions

| Windows version | Architecture | Status & sandbox notes |
| :--- | :--- | :--- |
| **Windows 11** | `x86_64` | Primary target. ConPTY, Job Object process-tree cleanup & quotas, named pipe IPC, and long/Unicode paths supported. Optional `app_container = true` is **experimental** (`NUL` device works for Git/Git Bash; external-agent combinations are unverified). |
| **Windows 10 (1903+)** | `x86_64` | Supported for default mode (ConPTY, Job Objects, named pipe IPC). **Experimental** `app_container = true` lacks the `NUL` device (Git and Git Bash do not work inside an AppContainer on Windows 10); external-agent combinations are unverified. |
| **Windows Server 2022 / 2025** | `x86_64` | Verified continuously in GitHub Actions CI (`windows-latest`). |

**Prerequisites:**

- **Git 2.32 or newer** on `PATH` — required for shadow checkpoints (`Ctrl+R` rewind) and isolated Git worktrees.
- **At least one AI provider** — either an API key for Zeal's built-in `native` agent (Anthropic, OpenAI, or Google Gemini) **or** an installed external CLI agent on `PATH` (`claude`, `codex`, `gemini`, `opencode`, or `agy`).
- **Optional:** `rust-analyzer` (`rustup component add rust-analyzer`) for Rust LSP diagnostics; Chrome, Edge, Brave, or Chromium for browser automation; `bubblewrap` (`bwrap`) on Linux for filesystem and network sandboxing.

### 2. Install Zeal

#### Windows (`x86_64`)

1. Download `zeal-<version>-setup.exe` and `SHA256SUMS` from the [GitHub Releases page](https://github.com/P541M/zeal/releases).
2. Verify the installer hash in PowerShell before running it:

   ```powershell
   Get-FileHash .\zeal-<version>-setup.exe -Algorithm SHA256
   ```

   Compare the output against `SHA256SUMS`.
3. Run `zeal-<version>-setup.exe`. It installs for your user only (no administrator rights required) into `%LOCALAPPDATA%\Programs\Zeal`, adds a **Zeal** Start menu entry, and can add `zeal` to your user `PATH`.
   - Windows SmartScreen may warn that the publisher is unknown when a release is not code signed. After verifying `SHA256SUMS`, choose **More info** → **Run anyway**.
4. Open a **new** terminal and confirm Zeal is installed:

   ```powershell
   zeal --version
   ```

*(If no stable release is published yet, you can try a rolling [nightly prerelease](https://github.com/P541M/zeal/releases/tag/nightly) built from `main` after CI passes, or use the source build below. Nightlies are prereleases, not signed with the stable update key, and ignored by `zeal update`.)*

*(Windows package-manager manifests for Winget (`P541M.Zeal`) and Scoop are prepared for the first stable release—see [Windows Package Managers](docs/WINDOWS_PACKAGE_MANAGERS.md) for planned commands, silent flags, and data preservation.)*

#### Linux (`x86_64`)

Prebuilt desktop (`zeal-<version>-x86_64-unknown-linux-gnu.tar.gz`), lightweight headless CLI/TUI (`zeal-<version>-x86_64-unknown-linux-gnu-cli.tar.gz`), standalone binary, and `.deb` (`zeal_<version>_amd64.deb`) packages are produced by the release workflow. See the [Linux Distribution Guide](docs/LINUX_DISTRIBUTION.md) for SHA-256 verification, glibc/distro baselines, runtime dependencies, Secret Service setup, Ubuntu AppArmor notes for `bwrap`, install/upgrade, and uninstall steps.

#### Build from Source (Linux, macOS, or Windows)

Install the stable **Rust** toolchain via [rustup](https://rustup.rs/) (edition 2024) and **Git 2.32+**, then install platform build dependencies:

- **Linux (Debian / Ubuntu):**

  ```bash
  sudo apt-get update
  sudo apt-get install -y bubblewrap libdbus-1-dev libasound2-dev libfontconfig1-dev libwayland-dev \
    libxkbcommon-x11-dev libxcb-xkb-dev libxcb-shape0-dev libxcb-xfixes0-dev libvulkan-dev
  ```

- **macOS:**

  Install Xcode Command Line Tools and ensure the Metal shader toolchain is available for GPUI:

  ```bash
  xcrun metal --version || xcodebuild -downloadComponent MetalToolchain
  ```

- **Build the `zeal` binary:**

  ```bash
  git clone https://github.com/P541M/zeal.git
  cd zeal
  cargo build --release -p zeal-cli
  ```

  The compiled binary is at `target/release/zeal` (or `target\release\zeal.exe` on Windows). Put it on your `PATH` or run it directly.

  For CLI/TUI-only builds without GPUI desktop dependencies (`cargo build --release -p zeal-cli --no-default-features`), `cargo install` workflows, size/build-time measurements, and crates.io status, see [Build Options](docs/BUILD_OPTIONS.md).

### 3. Connect an AI Provider (API Billing vs. Subscriptions)

Zeal supports two billing models—use whichever you already have:

- **Pay-as-you-go API keys (`--backend native`):** Zeal calls Anthropic, OpenAI, or Google Gemini directly using your API key. Usage is billed per token by the provider and is separate from consumer chat subscriptions (Claude Pro/Max, ChatGPT Plus/Pro, etc.).
- **Existing CLI subscriptions (`--backend claude`, `--backend codex`, `--backend acp`):** Zeal drives the external CLI you already installed and signed into, using that CLI's own subscription or API authentication.

Choose one primary setup below:

- **Option A — Zeal Native Agent (Anthropic, OpenAI, or Gemini API key):**

  Store your API key securely in the OS Keychain (prompts with hidden input, or reads piped stdin):

  ```bash
  zeal auth set-key anthropic   # or: openai, gemini
  zeal auth status
  ```

  Alternatively, set `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, or `GEMINI_API_KEY` in your environment (environment variables take precedence over the OS Keychain). The default native model is `claude-sonnet-4-6`; pass `--model` (for example `--model openai/gpt-5.4` or `--model gemini/gemini-2.5-pro`) or set `default_model` under `[llm]` in `config.toml` to use another provider.

- **Option B — Claude Code (default backend):**

  Install `claude` so it is on `PATH`. You can sign in directly from Zeal (during desktop onboarding, in **Settings → Agents**, or with `/login claude` in the TUI) or run `claude auth login` in a terminal. Because `claude` is Zeal's default backend, you can omit `--backend` or pass `--backend claude`.

- **Option C — Codex CLI:**

  Install `codex` so it is on `PATH`. You can sign in from Zeal (browser or device code in desktop onboarding / **Settings → Agents**, or `/login codex [device]` in the TUI) without restarting Zeal, then launch Zeal with `--backend codex`. Use `/login cancel` to cancel an in-progress login or `/logout <claude|codex>` to sign out (which signs out the CLI account on this machine). See [docs/PROVIDER_SIGN_IN.md](docs/PROVIDER_SIGN_IN.md) for details, security invariants, and the manual smoke check.

- **Option D — ACP Agents (Antigravity, experimental Gemini CLI / OpenCode):**

  Install and sign in to `agy` (or experimental `gemini` / `opencode`), then launch with `--backend acp --acp-agent agy` (or `gemini`, `opencode`). **Gemini CLI** and **OpenCode** over ACP are currently marked **experimental** until live-verified end to end.

Verify that Zeal sees your provider and check what sandbox features your OS supports:

```bash
zeal health
```

Look for `ready` next to `native` or `acp:agy` (ACP agents show `executable found`). `claude` and `codex` show `installed`, the CLI version and the sign-in state, such as `signed in with subscription` or `signed out`.

### 4. Run Your First Prompt (GUI, TUI & Headless)

Change into any project directory (`cd path/to/your-repo`) and try a harmless read-only prompt in `plan` mode (no files are edited):

> *"Summarize this repository's structure and main entry points without modifying any files."*

- **Desktop App (`zeal gui`):**

  ```bash
  zeal gui --backend native --mode plan
  ```

  *(On Windows, you can also open **Zeal** from the Start menu and select your backend/model and **Plan** mode in the composer.)*
  **Expected result:** On a fresh profile with no saved sessions and no usable explicit launch flags, Zeal shows a single first-run onboarding dialog inside the main window: **Welcome** (`Get started` / `Set up later`), **Connect an agent** (existing coding agent CLI or direct API key stored in the OS keychain only on explicit save), and **Open a project** (open an existing folder or create a new one, defaulting to **Supervised** mode without granting project trust). Local CLI checks report `"Sign-in unverified"` when an executable is found without making paid requests. Choosing **Set up later** persists `[desktop] setup_status = "dismissed"` in `config.toml`; completing setup persists `"complete"` only after the session is confirmed. You can reopen setup anytime from **Settings → General → Run setup** without losing your current conversation or draft. If offline, missing a key, blocked by an environment variable override, or hitting a keychain or malformed-config error, follow the inline recovery hint and click **Check again** or **Retry**—Zeal never overwrites malformed config files or repeats folder creation on retry. Once a project is open, send a prompt (or click the optional read-only starter suggestion to fill an empty draft without auto-sending) to see the streamed Markdown summary and read-only tool activity tree. Closing the window leaves the local daemon running.

  Open Settings with Ctrl+, (Cmd+, on macOS). Ctrl/Cmd+F searches page names and individual preferences. Use ↑ and ↓ to choose a match and Enter to reveal it. Escape clears a search or dismisses an open menu first. **Back to chats** returns to the same workspace. **Raw config.toml** stays below the navigation list.

- **Terminal UI (`zeal`):**

  ```bash
  zeal --backend native --mode plan
  ```

  **Expected result:** The interactive `ratatui` TUI opens attached to the same local daemon. Type the prompt and press `Enter` to watch the summary stream live. Press `Ctrl+C` / quit when done.

- **Headless CLI (`zeal run`):**

  ```bash
  zeal --backend native --mode plan run "Summarize this repository's structure and main entry points without modifying any files."
  ```

  **Expected result:** Zeal streams the plain-text repository summary to `stdout` and exits with code `0`. Add `--json` after `run` for newline-delimited JSON `EventEnvelope` output, or pipe stdin into `zeal run`. Because `zeal run` is non-interactive, it automatically denies any permission request (fail-closed)—use `--mode plan` for read-only runs.

*(Replace `--backend native` with `--backend claude`, `--backend codex`, or `--backend acp --acp-agent agy` to use an external CLI instead.)*

## Trust, Sandbox, Config & Storage Paths

- **Workspace Trust:** Repositories containing executable project configuration (`.zeal/config.toml`, `.zeal/hooks.toml`, `.zeal/skills/**`, `.claude/**`, `.codex/**`, or `.mcp.json`) stay untrusted—and agents stay read-only—until you review and hash-pin them (`Ctrl+T` in the TUI, the trust banner in the GUI, or `zeal trust status` followed by `zeal trust grant --sha256 <hash>`). Headless `zeal run` and `zeal send` refuse to run in an untrusted repository unless you pass `--mode plan`.
- **Sandbox Limits:** Every shell command, external agent, and `stdio` MCP server runs inside an isolated process tree with `ZEAL_*` variables scrubbed. Agent shell commands, integrated terminals, lifecycle hooks, `verification_gate` commands, language servers, and the browser host also strip known provider API credentials by default; see [Sandbox, Handoff & Rate Limits](#sandbox-handoff--rate-limits) for intentional inheritance rules. On **Windows (default)**, Zeal enforces process-tree cleanup and process/memory limits, but does **not** restrict file writes or network access (`read_only`, `allow_network = false`, and `network_allowlist` are refused unless `app_container = true` is enabled). On **macOS** and **Linux with `bwrap`**, Zeal enforces workspace-scoped write isolation and network controls. Run `zeal health` to inspect what your system enforces.
- **Configuration, Session Storage & Diagnostics:** On all platforms, Zeal stores files under your user home directory (`%USERPROFILE%` on Windows, `~` on Linux/macOS). Override paths with `ZEAL_CONFIG_DIR`, `ZEAL_STATE_DIR`, and `ZEAL_IPC_ENDPOINT`.

| Purpose | Default path | Notes |
| :--- | :--- | :--- |
| **Global config** | `~/.config/zeal/config.toml` | Also `hooks.toml`, `skills/<name>/SKILL.md`, `plugins/<id>/plugin.toml` |
| **Sessions & state DB** | `~/.local/state/zeal/zeal.db` | SQLite event store (`zeal.db-wal`, `zeal.db-shm`) for sessions, memories, usage, and audit log |
| **Checkpoints & data** | `~/.local/state/zeal/` | `shadows/` (shadow Git repos), `browser/` (isolated browser profiles), `sandbox/` (Windows AppContainer grant ledger) |
| **Daemon IPC & auth** | `~/.local/state/zeal/control.token` | IPC endpoint is `\\.\pipe\zeal-daemon` on Windows and `~/.local/state/zeal/daemon.sock` on Linux/macOS |
| **API keys & secrets** | OS Keychain (service `zeal`) | Windows Credential Manager, macOS Keychain, or Linux Secret Service (`zeal auth status`) |
| **Diagnostic logs** | `stderr` / `~/.local/state/zeal/gui.log` | Set `RUST_LOG=debug` or `[logging] level = "debug"` in `config.toml`. Run `zeal daemon` in a terminal for live daemon logs; Windows Start-menu GUI launches log to `gui.log` |

## Troubleshooting

| Symptom | Cause & Fix |
| :--- | :--- |
| **Windows SmartScreen warns "Unknown publisher"** | Releases without a code-signing certificate trigger SmartScreen. Verify the download against `SHA256SUMS` with `Get-FileHash`, then choose **More info** → **Run anyway**. |
| **`zeal` is not recognized after Windows install** | Open a new terminal so the updated `PATH` loads, or confirm `%LOCALAPPDATA%\Programs\Zeal` is in your user `PATH` (re-run the installer with the *Add Zeal to PATH* option checked). |
| **Daemon fails to connect, hangs, or reports a version mismatch** | Stop the background daemon with `zeal daemon stop` (use `zeal daemon stop --force` if work is stuck) and retry. To isolate daemon issues, run with `--no-daemon` or start `zeal daemon` in the foreground with `RUST_LOG=debug`. |
| **`claude` unavailable when you want the native agent or Codex/ACP** | Zeal defaults to `--backend claude`. Pass `--backend native`, `--backend codex`, or `--backend acp --acp-agent <name>`, and run `zeal health` to verify which backends are ready and signed in. |
| **Native agent fails with missing key or `401` / auth error** | Run `zeal auth status`. Save a valid API key with `zeal auth set-key <anthropic\|openai\|gemini>` (or check `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `GEMINI_API_KEY`, which override the keychain). Consumer chat subscriptions do not work as direct API keys. Make sure `--model` matches the provider you configured (e.g. `openai/gpt-5.4` for OpenAI, `gemini/gemini-2.5-pro` for Gemini). |
| **External CLI (`claude`, `codex`, `gemini`, `opencode`, `agy`) not found** | Ensure the CLI is installed, on `PATH`, and signed in (for example `claude --version` or `codex --version`), then re-check with `zeal health`, which also reports whether `claude` and `codex` are signed in. |
| **`zeal run` fails with "project configuration ... is not trusted"** | Review the repository's config with `zeal trust status` and approve it with `zeal trust grant --sha256 <hash>`, or pass `--mode plan` for a read-only run. |
| **Command refused by sandbox policy** | Settings your OS cannot enforce (`read_only`, `allow_network = false`, `network_allowlist` on Windows default or Linux without `bwrap`) are refused rather than silently skipped. Run `zeal health` to see what your system enforces. |
| **Checkpoints or worktrees fail to initialize** | Install **Git 2.32+** and ensure `git` is on `PATH`, or set `git_binary` under `[checkpoints]` in `config.toml`. |
| **Linux or macOS source build fails** | Install the required GUI/sandbox system libraries listed in [Build from Source](#build-from-source-linux-macos-or-windows) (`apt-get install ...` on Debian/Ubuntu, `xcodebuild -downloadComponent MetalToolchain` on macOS). |

## Update, Uninstall & Removing Retained Data

**Update (Windows prebuilt installs):**

```bash
zeal update --check   # check whether a newer release exists
zeal update           # download, verify signature/hash, and install it
```

Zeal installs a newer release only if its Ed25519 signature and SHA-256 hash match, and keeps the previous binary if replacement fails. If turns, tasks, or terminals are running, `zeal update` changes nothing and says so; pass `--force` to interrupt them. Open windows keep the old version until you close them. No network check is made unless you ask, or unless you opt in via `config.toml` (checks once a day, never auto-installs):

```toml
[updates]
channel = "stable"   # default: "off"
```

Stop the background daemon at any time with `zeal daemon stop` (`--force` interrupts running work).

**Uninstall:**

- **Windows:** Open **Settings → Apps → Installed apps**, find **Zeal**, and choose **Uninstall**. This removes the binary, Start menu shortcut, and `PATH` entry.
- **Linux / macOS (source build):** Stop the daemon (`zeal daemon stop`) and delete the compiled `zeal` binary from wherever you placed it.

**Remove retained data (optional):**

Uninstalling keeps your settings, session database, and stored keys. To remove everything completely:

1. Stop the daemon: `zeal daemon stop` (and on Windows, if you ever enabled `app_container = true`, run `zeal sandbox revoke` first to restore folder ACLs).
2. Delete the config and state directories:
   - **Windows:** `%USERPROFILE%\.config\zeal` and `%USERPROFILE%\.local\state\zeal`
   - **Linux / macOS:** `~/.config/zeal` and `~/.local/state/zeal`
3. Clear stored credentials with `zeal auth clear-key anthropic` / `openai` / `gemini` and `zeal auth clear-secret <name>` (or delete the `zeal` entries directly in Windows Credential Manager, macOS Keychain, or your Linux keyring).

## Why Zeal?

- **Headless Daemon, Thin Clients:** All agent loops, tool execution, Git worktree management, permissions, and session persistence live in an auto-spawned local daemon (`zeal-daemon`). Multiple TUI / GUI / CLI clients attach to the exact same live session simultaneously (with `--no-daemon` in-process mode for debugging/testing).
- **Native + Subscribed CLIs as Equal Peers:** Run the native Rust agent (direct Anthropic / OpenAI / Gemini API keys) alongside bespoke Rust adapters for Claude Code (`stream-json`) and Codex (`app-server`) plus a generic ACP adapter—all behind one `AgentBackend` trait and one event log.
- **Authoritative Safety & Isolation:** Unified Permission Broker (`Plan` / `Supervised` / `Auto-Workspace` / `YOLO`), hash-pinned Workspace Trust, shadow Git checkpoints for 1-click rewind, automatic Git worktrees for parallel writers, and process-tree sandboxing.
- **Built-in Code Intelligence:** `tree-sitter` repo maps, live LSP diagnostics injected on edit, and in-process `ripgrep` search—shared with external agents via an Internal MCP Bridge.
- **Windows-First, Cross-Platform Rust:** Built and tested on Windows first (named pipes, ConPTY, Job Objects), with macOS and Linux support. Zero Electron/Node runtime.

## Documentation

- [Security Policy](SECURITY.md) — Private vulnerability reporting, supported versions, and trust boundaries.
- [Contributing Guide](CONTRIBUTING.md) — Contributor setup, verification commands, and pull request expectations.
- [Architecture & Feature Specification](docs/ARCHITECTURE_SPEC.md) — Full design, security model, protocol, and data schema.
- [Releasing](docs/RELEASING.md) — How releases are built, signed, tested and published.
- [Windows Package Managers](docs/WINDOWS_PACKAGE_MANAGERS.md) — Winget/Scoop manifests, updater conflict prevention, and submission steps.
- [Linux Distribution](docs/LINUX_DISTRIBUTION.md) — Prebuilt Linux packages, runtime dependencies, Secret Service, `bwrap`/AppArmor notes, and verification.
- [Build Options](docs/BUILD_OPTIONS.md) — Full desktop vs. lightweight CLI/TUI builds (`--no-default-features`), `cargo install`, measurements, and crates.io readiness.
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
| **Phase 3A** | Generic ACP adapter (`agy acp`, experimental Gemini CLI / OpenCode presets), `zeal acp-serve`, smart Git worktrees & hunk diff review | Complete |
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

In the desktop app, the **Browser** tab of the Right Pane shows the page live, with its console and failed requests and a URL bar. The page fits the pane unless the viewport is set to Mobile. Click, scroll or type directly in the page, for example to sign in: deliberate input pauses agent automation automatically (hovering does not), and clicking **Resume agent** or pressing `Escape` twice hands control back. Reload works without taking control. Frames and typed text are never stored by Zeal.

Browsing preferences are under **Settings → Browser → Browsing**, in `[browser]`:

| Setting | Key | Default |
|---|---|---|
| Open web links in the system browser or in Zeal's (`"system"`, `"embedded"`) | `open_links` | `"system"` |
| Search engine (`"google"`, `"duckduckgo"`, `"bing"`, `"brave"`) | `search_provider` | `"google"` |
| Page of a new Browser tab (`http`, `https` or `about:blank`) | `new_tab_url` | `"https://www.google.com/"` |
| Zoom of every page, 50 to 200 percent | `zoom_percent` | `100` |
| Keep a local browsing history | `save_history` | `false` |
| Days until history is deleted, 1 to 365 | `history_retention_days` | `30` |

**Settings → Browser → History & Site Data** shows the open workspace's profile and history. History is off until you turn it on. It keeps the site and page title of pages that Zeal's browser loads, never paths or query strings, and nothing from temporary profiles or your own browser. You can search it by title or host and delete one entry or all of the workspace's. Clearing the browser profile, which signs you out, is a separate action. Each deletion needs a second click.

In the URL bar, Enter opens an address and searches everything else. Local paths, local addresses and text that looks like it holds a password are never searched. A new Browser tab loads its page only when the chat has no page yet. Zeal's browser has its own profile, so a link opened there may ask you to sign in. Zoom applies at once, to the pages that agents use too. Above 100 percent the live picture is softer; agent screenshots stay sharp.

Known limits:

- While one chat shows a public page, other chats of the same project cannot open local pages. This includes the start page: opening the Browser tab in one chat keeps `localhost` closed to agents in the others until that page is closed or leaves. Set the new tab page to Blank or to a local address to avoid this.
- A frame or script of a public site inside a **local** page can reach local servers, because the check looks at the top-level page. Browsers without local network checks behave the same. Use `blocked_origins` or a network allowlist to keep such content out.
- Subresources of an approved page can go to any public host, unless a network allowlist is set.
- An agent connected over ACP writes its own tool titles. They are stored as sent and may contain text that it typed into a page.
- An external agent may show its own permission prompt for a browser tool, and then Zeal asks again.
- Snapshots cover the main frame and same-origin frames only; closed shadow roots are missing.
- A company policy that forbids remote debugging, or Linux without user namespaces, stops the browser from starting. Zeal never passes `--no-sandbox` and never falls back to a debugging port.
- Some agents end a tool call after about 60 seconds while Zeal is still asking. The call then does nothing; "Allow for session" still counts when the agent tries again.

## Sandbox, Handoff & Rate Limits

- **Credential Isolation:** Subprocesses always drop `ZEAL_*` control variables (preserving non-Unicode environment entries). Ordinary tool environments—agent shell, integrated terminal, lifecycle hooks, `verification_gate`, LSP servers, and the browser host—also drop known provider API keys (`ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN`, `OPENAI_API_KEY`, `GEMINI_API_KEY`, `GOOGLE_API_KEY`, `GOOGLE_GENAI_API_KEY`, `OPENROUTER_API_KEY`, `AZURE_OPENAI_API_KEY`, `XAI_API_KEY`, `MISTRAL_API_KEY`, `DEEPSEEK_API_KEY`, `GROQ_API_KEY`). Credentials are kept only where intentionally needed: Zeal's **native agent** reads its key directly in-process (OS Keychain or environment); **Claude Code** inherits `ANTHROPIC_API_KEY`/`ANTHROPIC_AUTH_TOKEN`; **Codex CLI** inherits `OPENAI_API_KEY`/`AZURE_OPENAI_API_KEY`; the **Gemini ACP** preset inherits `GEMINI_API_KEY`/`GOOGLE_API_KEY`/`GOOGLE_GENAI_API_KEY`; multi-provider/custom **ACP agents** (`opencode`, `agy`, custom) inherit known provider keys plus explicit `config.env` overrides; and **`stdio` MCP servers** drop ambient provider keys and `*TOKEN*`/`*SECRET*`/`*PASSWORD*`/`*_KEY*` variables while passing only explicitly configured `env`/`env_from` values (project MCP servers cannot reference `ZEAL_*` or known provider credential names in `env_from`).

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

| | Linux with `bwrap` | macOS | Windows, default | Windows, `app_container` (experimental) |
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

### AppContainer (Windows, experimental)

`app_container = true` runs sandboxed processes in a Windows AppContainer, which limits network and writes without administrator rights. **Windows AppContainer and all AppContainer + external-agent combinations are experimental (unverified).** Read this before you turn it on:

- **Git and Git Bash do not work in it on Windows 10**, because the container cannot open the `NUL` device. `zeal health` shows whether your system can, alongside your Windows version/build.
- The terminal is refused, and so is `read_only`.
- A container has no network of its own. Without a list it still uses Zeal's proxy, which then allows every public host and no private address.
- Apart from Windows' own files, it reads only what it was given: the workspace and other writable folders, and `app_container_read_roots` for toolchains and agent programs. A drive, your user folder, `%WINDIR%`, and Zeal's state directory are not accepted.
- Zeal **changes the file permissions** of the granted folders and records each change. `zeal sandbox revoke` removes them again, and names files and folders that were replaced in the meantime, which it does not touch. The first preparation of a large folder can take a while.
- The container's own app data folder is deleted after each run.
- All AppContainer + external-agent combinations (`claude`, `codex`, `acp`) are experimental and unverified.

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

  [privacy]
  mode = false                  # desktop app masks emails, folder paths, project and account names
  generic_notifications = false # also on whenever `mode` is

  [files]                       # Desktop Files viewer and Review; also in Settings > Files & Diffs
  word_wrap = false
  line_numbers = true
  tab_width = 4                 # columns between tab stops, 1 to 16
  expand_diffs = false          # Review opens up to 10 changed files when it lists them

  [review]
  # default_reviewer = "codex"
  require_pre_merge_review = false
  comparison = "branch"               # Desktop Review starts in "working_tree" (default) or "branch"
  base = "refs/heads/develop"         # Absent: the repository's default branch

  [review.projects]                   # Per project; also set from Settings and Review
  'C:\code\app' = { comparison = "branch", base = "refs/heads/release" }
  ```

  ```bash
  zeal queue add "Refactor auth checks" --backend auto --isolation worktree
  zeal queue ls --json
  zeal queue cancel <task-id>
  zeal review <worktree-id> --json
  ```

## Safety Net

**Rewind.** Zeal snapshots the workspace before every turn and before shell commands, in a shadow repository that never touches your own `.git`. Press `Ctrl+R` in the TUI, pick a point, and both files and conversation go back to it. The state before the rewind is saved first, so a rewind can be undone the same way. Credential files, ignored files, files over 10 MiB, and nested repositories are not covered. Requires Git 2.32 or newer; settings are in `config.toml` under `[checkpoints]` (`enabled`, `git_binary`, `max_file_mb`).

**Settings.** Press `Ctrl+,` in the TUI or the desktop app, or type `/settings` or `/profile` in the TUI. The page shows your activity of the last 90 days, turns skills on and off, stores API keys in the keychain of your system, edits `config.toml`, and removes worktrees that hold no work of their own. The desktop app also has controls for the common settings, an editor for your own skills, the audit log, and your memories. The daemon refuses a file that is invalid, contains a secret, or was changed elsewhere since you opened it. An accepted change reaches every attached client at once and applies to the next turn; the few settings that need a restart are named. If you edit `config.toml` with another program, the change takes effect the next time a settings page is opened; until an invalid file is corrected, the last valid settings stay in effect. In the desktop app, **Projects** lists the folders your chats work in with their trust state, and can add, open or locate one without trusting it. **Remove from sidebar** archives its chats and keeps files and history. **Archived Chats** searches and filters them and restores one.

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

**TUI themes & shortcuts.** Under `[tui]` in `config.toml`, you can choose an optional terminal color preset (`default`, `ocean`, `forest`, `amber`, `high_contrast`, or `monochrome`) and remap the TUI's global actions (`help`, `sessions`, `model_mode`, `handoff`, `tool_tree`, `rewind`, `diff_review`, `queue`, `trust`, `settings`) using `ctrl+<key>` or `f1`–`f12`:

```toml
[tui]
theme = "ocean"

[tui.shortcuts]
help = "f2"
sessions = "ctrl+k"
```

`NO_COLOR` (any nonempty value) and `TERM=dumb` always take precedence over `[tui] theme`, emitting zero explicit ANSI colors while keeping bold, reversed, underlined, and italic emphasis. Reserved terminal controls (`ctrl+c`, `ctrl+s`, `ctrl+y`, `ctrl+m`, `ctrl+i`, `ctrl+[`), malformed keys, unknown actions, and conflicting bindings fall back to defaults and are reported in `F1` / `/help` and Settings. Use `/theme`, `/theme <preset>`, `/theme reset`, `/keys`, or `/keys reset` in the TUI, or press `t` (cycle theme) and `R` (reset TUI defaults) on the **Config** tab of `Ctrl+,`.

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

**Plugins & Connections.** On desktop, open **Plugins & Connections** from the top-left sidebar (directly below **New project**) or via the Command Palette (`Ctrl+K` / `Cmd+K`). The popup lets you browse built-in presets (such as read-only GitHub), locally installed plugins, and configured MCP servers even before starting your first chat. Browsing never starts a server, probes credentials, or grants workspace trust.

- **GitHub preset:** Read-only and off by default. Run `zeal auth set-secret github` with a personal access token, click **Recheck setup** in the popup, and confirm **Connect** — no TOML edits required. You can still configure it manually:

```toml
[plugins.github]
enabled = true
```

- **Local manifests:** Place your own plugins in `plugins/<id>/plugin.toml` in the Zeal config directory and click **Refresh** in the popup to pick them up. Invalid manifests appear under **Needs attention** with a sanitized reason and cannot be activated.
- **Disconnect and Settings:** **Settings → Plugins & Connections** shows linked global items only, with **Disconnect** and **Browse plugins**. Disconnecting a plugin sets `enabled = false`, keeps its configuration, URL override, and keychain secret intact, and prevents use on subsequent turns (an in-flight turn may finish). Removing a standalone global MCP server requires a separate confirmation because it deletes the server definition from `config.toml`. Disconnecting locally never edits project files or revokes vendor credentials.
- **TUI & diagnostics:** `/plugins`, `/mcp`, `/mcp restart <name>`, and `/skills` continue to work in the TUI, and **Settings → MCP Servers** keeps full server diagnostics and restart controls.

**Mentions.** Type these in a TUI message to attach content for that turn:

| Mention | Attaches |
| :--- | :--- |
| `@src/lib.rs`, `@src/lib.rs:10-40`, `@"a b.rs"` | A file, or some of its lines |
| `@src/` | File list and symbol outline |
| `@symbol:Name` | Definitions with that name |
| `@git-diff`, `@git-staged`, `@git-branch`, `@commit:<sha>` | A diff |
| `@github:pr/123`, `@github:issue/45` | A pull request or an issue of the `origin` repository |

A plugin mention contacts its server without another prompt, because you typed it. Protected files are never attached.

### GitHub Review & PR Management (Desktop)

Users who only want existing PR cards need no new credentials, and first-chat onboarding is never gated on GitHub.

To inspect checks, job log excerpts, review discussion, send selected feedback to the agent, or create/update/merge PRs from the desktop app's Right Pane:

- **Read-only setup first:** In **Settings**, add and verify a dedicated read credential stored in the OS keychain (separate from the read-only GitHub MCP preset). Zeal uses fixed HTTPS GitHub.com REST routes, disables automatic redirects on log downloads (allowing only approved unauthenticated download hosts with bounded, sanitized excerpts), and keeps private review payloads out of SQLite, replay, logs, and agent tools.
- **Optional separate write grants:** Write access is disabled by default. To enable PR creation, updates, or merges, configure a **distinct** write token for the same verified GitHub identity and explicitly allow selected `owner/repo` targets. Token reuse across read and write roles is rejected, failed reads never fall back to write credentials, and project configuration cannot supply credentials or grants.
- **Explicit feedback disclosure:** Selecting review comments or log lines never submits them automatically. Before sending, Zeal previews the exact bounded, quoted excerpt, destination session, and backend—and explains that the sent text becomes normal conversation content that may reach that provider.
- **Single-use confirmations & recovery:** Drafting a PR description works locally without write access and lists only safe session changes (omitting protected files and secrets; unverified tests are labeled explicitly). Each **Create PR**, **Update PR**, or **Merge PR** action requires a dedicated confirmation (60-second expiry, Cancel focused by default, consumed atomically before network dispatch). Ambiguous failures (timeouts or disconnects after dispatch) never auto-retry—Zeal shows **Outcome unknown** and provides **Reconcile** to verify remote state before preparing a new intent.

**Side Chat.** `/side <question>` asks a quick question while a turn runs, without tools and without changing the main conversation. `/side add` passes the answer to your next message, `/side new` starts afresh, and `/side stop` cancels. It needs an API key; choose a default model with `model` under `[side_chat]`. In the desktop app, each side chat tab picks its own API model and reasoning effort without changing the main chat or other tabs; in the terminal, each question shows which API model it asked.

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
