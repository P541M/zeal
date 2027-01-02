# Guided Provider CLI Sign-In (Codex & Claude Code)

Zeal lets users start, monitor, cancel, retry, and sign out of the official **Codex** and **Claude Code** CLI sessions directly from Desktop Onboarding, **Settings → Agents**, an authentication recovery card, or the TUI (`/login` and `/logout`), without restarting Zeal.

Credentials remain owned and stored exclusively by each provider's CLI.

## How It Works

### Codex (`codex app-server`)
- Zeal speaks `codex app-server` over JSON-RPC 2.0 stdio (`account/login/start`, `account/login/cancel`, `account/read`, `account/logout`, `model/list`).
- Zeal never spawns `codex login` directly, because `codex login` revokes existing credentials before the user completes sign-in.
- Supports both **Browser** (`chatgpt`) and **Device code** (`chatgptDeviceCode`) flows.
- Zeal opens the validated `https://` URL only in the client window that started the login; device-code flows never open a browser automatically.
- Note: Codex writes its own login log under `CODEX_HOME`. That file is managed by the Codex CLI, not Zeal.

### Claude Code (`claude auth` & model discovery)
- Zeal runs `claude auth login --claudeai`, `claude auth status --json`, and `claude auth logout`.
- Browser flow only; device-code login is reported as unsupported with the exact terminal fallback (`claude auth login`).
- Stdout and stderr from `claude auth login` are drained and discarded without parsing or storing output.
- When a Claude login ends (success, failure, cancellation, timeout, or shutdown), Zeal terminates only the CLI process chain (`stop_cli_only`) so any browser window opened by Claude stays open.
- When `claude auth status --json` reports `SignedIn`, Zeal spawns a short-lived `claude -p --verbose --input-format stream-json --output-format stream-json --safe-mode` process and sends a single `initialize` control request (`{"type":"control_request","request_id":"zeal-models","request":{"subtype":"initialize"}}`). No user prompt is sent, so no model turn starts; `--safe-mode` prevents user `SessionStart` hooks from running in the background and is never retried without it. Older CLIs that reject `--safe-mode` or lack the `models` array are reported as `unsupported`, and Desktop falls back to suggested Claude aliases (`opus`, `sonnet`, `haiku`), the CLI default, and manual ID entry.

### Status & Refresh
- Probed sign-in states (`SignedIn { Subscription | ApiKey | Other }`, `SignedOut`, `Expired`, `Unknown`) are carried alongside rate-limit cooldowns in `ProviderHealthEntry::sign_in`.
- Each probe also reads the CLI's version: `claude --version`, or the `userAgent` of Codex's `initialize` reply. It is carried in `ProviderHealthEntry::cli_version`. Only a short version string is kept; a failed version check never changes the sign-in state.
- `sign_in_checking` is `true` from the start of a probe until its sign-in state is known. `CheckProviderHealth` replies at once with the cached values and always sends another `ProviderHealthUpdated` when a check ends, also when nothing changed. `SettingsReloaded` is sent only when a sign-in state changed. A check without an answer keeps a known `SignedIn` or `Expired`, but turns `SignedOut` into `Unknown`, so it never blocks onboarding.
- `zeal health` waits up to 20 seconds for the checks. Its JSON `providers[]` carry `sign_in` and `cli_version`, and the text output reads `claude  installed 2.1.358, signed in with subscription`.
- `ProviderHealthUpdated` is live only. It is never stored, and events of this kind stored by older versions are not replayed.
- Onboarding does not continue with a signed-out CLI. An expired or unverified one may continue. The TUI lists the state in Settings → Config → `p` (which also refreshes it) and marks `[signed out]` or `[sign-in needed]` in the mode picker.
- The desktop model picker shows "Signed out" or "Sign in again" beside that CLI and links to Settings.
- A real turn `Auth` failure marks the backend `Expired` ("Sign-in needed again"). A `SignedIn` probe does not clear `Expired`; only a successful sign-in, a completed turn on that backend, or `SignedOut` clears it.
- A failed sign-out shows the CLI's logout command as the terminal fallback.
- On Desktop, Tab and Shift+Tab move between the sign-in buttons, Enter or Space presses one, and the sign-out confirmation starts on Cancel.
- A permission request hides the TUI sign-in modal, withdraws an open sign-out question and takes the keys.
- After a sign-in or sign-out completes, Zeal broadcasts `ProviderHealthUpdated` and `SettingsReloaded` so open clients refresh without a restart.
- During a Codex status probe (when signed in or unknown) and a Claude Code status probe (when signed in), Zeal queries the CLI's model catalog (`model/list` in `codex app-server`, or a prompt-free `--safe-mode` `initialize` control request in `claude`) and broadcasts `ProviderModelsUpdated` (privileged, never stored) with one of five states: `live`, `stale` (cached for the same account after a failed refresh or expired sign-in), `empty`, `unsupported`, or `failed`. Both clients list the reported models; the TUI rows are in `Ctrl+P`. A CLI turn sends only a reasoning level that the model lists ("Extra High" sends `xhigh`); any other stored level is left out, so the CLI uses its default, and the session keeps it. It refreshes on privileged `CheckProviderHealth`, after Claude or Codex sign-in/sign-out completes, and when `[claude]` or `[codex]` settings change. Account identity is hashed in memory only (excluding rotating fields such as Claude's `loginExpiresAt`) to detect account switches and is never sent, stored, or logged.
- `ProviderModelsUpdated` also carries the model lists of the direct API connections (`backend: native` with `llm_provider`). They come from the API key and base URL alone and never from a CLI account, sign-in state or file, and `zeal auth set-key` is noticed at the next check or settings change.
- Environment note: the daemon inherits `PATH`, `CODEX_HOME`, and `CLAUDE_CONFIG_DIR` from the environment that started it. If you change those in a new shell, restart the daemon to pick them up.

