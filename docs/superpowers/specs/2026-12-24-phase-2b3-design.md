# Phase 2B-3 Design — MCP Client, Plugins, Mentions, Side Chat

**Date:** 2026-12-24 · **Status:** Proposed
**Architecture Spec:** `docs/ARCHITECTURE_SPEC.md` (§4.3, §5.4, §5.5, §5.7, §8.1, §10.2, §10.3, §12 Phase 2B; D6, D10, D18, D19)
**Builds on:** the 2A and 2B-2 designs · **Plan:** `docs/superpowers/plans/2026-12-24-phase-2b3.md`

## 1. Intent & Exit Criteria
1. A repository cannot start or contact an MCP server before the user has reviewed and trusted its configuration.
2. `@github:pr/123` in a typed message attaches that pull request through an MCP-backed plugin.
3. The native agent can use MCP tools. Every call passes the permission broker, and no server can hang or fail a turn.
4. A quick question can be asked while a turn runs, and leaves no trace in the main context unless promoted.

## 2. Decisions

| Question | Decision | Rejected |
| :--- | :--- | :--- |
| MCP library | A small client in `zeal-mcp` over the existing `zeal-process`, `reqwest`, and `eventsource-stream` | `rmcp` 3.17: needs Rust 1.88 (we support 1.85) and `reqwest` 0.13 (we use 0.12). Message limits, process trees, `.cmd`, and secrets would stay our work |
| Protocol versions | Both the stateless 2026-07-28 and the older `initialize` handshake (2025-03-26 to 2025-11-25). Existing servers use either | Only one of them |
| Who may resolve mentions | A new privileged command `SendPrompt`, sent by the TUI. `SendMessage` never resolves them | A flag on `SendMessage`, which a child process can send |
| Lifetime of attached content | One turn, like a pinned file that is dropped afterwards. The log keeps only label, size, and result | Storing the content as events: secrets and repeated cost |
| Where Side Chat lives | As its own event types in the session's log. The main context ignores them | A `side_chats` table and schema 4 |
| Plugins from a repository | Never loaded. A project can only define plain MCP servers | A repository could define calls that need no prompt |

## 3. MCP Servers
### 3.1 Configuration and trust (D19)
- `[mcp.servers.<name>]` with `command` or `url`, plus `env`, `headers` (plain values), and `env_from`, `bearer_from`, `headers_from` with `"env:NAME"` or `"secret:NAME"`. Names match `[a-z0-9][a-z0-9-]{0,19}`; `project-` is reserved.
- **Global** servers and plugin servers start in an empty directory owned by Zeal, never in the workspace: `npx` there would run programs from the repository.
- **Project** servers in `.zeal/config.toml`, both `stdio` and HTTP, are inert until trust is granted. An HTTP server can take data out just as well. They are registered as `project-<name>`, so they cannot replace or imitate another server. HTTP needs `https`; plain `http` is accepted for loopback only, also globally.
- Project servers may name environment variables but not Zeal's secret store, and never `ZEAL_*` or the model providers' keys. A plain value that `redact_secrets` recognises makes the configuration invalid. The trust review lists each command, host, and variable that is passed on.
- A project can only tighten: `[mcp] disabled` and `[permissions] mcp_denylist`. A project `mcp_allowlist` is an error, like any unknown permission key.
- **In the trust hash:** everything covered today, including `.zeal/config.toml` with its new `[mcp]` table, plus `.zeal/skills/**/SKILL.md`. The hash format becomes `zeal-trust-v4`, so repositories trusted before `[mcp]` had a meaning are reviewed again. Scripts that a server runs are not in the hash; the review says so.
- **Checked:** at the start of each turn, before a retry of a verification gate, and when trust is revoked. Without trust, running project servers stop. A turn uses the bytes that were hashed.

