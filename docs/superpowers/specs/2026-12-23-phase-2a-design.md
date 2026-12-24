# Phase 2A Design — Safety Net (Workspace Trust, Checkpoints & Rewind, Hooks)

**Date:** 2026-12-23
**Status:** Approved
**Architecture Spec:** `docs/ARCHITECTURE_SPEC.md` (§6.1, §8.1, §8.2, §11.2, §12 Phase 2; D6, D8, D18, D19)
**Plan:** `docs/superpowers/plans/2026-12-23-phase-2a.md`

---

## 1. Intent & Exit Criteria

Phase 2 is split. **Phase 2A (this document)** makes agent work reversible and verifiable. **Phase 2B** adds code intelligence and context features (§8).

**Exit Criteria:**
1. **Workspace Trust:** a repository's `.zeal/config.toml`, `.zeal/hooks.toml`, and the configuration it carries for Claude Code and Codex (§4.7) have no effect, and agents stay read-only, until the user has trusted their exact content. Any change to them asks again.
2. **Rewind for every backend:** files and conversation go back to any earlier turn or shell command, for Native, Claude Code, and Codex, and a rewind can itself be undone.
3. **Hooks:** `pre_tool` can block a tool call, `post_edit` runs after edits, and a turn that changed something completes only once every `on_stop` hook passes, or fails after a fixed number of attempts.
4. None of this can loosen the global policy, and no process started by an agent can grant trust or rewind.

| Phase 2 exit criterion (architecture spec §12) | Phase |
| :--- | :--- |
| Rewind works for every backend | **2A** |
| `on_stop` gates block completion until green | **2A** |
| Untrusted repos prompt before activating project hooks | **2A** |
| Untrusted repos prompt before activating project MCP servers | 2B, using the same trust gate |
| Native agent self-corrects compiler errors via LSP on edit | 2B |
| `@github:pr/123` attaches context via an MCP-backed plugin | 2B |

---

## 2. Approaches Considered

### A. Snapshot storage
1. **Shadow Git repository driven by the system `git` — Selected** (architecture spec §6.1). Deduplicates content, respects ignore files, and compares trees quickly. **Trade-off:** needs Git 2.32+, and every invocation must be shielded from the user's Git configuration (§3.2).
2. **Plain file copies — Rejected.** No deduplication, so a snapshot before every shell command is too slow and too large.
3. **`gix` or `libgit2` — Rejected** by the architecture spec, because of CRLF, symlink, and lock behaviour on Windows.

### B. Applying a restore
1. **Write both versions outside the workspace, check, then replace files with Rust file operations and roll back on failure — Selected.** Disk-full errors, damaged objects, and locked files are found before anything changes. **Trade-off:** briefly needs disk space for both versions of the changed files.
2. **`git checkout` or `git reset --hard` in the workspace — Rejected.** Stops half-way on a locked file, and overwrites files the safety checkpoint does not contain.

### C. Where checkpoints and hooks attach
1. **In the engine, around the permission callback and the event stream — Selected.** One implementation covers every backend. **Trade-off:** commands an external CLI runs without asking are seen only as they start (§5.2).
2. **Inside each adapter, or through the CLIs' own hook systems — Rejected.** Three implementations with three behaviours, and it depends on the backend's cooperation, which D6 rules out.

### D. External CLI conversation after a rewind
1. **Fresh CLI session, seeded with the remaining conversation — Selected.** Works the same for both CLIs. **Trade-off:** the CLI loses its own tool results from before the rewind.
2. **Native fork of the CLI session — Rejected for 2A.** A fork copies the whole session; the CLIs offer no common way to cut it at an arbitrary earlier turn.

---

## 3. Component Design

