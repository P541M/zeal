# Git and Session Activity

Design proposal · 29 December 2026 · [Implementation plan](../plans/2026-12-29-git-and-session-activity.md) · [V1 roadmap](../../LAUNCH_ROADMAP.md)

A developer returns to a conversation after the weekend. They want to know which checkout the agent used, what changed, whether the PR merged and where to continue. They should be able to answer those questions without sending another prompt or losing their place in chat.

| Deliverable | User outcome |
| --- | --- |
| [#96 · Review changes](https://github.com/P541M/zeal/issues/96) | Inspect a local or isolated checkout and tell which changes were already present. |
| [#95 · Track pull requests](https://github.com/P541M/zeal/issues/95) | Reopen the same PR from chat even after switching branches or restarting. |
| [#94 · Session Activity](https://github.com/P541M/zeal/issues/94) | See current progress and jump to evidence from a small, dismissible panel. |

## Where the information lives

Keep detailed diffs in Review, durable PR references in the conversation and a short overview in Activity. A new inspector tab would compete with the terminal. A permanent third column would narrow the reading area. A floating panel can coexist with both, provided it yields to the composer and permission requests.

The daemon serves the same core queries as in-process mode. Core resolves session identity and policy, zeal-workspace reads Git, and the GUI renders typed results. A model's prose cannot establish a passing check, the active branch or ownership of edits. Existing CLI and TUI worktree operations keep their current semantics.

## Review the actual checkout · #96

Today `render_diffs_tab` in `crates/zeal-gui/src/views/right_pane.rs` requires a worktree ID. A local checkout needs its own read-only review target. The source of truth is the execution location confirmed by core under [#89](https://github.com/P541M/zeal/issues/89). A mode toggle expresses intent. While creation is pending or failed, show that state and withhold misleading local results.

| Target | Comparison | Actions |
| --- | --- | --- |
| Local | HEAD against the working tree including staged, unstaged and eligible untracked paths | Inspect only. Show index-only differences separately when staged and working content diverge. |
| Managed worktree | Recorded base OID against the active worktree, including commits since that base | Inspect and retain the existing selective apply and cross-review controls. |
| Unborn branch | Empty tree against eligible files | Inspect only. |
| Missing Git, non-repository, inaccessible checkout | Explain the specific unavailable state | Retry or select a project. Chat remains usable. |

Show the comparison base, relative paths, status, per-file additions and deletions, and inline hunks. Count each file once in the overview. Keep index-only counts separate from net totals. Use Git rename evidence for old → new rows. Fall back to add/delete if ambiguous. Binary, oversized, conflicted and unsupported text get a named status and no invented line counts. Indicate partial results. Do not stage, reset or write files to calculate a diff. Keep confirmation on destructive actions and the existing hunk-ID validation on apply.

**Attribution.** Capture the initial dirty paths before the first execution in each confirmed checkout, using existing checkpoint evidence when available. Store only eligible relative paths and the base identity. A path present then stays marked “Already changed” even after further edits. “Changed during session” means an observed difference since that baseline, including possible human edits. If the baseline is absent, the branch changed or history diverged, say “Origin unknown”. Never infer authorship from timestamps. A reopened chat labels current Git data “Current checkout” separately from historical turn evidence.

Apply D19 and the same protected path, canonical containment, symlink, workspace subdirectory and Git isolation rules before reading content or exposing a filename. Check both sides of a rename. Respect user globs and Windows case and separator rules. Bound bytes and output using existing Git and protocol limits. Fetch detail on demand. Revalidate identity before displaying a hunk if the base or file changed.

## Return to a pull request · #95

Use the existing opt-in, read-only GitHub preset in `crates/zeal-plugins/presets/github.toml`. Keep local review fully usable without GitHub. Explain that enabling branch discovery sends repository and branch identity to GitHub. Require explicit opt-in for automatic lookups, including for users who previously enabled mentions only. Never route background queries through project-configured servers or silently expand the preset's permissions.

| Entry point | Association rule |
| --- | --- |
| Agent creates a PR | Accept a validated, structured successful creation result bound to this session. For shell or opaque agent output, offer a suggested link or discover by branch. Never fetch arbitrary URLs from transcript text. |
| Branch discovery | Resolve the GitHub origin and actual head repository and branch. Verify exact head and base repository identity. Keep multiple matches as suggestions. Require user confirmation for a durable association based only on a branch, since branches can be reused. |
| Link PR | From Activity accept a canonical GitHub HTTPS pull URL or a positive number with an unambiguous origin. Preview repository and number before saving. An offline link stays marked unverified. |

Key each association by session, normalized base owner/repository and positive PR number. Preserve source and first conversation position. Repeated discovery updates the same card. A branch change removes obsolete suggestions and leaves linked history intact. Allow removing a link without altering GitHub. Session deletion removes its associations. Moving a conversation retains labeled historical links and requires fresh discovery for the new repository.

Render a compact card at the association point with repository, number, sanitized title, head → base, draft/open/merged/closed state, aggregate CI when available, **Open PR** and **Copy link**. Build the URL from validated identity. Activity uses the same record. Mark stale information with its last check time. Offline, missing credentials, rate limit, unsupported tool and inaccessible PR are distinct outcomes. Preserve the link on failure. Unknown checks never appear green. Store no tokens, raw responses, PR bodies or logs. Do not create, edit, comment on or merge PRs. Advanced review belongs to [#116](https://github.com/P541M/zeal/issues/116).

## Activity in the conversation · #94

Place **Activity** at the top right of the conversation, separate from account-wide Profile & Activity. On first open, show a raised popover anchored below the trigger. This example illustrates one session.

```text
Activity                         Pin   −   ×
Working                              2m 14s
Zeal / fix-timeout                 Worktree
C:\dev\zeal-timeout
Changes                   4 files  +135 −18 ›
#128  Fix timeout           Open · CI passed ›
Reviewer                   Waiting for input ›
Tasks                                3 of 4
Tests                             48 passed
Context 42%                   Est. cost $0.84
```

- **Open** by mouse or keyboard. Outside click or Escape dismisses a transient panel. Escape returns focus to the trigger before any global cancel shortcut can run. Pin keeps the panel visible within this window. Collapse retains pin state and leaves a compact status trigger. Close clears pin and restores focus.
- **Navigate** from Changes to Review, a PR to its card or external link, and an agent to its existing session or activity detail. Preserve the original transcript position and draft. The right pane retains its tabs. Opening Activity alone never replaces a terminal.
- **Prioritize** waiting approvals and failures over running and idle states. Show elapsed time from recorded timing. Show tasks, delegated agents, verification, context, tokens and estimated cost only when evidence exists. Do not wait for [#98](https://github.com/P541M/zeal/issues/98) or [#99](https://github.com/P541M/zeal/issues/99) to ship the panel.
- **Fit** a preferred 320 px width to the available conversation area. Cap height above the composer and scroll internally. Collapse automatically when the panel would cover a permission decision or cannot fit its header and one row. Keep the trigger reachable and honor explicit close. Hide empty sections. Offer Link PR even when no links exist.
- **Follow the [UI style guide](../../UI_STYLE.md)** with a raised surface, 14 px corners, 4 px grid, secondary text for readable labels, visible focus, accessible names, keyboard tooltips and text beside semantic colors. Use existing reversible 160 ms popup motion with reduced-motion support. Elide long paths in the middle and expose the full value on focus and hover.

## Freshness and failure boundaries

Scope requests to session, confirmed checkout and a client generation. Invalidate on navigation, workspace move, worktree change or disposal. Drop old replies, including A → B → A. On attach, panel open, Review open, turn completion, confirmed checkout change or manual refresh, coalesce local queries per target. Allow one in flight and one trailing refresh. Never run Git per token or block a render callback.

Refresh linked PRs on open, explicit refresh and relevant completed turns when allowed. Reuse fresh results for 60 seconds, respect server retry delays and avoid continuous polling. Local Git, remote PRs and live agent events fail independently. Persist durable links and baseline evidence. Keep transient snapshots out of replay and model context. A second attached client must observe link changes without duplicating timeline cards.

## Release evidence

Run the [implementation plan](../plans/2026-12-29-git-and-session-activity.md) in three independently reviewable changes. Reuse the disposable repository from [#88](https://github.com/P541M/zeal/issues/88). Record the actual checkout, a pre-existing edit, the resulting diff, a linked PR after restart and a narrow-window keyboard walkthrough. Separate observed behavior from mock or reducer coverage.