### 3.2 Tools and permissions (D6)
- A tool is called `mcp__<server>__<tool>`; no built-in starts with `mcp__`. Characters other than letters, digits, `_`, `-` become `_`. A name over 64 characters, or equal to another after this, ends in a hash of the original.
- Offered per turn: at most 128 tools and 64 KB of definitions. Descriptions are cut at 1,024 characters. Schemas are reduced to a fixed list of keywords, so a strange schema cannot make the provider refuse the whole request. What is left out is reported.
- The list is read when a server starts and stays fixed until it restarts. If a definition differs then, "Allow session" for that server ends.

| MCP tool call by the native agent | Verdict |
| :--- | :--- |
| Plan mode or untrusted workspace | Not offered, and denied |
| `mcp_denylist` (global or project) matches | Denied |
| An argument names a protected path or one outside the workspace | Asks, always |
| Supervised | Asks; "Allow session" counts |
| Auto-Workspace and YOLO | Asks, unless allowed for the session or listed in the user's `mcp_allowlist`. That list never applies to `project-` servers |

- Hints such as `readOnlyHint` are untrusted: they can only make a rule stricter (§5). Every text argument is checked as a path, whatever its name; if there are too many, a very long one, or a `file:` URL that is not plain, the call asks. An argument called `command` does not turn the call into a shell command, so the shell allowlist never applies.
- Hooks see these calls like any other. Calls run one after another. Every call marks the context as tainted before it runs.
- **Results** are text only (32,000 characters, then a visible cut); other content becomes a one-line note. The values of the server's secrets are removed, then `redact_secrets` runs. The same applies to errors and `stderr`, which goes only to status messages.
- **External backends** do not get MCP tools from Zeal. They use their own configuration, as today.

### 3.3 Processes and failures
- Programs are looked up with `resolve_outside_workspace` and run in a `ManagedChild`, registered as children for D18. Beyond `ZEAL_*`, provider keys and variables with `TOKEN`, `SECRET`, `PASSWORD`, or `_KEY` in the name are removed unless `env_from` names them.
- **Limits:** start 60 s, call 120 s (global `timeout_secs`, at most 600), shutdown 2 s, message 4 MiB, 10 minutes unused before a stop, not counting the time a turn holds the server's tools. A turn waits at most 10 s for servers and then starts without the slow ones, with a notice. HTTP redirects are not followed.

| Event | Behaviour |
| :--- | :--- |
| Crash or oversized message | The call returns an error that it may have run. No automatic repetition. New start in the next turn; after 3 failed starts only by `/mcp restart` |
| Hang | The call times out, and a `stdio` server is stopped |
| Lines that are not JSON | Skipped, as some servers log to stdout. After 100 the server is stopped |
| Cancel | The turn ends at once; the server is told and keeps running |
| Rewind | `stdio` servers of the workspace stop before files change, and start again when needed. Effects outside the workspace cannot be undone |
| The server asks for user input or sampling | Refused; the call returns an error |

## 4. Plugins and Skills
- A plugin is `<config_dir>/plugins/<id>/plugin.toml`: `id`, `name`, one `[server]` (same keys as above), `[[mentions]]` with `pattern`, `tool`, and `args`, and an optional `skills/` directory. Unknown keys are errors; a broken plugin is listed with its reason and nothing else fails.
- Built in: `github`, off until `[plugins.github] enabled = true`. It uses GitHub's own HTTP server in its read-only mode with `bearer_from = "secret:github"`, and offers `pr/<n>`, `issue/<n>`, and `<owner>/<repo>/pr/<n>`. `url` and `bearer_from` can be overridden. Owner and repository come from the `origin` remote; the repository controls it, so the shown label names them. An installed plugin cannot reuse a built-in ID or the name of a configured server.
- `zeal auth set-secret <name>` stores a secret in the OS keychain under its own prefix, so no server can name a provider key.
- **Skills:** the first of global, plugin, then project skills with a name wins. Today project skills win; that changes (D19). Project skills must lie inside the workspace and are loaded only without a trust restriction. `ListExtensions` returns all skills with scope, path, size, and state (`active`, `shadowed`, `untrusted`, `invalid`).

## 5. Mentions

