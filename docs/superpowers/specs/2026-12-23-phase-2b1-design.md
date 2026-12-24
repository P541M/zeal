# Phase 2B-1 Design — Code Intelligence (Symbol Index, Language Servers)

**Date:** 2026-12-23
**Status:** Proposed
**Architecture Spec:** `docs/ARCHITECTURE_SPEC.md` (§3, §5.1, §5.3, §8.1, §11.1, §12 Phase 2B; D16, D18, D19)
**Builds on:** `docs/superpowers/specs/2026-12-23-phase-2a-design.md`
**Plan:** `docs/superpowers/plans/2026-12-23-phase-2b1.md`

## 1. Intent & Exit Criteria

1. The native agent corrects a compiler error by itself from language server diagnostics after an edit.
2. The native agent starts each turn with a compact, ranked map of the repository, and can call `symbol_search` and `ast_outline`.
3. A project's `[lsp]` settings have no effect until the user has trusted their exact content.
4. An edit never fails or hangs because a language server is slow, missing, or crashed.

Later slices: compaction, FTS5 memory, usage ledger (2B-2); MCP client, plugins, `@` mentions, Skills Hub, Side Chat (2B-3); sharing this with external CLIs (Phase 3).

## 2. Decisions

| Question | Decision | Rejected |
| :--- | :--- | :--- |
| Shared process code | New leaf crate `zeal-process`, holding today's `zeal-agents/src/process.rs`. `zeal-agents` re-exports it, so its paths stay valid | `zeal-tools` depending on `zeal-agents`; a third copy of the Job Object code |
| Location of the features | `zeal-tools::symbols` and `zeal-tools::lsp`, as in the architecture spec. `zeal-core` decides policy: trust, protected paths, configuration | LSP client in `zeal-core` |
| LSP types | Own `serde` types for the few messages used, and `url` for file URIs | `lsp-types`: large, and its URI type does not convert Windows paths |
| Where diagnostics attach | The engine's existing `after_tool` callback, after the `post_edit` hooks, because a hook may reformat the file | Inside the native agent loop |
| Late diagnostics | One bounded check before the turn ends, sent back like a failed `on_stop` hook | Longer waits after every edit |

## 3. Symbol Index

- **Languages:** Rust, Python, TypeScript (`.ts`, `.tsx`). Grammars are compiled in, with Zeal's own queries: the query bundled with the TypeScript grammar finds no classes or functions.
- **Content:** name, kind, file, lines, container, and a one-line signature. A signature ends before the body or the `=`, so values of constants never enter it. Default values of parameters are replaced by `…`. It has at most 160 characters and no control characters.
- **Files:** the walker of `search_files`: `.gitignore` and `.zealignore` apply, links and junctions are not followed, `.git`, `.zeal`, and `.env*` are excluded. The built-in secret names and `extra_protected_globs` are excluded too.
- **Limits:** 5,000 files, 512 KiB per file. Only files whose size or modification time changed are parsed again. Refreshing has a deadline (1.5 s at turn start, 10 s for a tool). A partial index is used, labelled as partial, and completed by later refreshes.
- **Ranking:** the number of other files that mention the name, divided by the number of definitions with that name. Symbols in files changed in the last 24 hours count double, unless more than 20 files changed.
- **Repo map:** the best symbols grouped by file, at most 6,000 characters, redacted, at the end of the system prompt. It is fixed during a turn, so prompt caching keeps working. `[repo_map] enabled`, `max_chars`.
- **Permissions:** `symbol_search` counts as a search and `ast_outline` as a read. Both work in Plan mode and in untrusted workspaces, because nothing is executed. `ast_outline` refuses paths outside the workspace and excluded files.

## 4. Language Servers

