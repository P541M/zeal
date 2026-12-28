# Zeal launch readiness and roadmap

V1 should let a developer install Zeal, connect an agent, make a change in the intended checkout, review the diff and return to the same conversation after a restart. V2 expands integrations, distribution and customization.

This is the planning snapshot for [commit 4c74a92](https://github.com/P541M/zeal/tree/4c74a92c53748429404e8653aef443b049e26a36). The 36 linked issues track current status. Source links point to the audited revision so line numbers remain useful. The criteria below describe intended outcomes. Live provider behavior, desktop rendering and clean-machine installation still needed verification at the time of the audit.

| Milestone | Priority | Issues | Decision |
| --- | --- | ---: | --- |
| [V1](https://github.com/P541M/zeal/milestone/1) | P0 | 6 | Block publication until fixed or verified |
| V1 | P1 | 19 | Complete for daily use before launch |
| [V2](https://github.com/P541M/zeal/milestone/2) | P2 | 7 | Expand workflows after launch |
| V2 | P3 | 4 | Improve presentation and customization |

## Delivery order

| Batch | Outcome | Issues in suggested order |
| --- | --- | --- |
| [1. Real agent validation](#1-real-agent-validation) | Establish the live baseline and confirm isolation | [#88](https://github.com/P541M/zeal/issues/88), [#89](https://github.com/P541M/zeal/issues/89) |
| [2. Safety and permissions](#2-safety-and-permissions) | Protect workspaces and credentials | [#90](https://github.com/P541M/zeal/issues/90), [#91](https://github.com/P541M/zeal/issues/91), [#92](https://github.com/P541M/zeal/issues/92), [#108](https://github.com/P541M/zeal/issues/108), [#109](https://github.com/P541M/zeal/issues/109) |
| [3. Git and session activity](#3-git-and-session-activity) | Feed local changes and PRs into Activity | [#96](https://github.com/P541M/zeal/issues/96), [#95](https://github.com/P541M/zeal/issues/95), [#94](https://github.com/P541M/zeal/issues/94) |
| [4. Conversations](#4-conversations) | Make long tasks observable and recoverable | [#97](https://github.com/P541M/zeal/issues/97), [#98](https://github.com/P541M/zeal/issues/98), [#99](https://github.com/P541M/zeal/issues/99), [#100](https://github.com/P541M/zeal/issues/100) |
| [5. Setup](#5-setup) | Get from an empty profile to a working conversation | [#102](https://github.com/P541M/zeal/issues/102), [#101](https://github.com/P541M/zeal/issues/101), [#22](https://github.com/P541M/zeal/issues/22), [#103](https://github.com/P541M/zeal/issues/103) |
| [6. Terminal usability](#6-terminal-usability) | Keep the TUI usable across terminals | [#104](https://github.com/P541M/zeal/issues/104), [#105](https://github.com/P541M/zeal/issues/105), [#106](https://github.com/P541M/zeal/issues/106), [#107](https://github.com/P541M/zeal/issues/107) |
| [7. Public release](#7-public-release) | Document, verify and publish Windows x64 | [#110](https://github.com/P541M/zeal/issues/110), [#111](https://github.com/P541M/zeal/issues/111), [#93](https://github.com/P541M/zeal/issues/93) |
| [V2](#v2-backlog) | Expand platform support and workflows | [#21](https://github.com/P541M/zeal/issues/21), [#24](https://github.com/P541M/zeal/issues/24), [#112](https://github.com/P541M/zeal/issues/112)–[#116](https://github.com/P541M/zeal/issues/116), [#87](https://github.com/P541M/zeal/issues/87), [#117](https://github.com/P541M/zeal/issues/117)–[#119](https://github.com/P541M/zeal/issues/119) |

## V1 release gate

Start with a clean standard-user Windows account and a disposable repository with an existing uncommitted change. Use the [release procedure](RELEASING.md) for signing, scans and publication. The initial binary target is Windows x64. Linux and macOS remain source builds for V1.

1. **Install and connect.** Follow the public quickstart. Launch from the Start menu, select a project, connect a provider and choose a model and permission mode.
2. **Run a real task.** Ask for a multi-file change and regression test. Follow tool activity, inspect an approval, deny a request, then exercise cancellation and recovery.
3. **Review the work.** Compare local and isolated runs. Verify the actual directory and branch, inspect diffs and test results, and confirm the pre-existing edit survived. Exercise checkpoint recovery in the disposable project.
4. **Collaborate.** Inspect a delegated task and a linked test PR. Compare Activity with Git and GitHub. Switch chats and verify that each keeps its own state.
5. **Resume and upgrade.** Restart Zeal and reopen the conversation. Confirm history, PRs and worktree association. Test update, uninstall and documented data retention.

Record platform, application version, backend, model and observed outcome in the relevant issue. Sanitize evidence before sharing. As a final usability check, spend a working week using Zeal for normal development and record recurring friction.

## V1 delivery batches

### 1. Real agent validation

| Connection | Evidence required |
| --- | --- |
| Codex CLI and Claude Code | Authenticated sessions with each installed CLI |
| Native OpenAI, Anthropic and Gemini | An authenticated run with each provider's own credential |
| Gemini CLI and OpenCode over ACP | Verified behavior or a clear experimental designation |
| Custom ACP | A representative compatibility check |

Repeat the core journey across primary providers. Check streaming and permissions in both GUI and TUI, plus a headless prompt. Keep release evidence separate from deterministic CI fixtures.

#### [#88](https://github.com/P541M/zeal/issues/88) · P0 · Validate Zeal end to end with real AI models and external agents

Verify actual authenticated workflows on a disposable project. Recorded transcripts and mock providers do not establish the live chat experience. Record sanitized results only.

- Exercise authenticated Codex CLI and Claude Code, plus native OpenAI, Anthropic and Gemini.
- Verify Gemini CLI and OpenCode through ACP or explicitly mark them experimental. Check one custom ACP agent.
- Verify GUI and TUI streaming, model selection and supported reasoning controls.
- Exercise file reads, searches, edits and shell execution across multiple tool calls in a real multi-file task.
- Approve and deny tool requests and verify both outcomes.
- Cancel a running turn, send a follow-up, close Zeal and resume the same conversation.
- Exercise missing credentials, expired authentication, rate limits and interrupted connections.
- Verify a supported external-to-native agent handoff.
- Complete a normal headless CLI prompt.
- Record model, agent version, platform and result for each combination. Resolve critical failures or restrict unsupported combinations before publication.

**Source** [`crates/zeal-core/src/native_agent.rs:105-220`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-core/src/native_agent.rs#L105-L220) · [`crates/zeal-cli/src/main.rs:398-428`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-cli/src/main.rs#L398-L428) · [`crates/zeal-agents/src/claude.rs:26-52`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-agents/src/claude.rs#L26-L52) · [`crates/zeal-llm/src/lib.rs:198-218`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-llm/src/lib.rs#L198-L218) · [`crates/zeal-gui/src/views/chat.rs:17-145`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-gui/src/views/chat.rs#L17-L145) · [`crates/zeal-gui/src/views/mod.rs:1469-1519`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-gui/src/views/mod.rs#L1469-L1519) · [`crates/zeal-tui/src/lib.rs:644-749`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-tui/src/lib.rs#L644-L749)

#### [#89](https://github.com/P541M/zeal/issues/89) · P0 · Verify worktree isolation and ensure agents always use the selected workspace

The GUI sends CreateWorktree and SendPrompt separately. Verify the execution boundary, including delayed or failed creation, before relying on the isolation indicator.

- Confirm worktree creation before starting dependent execution.
- Verify the first prompt runs in the selected worktree and a creation failure never silently falls back to the original checkout.
- Match the displayed directory and branch to the actual execution location.
- Verify native tools, external agents, terminals and verification commands use their intended directories.
- Keep concurrent isolated sessions separate and preserve uncommitted changes in the original checkout.
- Restore the correct worktree association when reopening a session.
- Cover repository subdirectories and Windows paths with spaces and Unicode.
- Add deterministic regression coverage for creation failure.

**Source** [`crates/zeal-gui/src/state.rs:514-516`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-gui/src/state.rs#L514-L516) · [`crates/zeal-gui/src/state.rs:594`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-gui/src/state.rs#L594) · [`crates/zeal-gui/src/views/composer.rs:434-442`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-gui/src/views/composer.rs#L434-L442) · [`crates/zeal-gui/src/views/mod.rs:1494-1511`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-gui/src/views/mod.rs#L1494-L1511) · [`crates/zeal-core/src/engine.rs:1869-1889`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-core/src/engine.rs#L1869-L1889) · [`crates/zeal-workspace/src/shadow.rs:123-164`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-workspace/src/shadow.rs#L123-L164)

### 2. Safety and permissions

#### [#90](https://github.com/P541M/zeal/issues/90) · P0 · Stop opening the user's home directory as the default desktop workspace

The Windows Start menu shortcut uses %USERPROFILE%. The GUI automatically creates a session there, while checkpoint protection rejects the home directory.

- Open onboarding, a project picker or a previously selected valid project from the Start menu.
- Never automatically select the home directory or a filesystem root as an agent workspace.
- Avoid indexing and workspace processing before project selection.
- Preserve explicit launches from valid project directories and existing session attachment.
- Explain unsupported checkpoint locations.
- Cover fresh installation and subsequent launches.

**Source** [`packaging/windows/zeal.iss:37-39`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/packaging/windows/zeal.iss#L37-L39) · [`crates/zeal-cli/src/main.rs:393-396`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-cli/src/main.rs#L393-L396) · [`crates/zeal-cli/src/main.rs:1823-1839`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-cli/src/main.rs#L1823-L1839) · [`crates/zeal-gui/src/views/mod.rs:253-283`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-gui/src/views/mod.rs#L253-L283) · [`crates/zeal-core/src/checkpoints.rs:68-76`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-core/src/checkpoints.rs#L68-L76)

#### [#91](https://github.com/P541M/zeal/issues/91) · P0 · Require complete permission requests to be reviewable before approval

Memory approvals have a visibility safeguard. Other TUI requests can be accepted with clipped details. Users need to inspect the action and scope before granting access.

- Provide an expandable or scrollable view of the full command, arguments, paths and requested scope.
- Block one-time and session-wide approval while required details are inaccessible.
- Keep denial available at every terminal size.
- Ensure typing or pasting into the composer cannot approve a newly arrived request.
- Verify equivalent safeguards on desktop.
- Test long commands, multiline content, MCP requests and terminal resizing.

**Source** [`crates/zeal-tui/src/app.rs:341-346`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-tui/src/app.rs#L341-L346) · [`crates/zeal-tui/src/app.rs:1390-1408`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-tui/src/app.rs#L1390-L1408) · [`crates/zeal-tui/src/app.rs:1631-1686`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-tui/src/app.rs#L1631-L1686) · [`crates/zeal-tui/src/lib.rs:524-555`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-tui/src/lib.rs#L524-L555)

#### [#92](https://github.com/P541M/zeal/issues/92) · P0 · Keep provider API credentials out of ordinary agent shell environments

Apply consistent credential isolation to child environments. Preserve authentication for intentionally configured providers and adapters.

- Exclude known provider credentials from ordinary agent shell environments by default.
- Preserve native provider authentication and intentionally required external-agent credentials.
- Define credential handling for verification gates, hooks and other tools.
- Continue removing Zeal control variables and preserving non-Unicode environment support.
- Use synthetic credentials in regression tests.
- Document intentional credential inheritance.

**Source** [`crates/zeal-llm/src/secrets.rs:42-49`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-llm/src/secrets.rs#L42-L49) · [`crates/zeal-tools/src/shell.rs:400-403`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-tools/src/shell.rs#L400-L403) · [`crates/zeal-sandbox/src/policy.rs:352-375`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-sandbox/src/policy.rs#L352-L375) · [`crates/zeal-mcp/src/stdio.rs:35-56`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-mcp/src/stdio.rs#L35-L56) · [`crates/zeal-process/src/lib.rs:8-32`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-process/src/lib.rs#L8-L32)

#### [#108](https://github.com/P541M/zeal/issues/108) · P1 · Preserve every pending permission request in the TUI

The core tracks multiple requests. The TUI's single pending approval slot can replace an earlier unresolved request.

- Track unresolved requests by ID and preserve earlier requests when new ones arrive.
- Display the outstanding count and resolve only the selected request.
- Restore the next unresolved request after each decision.
- Handle out-of-order resolutions and cancellations.
- Verify reconnection with outstanding approvals.
- Add deterministic coverage for overlapping requests.

**Source** [`crates/zeal-core/src/engine.rs:1193`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-core/src/engine.rs#L1193) · [`crates/zeal-tui/src/app.rs:231`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-tui/src/app.rs#L231) · [`crates/zeal-tui/src/app.rs:914-938`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-tui/src/app.rs#L914-L938)

#### [#109](https://github.com/P541M/zeal/issues/109) · P1 · Verify Windows sandbox, terminal and process lifecycle guarantees

Build on #60, #61 and #65. Verify platform behavior and documented limits before release. This is a validation task.

- Show enforced capabilities during setup and explain default filesystem and network limitations.
- Verify Job Object cleanup for shells, terminals and external agents on cancellation and daemon shutdown.
- Verify terminal restoration after normal exit, initialization failure, disconnection and panic unwinding.
- Exercise Windows paths with spaces, long names and international characters.
- Confirm unsupported policies fail with actionable errors.
- Verify AppContainer cleanup and permission restoration.
- Confirm behavior on all supported Windows versions and label unverified AppContainer and external-agent combinations experimental.

**Source** [`crates/zeal-core/src/config.rs:274-285`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-core/src/config.rs#L274-L285) · [`crates/zeal-tools/src/shell.rs:115-143`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-tools/src/shell.rs#L115-L143) · [`crates/zeal-core/src/terminal.rs:371-401`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-core/src/terminal.rs#L371-L401) · [`crates/zeal-sandbox/src/windows.rs:96-127`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-sandbox/src/windows.rs#L96-L127) · [`crates/zeal-sandbox/src/windows.rs:341-351`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-sandbox/src/windows.rs#L341-L351) · [`crates/zeal-tui/src/lib.rs:127-147`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-tui/src/lib.rs#L127-L147) · [`README.md:129-194`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/README.md#L129-L194)

### 3. Git and session activity

Activity is a compact overview of the selected chat. Keep the composer and right pane usable while it is open. The branch, checkout, change counts and PRs should agree with the detailed views. A user returning to a chat should be able to open the relevant diff or PR directly.

#### [#96](https://github.com/P541M/zeal/issues/96) · P1 · Show Git changes for local checkouts and worktrees

The default checkout is Local, but Review currently requires an active worktree. Make changes reviewable in either mode.

- List added, modified, deleted and renamed files in both modes.
- Display per-file additions, deletions and readable inline diffs.
- Distinguish pre-existing changes from reliably attributable conversation edits. Avoid claiming unrelated edits.
- Reflect native and external agent edits after operations and when returning to the chat.
- Open detailed review from Activity and preserve worktree hunk review.
- Require confirmation before destructive restore or discard operations.
- Handle binary files and non-Git projects gracefully.

**Source** [`crates/zeal-gui/src/state.rs:594`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-gui/src/state.rs#L594) · [`crates/zeal-gui/src/views/right_pane.rs:926-965`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-gui/src/views/right_pane.rs#L926-L965) · [`crates/zeal-gui/src/actions.rs:600`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-gui/src/actions.rs#L600) · [`crates/zeal-gui/src/views/mod.rs:561`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-gui/src/views/mod.rs#L561) · [`crates/zeal-core/src/engine.rs:4203-4211`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-core/src/engine.rs#L4203-L4211)

#### [#95](https://github.com/P541M/zeal/issues/95) · P1 · Track pull requests associated with each conversation

GitHub mentions attach context. Add durable links between conversations and PRs so users can find the work again after restarting Zeal.

- Associate PRs created during a conversation and detect existing PRs for the active repository and branch.
- Support manual linking and multiple PRs per conversation.
- Show number, title, repository, source and target branches, draft/open/merged/closed state and available aggregate CI status.
- Render persistent chat cards and list associated PRs in Activity.
- Support opening the PR in a browser and copying its URL.
- Persist associations across restarts and deduplicate repeated references.
- Handle offline, unauthenticated and non-GitHub repositories gracefully.
- Keep credentials out of chat, logs and history.
- Detection must never create, merge or modify a PR.

**Source** [`README.md:323-342`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/README.md#L323-L342) · [`crates/zeal-gui/src/views/chat.rs:17-145`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-gui/src/views/chat.rs#L17-L145) · [`crates/zeal-gui/src/state.rs:510-522`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-gui/src/state.rs#L510-L522) · [`crates/zeal-gui/src/views/right_pane.rs:926-962`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-gui/src/views/right_pane.rs#L926-L962) · [`crates/zeal-protocol/src/lib.rs:1436-1447`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-protocol/src/lib.rs#L1436-L1447)

#### [#94](https://github.com/P541M/zeal/issues/94) · P1 · Add a collapsible session activity panel

Give the current conversation a compact top-right overview. Reuse core and protocol state and keep the full right pane available independently.

- Provide a discoverable top-right Activity control with open, collapse, close and pin actions.
- Keep the existing right pane independently usable.
- Display execution status, elapsed time, actual workspace path, branch and checkout mode.
- Show changed-file counts, additions, deletions and associated PR status.
- Show available delegated agents, task progress and recent verification results.
- Display context utilization and usage, identifying estimated costs clearly.
- Hide irrelevant sections and refresh immediately on conversation changes.
- Restore applicable information for historical sessions.
- Navigate directly to diffs, PRs and agent details.
- Adapt to narrow windows without obstructing the composer. Support keyboard navigation and light and dark appearances.

**Source** [`crates/zeal-gui/src/views/titlebar.rs:64-84`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-gui/src/views/titlebar.rs#L64-L84) · [`crates/zeal-gui/src/views/chat.rs:17-145`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-gui/src/views/chat.rs#L17-L145) · [`crates/zeal-gui/src/views/composer.rs:80-92`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-gui/src/views/composer.rs#L80-L92) · [`crates/zeal-gui/src/state.rs:510-522`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-gui/src/state.rs#L510-L522) · [`crates/zeal-gui/src/views/right_pane.rs:112-369`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-gui/src/views/right_pane.rs#L112-L369) · [`crates/zeal-protocol/src/lib.rs:1436-1447`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-protocol/src/lib.rs#L1436-L1447)

### 4. Conversations

#### [#97](https://github.com/P541M/zeal/issues/97) · P1 · Make agent tool activity understandable and inspectable

Validate and improve the existing collapsible tool groups during substantial tasks across primary providers.

- Show live operation names and meaningful summaries. Group repetitive exploration and searches.
- Expand individual calls to inspect relevant paths, commands, output and duration.
- Distinguish running, completed, cancelled, denied and failed operations. Keep actionable errors visible.
- Indicate truncation and allow inspecting additional output within configured limits.
- Preserve activity on replay and avoid repeated scrolling jumps during streaming.
- Safely handle sensitive information and terminal control sequences.
- Validate with substantial real tasks across primary providers.

**Source** [`crates/zeal-gui/src/views/chat.rs:366-450`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-gui/src/views/chat.rs#L366-L450) · [`crates/zeal-gui/src/state.rs:1594`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-gui/src/state.rs#L1594) · [`crates/zeal-tui/src/app.rs:1366-1478`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-tui/src/app.rs#L1366-L1478) · [`crates/zeal-core/src/engine.rs:4753`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-core/src/engine.rs#L4753)

#### [#98](https://github.com/P541M/zeal/issues/98) · P1 · Show live task progress and delegated agent activity

Make parent and child agent work understandable without reading raw events.

- Show active and completed agents with assigned task, backend and status.
- Display available structured plan progress without inventing percentages.
- Identify waiting approvals, failures and cancellations.
- Open agent conversations or activity details and offer supported cancellation actions.
- Synchronize with daemon events and restore durable task history on reopen.
- Summarize activity in the session Activity panel.

**Source** [`crates/zeal-gui/src/state.rs:510-522`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-gui/src/state.rs#L510-L522) · [`crates/zeal-gui/src/views/chat.rs:17-145`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-gui/src/views/chat.rs#L17-L145) · [`crates/zeal-protocol/src/lib.rs:1436-1447`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-protocol/src/lib.rs#L1436-L1447) · [`docs/ARCHITECTURE_SPEC.md:313-370`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/docs/ARCHITECTURE_SPEC.md#L313-L370) · [`README.md:196-218`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/README.md#L196-L218)

#### [#99](https://github.com/P541M/zeal/issues/99) · P1 · Add an end-of-turn summary with changes and verification results

Help users inspect the outcome of meaningful coding turns without adding large cards to casual chat.

- Summarize completed, failed, cancelled and interrupted coding turns accurately.
- Show elapsed time, available usage, changed files, diff statistics and associated PRs.
- Display recorded build, lint and test outcomes, distinguishing passed, failed and unrun checks.
- Never treat an assistant's textual claim as verified execution evidence.
- Link to relevant changes and checkpoints.
- Preserve summaries in history and keep ordinary replies lightweight.

**Source** [`crates/zeal-gui/src/views/chat.rs:17-145`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-gui/src/views/chat.rs#L17-L145) · [`crates/zeal-gui/src/state.rs:2173`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-gui/src/state.rs#L2173) · [`crates/zeal-protocol/src/lib.rs:1436-1447`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-protocol/src/lib.rs#L1436-L1447) · [`crates/zeal-core/src/engine.rs:4203-4211`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-core/src/engine.rs#L4203-L4211)

#### [#100](https://github.com/P541M/zeal/issues/100) · P1 · Make interrupted and failed conversations easy to recover

Validate recovery during live streaming and tool execution, including ambiguous outcomes when the connection drops.

- Provide a visible stop action, retry for failed prompts and continuation after interrupted responses.
- Preserve unsent drafts and attachments across recoverable failures.
- Explain authentication and rate-limit failures and offer actionable daemon reconnection.
- Restore the correct chat and completed history after reconnect.
- Avoid duplicate prompts and tool execution. Warn before retrying actions that may already have had side effects.
- Support provider changes through the existing handoff workflow.
- Explain whether follow-ups are queued or applied immediately.
- Verify recovery during real streaming and tool execution.

**Source** [`crates/zeal-gui/src/views/mod.rs:479`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-gui/src/views/mod.rs#L479) · [`crates/zeal-gui/src/views/mod.rs:567-603`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-gui/src/views/mod.rs#L567-L603) · [`crates/zeal-gui/src/views/mod.rs:1494-1519`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-gui/src/views/mod.rs#L1494-L1519) · [`crates/zeal-gui/src/views/mod.rs:2900-2917`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-gui/src/views/mod.rs#L2900-L2917) · [`crates/zeal-daemon/src/client.rs:66-77`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-daemon/src/client.rs#L66-L77) · [`crates/zeal-tui/src/lib.rs:680-749`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-tui/src/lib.rs#L680-L749)

### 5. Setup

#### [#102](https://github.com/P541M/zeal/issues/102) · P1 · Make provider health checks reflect actual model readiness

An arbitrary configured key can make native health appear ready even when the selected model needs another provider.

- Report each native provider separately and identify the selected default backend and model.
- Warn when the selected model lacks its credential.
- Distinguish executable discovery from confirmed authentication.
- Report Git and checkpoint readiness and provide setup recommendations.
- Keep GUI, TUI and JSON results consistent where applicable.
- Avoid billable requests and never expose credentials in diagnostics.

**Source** [`crates/zeal-cli/src/main.rs:1563-1596`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-cli/src/main.rs#L1563-L1596) · [`crates/zeal-core/src/config.rs:120-123`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-core/src/config.rs#L120-L123) · [`crates/zeal-core/src/native_agent.rs:193-220`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-core/src/native_agent.rs#L193-L220) · [`crates/zeal-llm/src/lib.rs:208-218`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-llm/src/lib.rs#L208-L218)

#### [#101](https://github.com/P541M/zeal/issues/101) · P1 · Make first terminal launch work without Claude Code installed

The engine defaults to Claude. Guide users to a usable backend before their first failed turn.

- Detect an unavailable default and offer actionable backend selection.
- Support a machine with only Codex or only a native provider configured.
- Explain how to configure a provider when none is available.
- Honor explicit --backend selections and remember a deliberately selected default.
- Keep configuration-free startup available.
- Never switch silently to a billable provider.

**Source** [`crates/zeal-cli/src/main.rs:398-418`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-cli/src/main.rs#L398-L418) · [`crates/zeal-core/src/engine.rs:1869-1889`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-core/src/engine.rs#L1869-L1889) · [`crates/zeal-core/src/config.rs:780-792`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-core/src/config.rs#L780-L792) · [`crates/zeal-tui/src/app.rs:2087-2096`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-tui/src/app.rs#L2087-L2096)

#### [#22](https://github.com/P541M/zeal/issues/22) · P1 · Guide new users through connecting an agent and opening their first project

- Offer setup on first launch when no usable provider is configured. Allow skipping optional steps and reopening setup in Settings.
- Offer native providers and installed CLIs, explain API billing versus subscriptions, and show how to authenticate unavailable agents.
- Use the secure credential store, allow default provider and model selection, and distinguish unavailable agents from ready ones.
- Provide a folder picker, explain workspace trust and supervised permissions, and finish with a usable conversation. Intro animation can wait.

**Source** [`crates/zeal-gui/src/views/mod.rs:253-283`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-gui/src/views/mod.rs#L253-L283) · [`crates/zeal-gui/src/views/mod.rs:1374`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-gui/src/views/mod.rs#L1374) · [`crates/zeal-gui/src/views/mod.rs:1630`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-gui/src/views/mod.rs#L1630) · [`crates/zeal-cli/src/main.rs:1563-1596`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-cli/src/main.rs#L1563-L1596)

#### [#103](https://github.com/P541M/zeal/issues/103) · P1 · Show recoverable desktop startup errors and keep recovery commands available

Configuration loading precedes GUI logging and command dispatch. Give users a way to diagnose failures even when the main window cannot open.

- Show visible startup errors before the main window opens.
- Identify configuration and diagnostic paths without disclosing sensitive values.
- Offer accessible recovery actions, including safe daemon shutdown with invalid configuration.
- Allow appropriate recovery operations independently of normal startup.
- Never silently overwrite malformed configuration.
- Cover inaccessible directories, invalid configuration and daemon connection failures.

**Source** [`crates/zeal-cli/src/main.rs:1805-1822`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-cli/src/main.rs#L1805-L1822) · [`crates/zeal-cli/src/main.rs:1846-1852`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-cli/src/main.rs#L1846-L1852) · [`crates/zeal-cli/src/main.rs:1892-1903`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-cli/src/main.rs#L1892-L1903) · [`crates/zeal-core/src/config.rs:780-799`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-core/src/config.rs#L780-L799)

### 6. Terminal usability

#### [#104](https://github.com/P541M/zeal/issues/104) · P1 · Keep long and multiline TUI prompts visible while typing

The bounded composer clamps cursor position without keeping all active input in view.

- Keep the active editing position visible while scrolling long lines and multiline prompts.
- Calculate display width correctly for CJK text, emoji and combining characters.
- Preserve drafts across terminal resizing.
- Keep pasted content editable before submission.
- Add regression cases for narrow terminals and long prompts.

**Source** [`crates/zeal-tui/src/app.rs:1366-1370`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-tui/src/app.rs#L1366-L1370) · [`crates/zeal-tui/src/app.rs:1699-1745`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-tui/src/app.rs#L1699-L1745)

#### [#105](https://github.com/P541M/zeal/issues/105) · P1 · Keep selected TUI list items visible in long menus

The session picker renders into a fixed paragraph. Follow the existing rewind picker pattern where practical.

- Scroll session lists with the selected row and keep New Session visible when selected.
- Apply equivalent behavior to overflowing selectors and preserve selection on resize.
- Verify navigation with at least 100 sessions at 80×24.
- Truncate long session names readably.
- Ensure Esc dismisses the active menu.

**Source** [`crates/zeal-tui/src/app.rs:1908-1955`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-tui/src/app.rs#L1908-L1955) · [`crates/zeal-tui/src/app.rs:1957-1969`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-tui/src/app.rs#L1957-L1969) · [`crates/zeal-tui/src/app.rs:2028-2083`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-tui/src/app.rs#L2028-L2083) · [`crates/zeal-tui/src/lib.rs:318-341`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-tui/src/lib.rs#L318-L341)

#### [#106](https://github.com/P541M/zeal/issues/106) · P1 · Add small-terminal handling and discoverable TUI help

The composer title hides important shortcuts at ordinary widths. Keep navigation and exit controls discoverable.

- Provide /help or a dedicated shortcut overlay and context-sensitive controls.
- Keep send, cancel, help and detach discoverable.
- Provide a readable fallback below the supported terminal size.
- Preserve drafts, approvals and selected sessions through resizing.
- Verify 40×10, 80×24 and 120×30 layouts and rapid resizing.
- Eliminate focus traps and preserve ordinary q and ? typing in input fields.
- Verify the documented detach shortcut across modal states.

**Source** [`crates/zeal-tui/src/app.rs:1409-1478`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-tui/src/app.rs#L1409-L1478) · [`crates/zeal-tui/src/app.rs:1712-1717`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-tui/src/app.rs#L1712-L1717) · [`crates/zeal-tui/src/slash.rs:44-69`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-tui/src/slash.rs#L44-L69) · [`crates/zeal-tui/src/lib.rs:210-239`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-tui/src/lib.rs#L210-L239)

#### [#107](https://github.com/P541M/zeal/issues/107) · P1 · Support monochrome terminals and readable light-terminal colors

Fixed colors can make critical text hard to read across terminal palettes.

- Respect a nonempty NO_COLOR environment variable.
- Maintain readable text on common light and dark palettes and terminals with limited color support.
- Use text or symbols for success, failure, warnings and approval states.
- Keep focus and selection visible without color.
- Verify Windows Terminal and representative Unix terminal behavior.

**Source** [`crates/zeal-tui/src/app.rs:1464-1466`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-tui/src/app.rs#L1464-L1466) · [`crates/zeal-tui/src/app.rs:1531-1553`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-tui/src/app.rs#L1531-L1553) · [`crates/zeal-tui/src/app.rs:1796-1899`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-tui/src/app.rs#L1796-L1899)

### 7. Public release

#### [#110](https://github.com/P541M/zeal/issues/110) · P1 · Add a five-minute public quickstart and installation troubleshooting guide

Help a new visitor install Zeal and complete a first coding prompt before reading detailed engineering material.

- Explain Zeal simply and put installation and quickstart near the top of README.md, ahead of engineering plans.
- Provide direct Windows download instructions, supported systems and architectures, Git and external-agent prerequisites.
- Explain API billing versus subscriptions and provide tested primary provider setup examples.
- Demonstrate GUI, TUI and headless launch with a harmless first prompt and expected result.
- Document Linux and macOS source-build dependencies.
- Explain trust, sandbox limitations, configuration, session storage and diagnostic paths.
- Cover common startup, provider and installation failures.
- Explain updates, uninstall and removing retained data.

**Source** [`README.md:6-29`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/README.md#L6-L29) · [`README.md:56-76`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/README.md#L56-L76) · [`README.md:95-113`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/README.md#L95-L113) · [`README.md:348-375`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/README.md#L348-L375) · [`.github/workflows/ci.yml:137-157`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/.github/workflows/ci.yml#L137-L157) · [`docs/RELEASING.md:85-89`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/docs/RELEASING.md#L85-L89)

#### [#111](https://github.com/P541M/zeal/issues/111) · P1 · Publish a security policy and private vulnerability-reporting process

Add the missing `SECURITY.md` at the repository root and make the reporting route easy to find.

- Publish SECURITY.md and link it from the README.
- Establish a working private vulnerability-reporting channel and document supported release versions.
- Explain agent, external tool and workspace trust boundaries, including platform-specific sandbox limitations.
- Warn against sharing credentials or sensitive session logs in public reports.
- Define a practical triage and disclosure process.

**Source** [`README.md:129-194`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/README.md#L129-L194) · [`AGENTS.md:49-61`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/AGENTS.md#L49-L61) · [`docs/ARCHITECTURE_SPEC.md:166-194`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/docs/ARCHITECTURE_SPEC.md#L166-L194) · [`docs/ARCHITECTURE_SPEC.md:371-413`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/docs/ARCHITECTURE_SPEC.md#L371-L413)

#### [#93](https://github.com/P541M/zeal/issues/93) · P0 · Publish the first verified Windows release

The release workflow and installer exist. Complete the owner-controlled release process for the first public Windows x64 build.

- Choose a stable public version and synchronize the workspace and lockfile.
- Configure and protect the signing environment and successfully exercise the release workflow.
- Produce a Windows x64 installer, standalone executable, checksums, signed update manifest and signature.
- Independently verify final artifacts and record Microsoft Defender scans of both executables.
- Install on a clean standard-user Windows account. Verify Start menu, PATH, --version, GUI and TUI.
- Verify reinstall, upgrade, rollback behavior and uninstall using a controlled prior build where necessary.
- Confirm supported upgrades preserve settings, sessions and credentials.
- Publish release notes, prerequisites, publisher signing status and known limitations.
- Confirm unauthenticated visitors can download the published release.

**Source** [`Cargo.toml:23-27`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/Cargo.toml#L23-L27) · [`.github/workflows/release.yml:35-73`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/.github/workflows/release.yml#L35-L73) · [`.github/workflows/release.yml:96-108`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/.github/workflows/release.yml#L96-L108) · [`.github/workflows/release.yml:183-214`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/.github/workflows/release.yml#L183-L214) · [`packaging/windows/zeal.iss:13-39`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/packaging/windows/zeal.iss#L13-L39) · [`docs/RELEASING.md:7-27`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/docs/RELEASING.md#L7-L27) · [`docs/RELEASING.md:53-76`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/docs/RELEASING.md#L53-L76)

## V2 backlog

### P2 · Workflows and distribution

#### [#21](https://github.com/P541M/zeal/issues/21) · P2 · Build a dedicated plugins and connections hub

- Add a discoverable navigation entry listing available and connected integrations with authentication and connection status.
- Support connecting, disconnecting and configuring integrations. Explain permissions before activation and provide useful failure messages.
- Keep Settings focused on configured integrations and preserve plugin and MCP security restrictions.

**Source** [`README.md:303-330`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/README.md#L303-L330) · [`crates/zeal-gui/src/views/left_pane.rs:41`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-gui/src/views/left_pane.rs#L41)

#### [#24](https://github.com/P541M/zeal/issues/24) · P2 · Expand right-pane layouts, terminals and file management

- Verify existing independent terminal tabs before extending them. Improve file navigation and management.
- Support split views on wide windows and usable tabs on narrower ones. Preserve applicable layout preferences.
- Make side chat accessible from the main conversation, preserve predictable keyboard focus and avoid duplicating Activity.

**Source** [`crates/zeal-gui/src/views/right_pane.rs:112-369`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-gui/src/views/right_pane.rs#L112-L369) · [`crates/zeal-gui/src/views/right_pane.rs:490`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-gui/src/views/right_pane.rs#L490) · [`crates/zeal-gui/src/views/right_pane.rs:1189`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-gui/src/views/right_pane.rs#L1189) · [`crates/zeal-gui/src/views/right_pane.rs:2102`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-gui/src/views/right_pane.rs#L2102)

#### [#112](https://github.com/P541M/zeal/issues/112) · P2 · Publish Zeal through Windows package managers

Make releases available through familiar Windows installation tools.

- Publish and validate a Winget package with unattended installation where appropriate.
- Validate package-manager upgrades while preserving settings and conversation history.
- Prevent conflicts with application updates.
- Document package-manager installation and removal.
- Evaluate Scoop support and add it if demand justifies maintenance.

**Source** [`packaging/windows/zeal.iss:13-39`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/packaging/windows/zeal.iss#L13-L39) · [`.github/workflows/release.yml:204-214`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/.github/workflows/release.yml#L204-L214) · [`README.md:18-29`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/README.md#L18-L29)

#### [#113](https://github.com/P541M/zeal/issues/113) · P2 · Ship native macOS packages and Homebrew installation

Move beyond source-only installation on macOS.

- Publish an Apple Silicon build and define Intel support.
- Provide a desktop application bundle and supported CLI installation.
- Sign and notarize official macOS packages.
- Provide a working Homebrew install and publish instructions.
- Verify keychain access, IPC, filesystem permissions and GUI startup.
- Document upgrades and uninstall.

**Source** [`.github/workflows/ci.yml:126-157`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/.github/workflows/ci.yml#L126-L157) · [`crates/zeal-update/src/lib.rs:19-25`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-update/src/lib.rs#L19-L25) · [`docs/RELEASING.md:85-89`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/docs/RELEASING.md#L85-L89)

#### [#114](https://github.com/P541M/zeal/issues/114) · P2 · Ship downloadable Linux packages

Provide a supported Linux distribution path for users without a Rust build environment.

- Publish downloadable Linux x86_64 builds and define supported distributions and runtime dependencies.
- Verify graphical startup in supported environments and headless use without a graphical session.
- Document Secret Service and bwrap requirements.
- Publish integrity verification instructions.
- Provide installation, upgrade and removal procedures.

**Source** [`.github/workflows/ci.yml:137-157`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/.github/workflows/ci.yml#L137-L157) · [`crates/zeal-update/src/lib.rs:19-25`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-update/src/lib.rs#L19-L25) · [`README.md:20-21`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/README.md#L20-L21)

#### [#115](https://github.com/P541M/zeal/issues/115) · P2 · Provide lightweight CLI and TUI builds without desktop dependencies

The CLI currently includes GPUI through the desktop dependency. Support terminal and headless users who do not need the GUI.

- Build the CLI and TUI without compiling GPUI while retaining existing full desktop builds.
- Verify daemon and headless functionality in the minimal build.
- Provide an actionable message when GUI functionality is requested but unavailable.
- Document a tested Cargo installation workflow and evaluate crates.io publication requirements.
- Measure build time and binary-size improvements.

**Source** [`crates/zeal-cli/Cargo.toml:1-32`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-cli/Cargo.toml#L1-L32) · [`Cargo.toml:30-44`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/Cargo.toml#L30-L44) · [`.github/workflows/ci.yml:137-146`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/.github/workflows/ci.yml#L137-L146)

#### [#116](https://github.com/P541M/zeal/issues/116) · P2 · Add advanced GitHub review, CI and pull-request management

Extend the conversation-level PR tracking in #95 with deeper review workflows and explicitly authorized actions.

- Show individual checks, workflow results, failed-check details and relevant logs.
- Show requested reviewers, decisions, PR conversations and inline review comments.
- Allow users to send review feedback to the current agent.
- Prepare PR descriptions from recorded changes.
- Support explicitly authorized PR creation and updates. Confirm merges and other consequential operations.
- Handle multiple repositories and disconnected accounts.
- Keep read-only and write-enabled permissions separate.

**Source** [`README.md:323-342`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/README.md#L323-L342) · [`crates/zeal-gui/src/views/right_pane.rs:926-1011`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-gui/src/views/right_pane.rs#L926-L1011) · [`crates/zeal-gui/src/views/chat.rs:17-145`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-gui/src/views/chat.rs#L17-L145)

### P3 · Presentation and customization

#### [#87](https://github.com/P541M/zeal/issues/87) · P3 · Create an official Zeal logo and application icon

- Create an original scalable logo with light and dark variants.
- Supply Windows icon sizes and verify legibility at small sizes.
- Apply the icon consistently to the executable, installer and Start menu. Provide repository branding assets.

**Source** [`packaging/windows/zeal.iss:13-39`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/packaging/windows/zeal.iss#L13-L39) · [`README.md:1-18`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/README.md#L1-L18)

#### [#117](https://github.com/P541M/zeal/issues/117) · P3 · Add contributor documentation and GitHub issue templates

Add `CONTRIBUTING.md` and structured forms under `.github/ISSUE_TEMPLATE/` for external contributors.

- Explain contributor setup, development commands and verification.
- Document contribution and PR expectations.
- Provide structured bug and feature request templates.
- Request application version, OS, backend and reproduction steps for bugs.
- Warn against sharing credentials or private project data and direct vulnerability reports to the V1 security policy.

**Source** [`AGENTS.md:1-22`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/AGENTS.md#L1-L22) · [`README.md:348-390`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/README.md#L348-L390)

#### [#118](https://github.com/P541M/zeal/issues/118) · P3 · Add optional TUI themes and customizable shortcuts

Extend existing presets with optional personalization while preserving accessible defaults.

- Provide optional terminal color presets and selected custom shortcuts.
- Validate conflicting mappings and keep standard controls stable.
- Display configured bindings in help.
- Preserve monochrome and accessibility behavior.
- Provide an easy way to restore defaults.

**Source** [`crates/zeal-tui/src/keys.rs:40-89`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-tui/src/keys.rs#L40-L89) · [`crates/zeal-tui/src/app.rs:1464-1466`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/crates/zeal-tui/src/app.rs#L1464-L1466) · [`README.md:227-254`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/README.md#L227-L254)

#### [#119](https://github.com/P541M/zeal/issues/119) · P3 · Add a product gallery and walkthroughs to the README

Show new users how the desktop and terminal workflows look with representative, sanitized examples.

- Include representative desktop and TUI screenshots.
- Show provider selection and a short onboarding walkthrough.
- Demonstrate a complete prompt-to-diff workflow, Activity and PR tracking.
- Show permission approval and checkpoint recovery.
- Exclude real credentials and sensitive project information.

**Source** [`README.md:1-18`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/README.md#L1-L18) · [`README.md:95-113`](https://github.com/P541M/zeal/blob/4c74a92c53748429404e8653aef443b049e26a36/README.md#L95-L113)
