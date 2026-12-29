# Security Policy

Zeal runs local coding agents, shell commands, MCP servers, and browser automation on your machine. Security boundaries are a core part of the design, and we appreciate responsible reports of any flaw that weakens them.

## Reporting a Vulnerability

**Do not open a public GitHub issue, pull request, or discussion for a suspected security vulnerability.**

Report vulnerabilities privately through GitHub Security Advisories:

- **Primary channel:** [Open a private security advisory](https://github.com/P541M/zeal/security/advisories/new)

### What to include

To help us reproduce and triage your report quickly, please include:

- The affected component or surface (for example: `zeal-daemon` IPC, permission broker, workspace trust, `zeal-sandbox`, external CLI/ACP adapter, `zeal-browser`, `zeal-update`, TUI, or GUI).
- The Zeal version (`zeal --version`) or Git commit SHA.
- Your operating system, architecture, and relevant sandbox configuration (for example, redacted `zeal health` output).
- Step-by-step reproduction instructions or a minimal proof of concept.
- Which security boundary you believe is broken and the practical impact.

### Do not share secrets or sensitive session logs

**Never include credentials or raw session data in public issues, discussions, or pull requests**—and omit or redact them from private reports whenever possible:

- API keys, OAuth tokens, GitHub personal access tokens, or OS keychain exports.
- Daemon UI control tokens or Internal MCP Bridge bearer tokens.
- `.env` files, SSH/cloud credentials, or private repository source code.
- Unredacted files from `~/.local/state/zeal/` (such as `zeal.db`, audit logs, shadow Git repositories, or raw external CLI transcripts).

If a credential or token is accidentally exposed in a report or log, revoke and rotate it immediately.

## Supported Versions

Zeal is currently in early development (`0.1.0` in `Cargo.toml`; no tagged release has been published yet).

| Version | Supported | Notes |
| :--- | :--- | :--- |
| `main` branch | Yes | Active development; security fixes land here first. |
| Latest published release (once released) | Yes | Signed Windows x86_64 packages (`zeal update` verifies Ed25519 signatures and SHA-256 hashes); Linux and macOS build from source. |
| Older releases | No | Backports are not maintained unless explicitly noted in an advisory. |

## Security Model & Trust Boundaries

Zeal enforces defense in depth across its daemon, permission broker, workspace trust system, and OS sandbox. Understanding these boundaries clarifies what is in scope as a vulnerability and what is a documented limitation.

### Daemon IPC & Control Plane

- `zeal-daemon` listens on a per-user Windows Named Pipe (`\\.\pipe\zeal-daemon`, created with `FILE_FLAG_FIRST_PIPE_INSTANCE` and a per-user SID DACL) or a `0600` Unix domain socket (`~/.local/state/zeal/daemon.sock`).
- Clients must present a 256-bit random UI control token during the `Hello` handshake. The token is stored in a protected state file and is never exported to spawned child processes (`ZEAL_*` control variables are scrubbed).
- Peer PID ancestry checks reject privileged `ClientCommand`s (such as approving permissions, changing autonomy mode, granting workspace trust, modifying settings, or restoring checkpoints) from descendants of daemon-spawned tools, external agents, or MCP servers.
- **Known limit:** PID ancestry cannot be followed for processes launched indirectly via another service (such as WMI or Task Scheduler on Windows, or `systemd-run` on Linux) or Linux processes detached with `setsid` after their parent exits. Those processes still lack access to the protected control token.

### Agents, Permission Broker & Protected Paths

- **Unified Permission Broker:** Tool calls from the native Rust agent, MCP servers, and external CLI/ACP agents (Claude Code, Codex, ACP) route through Zeal's broker (`Plan`, `Supervised`, `Auto-Workspace`, `YOLO`). External CLIs are not launched in their own bypass/YOLO modes by default; adapters fail closed if permission interception cannot be verified.
- **Internal MCP Bridge:** External agents and delegated subagents connect over loopback HTTP (`127.0.0.1:<port>/mcp`) using scoped 256-bit bearer tokens (SHA-256 hashed and verified in constant time). Browser `Origin` and non-loopback `Host` headers are rejected, `zeal_spawn_agent` enforces monotonic privilege attenuation, and `zeal_memory_save` over the bridge is restricted to `workspace` scope with `external_tainted` provenance.
- **Canonical Path Enforcement:** Filesystem reads, searches, and edits resolve final canonical paths/handles at access time to block symlink/junction traversal and TOCTOU swaps.
- **Immutable Control Paths:** `.git/**`, `.zeal/**`, `.claude/**`, `.codex/**`, `.agent/**`, `.agents/**`, `.gemini/**`, `.opencode/**`, `.mcp.json`, `opencode.json(c)`, and `bunfig.toml` are write-protected even in `Auto-Workspace` and `YOLO` modes.
- **Protected Secret & State Paths:** `.env*`, `~/.ssh/**`, `~/.aws/**`, `~/.gnupg/**`, cloud credential stores, and `~/.local/state/zeal/**` block both auto-reads and writes across all modes.

### Workspace Trust & External Tools

- **Untrusted Workspaces:** Opening a new or modified repository starts in an untrusted, read-only state. Repo-local executable configs (`.zeal/config.toml` executable/LSP overrides, `.zeal/hooks.toml`, `.zeal/skills/**`, project MCP servers, `.claude/**`, `.codex/**`, `.agent/**`, `.agents/**`, `.gemini/**`, `.opencode/**`, `.mcp.json`, `opencode.json(c)`, and `bunfig.toml`) stay inert until you review and hash-pin them. Any later change invalidates trust and re-prompts.
- **Monotonic Project Configs:** A trusted `.zeal/config.toml` may only *tighten* global policy (never loosen autonomy or allowlists) and cannot configure sandbox network or container settings.
- **ACP Restrictions:** Because ACP does not provide a way to stop external agents from loading repo-local configs, ACP agents do not start in untrusted workspaces or when `.env` files in the workspace or ancestor directories set variables that select programs or servers.
- **MCP Servers & Plugins:** `stdio` MCP servers run as local programs with your user rights, and HTTP MCP servers contact remote endpoints. Only configure servers you trust. Project MCP servers cannot read secrets stored in the OS keychain via `zeal auth set-secret`.
- **Lifecycle Hooks & Language Servers:** Hooks in `hooks.toml` and language servers under `[lsp]` are **not** wrapped by `SandboxRunner` or the sandbox network allowlist. By default, `rust-analyzer` runs in a static profile without build scripts, proc macros, or `cargo check` unless `run_project_code = true` is explicitly enabled (and trusted for project configs).
- **Browser Automation (`zeal-browser`):** Uses a separate per-workspace profile, opens no remote debugging port, routes traffic through Zeal's proxy, and checks permissions by top-level origin. Known limits: a public frame or script inside an approved local page can reach local servers; subresources of an approved page can reach any public host unless `network_allowlist` is set; ACP agents write their own tool titles, which are stored as sent.

### Platform-Specific Sandbox Limitations

`SandboxRunner` wraps shell commands, external agents, `stdio` MCP servers, and queued task `verification_gate` commands in a process tree with scrubbed `ZEAL_*` variables and an isolated temporary directory. Any configured restriction that the host OS cannot enforce is **refused** rather than silently ignored (`zeal health` reports what your system supports).

| Capability | Linux (`bwrap`) | macOS (Seatbelt) | Windows (default) | Windows (`app_container = true`) |
| :--- | :--- | :--- | :--- | :--- |
| `allow_network = false` | Enforced (network namespace, no Unix sockets) | Direct connections only | Refused | Enforced (no network capability) |
| `network_allowlist` | Enforced (proxy socket only) | Direct connections only (Zeal proxy ports on `localhost`) | Refused | Enforced (proxy named pipe only) |
| Write restrictions | Enforced | Enforced | Not enforced | Enforced (folder ACLs) |
| `read_only` | Enforced | Enforced | Refused | Refused |
| System call filter | Enforced (`x86_64`, `aarch64`) | Not applicable | Not applicable | Not applicable |

Key platform caveats:

- **Windows (default):** Uses Job Objects for process-tree cleanup and process/memory quotas only. File writes and network access are **not** isolated by default.
- **Windows (`app_container = true`):** Isolates writes and network without administrator rights, but Git and Git Bash do not work on Windows 10 (no `NUL` device), interactive terminals and `read_only` are refused, no external agent has been tested in AppContainer yet, and Zeal modifies ACLs on granted folders (`zeal sandbox revoke` removes them).
- **macOS:** Seatbelt blocks direct network connections and common IPC paths (`open`, Apple events, `launchctl`), but a sandboxed process may still ask other local programs or system services to connect on its behalf.
- **Linux:** Without `bubblewrap` (`bwrap`), Linux behaves like default Windows. While the network is restricted, Unix sockets are blocked (so Docker, `ssh-agent`, D-Bus, and socket-based databases will not work), and network restriction is refused on architectures other than `x86_64` and `aarch64`.
- **Cross-platform caveats:** Active agents can still write to their own config/hooks directories, `.git/hooks` in the workspace, and shared package caches (`npx`/`uvx`, except in `read_only`), which can influence code run later outside the sandbox. Reads are open outside explicitly blocked paths (Zeal state, other sessions' temp directories, user MCP server files, `~/.ssh`, `~/.aws`, `~/.gnupg`). The network proxy filters by hostname rather than TLS payload, so domain fronting or forwarding via an allowed host is possible, and processes already running when a list is first configured keep open network access until they exit.

## Triage & Disclosure Process

We aim to handle reports on a best-effort schedule suitable for a maintainer-run open-source project:

1. **Acknowledgement:** Within **3 business days**, we will confirm receipt of your advisory.
2. **Triage & Assessment:** Within **7 calendar days**, we will reproduce the issue, confirm whether it crosses a Zeal security boundary, and communicate severity and next steps.
3. **Fix & Verification:** We will develop and test a fix in a private advisory fork when appropriate, keeping you updated on progress and asking for verification if helpful.
4. **Coordinated Disclosure:** We target remediation and public disclosure within **30 to 90 days** depending on severity and complexity. Please avoid public disclosure until a fix is available or the agreed disclosure window expires.
5. **Credit:** When publishing a GitHub Security Advisory, we will credit you if you would like to be named.

### Scope Notes

- **In scope:** Bypasses of Zeal's permission broker, workspace trust, protected-path enforcement, daemon IPC authentication/PID ancestry checks, Internal MCP Bridge isolation, browser proxy/origin checks, update signature verification, or documented OS sandbox guarantees.
- **Out of scope:** Documented limitations listed above (for example, default Windows sandbox not restricting writes, or actions explicitly approved by the user in `YOLO` mode), and vulnerabilities solely inside third-party external CLIs or LLM providers (please report those directly to their respective vendors).
