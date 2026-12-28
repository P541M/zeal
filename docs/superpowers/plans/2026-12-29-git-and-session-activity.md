# Git and Session Activity Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal** — Review the real checkout, retain session PRs and expose both alongside live progress without interrupting chat.

**Architecture** — The workspace crate reads Git. Core resolves the execution target, enforces policy and owns SQLite and GitHub access. Protocol carries typed commands and results through both transports. GPUI renders a session-scoped projection.

**Tech stack** — Rust 2024, isolated Git runner, similar, Tokio, rusqlite, serde, existing read-only GitHub MCP preset, GPUI and headless reducer tests.

**Spec** — [Git and Session Activity design](../specs/2026-12-29-git-and-session-activity-design.md). Read it with [the UI guide](../../UI_STYLE.md) and [architecture](../../ARCHITECTURE_SPEC.md).

## Global constraints

Deliver three PRs in dependency order. Each should leave desktop, TUI and headless clients usable.

| PR | Owner and files | Deliverable |
| --- | --- | --- |
| [#96](https://github.com/P541M/zeal/issues/96) | `crates/zeal-workspace/src/{diff,git_view,lib}.rs`, core engine and store, protocol, GUI Review | Safe checkout identity, change summaries and inspectable local diffs |
| [#95](https://github.com/P541M/zeal/issues/95) | Core store, extensions, protocol, GUI chat | Durable PR cards and opt-in discovery independent of the panel |
| [#94](https://github.com/P541M/zeal/issues/94) | GUI state, titlebar, chat layout and Activity view | Navigation and a responsive overview of the same records |

Paths below are relative to `crates/zeal-<crate>/` as named in each task. Suggested new symbols describe future interfaces. Preserve D6, D18 and D19. No new runtime or GitHub write capabilities. Use existing integration executables, temporary state and repositories, fake MCP responses and deterministic channels. Never require live credentials in CI.

For every wire change update `protocol/src/lib.rs`, `protocol/tests/protocol_roundtrip.rs`, core dispatch and `core/src/store.rs` event classification together. Check `daemon/src/server.rs`, `gui/src/state.rs`, `tui/src/app.rs` and CLI matches for compatibility. Classify sensitive commands and events as privileged. Include direct replies in the checks. Follow the current protocol version policy and coordinate the next version with concurrent work. Never reuse a stale version number from this document.

## Review focus

| Failure to catch | Owning test |
| --- | --- |
| An old response overwrites the active checkout after A → B → A | Task 3 · `late_checkout_reply` |
| A rename exposes a protected path or the staged version disappears | Task 1 · `local_review_boundaries` |
| Failed worktree creation shows local edits | Task 2 · `pending_checkout_never_falls_back` |
| Two repositories share a PR number or a branch is reused | Tasks 4–5 · `links_survive_reopen`, `discovery_is_read_only` |
| A narrow pinned panel covers a permission or steals Escape | Task 7 · `activity_yields_to_decisions` |

## PR 1 · [#96 — Git changes in both checkout modes](https://github.com/P541M/zeal/issues/96)

### Task 1 · Compare without changing the index

**Files** — Modify workspace `src/diff.rs`, `src/git_view.rs`, `src/lib.rs` and `tests/hunk_diff.rs`.

- [ ] Extend the existing repository fixture with `local_review_boundaries`. Stage a change to `a.rs`, return its working content to HEAD, add `new.rs`, rename a tracked file, and include a protected rename, a symlink where supported and a binary file. Assert `assert_eq!(index_only, ["a.rs"])`, `assert_eq!(untracked, ["new.rs"])` and `assert_eq!(index_after, index_before)`. Assert both names of a protected rename are absent, binary counts are absent and the ordinary rename is one row.
- [ ] Run `cargo test -p zeal-workspace --test hunk_diff local_review_boundaries`. Expect the new comparison API to be missing.
- [ ] Add `review_changes(git: &GitBinary, root: &Path, base: Option<&str>, protected: &[String]) -> Result<Vec<ReviewFile>, WorkspaceError>`. A supplied base is the managed base OID. Otherwise resolve HEAD or the unborn empty tree. Use the isolated runner, NUL-delimited paths and rename-aware status. Combine net, staged and untracked sets once per path. Keep index-only changes separate. Filter both rename endpoints before blob reads. Reuse `check_no_symlink_inside`, existing path exclusions, protected globs and `build_hunks`.
- [ ] Define `ReviewFile` with relative path, optional old path, kind, index-only flag, optional added/removed counts and optional unavailability reason. Compute counts under existing output budgets, discard hunk bodies after counting and expose `review_detail` with the same inputs plus `path: &str` returning `Result<WorkspaceFileDiff, WorkspaceError>`. Only accept a path in a freshly validated result. Leave `compute_worktree_diff` and apply IDs compatible.
- [ ] Extend the fixture for unborn HEAD, staged plus unstaged edits, conflicts, deleted files, unsupported text and subdirectory roots. Run `cargo test -p zeal-workspace --test hunk_diff`. Expect all cases including prior selective apply and rollback to pass. Commit the workspace API and tests.

### Task 2 · Resolve checkout identity and persist baseline evidence

**Files** — Core `src/engine.rs`, new `src/engine/changes.rs`, `src/store.rs`, `tests/workspace/gui_backend_queries.rs` and the shared wire files above.

- [ ] Add `pending_checkout_never_falls_back` using the existing echo engine. Put a unique file in the original checkout. Delay worktree confirmation using a channel, then fail it. Assert `assert!(!paths.contains(&local_only))` in both states, and that a confirmed checkout returns its real branch and path. Exercise denial for an unprivileged caller.
- [ ] Run `cargo test -p zeal-core --test workspace pending_checkout_never_falls_back` and confirm the missing query fails.
- [ ] Reconcile with [#89](https://github.com/P541M/zeal/issues/89) before wiring the handler. Add `GetSessionChanges { session_id: String, generation: u64, path: Option<String> }` and a direct `SessionChanges` reply echoing session and generation, confirmed worktree ID if any, path, branch, base and result. Distinguish pending, unavailable, partial, summary and detail. Accept no caller-supplied root or base. Resolve the same checkout used by execution, then run Task 1 on the blocking pool outside the engine write lock. Recheck target and file freshness before returning detail.
- [ ] Before the first execution for a confirmed checkout, save eligible dirty paths, branch and base in the store under session and checkout identity using the existing schema migration mechanism. Reuse checkpoint evidence where available. Insert once, clear on session deletion and invalidate mismatched identity. Return `Already changed`, `Changed during session` or `Origin unknown` under the design rules. Missing observations never imply a clean baseline.
- [ ] Verify a dirty file stays marked after reopening, a changed base loses attribution, an old session has unknown origin and restricted paths never enter storage or replies. Round-trip the wire variants. Run `cargo test -p zeal-core --test workspace gui_backend_queries` and `cargo test -p zeal-protocol --test protocol_roundtrip`. Expect both to pass. Commit the query and baseline.

### Task 3 · Display local changes in Review

**Files** — GUI `src/actions.rs`, `src/state.rs`, `src/right_pane.rs`, `src/views/{mod,right_pane}.rs` and `tests/ui/mission_control_state.rs`.

- [ ] Add `late_checkout_reply`. Select A, B, then A again. Inject the first A result last. Assert `assert_eq!(visible_branch, "fresh")` and `assert!(apply_command.is_none())` for Local. Extend the existing hunk selection test to prove managed apply still works.
- [ ] Run `cargo test -p zeal-gui --test ui late_checkout_reply`. Expect missing local state or incorrect stale data.
- [ ] Add `GuiState::request_changes(&mut self, path: Option<String>) -> ClientCommand`. Increment the generation for each request and invalidate on navigation, checkout changes and disposal. Retain one in-flight and one trailing refresh per target. Route replies through `apply_event` and reject mismatches. Trigger on attach, Review open, completed turns, confirmed checkout changes and manual refresh. Do not trigger per token.
- [ ] Update `commands_for_right_tab` and `render_diffs_tab`. Render Task 2 summaries and expandable details with counts, rename labels, partial results and actionable unavailable states. Keep managed selective apply on the existing verified worktree route. Hide it in Local. Preserve destructive confirmations and never represent Local with a fake worktree ID.
- [ ] Run `cargo test -p zeal-gui --test ui mission_control_state`. Verify the same edit through native tools and an external agent in the disposable project. Commit the Review UI and complete the PR checks below.

## PR 2 · [#95 — Pull requests in chat](https://github.com/P541M/zeal/issues/95)

### Task 4 · Store one durable reference per session and PR

**Files** — Core `src/store.rs`, `src/engine.rs`, new `src/engine/pull_requests.rs`, `tests/workspace/gui_backend_queries.rs` and shared wire files.

- [ ] Add `links_survive_reopen`. Link `A/R#7` twice with different case and `A/S#7` once. Reopen SQLite, assert `assert_eq!(links.len(), 2)` and `assert_eq!(links[0].first_seq, original_seq)`. Verify independent sessions, unlink, workspace moves and session deletion.
- [ ] Run `cargo test -p zeal-core --test workspace links_survive_reopen`. Expect the missing store API.
- [ ] Define `PullKey { owner: String, repo: String, number: u64 }` and `PullLink { key: PullKey, first_seq: u64, source: PullSource }`. Validate positive numbers and canonical GitHub HTTPS URLs. Reject credentials, foreign hosts, unexpected path components and invalid names. Resolve a bare number only from an unambiguous GitHub origin. Generate links from normalized parts.
- [ ] Add a SQLite migration keyed by session, lowercase owner, lowercase repo and number. Persist first sequence and source. Transactionally upsert or remove and notify attached privileged clients through session events. Rehydrate from the authoritative list on attach. Add `SetSessionPull { session_id: String, key: PullKey, linked: bool }` and `GetSessionPulls { session_id: String, generation: u64 }`. Never store credentials or raw remote content. Include the association in session deletion cleanup.
- [ ] Exercise replay with two subscribers, malformed identities and unauthorized access. Run the Task 2 suites and confirm both pass. Commit persistence and protocol.

### Task 5 · Discover and refresh with user consent

**Files** — Core `src/engine/pull_requests.rs`, `src/extensions.rs`, `src/engine/turn_context.rs`, `src/engine.rs`, `tests/workspace/native_mcp.rs`. Inspect `crates/zeal-plugins/presets/github.toml`.

- [ ] Add `discovery_is_read_only` using the mock MCP fixture. Assert `assert_eq!(calls.len(), 0)` before opt-in and on arbitrary chat URLs. With consent, return two matching PRs plus a fork using the same branch. Assert `assert_eq!(suggestions.len(), 2)` and `assert!(persisted.is_empty())`.
- [ ] Run `cargo test -p zeal-core --test workspace discovery_is_read_only` and verify missing discovery behavior.
- [ ] Add `SetPullDiscovery { session_id: String, enabled: bool }` as a privileged command. Store per-session consent, default off, and clear on project move. Implement `Extensions::read_session_pulls` as an async method taking validated origin, optional head and linked keys, returning typed per-key outcomes and suggestions. Reuse `github_origin` and the enabled built-in read-only preset. Check advertised tool schemas for list, get and aggregate checks. Never call arbitrary project servers. Report unsupported capabilities explicitly.
- [ ] Bind confirmed structured creation results to Task 4 only after checking session and repository identity. Treat shell output as a suggestion. Match head repo, base repo and exact branch, invalidate stale suggestions and require confirmation before linking branch matches. Keep manual links usable offline. Scope cached metadata to authorization and identity, expire after 60 seconds, respect retry delays and clear on disconnect or revoked access. No periodic polling.
- [ ] Test draft, merged, closed, open, unavailable checks, disabled integration, bad credentials, throttling and offline reuse. Use an injected clock for expiry. Run `cargo test -p zeal-core --test workspace native_mcp` and protocol round trips. Expect no writes and no secret-bearing results. Commit discovery.

### Task 6 · Render persistent PR cards

**Files** — GUI `src/state.rs`, `src/actions.rs`, `src/views/{mod,chat}.rs`, `tests/ui/mission_control_state.rs`.

- [ ] Add `one_card_per_pull`. Replay a link twice and apply a status refresh. Assert `assert_eq!(cards.len(), 1)` and `assert_eq!(cards[0].first_seq, original_seq)`. Switch chats and reject the previous response.
- [ ] Run `cargo test -p zeal-gui --test ui one_card_per_pull` and confirm missing card support.
- [ ] Add `GuiState::request_pulls(&mut self) -> ClientCommand` with an independent generation. Merge snapshots by `PullKey` at first sequence, outside assistant text. Render repository, number, title, branches, state, CI and last check time. Provide keyboard-accessible Link PR, preview, confirm, unlink, copy, open and refresh controls in chat before Activity ships. Explain discovery consent and show recovery actions for Task 5 failures.
- [ ] Run `cargo test -p zeal-gui --test ui mission_control_state`. Confirm two links survive restart, a stale card remains usable offline and unlink never changes GitHub. Commit the cards and complete PR checks.

## PR 3 · [#94 — Session Activity](https://github.com/P541M/zeal/issues/94)

### Task 7 · Compose the overview and keyboard behavior

**Files** — GUI `src/state.rs`, `src/actions.rs`, `src/views/{mod,titlebar,chat}.rs`, new `src/views/activity.rs`, `tests/ui/mission_control_state.rs` and existing contrast tests in `tests/ui/gui_state.rs`.

- [ ] Add `activity_yields_to_decisions`. Pin Activity, open a terminal, shrink the conversation and deliver an approval. Assert `assert!(collapsed)`, `assert_eq!(active_tab, previous_tab)` and `assert_eq!(draft, original_draft)`. Check Escape on transient Activity returns focus without cancelling a turn.
- [ ] Run `cargo test -p zeal-gui --test ui activity_yields_to_decisions`. Expect the missing state.
- [ ] Add window-local `ActivityState { open: bool, pinned: bool, collapsed: bool }` and `GuiState::activity_rows(&self) -> Vec<ActivityRow>`. Derive rows from Tasks 3 and 6 plus available timing, permissions, agent, task, verification, context and usage evidence. Distinguish estimated cost. Hide absent data. Refresh on open and explicit request through the existing actions. Reset session data immediately on switch.
- [ ] Mount a top-right trigger outside window drag controls. Render a 320 px preferred popover above the composer with internal scroll, 14 px corners, 4 px spacing grid and reversible 160 ms entrance respecting reduced motion. Apply the design's pin, close, collapse, outside click and focus rules. Navigate to Review, PR cards or agent detail without losing scroll, tabs or drafts.
- [ ] Run `cargo test -p zeal-gui --test ui`. Verify keyboard-only navigation, contrast, light/dark and solid/frosted themes, reduced motion, long names, failures, absent metrics and a 1080 px window with both panes open. Record which states were visually inspected. Commit Activity and complete PR checks.

## Before each implementation commit and PR

- [ ] Run `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace`. Require success, including existing IPC, TUI and provider replay coverage. Keep fixtures synthetic.
- [ ] Stage the task files explicitly. Follow [MAINTAIN](../../../CODEBASE.md#maintain) for changed paths, behavior and contracts. Regenerate with `python .github/scripts/codebase.py --write`, verify with `python .github/scripts/codebase.py` and review `git diff --cached --check` before committing.
- [ ] Record evidence against the linked issue. Verify daemon and in-process behavior, TUI attach and streaming, and the design's relevant release checks. Leave unrelated issues open.
