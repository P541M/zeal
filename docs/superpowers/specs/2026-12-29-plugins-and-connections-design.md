# Plugins & Connections

[Issue #21](https://github.com/P541M/zeal/issues/21) · V2 / P2 · [Implementation plan](../plans/2026-12-29-plugins-and-connections.md)

## The experience

A developer opens Zeal for the first time and wants to use GitHub in chat. They can find GitHub before creating a project, see what access it enables, finish setup and learn how to use a PR mention. Later they can tell why a connection stopped working or disconnect it from Settings. Neither path requires browsing raw TOML for the built-in preset.

Use a dedicated, dismissible popup over the current desktop window. It has its own navigation and focus, separate from Settings. Keeping it in the current window preserves the active workspace, chat and approval flow. The existing Settings page becomes a short list of what the user has linked.

## Starting point and scope

On the [planning baseline](https://github.com/P541M/zeal/tree/f37fb61), `views/left_pane.rs` has New chat, Search and New project. `views/settings.rs::render_plugins_section` displays all reported plugins with toggles. `settings_model.rs` only requests `ListExtensions` with a session. `Extensions::list` returns plugin metadata and separate MCP server rows. Only enabled plugins have backing server rows. A stopped server may simply be waiting for first use.

Follow [architecture decision D10](../../ARCHITECTURE_SPEC.md) and [Phase 2B-3](../plans/2026-12-24-phase-2b3.md). The catalog consists of Zeal’s shipped presets (currently GitHub) and locally installed manifests discovered by `PluginCatalog::load`. Include configured standalone MCP servers as connections with clear scope and a route to their existing controls. Never count a plugin’s own server twice. Do not invent integrations, download code, crawl a remote marketplace or add vendor OAuth. Model accounts, arbitrary MCP definition editing and [#116](https://github.com/P541M/zeal/issues/116) review/write grants remain separate.

## Layout and navigation

Place **Plugins & Connections** directly below **New project** in the upper-left action group. Keep New chat, Search and New project in their existing order. Use the same 30 px row, puzzle icon, alignment, hover and keyboard treatment. Provide the same command through the command palette when the sidebar is hidden.

```text
Plugins & Connections                                Close
[ Search plugins and connections… ]                Refresh

Connected
  GitHub              Ready · Read-only             Manage
  Docs                Global MCP · Idle             Manage

Available
  Local tracker       Installed plugin             Connect

Workspace connections · current project
  Design tools        Requires workspace trust      Details
```

The example illustrates a populated local catalog. Only render real entries. Use one searchable list with persistent group labels and counts. Match name, ID and mention prefix case-insensitively. Keep a stable order by display name then scoped ID. Preserve query, scroll and selection across detail navigation and refresh. If a row moves, focus its new position and announce the result. Distinguish no linked items, no matches, no additional plugins, loading and a failed refresh. Offer **Clear search**, **Retry** or **Refresh** as appropriate. Explain where Zeal reads local manifests and how to reload them.

Open details in place. Show name, source, scope, status, purpose when declared, safe host or program name, supported mentions, available tools if known, setup requirements and one primary action. Never imply a tool list is complete before discovery. Show **Back**, a visible close button and keyboard focus. Escape closes the topmost confirmation, then details, then the popup. Tab stays inside the active dialog. Restore the invoking control or composer. Preserve drafts, transcript scroll, split panes and Activity. Defer opening during blocking onboarding or approval. If approval arrives while open, let it take priority and return without firing a hub action.

Follow [UI_STYLE.md](../../UI_STYLE.md). Use a single raised surface, 16 px modal corners, 4 px grid, 8 px row corners, readable secondary text, icon plus words for status and 160 ms entrance with reduced motion honored. Size to the viewport, scroll content independently and keep the close action reachable. Wrap long names in details. Check both themes, keyboard-only operation, high scaling and narrow windows with both panes visible.

## What counts as connected

Membership reflects the user’s saved choice. Health is a separate label. Never report authentication or network success from a config flag.

| Source | Hub | Settings → Plugins & Connections | Action |
| --- | --- | --- | --- |
| Valid disabled preset or local plugin | Available | Hidden | Connect |
| Enabled plugin | Connected with Ready, Starting, Idle, Needs setup, Failed or Restricted | Same linked item and status | Manage, repair or Disconnect |
| Invalid or duplicate manifest | Needs attention with sanitized reason | Never a fabricated connection | Show fix and refresh, no activation |
| Standalone global MCP definition | Connected, labeled Global MCP | Linked row | Manage or Disconnect with explicit removal preview |
| Project MCP definition | Separate workspace group only when a session exists | Remains under MCP Servers | Inspect scope or navigate to trust controls, never edit a repository silently |

Keep Settings → MCP Servers as the advanced diagnostic and restart surface. In Plugins & Connections show only linked rows, **Disconnect** and **Browse plugins**. Empty copy reads “No connections yet” with that same button. Browse opens the same popup and returns to Settings without losing unsaved edits. Block conflicting saves and offer to finish or discard pending Settings changes first.

## Connect, recover and disconnect

1. **Connect** opens a preview of the exact source, scope and consequences. Explain that a local server can run a program as the user. Never execute a command or contact a provider while browsing. Respect workspace trust, sandbox and broker rules. Never alter allowlists.
2. For GitHub, explain read-only access and the existing `zeal auth set-secret github` keychain flow. Offer a copyable command and a recheck without asking for the token in chat or a config file. For custom plugins show required reference names only. Missing prerequisites keep setup actionable. An unavailable keychain is distinct from a missing secret. Do not claim successful authentication until the service confirms it.
3. On explicit confirmation persist only the selected override. Refresh authoritative state and show Idle until first use if no live status exists. Show an example from the manifest such as `@github:pr/123` when the repository is known. Offer a retry through existing server controls when a session permits it. No automatic prompt submission.
4. **Disconnect** names the exact target, global impact and timing. For a plugin set `enabled = false` and retain its manifest, URL override, credential references and keychain entries. For standalone global MCP explain that removal deletes the selected server definition and reconnection requires re-adding it. Use a distinct **Remove server definition** confirmation. Never delete project files, shared secrets or provider accounts. Explain that local disconnect does not revoke vendor access. Cancel changes nothing.
5. Apply changes through current reload semantics. Prevent new turns from using disconnected tools, mentions or plugin skills. Explain when an in-flight turn may finish. A disconnected plugin returns to Available. On write failure retain the last confirmed state. On successful save followed by failed refresh show “Saved, refresh needed” and retry the read only.

## Data and trust boundaries

- Core owns discovery, validation, trust, credential checks, config mutation and runtime state. GPUI owns navigation and presentation. Reuse existing catalog, server summaries, Settings validation and reload. Do not add a second registry or persist UI membership.
- Provide a requester-only, privileged catalog query with optional session and request ID. Without a session use global sources only, no fabricated workspace or background session. With one, verify its workspace and include scoped status. Keep existing `ListExtensions` semantics for skills and TUI. Correlate responses by request, session and connection generation. Drop late replies after switching project, reconnect or close. Never use a display name as an action key.
- Return only bounded, sanitized display fields. No secret values, full URLs with queries, command arguments or raw error payloads. Query credential presence only on explicit setup for an eligible global source. Project manifests cannot request arbitrary keychain probes. No credentials or private diagnostics in replay, logs or broadcasts.
- Use a revision-checked global settings edit. Validate the target and source again at confirmation. Reject stale manifest changes, collisions and edits against a new config revision. Preserve unrelated config and comments. Serialize per-target saves, suppress repeat clicks and refresh both surfaces after changes from either one. Fresh catalog reads must include newly installed local manifests without starting their servers.
- Preserve [#22](https://github.com/P541M/zeal/issues/22) first-run routing and [#24](https://github.com/P541M/zeal/issues/24) focus restoration. Never grant GitHub write access or change PR links when enabling the preset.

## Acceptance walkthrough

From a clean profile, open the hub before creating a chat. Find GitHub exactly once. Cancel setup, then complete it with a fake credential and observe Idle followed by Ready on simulated use. Open Settings, disconnect and reopen Zeal. GitHub is available again, its credential still exists and the next turn cannot invoke it. Repeat with a malformed neighboring manifest, two similarly named connections, an untrusted workspace, failed save and a late reply. Verify no unintended network calls, process starts, secret exposure or lost drafts.
