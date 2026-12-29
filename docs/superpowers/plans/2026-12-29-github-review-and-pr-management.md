# GitHub Review and PR Management Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Complete [#116](https://github.com/P541M/zeal/issues/116) by taking a developer from a linked PR to actionable feedback and an explicitly confirmed create, update or merge.

**Architecture:** Reuse #95 links and summary events. Core owns GitHub requests, account separation, evidence and one-shot authorization. The desktop renders requester-only replies. No change to agent tool permissions.

**Tech Stack:** Rust 2024, serde, Tokio, workspace reqwest with rustls and streaming, OS keychain, Zeal IPC, GPUI and existing Cargo test suites.

**Spec:** [GitHub review and PR management](../specs/2026-12-29-github-review-and-pr-management-design.md)

## Global Constraints

- [ ] Start on current main. Read [CODEBASE.md](../../../CODEBASE.md#start) through the task index, [AGENTS.md](../../../AGENTS.md), [architecture](../../ARCHITECTURE_SPEC.md), [UI style](../../UI_STYLE.md) and the [#95 plan](2026-12-29-git-and-session-activity.md). Check #24 and #94 changes to shared views before editing. Keep one owner for protocol, engine dispatch and GUI state wiring.
- [ ] Treat new names below as proposed. Follow the current `GetSessionPulls` call chain and reuse existing helpers where available. Keep `crates/zeal-plugins/presets/github.toml` read-only. No real credentials, live GitHub writes or paid model calls in tests.
- [ ] For each task, extend the indicated suite first. Run the command and confirm the intended failure, implement, then repeat and verify the named case actually ran. Use injected clocks and recorded HTTP responses. Before each logical commit run the repository gates in Task 8. Keep changes to shared files scoped.

## Review Focus

| Behavior to demonstrate | Primary regression case |
| --- | --- |
| A subscriber cannot see private details or issue privileged requests | `review_is_requester_only` |
| A denied read never consults write credentials | `review_credentials_are_isolated` |
| Old results cannot replace another repository’s view | `review_ignores_old_generation` |
| Only previewed feedback reaches the chosen agent | `review_feedback_is_explicit` |
| Double-clicking, stale previews and ambiguous outcomes cannot replay a write | `review_write_is_single_use` |

### Task 1. Define the private protocol and caller boundary

**Modify** `crates/zeal-protocol/src/lib.rs`, `crates/zeal-core/src/engine.rs`, `crates/zeal-core/src/engine/turn_context.rs`, `crates/zeal-core/src/store.rs`, `crates/zeal-daemon/src/server.rs` and `crates/zeal-tui/src/app.rs` where dispatch or exhaustive matching requires it.

- [ ] In `crates/zeal-protocol/tests/protocol_roundtrip.rs` add `review_commands` covering round trips, privileged classification, invalid keys and Debug redaction. Run `cargo test -p zeal-protocol --test protocol_roundtrip review_commands`.
- [ ] Define `ReviewTarget` using session ID, account ID and `PullKey`. Carry request ID, generation and resolved SHA on detail replies. Define typed page queries, account setup/removal, draft, selected feedback, prepare, cancel and confirm commands. Use `PullIntent::{Create, Update, Merge}` with a branch pair for Create. Confirm accepts only a preview ID. Use typed failure states from the spec.
- [ ] In `crates/zeal-daemon/tests/daemon_ipc.rs` add `review_is_requester_only`. Connect two clients, deny an unprivileged command and assert a subsequent sentinel event arrives at the second client without a preceding private result. Run `cargo test -p zeal-daemon --test daemon_ipc review_is_requester_only`.
- [ ] Route through authenticated direct replies, never session replay or global fan-out. Bind a connection lifetime to pending previews in daemon and in-process transports. Ignore private desktop results in TUI. Check protocol compatibility rules and old #95 round trips. Repeat both tests. Commit `feat(protocol): isolate GitHub review requests`.

### Task 2. Separate credentials and constrain transport

**Modify** `crates/zeal-llm/src/secrets.rs`, `crates/zeal-core/Cargo.toml`, `crates/zeal-core/src/lib.rs`, `crates/zeal-core/src/engine.rs` and `crates/zeal-gui/src/views/settings.rs`. **Create** `crates/zeal-core/src/github.rs`.

- [ ] Add `review_credentials_are_isolated` beside the new client. Use a fake keychain and request recorder. Assert `assert_eq!(write_secret_reads, 0)` after a forbidden read. Cover mismatched identity, token reuse, revoked grants and project config overrides. Run `cargo test -p zeal-core --lib review_credentials_are_isolated`.
- [ ] Add distinct keychain service entries inaccessible through named MCP credentials. Verify identities during global settings setup, store nonsecret repository grants separately and expose only account labels and capabilities. Provide independent disable/forget controls. Revoke outstanding previews and evict sensitive view data on disconnect.
- [ ] Reuse workspace HTTP dependencies. Build validated API paths from typed inputs, disable automatic redirects, set the spec’s deadlines and byte limits, sanitize errors and make read and mutation entry points distinct. Inject a fake transport only in tests. Repeat the test and run `cargo test -p zeal-core --test workspace discovery_is_read_only`. Commit `feat(core): separate GitHub read and write access`.

### Task 3. Load checks, logs and discussion

**Modify** `crates/zeal-core/src/github.rs`, `crates/zeal-core/src/engine/pull_requests.rs` and `crates/zeal-core/src/engine.rs`. **Test** `crates/zeal-core/tests/workspace/gui_backend_queries.rs`.

- [ ] Add `review_details` cases for same-name jobs on different attempts, old head, failed external check, requested team, dismissed decision, inline replies, outdated lines and a denied second page. Run `cargo test -p zeal-core --test workspace review_details`.
- [ ] Validate the session link and fetch the PR head. Load the selected page only. Join checks, statuses and Actions jobs by IDs and revision. Preserve source IDs for selected feedback. Group replies by parent and keep partial failures local to their section.
- [ ] In the client unit suite add `review_log_bounds`. Run `cargo test -p zeal-core --lib review_log_bounds`. Prove an unapproved redirect is never followed, an approved download has no Authorization header and a large response is cut off without leaking a signed query, token or escape sequence.
- [ ] Implement the bounded, on-demand excerpt and safe link fallback. Reuse or extract sanitization from `crates/zeal-core/src/extensions.rs` where appropriate. Repeat both commands. Commit `feat(core): fetch revision-specific GitHub review details`.

### Task 4. Open and navigate the review view

**Modify** `crates/zeal-gui/src/{state.rs,actions.rs,views/mod.rs,views/chat.rs,views/activity.rs,views/right_pane.rs}`. **Create** `crates/zeal-gui/src/views/pull_review.rs`. **Test** `crates/zeal-gui/tests/ui/mission_control_state.rs`.

- [ ] Add `review_ignores_old_generation`. Open repo A #7, switch to repo B #7, deliver A’s late response and assert `assert_eq!(state.active_review(), before_reply)` using the actual reducer accessor. Repeat after unlink, head change and disconnect. Run `cargo test -p zeal-gui --test ui review_ignores_old_generation`.
- [ ] Store the request generation, active target, independent page states and prior focus. Wire Review from chat and ActivityRow::PullRequest to the same handler. Preserve ActivityAction::OpenPull for external navigation. Wire Back, Escape and retry. Render both sections, pagination, log expansion and the spec’s recovery states. Keep the diff selection and composer intact.
- [ ] Repeat the case and run `cargo test -p zeal-gui --test ui one_card_per_pull`. Inspect keyboard focus and narrow layout. Commit `feat(gui): open GitHub review from a conversation`.

### Task 5. Send selected feedback

**Modify** `crates/zeal-gui/src/{state.rs,actions.rs,views/pull_review.rs}`, `crates/zeal-core/src/engine.rs` and `crates/zeal-core/src/engine/pull_requests.rs`. **Test** `crates/zeal-core/tests/workspace/gui_backend_queries.rs`.

- [ ] Add `review_feedback_is_explicit` with a recording backend. Preview a comment containing a slash command and a mention. Assert zero turns on selection, cancel, busy or switched backend, then exactly one quoted turn on explicit send. Exclude unselected content. Run `cargo test -p zeal-core --test workspace review_feedback_is_explicit`.
- [ ] Resolve selected source IDs against the current revision. Prepare a bounded, sanitized excerpt with source labels. Show provider disclosure and destination. Bind send to the preview and revalidate session/backend. Submit through normal turn admission as literal content without command expansion. Keep permission prompts active and preserve existing composer text.
- [ ] Repeat the case. Verify failure retains the selection for deliberate retry. Commit `feat(gui): preview review feedback before sending it to the agent`.

### Task 6. Build a draft from session evidence

**Modify** `crates/zeal-core/src/engine/pull_requests.rs`, `crates/zeal-core/src/store.rs` if existing queries are insufficient, and `crates/zeal-gui/src/{state.rs,actions.rs,views/chat.rs,views/pull_review.rs}`.

- [ ] In `crates/zeal-core/tests/workspace/gui_backend_queries.rs` add `review_draft_scope` with two repositories, a protected file, unpublished changes and no test result. Assert the draft includes only selected safe paths, labels unverified tests and makes zero mutations. Run `cargo test -p zeal-core --test workspace review_draft_scope`.
- [ ] Build title, summary and verification sections deterministically from recorded evidence. Show local versus published changes. Allow editing without write access. Require explicit repository, head and base selection for creation. For updates preserve original remote text and show only proposed changes.
- [ ] Repeat the case. Check draft retention on cancel and missing published head. Commit `feat(gui): prepare editable PR descriptions from session changes`.

### Task 7. Confirm and reconcile GitHub mutations

**Modify** `crates/zeal-core/src/{github.rs,engine.rs,engine/pull_requests.rs}`, `crates/zeal-daemon/src/server.rs` and `crates/zeal-gui/src/{state.rs,actions.rs,views/pull_review.rs}`.

- [ ] Add `review_write_is_single_use` in `crates/zeal-core/tests/workspace/gui_backend_queries.rs`. Exercise all three operations with a fake clock and transport. Expect zero mutations on prepare, cancel, expiry, caller mismatch, changed head/body or lost permission. Race two confirms and assert `assert_eq!(recorded_mutations.len(), 1)`. Run `cargo test -p zeal-core --test workspace review_write_is_single_use`.
- [ ] Implement `prepare(intent) -> PendingPreview` and `confirm(preview_id) -> MutationOutcome` with caller context supplied by dispatch. Store the exact intent in memory for 60 seconds. Show the spec’s operation-specific confirmation. Consume before awaiting, serialize by target and recheck remote preconditions. Cancel and invalidate on edit or disconnect.
- [ ] Create only after checking the branch pair, patch only edited fields and merge only with expected SHA and permitted method. Reuse the #95 link path after create. Refresh summaries and discard stale details. Never attach response bodies to audit records.
- [ ] Add `review_write_recovery` in the same suite. Simulate accepted create with lost response, failed local link, concurrent edit and rejected merge. Run `cargo test -p zeal-core --test workspace review_write`. Implement explicit unknown outcome and remote reconciliation before any new attempt. Repeat until both cases pass. Commit `feat(core): confirm and reconcile individual GitHub PR operations`.

### Task 8. Verify and document the complete workflow

- [ ] Extend the existing GUI suite in `crates/zeal-gui/tests/ui/gui_state.rs` for the remaining interaction boundary. Run `cargo test -p zeal-gui --test ui review_navigation`. Verify nested Escape restores focus without sending or confirming. Fix any missing transitions and repeat.
- [ ] On Windows use a fake account and backend to walk from card to failed job, discussion, selected feedback, editable draft and each confirmation. Check both themes, reduced motion, laptop and 1080p, both sidebars, narrow mode and permission prompts. Disconnect mid-request and verify no private content remains. Smoke-test TUI attach and streaming.
- [ ] Update `README.md`, `AGENTS.md` privileged commands, `docs/ARCHITECTURE_SPEC.md` and `CODEBASE.md` per MAINTAIN. Explain read-only setup, optional write grants, agent disclosure and recovery. Record evidence against each #116 checkbox.
- [ ] Run `python .github/scripts/codebase.py`, `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` and `git diff --cached --check`. Require passing checks and report any unavailable manual verification. Commit `docs: explain GitHub review permissions and recovery`.