### 4.1 Lifecycle
- One server per canonical workspace and server name, shared by its sessions. It starts in the background when the native agent reads or is allowed to edit a matching file, never in Plan mode. Reading a file first gives the server time to load and records the errors that already exist.
- `zeal-core` creates the manager only for the real binary (`with_code_intel()`), so unrelated tests start no processes.
- A server stops after 10 minutes without use, when its settings change, and at once when trust is revoked. After three failed starts it stays off until its settings change or Zeal restarts.
- **Process rules:** `ZEAL_*` is removed, and the process tree is in a Job Object (Windows) or process group (Unix). The PID is registered before the first message and unregistered only after the process has ended. The per-turn registration of 2A would drop it at the end of the turn, and code started by the server could then approve permissions (D18).

### 4.2 Diagnostics after an edit
- Zeal sends the new text (`didOpen` or `didChange`, then `didSave`) and waits at most `wait_ms` (default 800, maximum 5,000) for diagnostics of that version, plus 150 ms of quiet, because servers publish in stages.
- **Confirmation:** `rust-analyzer` publishes nothing after an edit that changes no results. Zeal therefore also sends `textDocument/diagnostic` if the server supports it, and counts the answer as confirmation. Answers count only once the server reports that it has loaded, and a request the server cancels is repeated. While an answer is expected, a publish confirms nothing, because it may be the first of several stages. Each answer replaces the previous one; published errors that no answer contained are kept. A running `cargo check` is awaited within the same limits.
- Reported are errors and warnings that were not there before, in any workspace file, compared by severity, code, and message without line numbers. At most 20 entries and 4,000 characters, errors first, redacted.
- **The result of the edit never becomes an error.** One line states what happened:

| Situation | Text after the edit result |
| :--- | :--- |
| New problems | `[diagnostics] rust: 1 new error`, then one line per problem |
| None, confirmed for this version | `[diagnostics] rust: no new problems` |
| No answer in time | `[diagnostics] rust: no result yet` |
| Not installed, blocked, or failed | The reason, once per turn |

- **Before the turn ends**, if it edited files, Zeal waits up to `final_wait_ms` (default 15,000, maximum 30,000). Errors the agent has not seen are sent back as the next prompt, at most once per turn, before the `on_stop` hooks run. It is recorded as `VerificationFailed` with the hook name `language-server`, so the protocol does not change.
- Before this wait, open files that changed on disk are sent again. If a reported file has no earlier state, because it was edited while the server loaded, the prompt says that errors may be older and asks to fix only those the edits caused.
- The wait ends as soon as every edited file is confirmed, and after 3 s for a server that does not report whether it has loaded. A server that does not answer `initialize` within 30 s counts as failed. The default covers the first load: measured in this order, an error made while the server loads came back after 5 to 6 s in a small crate and after 10 s in this repository.
- A project whose server is still loading after that ends the turn without diagnostics. To enforce a check, use an `on_stop` hook.

### 4.3 Which program is started
- Built in: `rust-analyzer`. The user can change it or add servers for other languages in the global `config.toml`, a trusted project in `.zeal/config.toml`: `[lsp.servers.<name>]` with `command`, `extensions`, `language_id`.
- A bare name is searched on `PATH`, on every platform, skipping relative entries and everything that resolves into the workspace. An absolute path from the global configuration must not resolve into the workspace either. Only a trusted project configuration may name a program inside the workspace, as a relative path.

### 4.4 Untrusted workspaces and repository code
Language servers can run code from the repository. `rust-analyzer` runs build scripts and procedural macros, and `cargo` starts programs named in `.cargo/config.toml`. This also matters in a repository without any Zeal configuration, for which 2A asks nothing.

| Workspace | Behaviour |
| :--- | :--- |
| Untrusted, changed, or invalid configuration | No server starts, and running ones stop. Agents are read-only there anyway. The symbol index works |
| Everything else, by default (**static profile**) | Only the server named `rust` starts, with build scripts, procedural macros, `cargo check` off, automatic reload off once the project has loaded, and only for the `Cargo.toml` in the workspace root. The analyzer still reports syntax errors and type mismatches, but not unresolved names, methods, or imports |
| `run_project_code = true` (**full profile**) | Everything the server offers, including `cargo check` in its own target directory. Other servers start only with this setting |