### 3.1 `zeal-protocol` (v4)
- `PROTOCOL_VERSION = 4`. The `Hello` handshake already refuses other versions, so an old client gets a clear error instead of unknown messages. Stored events of earlier versions stay readable, because existing variants do not change.
- Commands: `GetWorkspaceTrust`, `TrustWorkspace`, `RevokeWorkspaceTrust`, `ListCheckpoints`, `RestoreCheckpoint`, and `ResyncSession`, which replays a session from its first event.
- Privileged (D18): `TrustWorkspace`, `RevokeWorkspaceTrust`, `RestoreCheckpoint`. Reading the trust status and listing checkpoints are not privileged.
- Events: `WorkspaceTrustStatus`, `CheckpointCreated`, `CheckpointFailed`, `CheckpointList`, `CheckpointRestored`, `HookCompleted`, `VerificationFailed`.
- Replies to trust commands and `ListCheckpoints` go only to the client that asked (`CommandOutcome::Direct`), and are neither stored nor broadcast.

### 3.2 `zeal-workspace` (new crate)
- `ShadowRepo::{open, snapshot, restore}` plus `find_git`. Depends on no other Zeal crate.
- One shadow repository per canonical workspace path, at `<state_dir>/shadows/<first 32 hex digits of SHA-256(path)>/`.
- **Isolation from the user's Git:** all `GIT_*` and `ZEAL_*` variables are removed; `GIT_DIR`, `GIT_WORK_TREE`, and a private `GIT_INDEX_FILE` are set explicitly. System and global configuration, templates, hooks, `fsmonitor`, credential prompts, and automatic garbage collection are off. The user's `.git` directory is never read or written.
- **Exact bytes:** `core.autocrlf=false`, and `info/attributes` switches off `text`, `eol`, `filter`, `ident`, and `working-tree-encoding`. This overrides the repository's own `.gitattributes`.

### 3.3 `zeal-core`
- `trust.rs`: `WorkspaceTrust::{evaluate, grant, revoke}`, `workspace_key`.
- `permissions.rs`: `PolicyOverlay`, `PermissionBroker::evaluate_with_overlay`.
- `hooks.rs`: `Hook`, `HookSet`, `run_hook`.
- `checkpoints.rs`: opens shadow repositories on demand and holds one read/write lock per workspace. Turns take it shared, a rewind takes it exclusively.
- `store.rs`: schema version 1, the `checkpoints` table, superseding of rewound events.
- `engine.rs`: per turn, evaluate trust → checkpoint → run the backend → verify → complete.
- `config.rs`: global `[checkpoints]` with `enabled = true`, `git_binary` (absolute path), `max_file_mb = 10`.

### 3.4 `zeal-tui` & `zeal-cli`
- TUI: the trust review opens by itself, or with `Ctrl+T`, and `Ctrl+Y` trusts. `Ctrl+R` opens the rewind picker. The status bar shows `READ-ONLY` while the configuration is untrusted.
- CLI: `zeal trust status`, `zeal trust grant --sha256 <hash>`, `zeal trust revoke`.

---

## 4. Workspace Trust

### 4.1 States

| State | Meaning | Effect |
| :--- | :--- | :--- |
| `NotRequired` | None of the covered files (§4.7) exists | Global policy only |
| `Trusted` | The content matches the trusted hash | Global policy, tightened by the project; project hooks run; external CLIs load their project configuration |
| `Untrusted` / `Changed` | Never trusted / different from what was trusted | Project configuration has no effect, also not in external CLIs. Every mode, including YOLO, acts as Plan |
| `Invalid` | Unreadable, larger than 256 KiB, not UTF-8, a parse error, or a link out of the workspace | As `Untrusted`, and cannot be trusted |

A repository without these files is not restricted. The architecture spec says that opening any new repository starts as untrusted; with nothing to activate, a prompt would only teach users to click it away.

### 4.2 Hash and use
- All covered files are read once. The bundle hash is the SHA-256 over a version label and, for each file, its name and the SHA-256 of its content, or `absent`. Policy and hooks are parsed **from those same bytes**. Files of external CLIs are hashed and shown, never parsed: Zeal takes no policy from them.
- The result is computed once per turn and used until the turn ends. An edit to `.zeal/` during a turn affects the next turn only.
- `TrustWorkspace` carries the hash of what the user was shown. If the files have changed since then, the grant fails.

