# Zeal UI style guide

**Zeal is a quiet, conversation-first coding workspace.** Give prose room to breathe, keep navigation compact and make the next action easy to find. Use aligned type, spacing and subtle shifts in surface color to show what belongs together. Keep the workspace still while the agent works.

On a blank screen, the eye should go to the composer. During a turn, it should go to the latest answer. When a decision is required, the request and its consequences take priority.

## Start with the whole window

Use [Zeron](https://zeron.sh/) as the primary reference for visual hierarchy. Look at how little surrounds the work. A flat sidebar, a continuous reading surface and a single raised input give the window a recognizable shape even when the text is too small to read. Keep Zeal’s own type, icons, accents and interaction conventions.

Before adding a control, look at the window with realistic content. Decide what the user is doing, what must stay visible while they do it, and where they would look for the next action. State the answer in one sentence. For example, “While a reply streams, the answer leads, Stop stays under the pointer, and Git actions live with the checkout.”

For a new or substantially redesigned surface, sketch two arrangements that differ in **what stays visible**. Try one with the secondary controls removed. Bring back whatever the user needs to understand the state, act safely or find the next step. A quick sketch is enough. Skip this exercise for a localized fix.

### Give the design a point of view

- **Spend emphasis once.** If a selected tab already has a distinct fill and stronger text, try removing its underline, border and colored icon. Check that it still reads as selected without color. Save stronger emphasis for a decision or failure.
- **Design the negative space.** Leave breathing room around a new prompt and between turns. Inside a tool, give that space to the diff, terminal or page. A large empty margin around a tiny browser frame is a sizing bug.
- **Use alignment to explain relationships.** Line up the first letter of a heading, the rows it describes and the empty state that replaces those rows. Align a toolbar’s icons by visual center. Give every row with a trailing action the same ending edge.
- **Put personality in behavior.** A composer that settles into place, a ring that brightens under the pointer or a clear one-line account of what the agent did can give Zeal character. Avoid decorative gradients, generic welcome slogans, repeated icon tiles and permanent instruction banners.
- **Challenge the nearest precedent.** Reuse a good component. If the adjacent view has clipped labels, redundant frames or weak contrast, treat those as defects. Explain a deliberate departure by the space, clarity or interaction it improves.

## How to design a surface

| Surface | What belongs in view | What can wait |
| --- | --- | --- |
| New chat | Center the composer in the available canvas. Leave the surrounding space open. | Suggestions, project details and setup help can appear when relevant. |
| Conversation | Align prose and composer to the same column, currently capped at 720 px. Give the user message a soft fill. Let assistant text sit directly on the canvas. | Summarize routine work in a line such as “Read 3 files · ran 2 checks”. Expand for commands and output. Keep failures visible. |
| Composer | Give the input the clearest silhouette. Keep attach and send or stop in stable positions. Group model, workspace and access controls in a quiet footer. | Open choices in a nearby popover. Keep the current permission mode legible even at narrow widths. |
| Navigation and inspector | Use compact rows, small outline icons, aligned shortcuts and one clear selected row. Show the relevant diff, file or tool alongside the conversation. | Reveal occasional actions on hover **and keyboard focus**. Keep empty panels collapsible. |
| Settings | Group related rows under a short heading. Align labels on the left and controls on the right. Use a sentence of help when a choice has consequences. | Put advanced options behind disclosure. Reserve individual cards for content that benefits from independent comparison. |
| Permission or error | Name the action, target and impact in plain language. Pair status color with text or an icon. Keep the decision and recovery controls visible. | Collapse supporting logs. Never hide risk, scope or the ability to decline. |

## Desktop patterns

These are design targets for new and revised UI. Some existing views still need this treatment. Apply the relevant pattern to the requested scope.

### One composer, two shapes

The Claude desktop reference shows the useful distinction. An empty chat invites a substantial first prompt. An active chat gives the answer most of the height. Keep the same horizontal axis and familiar controls in both states.

```text
New chat · centered in the available canvas
╭────────────────────────────────────────────────────────────╮
│ Ask Zeal…                                                  │
│                                                            │
│ +                                                        ↑ │
╰────────────────────────────────────────────────────────────╯
  Local · main                         Model · Effort   Auto ◯

Conversation · anchored below the transcript
╭────────────────────────────────────────────────────────────╮
│ +   Ask a follow-up…                                     ↑ │
╰────────────────────────────────────────────────────────────╯
  Local · main                         Model · Effort   Auto ◯
```

The sketches show grouping and relative height. Use the app’s icons and real model names. Keep the active input wide and about one line of text plus comfortable padding (roughly 40–48 logical px at default scale). Let it grow for pasted code, attachments and multiline drafts. Reserve the **entire** footer and bottom inset before allocating the transcript height.

On the first accepted send, move and shrink the same composer in one eased transition. Start with the existing pane timing. Keep the caret, draft and focus intact. A fast reply can arrive mid-transition. A restored chat starts in its final position. Use the same behavior in side chat, measured against its own pane.

Show the first reply text promptly. Smooth out bursts by revealing only newly arrived text. Keep completed lines steady, preserve selection and let a reader scroll away. Catch up immediately on completion, cancellation or error. Reduced motion shows the final layout and received text immediately.

### Put controls where the question arises

| User question | Visible cue | On interaction |
| --- | --- | --- |
| Where am I working? | A readable checkout and branch in the composer footer | Open a menu anchored to that control. Follow the Antigravity example with search, a checked current branch, a scrolling list and a separate new-worktree action. |
| How much context is left? | A small ring that highlights on hover and focus | Show a compact Zeron-style popover with percentage, progress, used tokens, capacity and remaining count. Identify estimates and unknown limits. |
| What is running? | One stable Activity icon in the title bar | Show status, duration, checkout and shortcuts in a compact popover. Keep the icon and its hit area fixed as status changes. Terminal reveals and focuses the right pane. |
| How do I prepare a PR? | A Git action in Review, reachable from Activity | Group Link PR, Prepare PR and branch discovery here. Explain data sharing at the opt-in. Keep this setup out of the transcript. |
| Which account and model will answer? | The active chat’s model or provider default | Group choices by connection. Distinguish installed, signed in and unverified. Show whether the route uses a subscription or API billing when known. Never guess a model from list order. |

Anchor popovers to the invoking control and keep them inside the window. Size them to useful content. Long paths can elide in the middle with the full value available on focus or hover. A second press of the trigger closes the popover even with another pane open. One click or Enter commits a choice once, dismisses the menu and returns focus to the originating input. Keep side-chat choices local to that thread.

### One right pane, several tools

Use a shared tab strip and one continuous tool surface. Reserve trailing actions first. Within each tab keep icon, flexible title and close button on **one line**. Shorten the title before touching the close target. When tabs no longer fit, provide overflow and keep the active tab reachable.

| Tool | Composition | Signs it needs another pass |
| --- | --- | --- |
| Terminal | Continue the pane background behind the grid. Give text a small even inset. Preserve explicit ANSI backgrounds and cursor contrast. | A black rectangle inside another panel, a repeated full shell path, or a clipped last row. |
| Browser | One navigation row with back, forward, reload, flexible address and clear control ownership. Fit the page viewport to the space below it. | A scaled-down landscape picture, empty bands, misaligned clicks or two competing toolbars. |
| Review | Align branch, checkout and refresh in one header. Let changed files and the diff lead. A clean checkout gets one calm sentence. | A lone refresh icon on its own row, a raw path dominating the header, or a wall of equally bright badges. |
| Side chat | Share the main chat’s typography and composer behavior. Keep its model and draft independently visible. | Switching tabs moves focus to the main chat, changes its model or loses a draft. |

### Decide what yields under pressure

Start with real long names and both panes open. Remove redundant words first, then move infrequent actions to a labeled overflow menu. Truncate variable text next. If the remaining controls still collide, reflow groups and reserve the resulting height. A footer may wrap deliberately. A tab or button must never wrap internally. Preserve send or stop, permission state, focused controls and the choice to decline. Never solve overflow by shrinking the whole interface.

## Desktop defaults

Reuse [theme tokens](../crates/zeal-gui/src/theme.rs), [font presets](../crates/zeal-gui/src/fonts.rs), [icons](../crates/zeal-gui/src/icons.rs) and [motion helpers](../crates/zeal-gui/src/anim.rs). The values below describe the existing scale. Use the named roles in code and respect user preferences.

- **Color and depth.** Start with neutral chrome, canvas and raised surfaces. Separate groups with space first, a hairline when needed. Keep a soft shadow for the composer and floating controls. Use the chosen accent sparingly for focus and active controls. Reserve semantic colors for outcomes, warnings and diffs. The hierarchy should survive solid and frosted modes.
- **Type.** Default to Geist for interface and prose, Geist Mono for code and terminal output. Use the 13 px base, 14 px composer, 12–12.5 px controls and 20 px page title. Use weight before adding another size. Keep meaningful labels readable at normal zoom. Aim for at least 4.5:1 contrast for ordinary text on its actual background.
- **Spacing and shape.** Use the 4 px grid. Start with 4–8 px within a control, 12–16 px within a group and 20–24 px between groups. Use the 8 px row and control radius, 13 px pane, 14 px popover, 16 px modal and 20 px composer. Avoid nesting several outlines around the same content.
- **Interaction.** Distinguish hover, keyboard focus, selection and disabled states. Give icon buttons accessible names and tooltips. Keep hit areas generous even for small glyphs. Escape should dismiss a transient surface and return focus to its trigger.
- **Motion.** Use the existing 160 ms popup entrance, 180 ms model popup and 200 ms pane slide. Let users reverse a transition immediately. Honor reduced motion. Typing and streaming should never wait for animation. Preserve the reader’s scroll position when they move up the transcript.

## Zeal mark

Use [the approved motion reference](../assets/brand/motion/README.md) for the desktop mark. Relay identifies active thinking, Breathe indicates loading and the monochrome v2 entrance belongs to first launch. Use the static mark with reduced motion. Thinking rows animate only while reasoning or a side answer is pending; answering, permission prompts and finished rows hold the static mark.

On first launch, [the Windows welcome screen](../assets/brand/motion/windows/welcome.png) leads directly to [a coding agent](../assets/brand/motion/windows/agent.png) or [an API key](../assets/brand/motion/windows/api.png). Escape settles the [introduction](../assets/brand/motion/windows/intro.gif). Tab and the arrow keys move between choices. Opening setup again skips the introduction.

For sustained waits, [show Breathe](../assets/brand/motion/windows/loading.png) after 180 ms and remove it as soon as the result arrives. Keep session replay in the transcript and reconnection in the disconnected banner when the workspace is visible. Keep the last successful content during refresh.

## Terminal

Carry the hierarchy into [the TUI](../crates/zeal-tui/src/app.rs) with aligned columns, short labels, whitespace and restrained emphasis. Keep the transcript and prompt usable as space shrinks. Drop redundant hints before truncating a decision. Use explicit words for focus, failures and permissions so the interface still works without color or a mouse.

## Review checklist

Inspect the actual rendered surface. For a desktop change, start with the whole window, then zoom into the affected control. For a terminal change, inspect a rendered terminal at normal and small sizes with color disabled. Apply the checks relevant to the change.

1. **Compare.** Capture the same task before and after at the same size. At thumbnail size, what draws the eye first? At normal size, can you find the next action? Remove one redundant visual treatment and compare again if the hierarchy is unclear.
2. **Stress the layout.** Try a wide window, roughly 1080 px with both panes open, and a short window. On Windows check default and increased display scaling where available. Use long paths, a long model name and a multiline draft. Inspect all four edges for clipping.
3. **Exercise the interaction.** Walk through empty, busy, success and failure states that apply. Open, select, dismiss and reopen with mouse and keyboard. Check focus, Escape, repeated clicks and pending permissions. Watch motion at normal speed, interrupt it halfway and try reduced motion.
4. **Check legibility.** Inspect light and dark themes and compact spacing. Use the [existing contrast checks](../crates/zeal-gui/tests/ui/gui_state.rs) when changing text roles. Confirm hover, focus and selection are distinguishable together.
5. **Fix and look again.** Clipped controls, unintended wrapping, stale labels, moving click targets and visible jumps are unfinished work. Correct them in scope and repeat the failing interaction. A passing build cannot establish visual quality.

In the handoff, name the rendered states inspected, the design choice that improved the view and any remaining gaps. Use sanitized comparison images for layout changes or a short capture for motion when available. Keep local paths, private conversations and credentials out of shared evidence. If rendering was blocked, say what prevented it and which checks were code-only. Leave visual verification explicitly open.

## Audit notes · December 2026

The Windows review covered Zeal’s new chat, a short local session, both side panes, Profile & Activity and Appearance. The terminal review used source and render tests. The installed Zeron app showed a nearly flat sidebar and canvas around a single raised composer. Its [public workspace demo](https://zeron.sh/) also shows how short activity summaries leave a busy transcript readable. Borrow that hierarchy while keeping Zeal’s own controls and theme preferences.

**Keep** the centered input, restrained violet accent, compact project rows and grouped Appearance settings. Prioritize these improvements in order.

1. **Improve label contrast.** In [Profile & Activity](../crates/zeal-gui/src/views/profile.rs), dark solid metric labels use `text_muted` on `surface_raised` (2.67:1). The existing `text_secondary` gives 5.28:1 on that surface. Start there for labels people need to interpret a value.
2. **Protect reading space.** In a roughly 1080 px window with both panes open, the empty inspector occupied about 365 px beside a 457 px conversation. Try a narrower launcher before shrinking the composer further. Check long model and branch names.
3. **Reduce repeated framing.** Profile gives seven metric tiles similar weight even when most values are zero. Try grouping the three tool counts into one row so the activity chart and key totals lead.