- `run_project_code` is off by default. The user can set it globally, a project in its trusted configuration. A project can also switch it off. The trust review states what the setting and custom commands do.
- **The static profile refuses to start** if the workspace or any directory above it has a `.cargo/config` or `.cargo/config.toml`, a `rust-analyzer.toml` or `.rust-analyzer.toml`, or a `rust-toolchain` file with a `path`. Each can make the tools run a program chosen by the repository, and Cargo and rustup do not stop at a Git root. The user's own Cargo directory above the workspace is exempt. It also refuses if a `Cargo.toml` in the root or above it is a link elsewhere, cannot be parsed, or names a `workspace` (in `[package]` or its old name `[project]`) other than the root or a directory above it, because Cargo then reads the settings of that directory. Paths are compared as written, so one that leads to a parent through a link is refused too. A manifest with TOML 1.1 syntax counts as one that cannot be parsed. The check is repeated before every message with file content, and the server is stopped **before** an edit of such a file is executed. Otherwise permission to edit would become permission to run programs. A rewind, a worktree merge, and a turn of an external agent stop the servers of the workspace, and of workspaces above and below it, until they are done. An external agent may edit files without asking first. A native turn at the same time gets no diagnostics.
- **Checked with rust-analyzer 1.100.1:** in the static profile no build script, macro, or `rustc-wrapper` ran. With `rust-analyzer.toml` or `.cargo/config.toml` in the root they did, so both must block. The same files in a member crate had no effect. `diagnostics.experimental.enable` would add unresolved names, but it also reports valid code that uses generated items, so it stays off.
- **Automatic reload** (`cargo.autoreload`) is on while the project loads and is switched off through `workspace/didChangeConfiguration` as soon as the server reports that it has loaded. If it is off from the start, errors in files opened during the load are never reported (0 of 4 runs, against 4 of 4). If it stays on, a `.cargo/config.toml` with a `rustc-wrapper` that appears later, for example through `git pull`, is run after the next change to `Cargo.toml` (3 of 3 runs, against 0 of 3 with the switch). As a result, a dependency added later is unknown until the server restarts. During the load the check is repeated every 250 ms, and an edit of a `Cargo.toml` stops the server first. It is started again after the edit, with the files whose results were still missing. A file that another program creates together with a manifest change within that interval is not caught. A server that has not reported the end of its load after 300 s is stopped and counts as failed.
- In the static profile the server's working directory is that of its program, so the toolchain file cannot select a different `rust-analyzer`.
- `cargo metadata` may still download dependencies. It does not run them.
- **Trust given in 2A does not carry over.** `[lsp]` was ignored when the user reviewed it, so the bundle hash label becomes `zeal-trust-v3` and every trusted workspace asks once more.

## 5. Cut from this slice
- Built-in setups for `typescript-language-server`, `pyright`, and `gopls`. Each runs or loads repository content in its own way (the first loads `typescript` from `node_modules`) and needs its own static profile. They work as configured servers in the full profile.
- Grammars for JavaScript and Go; call-site lists; ranking over the whole reference graph.
- Settings UI and status display for language servers in the TUI.

## 6. Interpretations & Remaining Risks
1. "Repo map of tracked files" (§5.3) means files that are not ignored. A workspace need not be a Git repository.
2. `run_project_code` in a project widens what runs, like a project hook. It is an executable setting behind trust (§11.1), not a loosened permission.
3. Two sessions in one workspace share the list of known problems, so a problem may be reported to only one of them.
4. In the full profile, an edit to `build.rs` runs without a shell approval. The review says so. The sandbox of Phase 3 (D20) limits it.
5. The grammars are C code that parses repository content inside Zeal's process.
