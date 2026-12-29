# Right Pane Workflows Design

[GitHub issue #24](https://github.com/P541M/zeal/issues/24) · [Implementation plan](../plans/2026-12-29-right-pane-workflows.md) · [UI style guide](../../UI_STYLE.md)

**V2 · P2 · Proposed behavior** · Windows observations from [87f706c](https://github.com/P541M/zeal/tree/87f706c)

A developer opens a file while reviewing a diff. On a wide screen they can read both, then narrow the window and continue in the focused tool. A follow-up question goes to a side conversation without disturbing the main draft or sending anything automatically.

## Preserve prior work

Keep the existing launcher, repeatable Terminal, Review, Files and Side Chat tabs, single-instance Browser and History, independent PTYs, file tree, syntax viewer, line mentions and hunk review. Keep [Activity](https://github.com/P541M/zeal/issues/94) independent. No general docking system, editor or new model integration.

At about 1080 px wide the Windows build gave Files about 365 px. Its nested tree left too little space for short TOML keys. A third tab was clipped beside **+**. A new Side Chat showed the first tab’s unsent draft. These observations motivate the changes below. Late replies and simultaneous terminals still require execution tests.

## One tab owns one tool

Use a stable tab ID for each instance. Keep the ordered tab strip distinct from the one or two visible IDs and the focused ID. Store each instance’s working state independently. Rendering a second view cannot depend on swapping its state into the first slot. Changing focus does not start, stop or recreate a tool.

| Tool | State that must follow the tab |
| --- | --- |
| Side Chat | Draft, attachments, quoted context, pending request, transcript, scroll and source focus |
| Files | Open directories, tree scroll, selected file and lines, viewer position, wrap and tree preferences |
| Review | Comparison target, expanded files, selected hunks and scroll |
| Terminal | Existing session/terminal identity, PTY, viewport, output and scrollback |
| Browser and History | Preserve current singletons. A visible background Browser still receives frames. Only the focused tool gets input. |

Keep the existing one-running-side-question-per-session limit. Allow editing another draft while a request runs. Show which tab is busy and disable conflicting sends with an explanation. Route new side questions by stable thread identity, and answers, errors and promotion by session and question sequence. Limit earlier side history to that thread. Legacy history goes to the default thread. A closed owner cannot donate a late reply to the next tab. Closing a running side question must explicitly offer to cancel it or keep it open. Never cancel on hide or collapse. Preserve unsent work on a cancelled close.

## Layout and focus

Follow [Zeal UI style](../../UI_STYLE.md). The main conversation and permission controls get first claim on space. Keep the existing default width and centered prose up to 720 px. Allow deliberate dragging past the current 640 px right limit only within the space left after chrome, left pane and center minimum. Shrinking the window should never force both tools to remain visible.

```text
Main conversation       │ Files       Review       Terminal      ▾  +
                        │ src/lib.rs         │ Review · 3 files
Latest answer           │                    │
                        │ file contents      │ selected change
Composer                │                    │
```

The following logical-pixel thresholds are proposed starting values. Measure the space inside the right pane after padding. Verify them against rendered content before finalizing.

- Reserve 320 px per Files, Side Chat, Terminal or History view and 360 px per Review or Browser view. Use an 8 px draggable gutter with a hairline center. Enter split when the two minima plus gutter and 24 px spare fit. Exit when less than the two minima and gutter fit. This gap prevents oscillation.
- On automatic split, pair the focused tab with the last distinct tab used. Keep a stable left/right order when focus changes. **Split with…** selects a partner. Disable choices that do not fit with a visible explanation. **Single view** persists in that window until the user explicitly splits or re-enables automatic splitting.
- Preserve the divider fraction per pair. Clamp both sides to their minima and support keyboard adjustment. Selecting a third tab replaces the focused side only. Selecting a visible partner just focuses it. On narrow collapse show the focused tool. Restore the pair when space returns unless a member closed or was replaced.
- Closing a visible tab leaves its partner focused in single view until another tab is selected or paired. Closing a hidden tab leaves the pair unchanged. Closing the last tab returns to the launcher. Hiding the pane restores chat focus without discarding the layout.
- Resize each visible terminal from its own measured viewport. Send changes only when rows or columns change. Scroll the pane under the pointer and route keyboard input only to the focused surface. Keep the main stop and approval controls accessible.

## Finding a tab and reading files

Reserve space for **+** and the overflow menu before measuring the scroll strip. Reveal the full selected tab and close action after creation, selection or resize. In very narrow layouts show the active tab and menu. Use “Side Chat” consistently. Give repeats stable ordinal labels and disambiguate identical filenames with the shortest helpful parent path. Full names appear on focus and hover. Provide a keyboard-accessible list with selected and focused states.

Within each Files view, show tree and viewer together when at least 160 px for the tree, 8 px for the divider and 320 px for code fit. Below that, open a file at full tool width with **Back to files**. Retain tree expansion and scroll. Restore the previous tree preference when widening. Use horizontal code scrolling with a fixed line gutter and optional wrapping. Selections and mentions always use source line numbers. When targeting Side Chat, identify the destination explicitly if more than one tab exists.

## Ask about a message

Right-click a message or open its keyboard-accessible actions menu. **Open in Side Chat** starts a new tab with a removable preview of the selected excerpt, or the source message if nothing is selected. Keep the main draft, scroll and generation intact. Show exactly what will accompany the question and require explicit Send. Keep quoted content separate from typed text so mentions or instructions in it never trigger attachment resolution or tool calls. Respect the existing request size limit and ask the user to shorten oversized quotes. Side replies enter the main context only through explicit promotion. **Back to source** returns focus to the message or falls back to the transcript if unavailable.

## Visual review

Use existing theme roles, 4 px spacing, 8 px row corners, 14 px popovers, 12–12.5 px controls and readable secondary labels. Distinguish focused and visible tabs with a marker plus contrast. Show close and menu controls on focus as well as hover. Use the existing 160 ms popup and 200 ms pane motion, no interpolation during drag, and honor reduced motion. Escape dismisses the innermost menu first and returns focus to its trigger.

Repeat the original laptop scenario and test wide Files + Review, Files + Side Chat and two terminals. Check both sidebars, long duplicate names, both themes, keyboard-only input, pending permissions and reduced motion. Verify no accidental send, lost draft, disappearing focus or terminal restart. Record measured widths and distinguish live observations from state tests.