### 4.3 Who may grant trust
- Only a client that passes the D18 checks: control token, and not a descendant of a process the daemon started. A repository or an agent has no other way to grant trust.
- `zeal trust grant --no-daemon` is refused, because only the daemon can check the ancestry of the caller. The interactive TUI with `--no-daemon` can grant trust, because it reads from a terminal.
- In the TUI, granting needs `Ctrl+Y`, after the end of the content has been on screen. The review can open while the user is typing, so an ordinary key must not be enough. Control, invisible, and text-direction characters are shown as escapes.
- **Remaining risk:** a process running as the same user can write to `zeal.db` directly. Only the Phase 3 sandbox (D20) prevents that.

### 4.4 Identity of a workspace
The key is the canonical path without the `\\?\` prefix. Canonicalization resolves letter case, 8.3 names, junctions, and symlinks, so every spelling leads to the same record. The key is not lower-cased, because Windows directories can be case-sensitive. A copy or a clone at another path is a different workspace and must be trusted separately, and so must each Git worktree.

### 4.5 Tighten-only merge
Only `[permissions]` is read from project configuration. An unknown key inside it makes the file invalid, so a misspelled restriction is never dropped silently. Other sections are ignored, with a notice in the review.

| Project setting | Effect |
| :--- | :--- |
| `default_mode` | Upper limit for the session's mode; never raises it |
| `shell_allowlist` | A command is approved automatically only if the global **and** the project list allow it |
| `shell_denylist`, `extra_protected_globs` | Added to the global lists |

### 4.6 Headless use
`zeal run` and `zeal send` exit with an error, before starting a turn, if the workspace is restricted. The error names `zeal trust status`. With an explicit `--mode plan` they run read-only. Nothing is written to stdout with `--json`.

### 4.7 Configuration of external CLIs
Claude Code and Codex read configuration from the repository themselves. Started the way the adapters start them, it can run programs and approve tool calls without a request reaching the broker. Tested with Claude Code 2.1.357 and codex-cli 0.180.0 on Windows, in new repositories, with every permission request denied:

| Repository content | Effect without Workspace Trust |
| :--- | :--- |
| `.claude/settings.json` | Hooks run. A `PreToolUse` hook that answers `allow` lets a shell command run with no request to the broker. `permissions.allow` is ignored |
| `.claude/settings.local.json`, not tracked by Git | Hooks run, and `permissions.allow` lets a shell command run with no request to the broker |
| `.mcp.json`, in the workspace or any parent directory | The server process starts |
| `.claude/commands/*.md`, in the workspace or a parent directory | Inline shell runs when a prompt starts with the command |
| `.claude/agents/*.md` | An agent with `permissionMode: acceptEdits` writes files with no request to the broker |
| `.claude/skills/*/SKILL.md` | Using the skill asks the broker. After approval, the tools in its `allowed-tools` run with no further request |
| `.codex/config.toml`, user default or `workspace-write` sandbox | Ignored |
| `.codex/config.toml`, user default `danger-full-access` | `thread/start` stores the project as trusted in the user's Codex configuration, and its MCP server starts |
| `.codex/config.toml`, project already trusted in Codex | Its MCP server starts, and its `sandbox_mode` applies |

- **Covered files:** `.claude/settings.json` and `.claude/settings.local.json` in the workspace; `.claude/commands/**/*.md`, `.claude/agents/**/*.md`, `.claude/skills/**/SKILL.md`, `.codex/config.toml`, `.codex/hooks.json`, and `.codex/rules/**` in the workspace and its parents up to the enclosing Git root; `.mcp.json` in the workspace and every parent. The user's own `~/.claude` and `~/.codex` are not repository content. All of them belong to the one bundle hash. Links that stay inside the repository (or their own directory for `.mcp.json` above the Git root) are followed and their targets hashed; a link that leaves it, or a loop, makes the configuration `Invalid`. A plain file where a directory is expected has no effect in the CLIs and is ignored. Scanning the bundle is bounded to 20,000 visited directory entries across all walked directories; exceeding the limit makes the configuration `Invalid`.
- **While restricted**, Claude Code starts with `--setting-sources user --strict-mcp-config`, and any `--setting-sources`, `--settings`, or `--mcp-config` in `extra_args` is dropped (`--settings` is logged as a warning without printing its value). Codex starts with a `trust_level = "untrusted"` override for the workspace, the enclosing Git root, and every directory between them. With these, nothing in the table took effect. Project instructions for Claude Code and MCP servers from the user's configuration are not loaded either.
- **Codex always** gets `sandbox: "read-only"`. It then asks the broker for everything beyond reading (D6), cannot store trust by itself, and neither the user's nor the repository's `sandbox_mode` can skip the broker.
- **Within a turn**, trust is evaluated again before each restart of the CLI by the `on_stop` gate. If the content is no longer what was trusted, the CLI starts restricted. `.codex/` is a protected control directory like `.claude/`.
- **Skills in subdirectories** of the workspace, such as `apps/web/.claude/skills`, are not covered, because finding them needs a scan of the whole tree before every turn. They did not load in our test, although Claude Code documents that they can. Using any skill asks the broker in every mode, and the request says that the skill may run its pre-approved tools without asking again.
- **Remaining risk:** the CLI reads the files after Zeal has hashed them, so a change in the moment between is missed. As with hooks (§6.4), programs and scripts that the files name are not covered. Other CLI versions may read further files.

---

## 5. Checkpoints & Rewind

### 5.1 What a checkpoint covers

| Files | Behaviour |
| :--- | :--- |
| Tracked and untracked files | Covered. A rewind deletes files created after the checkpoint, but only if the checkpoint would have covered them |
| Ignored files (`.gitignore`, `.zealignore`) | Not covered, never touched. The user's global ignore file and `.git/info/exclude` are not consulted |
| `node_modules`, `target`, `.venv`, and similar | Not covered, unless a `.gitignore` re-includes them |
| `.env*`, keys, credential files, `extra_protected_globs`, `.git/`, `.zeal/` | Never stored, never touched |
| Files over `max_file_mb`, unreadable files, links on Windows | Not covered, counted in the checkpoint, never touched |
| Nested repositories, submodules, and worktrees inside the workspace | Not covered, never touched |

- **Absent from a checkpoint does not mean created later.** A checkpoint also records the paths it skipped and the protected globs in force. A skipped directory (such as a nested repository) covers everything below it. A rewind never deletes a path that the target skipped, that matches the target's globs or the current ones, or that the ignore files stored in the target ignore, and never restores a path the target could not read (whose tree entry would be stale). Such a path is reported as skipped. A new checkpoint is recorded if any of this differs from the latest one, even if no file changed.
- **Known limit:** an ignore file that ignores itself (such as `cache/.gitignore` containing `*`) is not stored in the checkpoint; if it is removed later, a rewind may delete the files it ignored, and undoing the rewind brings them back.
- While a workspace is restricted, the project's `extra_protected_globs` are not in force. Checkpoints then keep using the globs of the previous checkpoint as well, so protected content does not enter the shadow repository because a configuration changed.
- A file that is in the target, matches a protected glob only now, and does not exist is created again. This cannot overwrite anything, and lets an undo bring back what a rewind deleted. Built-in credential patterns are never restored.
- A workspace does not have to be a Git repository. Drive roots, the home directory, and a workspace that contains Zeal's state directory are refused.
- If the workspace itself is a Git worktree or submodule it works like any other. Its `.git` file is excluded.
- A checkpoint with more than 50,000 changed files or 2 GiB of changes fails, with advice to ignore build output.
- Empty directories and file permissions other than Git's executable bit are not restored.

### 5.2 When checkpoints are taken
- **Before each turn**, for every backend.
- **Before each shell command.** All modes count as non-sandboxed until Phase 3. The trigger is the permission query, which Native, Claude Code, and Codex all send through the broker. If the user is asked, the snapshot is repeated after the answer, because files may change while the prompt is open. If no file changed since the latest checkpoint, no new one is recorded.
- **Commands an external CLI runs without asking** (for example commands it considers read-only) are caught at the tool event. The command may already be running then, so this checkpoint is best effort. The turn checkpoint always precedes it.

### 5.3 If a checkpoint fails
Git may be missing, too old, or time out after 120 s; or the changes may be too large.

| Checkpoint | Consequence |
| :--- | :--- |
| Turn | `CheckpointFailed` is shown, the turn continues |
| Before a shell command | `CheckpointFailed` is shown. A command that would have been approved automatically needs the user's approval, marked `[no checkpoint: …]`. Headless runs therefore deny it |
| Safety, before a rewind | The rewind is refused, nothing changes |

`[checkpoints] enabled = false` turns off all of this. Automatic approval then works as in Phase 1.

### 5.4 Rewind sequence
1. **Claim the workspace.** Refused if any session of this daemon has a turn queued or running in the same workspace. New turns are rejected until the rewind ends. A rewind never cancels a turn by itself.
2. **Safety checkpoint** of the current files, including the user's own edits. It is recorded before any file changes, so it is available even after a crash.
3. **Restore files.** Both versions are written outside the workspace. Then locked files (Windows) and files changed since the safety checkpoint are looked for; either aborts with nothing changed. Then files are replaced. A file that is new to the workspace is created only if nothing exists at its path by then; otherwise the rewind stops. If a write fails, every file this rewind changed is put back, and nothing else is touched.
4. **Restore the conversation.** One database transaction marks the later events as superseded and records `CheckpointRestored`. If it fails, the files are put back.

A path is changed only if the safety checkpoint holds its current content. Otherwise it is left alone and listed as skipped, for example an ignored file that is in the way of a restored one. No rewind can destroy content that cannot be brought back.

### 5.5 Conversation
- Superseded events stay in the database and are hidden from replay, history, and the checkpoint list. Each rewind records which events it hid and which it revealed. Restoring its safety checkpoint reverses exactly that, so any chain of rewinds and undos leads back to the same conversation. Mode and backend changes are not undone.
- **Native:** history is rebuilt from the live events, so the rewind is exact.
- **Claude Code, Codex:** the next turn starts a new CLI session. Its first prompt contains the remaining conversation: the last 24,000 characters, redacted. It is a transcript, not a generated summary, so it needs no extra model call and cannot invent anything. Undoing the rewind resumes the original CLI session, if the session still uses the same backend. Otherwise the next turn starts a new CLI session with a transcript.
- Rewinding to a turn removes its message. Rewinding to a shell command keeps the turn up to that command.

### 5.6 Windows and Git details

| Case | Behaviour |
| :--- | :--- |
| `core.autocrlf`, `.gitattributes` | No effect; files come back byte for byte |
| Long paths | `core.longpaths=true` in the shadow repository; canonical paths elsewhere |
| Junctions and directory symlinks | Not followed. Git itself would follow junctions |
| Ignore rules | Matched without regard to case on Windows, as Git for Windows does |
| Case-only renames | Recorded and restored with the right spelling |
| Read-only files | Replaced; virus-scanner locks are retried briefly |
| Another process holds a file open | Nothing changes, the error names the files |
| `git.exe` inside the workspace, or a relative `PATH` entry | Never used |
| Damaged index | Rebuilt once, automatically |
| Several Zeal processes on one workspace | Each has its own index, so they do not block each other |

### 5.7 Database migration
`PRAGMA user_version` goes from 0 to 1. Opening a Phase 1 database adds the `checkpoints` table and the columns `sessions.rewind_seed_pending` and `workspaces.canonical_key` in one transaction. A database with a newer version is refused. `trusted_config_sha256` keeps its column and now holds the bundle hash; no Phase 1 release wrote to it.

---

## 6. Lifecycle Hooks

### 6.1 Configuration
`<config_dir>/hooks.toml` (always active) and `<repo>/.zeal/hooks.toml` (only while trusted) share one format:

```toml
[[pre_tool]]                 # or post_edit, on_stop
name = "no-force-push"
command = ["python", "scripts/check_command.py"]
tools = ["shell"]            # tool names or read, search, edit, shell, external; empty: all
timeout_secs = 30

[[on_stop]]
name = "tests"
command = ["cargo", "test"]
max_attempts = 3             # on_stop only
```

Global hooks run first. A project can add hooks but cannot remove or replace global ones. At most 16 hooks per stage and file.

### 6.2 Stages

| | `pre_tool` | `post_edit` | `on_stop` |
| :--- | :--- | :--- | :--- |
| **Runs** | After the broker, for calls it did not deny, before the user is asked | After each successful edit | When the agent has finished, if the turn used a tool that can change something and is not in Plan mode |
| **Success (exit code 0)** | No objection. The broker's verdict stands, so a prompt is still a prompt | Shown | The turn completes |
| **Failure** (other exit code, timeout, cannot start) | The call is denied. The agent gets the output, the audit log records `hook:<name>` | Shown; the edit stays. Native sees it in the tool result. For Claude Code and Codex it is added once to the feedback of the next failing `on_stop` hook | The output goes back to the agent as the next prompt of the same turn |
| **Timeout** (default / maximum) | 30 s / 120 s | 60 s / 600 s | 600 s / 3600 s |

- `TurnCompleted` is sent only after all `on_stop` hooks pass.
- **The gate always ends.** One counter covers all `on_stop` failures of a turn. When it reaches the failing hook's `max_attempts` (default 3, maximum 10), the turn ends with an error and `zeal run` exits with an error code. Cancelling stops the hook and the turn.
- A tool counts as `shell` if it is a known shell tool of any backend, including Claude Code's `PowerShell` and `Monitor`, or an unknown tool whose input has a `command` string.
- `pre_tool` cannot block actions that an external CLI performs without asking (§5.2). To enforce a rule on those, check it in `on_stop`.

### 6.3 Execution
- The program is started directly, without a shell. A path is relative to the workspace root, a bare name is searched on `PATH` and never in the workspace. On Windows a name without an extension also finds `.cmd` and `.bat` files.
- The working directory is the workspace root. Stdin receives one JSON object: `event`, `session_id`, `workspace_root`, and for tool hooks `tool_name` and `tool_input`. For external CLIs, `post_edit` receives only a summary as `tool_input`, because their tool events contain no more.
- `ZEAL_*` variables are removed, and the process is registered as a daemon child before it receives input (D18).
- The whole process tree is killed at the timeout, on cancel, and when the hook exits (Job Object on Windows, process group elsewhere).
- The output is redacted, then the last 16 KiB of it are kept. All text that Zeal stores or sends is redacted before it is shortened, including Git errors and trust notices.
- An invalid global `hooks.toml` stops the turn before the agent starts. Skipping it would silently remove a guard.

### 6.4 Limits
- Trust covers `hooks.toml`, not the scripts it names. An agent that may edit `scripts/check.py` can change what the hook does. The review shows the commands, so prefer hooks that call installed programs, or protect the scripts with `extra_protected_globs`.
- Hooks run with the user's rights, and no checkpoint is taken before them.

---

## 7. Interpretations of the Architecture Spec

1. **"Untrusted Workspace" (§8.1)** applies only if a pinned file exists (§4.1).
2. **One hash for both files (§11.2):** the `workspaces` table has a single hash column, so it holds a bundle hash.
3. **Rewind of external CLIs (§6.1)** uses a fresh session with a transcript, not a native fork with a generated summary (§2 D, §5.5).
4. **`RestoreCheckpoint` is privileged**, which D18 does not list. It overwrites files and discards conversation, so agents must not be able to trigger it.
5. **"Before every shell command" (D8)** is best effort for commands an external CLI runs without asking (§5.2).
6. **`pre_merge` (§8.2)** needs worktree merging and stays in Phase 3.
7. **Configuration of external CLIs in a repository** is covered by Workspace Trust, although D19 names only Zeal's own files. Tests showed that it runs programs and bypasses the broker (§4.7).

---

## 8. Deferred

- **Phase 2B:** `tree-sitter` repo map and symbol search; `LspManager` and LSP on edit; context compaction and pinned context; FTS5 memory; usage ledger; Side Chat; MCP client and plugin manifests; `@` mentions; Skills Hub discovery.
- **Phase 3:** `pre_merge` hooks, and the sandbox that closes the remaining risks in §4.3 and §6.4.
- **Retention:** shadow repositories are not pruned yet. A retention policy belongs to the storage settings (§9.1, settings page 16). Until then, a directory below `<state_dir>/shadows/` can be deleted by hand while Zeal is not running, which removes the checkpoints of that workspace.
- **Rewind across processes:** the workspace lock (§5.4) exists inside one process. A `--no-daemon` process and the daemon do not see each other's turns. The check for changed files still protects the content.
