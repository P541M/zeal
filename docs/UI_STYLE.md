# Zeal UI style guide

**Zeal is a quiet, conversation-first coding workspace.** Give prose room to breathe, keep navigation compact and make the next action easy to find. Use aligned type, spacing and subtle shifts in surface color to show what belongs together. Keep the workspace still while the agent works.

On a blank screen, the eye should go to the composer. During a turn, it should go to the latest answer. When a decision is required, the request and its consequences take priority.

## How to design a surface

| Surface | What belongs in view | What can wait |
| --- | --- | --- |
| New chat | Center the composer in the available canvas. Leave the surrounding space open. | Suggestions, project details and setup help can appear when relevant. |
| Conversation | Align prose and composer to the same column, currently capped at 720 px. Give the user message a soft fill. Let assistant text sit directly on the canvas. | Summarize routine work in a line such as “Read 3 files · ran 2 checks”. Expand for commands and output. Keep failures visible. |
| Composer | Give the input the clearest silhouette. Keep attach and send or stop in stable positions. Group model, workspace and access controls in a quiet footer. | Open choices in a nearby popover. Keep the current permission mode legible even at narrow widths. |
| Navigation and inspector | Use compact rows, small outline icons, aligned shortcuts and one clear selected row. Show the relevant diff, file or tool alongside the conversation. | Reveal occasional actions on hover **and keyboard focus**. Keep empty panels collapsible. |
| Settings | Group related rows under a short heading. Align labels on the left and controls on the right. Use a sentence of help when a choice has consequences. | Put advanced options behind disclosure. Reserve individual cards for content that benefits from independent comparison. |
| Permission or error | Name the action, target and impact in plain language. Pair status color with text or an icon. Keep the decision and recovery controls visible. | Collapse supporting logs. Never hide risk, scope or the ability to decline. |

## Desktop defaults

Reuse [theme tokens](../crates/zeal-gui/src/theme.rs), [font presets](../crates/zeal-gui/src/fonts.rs), [icons](../crates/zeal-gui/src/icons.rs) and [motion helpers](../crates/zeal-gui/src/anim.rs). The values below describe the existing scale. Use the named roles in code and respect user preferences.

- **Color and depth.** Start with neutral chrome, canvas and raised surfaces. Separate groups with space first, a hairline when needed. Keep a soft shadow for the composer and floating controls. Use the chosen accent sparingly for focus and active controls. Reserve semantic colors for outcomes, warnings and diffs. The hierarchy should survive solid and frosted modes.
- **Type.** Default to Geist for interface and prose, Geist Mono for code and terminal output. Use the 13 px base, 14 px composer, 12–12.5 px controls and 20 px page title. Use weight before adding another size. Keep meaningful labels readable at normal zoom. Aim for at least 4.5:1 contrast for ordinary text on its actual background.
- **Spacing and shape.** Use the 4 px grid. Start with 4–8 px within a control, 12–16 px within a group and 20–24 px between groups. Use the 8 px row and control radius, 13 px pane, 14 px popover, 16 px modal and 20 px composer. Avoid nesting several outlines around the same content.
- **Interaction.** Distinguish hover, keyboard focus, selection and disabled states. Give icon buttons accessible names and tooltips. Keep hit areas generous even for small glyphs. Escape should dismiss a transient surface and return focus to its trigger.
- **Motion.** Use the existing 160 ms popup entrance, 180 ms model popup and 200 ms pane slide. Let users reverse a transition immediately. Honor reduced motion. Typing and streaming should never wait for animation. Preserve the reader’s scroll position when they move up the transcript.

## Zeal mark

Use [the approved motion reference](../assets/brand/motion/README.md) for the desktop mark. Relay identifies active thinking, Breathe indicates loading and the monochrome v2 entrance belongs to first launch. Use the static mark with reduced motion.

## Terminal

Carry the hierarchy into [the TUI](../crates/zeal-tui/src/app.rs) with aligned columns, short labels, whitespace and restrained emphasis. Keep the transcript and prompt usable as space shrinks. Drop redundant hints before truncating a decision. Use explicit words for focus, failures and permissions so the interface still works without color or a mouse.

## Review checklist

- Compare the changed view with its nearest existing equivalent. Can you identify the current task, its state and the next action at a glance?
- Check empty and busy states, long names, failures and pending permissions where relevant. Try a narrow window with both panes open. Look for clipped text, jumping controls and lost focus.
- Check light and dark, compact spacing, keyboard-only use and reduced motion. For the terminal, try a small viewport with color disabled.
- Inspect the rendered result. Report which states you saw and which you only checked in code. Use the [existing contrast checks](../crates/zeal-gui/tests/ui/gui_state.rs) when changing text roles.

## Audit notes · December 2026

The Windows review covered Zeal’s new chat, a short local session, both side panes, Profile & Activity and Appearance. The terminal review used source and render tests. The installed Zeron app showed a nearly flat sidebar and canvas around a single raised composer. Its [public workspace demo](https://zeron.sh/) also shows how short activity summaries leave a busy transcript readable. Borrow that hierarchy while keeping Zeal’s own controls and theme preferences.

**Keep** the centered input, restrained violet accent, compact project rows and grouped Appearance settings. Prioritize these improvements in order.

1. **Improve label contrast.** In [Profile & Activity](../crates/zeal-gui/src/views/profile.rs), dark solid metric labels use `text_muted` on `surface_raised` (2.67:1). The existing `text_secondary` gives 5.28:1 on that surface. Start there for labels people need to interpret a value.
2. **Protect reading space.** In a roughly 1080 px window with both panes open, the empty inspector occupied about 365 px beside a 457 px conversation. Try a narrower launcher before shrinking the composer further. Check long model and branch names.
3. **Reduce repeated framing.** Profile gives seven metric tiles similar weight even when most values are zero. Try grouping the three tool counts into one row so the activity chart and key totals lead.
