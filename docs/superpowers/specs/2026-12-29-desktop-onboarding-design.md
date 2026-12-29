# Desktop Onboarding Design

[GitHub issue #22](https://github.com/P541M/zeal/issues/22) · [Implementation plan](../plans/2026-12-29-desktop-onboarding.md) · [UI style guide](../../UI_STYLE.md)

**V1 · P1 · Proposed behavior** · Baseline [87f706c](https://github.com/P541M/zeal/tree/87f706c)

A developer opening Zeal for the first time should reach a focused conversation with a project they chose and a clear understanding of which account will handle their first prompt. The entire flow takes place in the desktop window. No new Zeal account, subscription authentication protocol, external tour or logo dependency.

## First impression

Start on the normal canvas with a centered Zeal wordmark and the line “Work on your code with the AI agent you choose.” Show **Get started** and **Set up later** immediately. On Get started, the wordmark moves up as a single setup dialog fades in. Change the contents in place so the primary action stays predictable. Avoid a second native window or stacking a wizard over the project picker.

Use the existing 160 ms popup motion, 16 px dialog corners, 4 px spacing grid and theme roles. Cap the dialog at 480 logical px with a 16 px window gutter. Scroll its body at small heights while keeping Back and Continue reachable. With reduced motion render the first applicable step immediately, including Set up later. No timer or network result gates input.

## Entry rules, in precedence order

| Launch | Behavior |
| --- | --- |
| Explicit session attachment | Attach as today. Never start another conversation or alter its backend. |
| Returning profile, completed or dismissed setup | Follow normal startup. Show a contextual Connect an agent or Open a project action when required. Settings → Run setup is always available. |
| Existing profile predating the marker | Treat existing saved sessions as returning use. Reuse explicit CLI defaults and credentials. Do not force a tutorial on upgrade. |
| New profile, usable explicit provider and project supplied | Respect launch choices and go directly to chat. An explicit one-off flag never overwrites saved defaults. |
| Other first launches | Show welcome, then the first incomplete step. A valid launch folder is a suggested project. Never create a session against a home directory or drive root. |

Wait for the local profile decision before creating any new session. While resolving, keep a neutral canvas with an immediate skip path. Missing status on an older installation must not overwrite settings. A health failure is recoverable independently of the profile decision.

## Connect an agent

Present two choices with short billing copy. Show the selected agent and model together above Continue.

| Choice | Interaction | Recovery |
| --- | --- | --- |
| Use an existing coding agent | Show detected Claude Code, Codex and supported configured agents. Explain that the CLI manages sign-in and subscription terms. Use declared compatible models or “Agent default”. | Missing → install instructions. Needs sign-in → provider-specific sign-in instructions and Check again. Installed without proof → “Sign-in unverified”, with explicit continuation if launchable. |
| Use an API key | Offer Anthropic, OpenAI and Gemini with separate usage billing explained before entry. Prefer reuse of a configured credential. Mask new input. Save through OS keychain on explicit action only. | Missing key, keychain failure, an overriding environment variable and offline state each name the next action. Never echo a key. On reported rejection, offer replacement or provider change. |

Reuse [#102](https://github.com/P541M/zeal/issues/102) health evidence and [#101](https://github.com/P541M/zeal/issues/101) default semantics. Configured credentials are not proof of authentication. No paid probe, automatic sign-in, background installation or silent provider fallback. Explain when validation must wait until the first user-initiated request. Make saving a default explicit. An acknowledged key save survives Back. Clear unsubmitted secrets on Back, provider change, dismiss, failure or close. Never include key material in setup state, diagnostics or analytics.

## Open a project

Reuse the New Project form in the dialog with **Open existing folder** and **Create new project**, the folder browser and optional Git initialization. Show the resolved target before confirmation. Preserve the last valid selection on browser cancellation. Keep the current step on missing permissions, unsafe path or create failure. If the folder was created but chat creation failed, retry using the existing folder.

Explain “Zeal will work in this folder. In Supervised mode, you can review actions that need permission. Project tools and hooks require a separate trust decision.” Default new users to Supervised, respect explicit choices and keep [#90](https://github.com/P541M/zeal/issues/90) checks. Recheck at submission. Opening never grants trust.

## Finish, skip and resume

- Only one submission can be pending. Wait for the matching session confirmation before marking setup complete. Focus the main composer with the active agent, model and mode visible. Offer “Explain how this project is organized without changing any files.” as a suggestion. Fill only an empty draft and never send it automatically.
- Set up later persists dismissal and leaves the normal empty workspace with the relevant next action. Back edits the prior step. Escape backs out of the current picker or step first. Closing the app before completion resumes from confirmed settings. Unconfirmed secrets never survive.
- Reopening from Settings preserves the current conversation and draft. Closing returns focus to Settings. New defaults apply to future sessions. Starting a different project requires explicit confirmation. Failed preference saves show Retry without repeating project creation.
- Reuse the visible startup recovery from [#103](https://github.com/P541M/zeal/issues/103). Keep core responsible for health, credential handling, policy and persistence. GPUI owns navigation, animation and focus. No change to CLI or TUI startup.

## Acceptance walkthrough

On a clean Windows profile, open from the Start menu, connect an installed CLI, open an existing project and send a prompt. Repeat with only a native provider and a newly created project. Verify a streaming reply for both paths using authorized accounts. Exercise offline startup, invalid credentials, keychain failure, skip, restart and explicit attachment. Inspect long paths, both themes, narrow windows, keyboard-only navigation and reduced motion. Use the [issue checklist](https://github.com/P541M/zeal/issues/22) for sign-off.