## Install and Update

Desktop onboarding and **Settings → Providers** show a panel for Claude Code and Codex when the CLI is missing, incompatible or older than the registry's release. The terminal UI and `zeal health` show the state and the command to copy, and never run it.

States (`ProviderHealthEntry::setup`):

- **Missing:** the executable does not resolve. Zeal searches the daemon's `PATH`, then the current user and machine `Path` from the registry and `~\.local\bin` (`~/.local/bin`, `/opt/homebrew/bin`, `/usr/local/bin` on Unix).
- **Incompatible:** the CLI reports a version but `codex app-server` exits before `initialize` and its help does not know `app-server`, or `claude auth status --json` fails with an unknown option or command. Timeouts stay unknown.
- **Update available / Up to date:** compared with the npm `dist-tags` (`latest`, or `stable` for the Homebrew cask `claude-code`). Zeal asks the registry only after **Check for updates**.
- **Not checked:** no readable version or no answer yet.

Actions:

| Case | Zeal runs | Otherwise shown to copy |
| --- | --- | --- |
| Missing Claude Code | `winget install` (Windows), `brew install --cask` (macOS), else `npm install -g` | the official install script |
| Missing Codex | `brew install --cask` (macOS), else `npm install -g` | the official install script |
| Native Claude Code, standalone Codex 0.126.0 or later | `<cli> update` | the install script for older Codex |
| npm copy | `npm install -g --prefix <owning prefix> <package>@latest` | |
| Homebrew cask | `brew upgrade --cask <cask>` | |
| WinGet | `winget upgrade` for Claude Code | the Codex command, which may ask for elevation |
| Anything else (pnpm, bun, Volta, Scoop, apt, unknown) | nothing | no command; the official instructions |

A missing custom `[claude] binary` or `[codex] binary` gets no install action. ACP agents get instructions only.

A click sends the shown command back. Core rebuilds the plan and runs its own fixed argument list only if the text matches; client text is never executed. An install or update takes the CLI's sign-in slot and an exclusive per-CLI lock. Turns, side questions, compaction, reviews and status checks hold that lock shared, so a CLI is not replaced while Zeal uses it, and a turn that starts meanwhile waits (Stop still works). Closing the window does not stop an installer, and `CancelProviderLogin` refuses it. It ends after 10 minutes or at engine shutdown. Its output is discarded. Success needs the CLI to resolve and report a version, and an update needs a changed version.

Child processes keep the daemon's `PATH` (installers and updaters without relative entries and folders inside a known workspace), so an npm shim cannot find a Node.js that was installed after Zeal started.

## Security Invariants

- **D18 (Privileged Control Plane):** `StartProviderLogin`, `GetProviderLoginPrompt`, `CancelProviderLogin`, `SignOutProvider`, `CheckCliUpdates`, and `StartProviderSetup` are privileged commands rejected from any descendant of a daemon-spawned child process.
- **Owner-only prompt delivery:** `ProviderLoginUpdated` broadcasts carry no URL or device code. `ProviderLoginPrompt` (carrying `SecretText` URL and optional device code) is delivered only as a direct reply to the connection that started the login.
- **Trusted executable:** Binaries come only from global config (`[claude] binary` or `[codex] binary`) and are resolved outside every workspace and worktree that Zeal knows (`resolve_outside_workspaces`), running with `config_dir` as working directory and `ZEAL_*` scrubbed. Turns refuse a relative path or a program inside their workspace.
- **Codex arguments (D6):** `[codex] extra_args` accepts only `--strict-config` and `-c` with `model`, `model_auto_compact_token_limit`, `model_context_window`, `model_provider`, `model_reasoning_effort`, `model_reasoning_summary`, `model_verbosity` or `service_tier`. Other Codex arguments could bypass the permission prompts, such as `-c approvals_reviewer=...`, `-c mcp_servers...` or `--listen`. With any of them a turn fails and names the argument, and sign-in and status checks drop the whole list.
- **No persistence or log leaks:** Login events are never written to SQLite, raw CLI output and RPC errors are never captured into protocol errors or logs, and `SecretText` redacts `Debug` output.

## Manual Browser Smoke Check (Pre-Merge Gate G1)

Run with a real test account on Windows before merging (do **not** record screenshots containing URLs, device codes, or account emails):

1. **Per provider (Claude Code & Codex):** Start signed out → trigger **Sign in** (or `/login <claude|codex>`) → finish in the browser → confirm the status row updates without restarting Zeal → run one real turn with consent.
2. **Browser survival (G1b):** Close all browser windows before starting → complete a sign-in and also test cancelling a sign-in → confirm the opened browser window stays open in both cases.
3. **Cancel preserves existing account (G1c):** While signed in, start **Reconnect** and cancel halfway → run the CLI's own status command (`claude auth status` / Codex account check) and confirm the previous account is still signed in.
4. **Codex device code (G1d):** Start Codex device-code sign-in (`/login codex device` or **Use a device code**) and complete from another device.
5. **Sign-out impact:** Trigger **Sign out** (confirming the machine-wide impact warning) → verify a separate terminal is also signed out.
6. **Zero-leak verification:** Search Zeal's log files and SQLite database for the login host, device code, and test account email; expect zero matches.

Record only date, CLI versions, and pass/fail result.
