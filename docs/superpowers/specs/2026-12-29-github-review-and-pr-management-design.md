# GitHub review and PR management

[Issue #116](https://github.com/P541M/zeal/issues/116) · V2 / P2 · [Implementation plan](../plans/2026-12-29-github-review-and-pr-management.md)

## What a developer can do

From a linked PR in a Zeal conversation, find the failed job, read the relevant lines, select a reviewer’s inline comment and ask the current agent to fix it. Return to the same PR after the fix. Prepare a description from session changes, check exactly what will be published and authorize one operation. A user who only wants the existing PR cards needs no new credentials.

This extends [#95](https://github.com/P541M/zeal/issues/95) and its [Git and Session Activity design](2026-12-29-git-and-session-activity-design.md). The first surface is GPUI on GitHub.com. Keep the TUI compatible. No dependency on a particular #94 panel layout or #24 tab order. Branch pushes, publishing reviews, changing protection rules, rerunning jobs, automatic merging and Enterprise hosts are outside this issue.

## Entry and navigation

Keep `render_pull_controls` and `render_pull_card` in `crates/zeal-gui/src/views/chat.rs` compact. **Review** on a card opens a detail view in the existing right pane. **Prepare PR** in the conversation’s PR controls also works before a PR exists. On #94’s Activity row, keep the existing Open on GitHub action and add a distinct Review action that opens the same detail view. Preserve the previous pane tab, selected diff, scroll and focus. Back or Escape unwinds one level, dismissing a confirmation first. Closing the surface cancels pending authorization. Never discard an edited draft silently.

Follow the [UI style guide](../../UI_STYLE.md). Keep the repository, PR number, branch pair, account and freshness visible above **Checks** and **Discussion**. Use compact rows on the 4 px grid, 8 px corners, 13 px body text and existing controls. Pair status icons with words, retain visible keyboard focus and 4.5:1 text contrast in both themes. Wrap or truncate long paths with a way to read the full value. On a narrow window use the existing compact pane treatment, preserve the conversation column and keep permission prompts reachable. Respect reduced motion.

| Surface | Information and behavior |
| --- | --- |
| Checks | Show check name, provider, conclusion or running state, workflow, run attempt and job where available. Separate legacy statuses from checks. Expand a failure for summary, annotations, failed step and an explicit **Load log excerpt**. |
| Discussion | Separate outstanding user/team requests from submitted reviews. Show author, decision and time, preserving dismissed reviews and comments. Distinguish conversation messages from file threads with path, line or outdated location, replies and original link. Never infer merge eligibility from the last review. |
| Feedback | Select specific comments or log lines. Preview the exact bounded text, source, destination session and backend. **Send to agent** sends once. Cancel leaves the composer untouched. |
| Draft | Choose repository and published head/base, inspect supporting evidence and edit title and body. For an update, start from the remote text and preview the diff. Keep merge separate from save. |

## Data and permissions

Keep #95’s durable `PullKey` links, summary cache and read-only GitHub MCP preset intact. `PullMetadata` has no immutable revision. Fetch a fresh head SHA before showing revision-specific details. Never promote `extract_created_pull` output, transcript text or a cached green badge into authority to write.

Use a narrow core-owned GitHub REST client for details and mutations. The preset does not promise Actions logs or isolated write access. Avoid shelling out to the user’s ambient `gh` account. In global settings, let users add, verify and forget a read credential and independently enable a write credential for selected repositories. Explain required grants per operation. Use distinct OS keychain entries outside the MCP secret resolver, verify the GitHub identity for each, and require matching identities before enabling writes. Reject reuse of the same token for both roles. Only the mutation path can retrieve the write secret after setup. Never fall back to it for a failed read. Project settings cannot supply hosts, credentials or grants.

Use authenticated privileged commands for both daemon and in-process operation. Derive caller identity from the transport. Keep credential input redacted even in Debug output. Deliver details, previews and results only to the requester. The existing global `SessionPullsUpdated` event can carry refreshed summaries only. Keep private review content, drafts and confirmations out of SQLite, diagnostics, replay and agent tools. The explicitly sent excerpt becomes normal conversation content and may reach the selected provider. Explain that before sending.

Key view state by session, account, owner/repository and PR number. Before creation use the selected remote and branch pair. Bind requests to a generation and revision. Cancel or discard obsolete replies after switching, unlinking, disconnecting or changing heads. Clear private data on disconnect and show **Reconnect** without losing durable links. A denied log request leaves readable comments intact. Distinguish loading, empty, partial, stale, rate limited with retry time, unavailable and signed out. Show a validated GitHub link when Zeal cannot display details.

## Reading safely

Use fixed HTTPS API routes and validated path segments. Read [PRs and reviews](https://docs.github.com/en/rest/pulls), issue comments, requested reviewers, commit statuses, check runs and workflow runs for the selected head. Correlate jobs by verified run, attempt and job identifiers, never by display name alone. Keep unmatched third-party checks visible with a safe link. Fetch one page at a time with **Load more**. Proposed limits are 50 rows per page, 1 MiB per JSON response and a 15 second request deadline. Report truncation or incomplete data.

For [job logs](https://docs.github.com/en/rest/actions/workflow-jobs#get-job-logs), disable automatic redirects. Accept only a validated HTTPS GitHub Actions download destination on an explicit allowlist, with a fresh unauthenticated request, no cookies and no further redirects. Otherwise fall back to the GitHub job page. Never expose signed URLs. Bound decompressed bytes to 1 MiB and show at most 200 lines or 32 KiB around the failure, identifying a partial excerpt. Strip terminal escapes and controls, mask known secrets and token patterns before display or transfer. Redaction cannot guarantee arbitrary logs are safe to share.

Treat all remote text as untrusted data. Quote and label selections with source and revision, never expand mentions, slash commands or attachments from that text. Recheck the session and backend on send. Use normal turn admission and permission checks. If busy or changed, retain the preview for explicit retry. No background prompt submission.

## Draft and authorization contract

Build an editable local draft from recorded session file changes and verified test outcomes scoped to the selected repository. List paths and summaries, omit protected files, raw transcripts, secrets and unrelated work. Label missing evidence and unverified tests. Distinguish local edits from the published branch. A missing remote branch permits drafting only. Never push implicitly. For forks show both owners and verify the head repository. Require explicit selection when multiple remotes match.

| Operation | Preview and preconditions | Confirmed effect |
| --- | --- | --- |
| Create | Account, target repo, base, published head repo/ref/SHA, title and body. Check for an existing open PR for the pair. | Create once and link the returned key through #95. Offer an existing match instead of duplicating it. |
| Update | Linked key, current head and original title/body compared to the exact edited fields. | Patch only changed title/body fields. If remote content changed, preserve edits and require a new comparison. |
| Merge | Linked key, base, head SHA, permitted method, CI and review state. Require a fresh open, non-draft, mergeable PR with no known blockers. | Send the expected SHA with the chosen method. Respect GitHub rejection. Never bypass protections or delete a branch. |

Core validates a typed intent and returns a short-lived, opaque preview ID bound to the authenticated connection, session, account, target, exact payload, remote snapshot and operation. Show **Create PR**, **Update PR** or **Merge PR** in a dedicated confirmation with Cancel focused. Editing, disconnect, cancellation or 60 seconds of age invalidates it. Consume the ID atomically before network work. Serialize writes per target, recheck grants, identity and snapshot immediately before submission. A mismatch requires a fresh preview. GitHub’s [pull request API](https://docs.github.com/en/rest/pulls/pulls) cannot make a client-side read and subsequent edit atomic. Reconcile the returned state and surface concurrent changes.

Never retry an ambiguous mutation automatically. On timeout or disconnect after dispatch, show **Outcome unknown** and refresh by branch pair, changed fields or merge state before allowing a new intent. If a create succeeded but linking failed, offer to link the existing PR. Report success only from verified remote evidence. Refresh #95 summaries and invalidate affected details. Record only sanitized operation, target, time and outcome in existing audit facilities.

## Release evidence

Use offline fixtures for two repositories sharing a PR number, stale revisions, disconnected identities, partial permissions, malicious content and ambiguous writes. Demonstrate the entire read → selected feedback → draft → confirm flow with a fake service, including explicit cancellation and zero unintended writes. Check Windows desktop with keyboard and mouse, light and dark, laptop and 1080p, sidebars open and narrow mode. Record any unverified surfaces. Live mutations require a separately authorized disposable repository.