| Mention | Attaches |
| :--- | :--- |
| `@path`, `@path:10-40`, `@"a b.rs"` | A file or lines of it, up to 24,000 bytes |
| `@dir/` | File list and symbol outline, up to 8,000 characters |
| `@symbol:Name` | Source of up to 5 definitions with that exact name |
| `@git-diff`, `@git-staged`, `@git-branch`, `@commit:<sha>` | A diff without protected files |
| `@<plugin>:<item>` | Result of the plugin's one declared call |

- At most 20 mentions and 64,000 bytes per message. A mention starts the text or follows a space or bracket. What does not look like one of these, such as `@param`, stays text. A mention that fails is shown with its reason, to user and model, and the turn goes on.
- Files follow the rules for pins: canonical path inside the workspace, not protected, regular UTF-8 file, checked again when read, redacted. Git runs through the isolated runner, without external diff programs.
- Content is framed as `<zeal-context kind="mention" trust="data">`. It is read when the turn starts and never searched for further mentions. Tool output, files, and `SendMessage` text are never searched either.
- **A plugin mention needs no prompt**, in every mode and also in an untrusted workspace, because the user typed it and the user's own manifest fixes tool and arguments. It is refused, not asked, if the denylist or a hook refuses it, or if the server declares the tool as writing or destructive. It is audited as `mention:user_request` and taints the context first.
- For external backends the content is added after the prompt, so that their `/commands` still work. A space is put after each `@` in it, because these agents may read an `@path` themselves without asking.

## 6. Side Chat
- `/side <question>` sends one request without tools to `[side_chat] model`, else to the native session's model, else to `llm.default_model`. It works in sessions of every backend but needs an API key.
- It gets the last 24,000 characters of the main conversation as `data`, up to 10 earlier side answers (`/side new` starts afresh), and local mentions. Plugin mentions are refused, so it reaches nothing outside the workspace. It runs beside a main turn, one question at a time per session, 120 s at most, and has its own cancel. The answer arrives whole. If the question was rewound meanwhile, the answer is dropped, and a question asked during a rewind goes with it.
- Usage goes to the ledger with `turn_count = 0`. The answer is redacted before it is stored.
- **Promote** (`/side add`) attaches question and answer to the next main message, once, as `data`. Until then neither the main context nor a compaction nor a rewind seed contains any of it.

## 7. Protocol 7 and Control Plane (D18)

| Commands | Privileged? |
| :--- | :--- |
| `SendPrompt`, `SendSideChatMessage`, `PromoteSideChatToMain`, `RestartMcpServer` | Yes. They can read through a server without a prompt, spend money, change the main context, or start a program |
| `ListExtensions`, `CancelSideChat` | No. The list has no values, only names of variables |

Persisted events: `ContextAttached`, `ExtensionNotice`, `SideChatQuestion`, `SideChatAnswer`, `SideChatPromoted`. Direct reply: `ExtensionList`. **SQLite stays at schema 3.** Pull request #8 also uses protocol 6 and schema 3; if it merges after this, it takes 8 and 4; if before, with 7 and 4, this slice takes protocol 8.

## 8. Cut from this slice
- OAuth and multi-account, the older SSE transport, MCP resources, prompts, sampling, and elicitation, change notifications, installing plugins from Git, presets other than GitHub, project plugins, servers from `.mcp.json`.
- The Internal MCP Bridge, sharing plugins with external agents, MCP usage counters.
- `@` completion list in the composer and remote search (moves to the GUI phase or a follow-up), bare `@github`, `@terminal`, `@diagnostics`, `@browser`, `@thread`, pinning a mention, mentions in `zeal run` and ACP mode. Skill switches, editing, and import. Side Chat streaming, plugin mentions, "turn into task".

## 9. Interpretations & Remaining Risks
1. §8.1 says YOLO asks for external actions "(configurable)". `mcp_allowlist` is that setting.
2. Tool descriptions enter the request without tainting. They come only from servers that the user configured or trusted.
3. Pasted text is not told apart from typed text. A pasted mention can cause one bounded read, which is shown.
4. A server runs as the user and can read the user's files. Process ancestry remains the only barrier until sandboxing (D20).
