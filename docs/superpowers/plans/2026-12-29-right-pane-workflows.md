# Right Pane Workflows Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

[GitHub issue #24](https://github.com/P541M/zeal/issues/24) · [Design spec](../specs/2026-12-29-right-pane-workflows-design.md) · [UI style guide](../../UI_STYLE.md)

**Goal** — Keep two tools usable together while preserving each tab’s state, the main conversation and keyboard focus.

**Architecture** — Core owns durable question identity and cancellation. GPUI owns per-tab working state, measured layout and focus routing. Reuse existing PTYs, Review and Files and keep the [Activity panel](2026-12-29-git-and-session-activity.md) independent.

**Tech stack** — Rust 2024, GPUI, existing Tokio session engine, serde protocol and headless UI tests.

## Global constraints

Paths start at `crates/`. Use the linked spec and [architecture](../../ARCHITECTURE_SPEC.md). Preserve one running side request per session, current permission checks and no-tool side requests. Keep legacy transcripts readable. No new docking framework or terminal processes on resize. Coordinate edits with #94 and #97–#100 if their branches touch the same views.

## Review focus

| Risk | Test |
| --- | --- |
| Draft or reply lands in another tab | `side_threads_are_isolated`, `drafts_follow_tab_ids` |
| Hidden selected tab or close action | `active_tab_stays_visible` |
| Split flaps or keys reach the wrong shell | `split_thresholds`, `terminal_cells_are_independent` |
| Compact viewer loses line numbers or tree position | `files_follow_cell_width` |
| Quoted text executes a mention or changes main history | `quote_is_data`, `open_side_chat_preserves_main` |

### Task 1 · Correlate side requests before rendering multiple tools

**Files** — `zeal-protocol/src/lib.rs`, `zeal-protocol/tests/protocol_roundtrip.rs`, `zeal-core/src/{engine,engine/side,side_chat,store}.rs`, `zeal-core/tests/orchestration/side_chat.rs`, `zeal-gui/src/{state,right_pane}.rs`, `zeal-tui/src/{app,side_view}.rs`.

- [ ] Add `side_threads_are_isolated` to the existing harness. Alternate A and B in one session. Assert `assert!(!request_b.contains("only-in-A"))` for side-only history. Delay A’s answer, switch to B and attempt cancellation with the wrong question sequence. Assert the request remains live. Test explicit promotion, legacy replay and late failure.
- [ ] Run `cargo test -p zeal-core --test orchestration side_threads_are_isolated` and expect missing thread identity.
- [ ] Add serde-defaulted `thread_id: Option<String>` to `SendSideChatMessage` and `SideChatQuestion`. Use collision-resistant per-thread IDs across windows, independent of local numeric tab IDs. Treat missing IDs as the legacy thread. Carry identity through `ask_side_question`. Scope `render_side_history` and Fresh to the matching thread while retaining existing history limits. Do not alter main context construction.
- [ ] Keep `SideClaim` keyed by session. Record the committed question sequence on the running claim before exposing cancellability. Add optional `question_seq: Option<u64>` to `CancelSideChat` and reject mismatches. GUI cancellation targets the exact sequence. Preserve legacy default-thread behavior without cancelling unrelated questions. Promote by exact sequence and route events using the original question’s session and thread. Check all command constructors and event consumers with `rg 'SendSideChatMessage|SideChatQuestion|CancelSideChat' crates`.
- [ ] Run `cargo test -p zeal-core --test orchestration side_chat`, `cargo test -p zeal-protocol --test protocol_roundtrip` and `cargo test -p zeal-tui`. Verify old serialized questions decode with no ID, explicit IDs round-trip and side events remain outside main context. Commit routing and compatibility.

### Task 2 · Give each tab a single owner

**Files** — `zeal-gui/src/{right_pane,state,actions,views/mod,views/right_pane}.rs`, `zeal-gui/tests/ui/mission_control_state.rs`.

- [ ] Add `drafts_follow_tab_ids`. Open A, type “First tab draft”, attach one file and open B. Assert `assert!(b.draft.is_empty() && b.attachments.is_empty())`. Deliver A’s answer while B has focus. Assert A alone updates. Switch back and verify draft, attachment and scroll survive. Test closure while busy and delayed events after close.
- [ ] Run `cargo test -p zeal-gui --test ui drafts_follow_tab_ids`. Expect the current shared composer to fail.
- [ ] Replace `save_active_tab_state` swapping with ID-keyed state for repeatable tools. Expose `RightPaneState::side_mut(&mut self, id: u64) -> Option<&mut SideChatPanelState>` and equivalent Files and Review accessors. Move `side_chat_input`, `side_attached_files`, pending state, scroll and source reference into the owning instance. Preserve existing terminal keys and singleton tabs. Use IDs in element keys, commands and delayed file/Review responses. Correlate replies to initiating session, tab and request generation. Extend typed replies if current identifiers cannot distinguish concurrent reads.
- [ ] Route Task 1 events to their owner even when hidden. Reject stale events after session changes. Show a busy explanation in other tabs while allowing editing. Confirm running cancellation before close and preserve state if declined. Keep closing a tab distinct from hiding the pane.
- [ ] Run `cargo test -p zeal-gui --test ui mission_control_state` and `cargo test -p zeal-gui --lib right_pane`. Verify independent Files and Review selections, terminal lifecycle and existing hunk behavior. Commit tab ownership.

### Task 3 · Keep the active tab and controls reachable

**Files** — `zeal-gui/src/{right_pane,views/right_pane,views/mod,actions}.rs`, `zeal-gui/tests/ui/mission_control_state.rs`.

- [ ] Add `active_tab_stays_visible` with Files followed by two Side Chats at 365 px. Assert `assert!(visible_ids.contains(&third))`, `assert!(close_right <= overflow_left)` and `assert_eq!(label, "Side Chat 2")`. Close the first and confirm no renumbering.
- [ ] Run `cargo test -p zeal-gui --test ui active_tab_stays_visible` and confirm the missing strip behavior.
- [ ] Implement `tab_strip_offset(width: f32, active: std::ops::Range<f32>, offset: f32) -> f32` using the measured viewport after reserving overflow and plus controls. Reveal the full active tab after creation, activation or resize. Show only the active tab and menu at minimum width. Update `dynamic_tab_title` and launcher labels. Disambiguate duplicate filenames by shortest distinguishing path. Add full-name tooltips and a keyboard list with visible selection, close and focus return.
- [ ] Re-run the test for both themes and repeated filenames using deterministic measured widths. Commit the strip.

### Task 4 · Choose one or two visible tools

**Files** — `zeal-gui/src/{actions,right_pane,views/mod,views/right_pane}.rs`, `zeal-gui/tests/ui/mission_control_state.rs`.

- [ ] Add `split_thresholds` for a Files/Review pair. Assert `assert!(!split(711., false))`, `assert!(split(712., false))`, `assert!(split(688., true))` and `assert!(!split(687., true))` for the proposed logical widths. Verify a third selection replaces only the focused side, closing keeps the survivor, and Single view survives resizing.
- [ ] Run `cargo test -p zeal-gui --test ui split_thresholds`. Expect the one-visible-tab model to fail.
- [ ] Add `RightPaneState::visible_pair(&mut self, inner_width: f32) -> (Option<u64>, Option<u64>)`. Store focused ID, prior pair, divider fraction, explicit single-view preference and last split visibility. Use measured inner width and the spec’s per-tool minima. Enter at summed minima plus 32 px, leave below summed minima plus 8 px. Preserve the launcher when no tab is selected.
- [ ] Replace the fixed maximum in both layout and `clamp_dragged_right_width` with the remaining width after protected chat, left pane and chrome. Preserve default sizing. Render the two IDs through the same tool renderer with unique element IDs, **Split with…**, **Single view**, automatic mode and a keyboard-adjustable clamped divider. Retain the pair through narrow collapse. Suppress immediate re-pairing after close.
- [ ] Run `cargo test -p zeal-gui --test ui split_thresholds` and `cargo test -p zeal-gui --lib actions`. Verify the original center minimum and permission visibility. Commit adaptive layout.

### Task 5 · Route focus, terminal geometry and browser visibility

**Files** — `zeal-gui/src/{actions,right_pane,state,views/mod,views/right_pane,views/browser}.rs`, `zeal-gui/tests/ui/{mission_control_state,browser_state}.rs`.

- [ ] Add `terminal_cells_are_independent` beside the existing terminal routing test. Feed different cell sizes and outputs. Assert `assert_ne!(left_grid, right_grid)`, `assert_eq!(input_targets, [focused_id])` and no extra resize on unchanged dimensions. Verify closing one terminal leaves the other intact.
- [ ] Run `cargo test -p zeal-gui --test ui terminal_cells_are_independent`. Confirm the current single-grid assumption fails.
- [ ] Key `terminal_needs_resize` and `resize_terminal` by tab ID and measured tool area. Reuse the existing PTY key and emit resize only for changed grids. Separate pointer scrolling, keyboard focus and visibility. Watch Browser whenever its ID is visible, including the unfocused side. Stop watching when hidden. Preserve existing takeover rules.
- [ ] Run `cargo test -p zeal-gui --test ui`. Verify keyboard and pointer routing across both cells, active permissions, hiding and restoring. Commit per-cell input and geometry.

### Task 6 · Adapt Files to its own viewport

**Files** — `zeal-gui/src/{right_pane,views/right_pane}.rs`, `zeal-gui/tests/ui/mission_control_state.rs`.

- [ ] Add `files_follow_cell_width`. Assert `assert!(!tree_and_code(487.))` and `assert!(tree_and_code(488.))` for an expanded tree. Test returning from a file at 365 px with identical expansion, tree scroll, selected range and source line mention.
- [ ] Run `cargo test -p zeal-gui --test ui files_follow_cell_width`. Confirm the existing tree leaves insufficient code width.
- [ ] In `render_files_tab`, budget 160 px tree, 8 px divider and 320 px viewer using the individual cell. Below 488 px switch between tree and full-width code with Back to files. Preserve the user’s wider layout preference. Keep a fixed line gutter, horizontally scrollable code and a wrap toggle. Use original source line IDs for selections and mentions. Offer a named target when several Side Chats exist.
- [ ] Re-run the test and `cargo test -p zeal-gui --test ui file_viewer_formats_line_range_mention`. Check long TOML keys, Unicode and two Files instances. Commit compact Files.

### Task 7 · Open a contextual Side Chat from a message

**Files** — `zeal-gui/src/{actions,state,right_pane,views/chat,views/mod,views/right_pane}.rs`, `zeal-protocol/src/lib.rs`, `zeal-core/src/{engine,engine/side,side_chat}.rs`, `zeal-gui/tests/ui/mission_control_state.rs`, `zeal-core/tests/orchestration/side_chat.rs`.

- [ ] Add `open_side_chat_preserves_main`. Assert `assert_eq!(main_after, main_before)` for draft, scroll and running state, a fresh focused side tab, removable selection and zero sends. Add `quote_is_data` with a quoted file mention. Assert `assert!(resolved_attachments.is_empty())` and no main event before promotion.
- [ ] Run `cargo test -p zeal-gui --test ui open_side_chat_preserves_main` and `cargo test -p zeal-core --test orchestration quote_is_data`. Confirm both missing behaviors.
- [ ] Add `open_side_from_message(&mut self, source_seq: u64, excerpt: Option<String>)`. Bind right-click and keyboard actions to the same source. Prefer a selection belonging to that message, otherwise use its displayed text. Show the exact removable excerpt and block oversize sends with shortening guidance. Restore focus by sequence or fall back to the transcript.
- [ ] Carry a separate serde-defaulted optional quote through the send command and stored question. Validate combined size and redact before storage. Resolve mentions only from typed text. Feed the quote as delimited source data in the no-tool side request. Preserve explicit promotion semantics. Verify old payloads and test both entry points.
- [ ] Run the Task 1 suites and `cargo test -p zeal-gui --test ui`. Inspect the design’s laptop and wide scenarios in light and dark, keyboard-only and reduced-motion modes. Check 4 px spacing, visible focus, accessible names and text contrast against [UI_STYLE.md](../../UI_STYLE.md). Record measured thresholds and update boundary assertions if the rendered result requires adjustments. Commit contextual Side Chat.

## Commit and delivery checks

For every task, keep the failing regression in the existing suite, run the indicated check again after the change and require a pass. Before each implementation commit or PR:

- [ ] Run `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace`. Require success including daemon attach, existing TUI behavior and protocol tests.
- [ ] Stage intended paths, update [CODEBASE.md](../../../CODEBASE.md#maintain) following MAINTAIN, regenerate with `python .github/scripts/codebase.py --write` and verify with `python .github/scripts/codebase.py`. Review `git diff --cached --check` and commit the task as a logical unit.
- [ ] For each protocol change update the wire version per repository policy, all constructors, exhaustive matches, privilege classification and saved-event compatibility. Exercise daemon and in-process paths. Use temporary profiles, synthetic secrets and deterministic events.
- [ ] In the implementation PR, link the issue and record observed UI states separately from headless coverage. Hold completion if a required live check remains unverified.
