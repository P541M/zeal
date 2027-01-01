# Phase 5A Design — Browser Tools, Isolated Profile, Live View and Take Control

**Date:** 2026-12-26
**Status:** Approved
**Architecture Spec:** `docs/ARCHITECTURE_SPEC.md` (§5.6, §7.3, §8.1, §10.1 row 13, §12 Phase 5)
**Depends On:** Phase 4C (`PROTOCOL_VERSION = 12`, `SCHEMA_VERSION = 10`) and the forward proxy of Phase 5B (`zeal-sandbox::{net_policy, proxy}`, plan 5B Task 1).

---

## 1. Intent & Exit Criteria

Agents can open, read and operate a web page in an installed Chromium browser. The user watches in the Right Pane and can take over at any time.

1. **Tools:** the native agent has `browser_open`, `browser_click`, `browser_type`, `browser_scroll`, `browser_screenshot`, `browser_dom_snapshot`, `browser_eval_js`, `browser_console_logs`, `browser_network_requests`. External agents get the same as `zeal_browser_*` on the Internal MCP Bridge.
2. **One permission path:** native and bridge calls go through the same broker check with origin rules, hooks and audit.
3. **Isolation:** a profile per workspace that never is the user's own, or an ephemeral one. No debugging port is ever opened.
4. **Live View:** a Right Pane tab with frames, console and network lists, URL bar and Take Control.
5. **Settings → Browser** works in the GUI; the TUI edits `[browser]` in its Config tab.
6. No browser process is left after the workspace's browser closes, the daemon stops, or the daemon crashes.

**Out of scope:** `wry` preview, Firefox/WebKit, uploads and downloads, frames of other origins in snapshots (main frame only), recording.

---

## 2. Approaches Considered

### A. CDP client
1. **Own small client (NUL-delimited JSON over two byte streams, about ten CDP domains) — Selected.** The pipe transport is the simplest CDP transport, and tests can replace the browser with a fake on the same streams.
2. `chromiumoxide` — Rejected: large generated code, WebSocket first, own process handling that would bypass `zeal-process`.

### B. Passing the pipe handles
Chromium on Unix reads fd 3 and writes fd 4. On Windows it takes handle numbers in `--remote-debugging-io-pipes=<read>,<write>`, which it must inherit.

1. **Launch helper `zeal browser-host` — Selected.** The daemon starts its own executable with piped stdio through `ManagedChild`. The helper is single-purpose and starts exactly one process: on Windows it duplicates its stdin/stdout as inheritable handles and starts the browser with `STARTUPINFOEXW` and `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` containing only these two and `NUL`; on Unix it `dup2`s them to 3 and 4 and spawns. Then it waits for the browser and exits with its code.
2. Inheritable handles in the daemon — Rejected: any process started at the same time by another thread (an agent, a shell) could inherit full control of the browser.
3. `--remote-debugging-port` — Rejected: any local process, agents included, could connect.

A spot check with installed Chrome 159 and Edge 159 confirmed option 1 on Windows 10, with `--headless=new`, screencast, `Fetch`, accessibility tree and a clean exit on `Browser.close`.

### C. Where network rules are enforced
1. **Zeal's forward proxy as the floor, `Fetch.requestPaused` for top-level navigation — Selected.** The proxy sees every connection, including those of workers and WebSockets, and connects to the address it checked, so a changed DNS answer gains nothing.
2. `Fetch` alone — Rejected: does not cover all targets, and `chrome://` navigation did not trigger it in the spot check.

---

## 3. Component Design

### 3.1 Process, lifetime and D18
- One browser process per workspace, one page target per session. Started by the first `browser_open` or `BrowserNavigate`, closed with the last session page, on `CloseBrowser`, and after 10 minutes without a command or a watcher.
- The commands of the user for a session run one after another. `CloseBrowser` does not wait for a loading page: the load is given up, and waiting addresses and input are dropped. `BrowserTakeover` is not queued.
- `ManagedChild` puts the helper and all descendants in a kill-on-close Job Object (Windows) or a process group (Unix). Its PID goes through `CoreEngine::process_callbacks()` into the `ChildPidRegistry`, so nothing in the browser tree can use the control plane. A daemon crash closes the job handle on Windows; on every OS it also closes the pipe, on which Chromium exits.
- The environment is scrubbed (`apply_scrubbed_env`). **`SandboxRunner` does not wrap the browser.** Chromium's own sandbox cannot start inside Seatbelt, `bwrap` or an AppContainer, and `--no-sandbox` would be weaker. Zeal never passes `--no-sandbox`; if Chromium cannot start its sandbox, the launch fails with that message.
- The executable is `browser.executable`, or the first found of Chrome, Edge, Brave, Chromium in fixed install locations (Windows: `Program Files`, `Program Files (x86)`, `%LOCALAPPDATA%`; macOS: `/Applications`; Linux: `PATH`). A path inside the workspace is refused.
- Profile: `<state_dir>/browser/<workspace-hash>/profile`; ephemeral: a new directory from `create_private_temp_dir`, deleted at close. The state directory is a protected path already. If the browser exits before the first reply, the error names a profile that is in use as the likely reason.

**Arguments (exact):** `--remote-debugging-pipe`, `--user-data-dir=<dir>`, `--no-first-run`, `--no-default-browser-check`, `--disable-background-networking`, `--disable-component-update`, `--disable-sync`, `--disable-quic`, `--disable-extensions`, `--dns-prefetch-disable`, `--force-webrtc-ip-handling-policy=disable_non_proxied_udp`, `--proxy-server=http://127.0.0.1:<port>`, `--proxy-bypass-list=<-loopback>`, `--headless=new` when headless, `about:blank`; on Windows also `--remote-debugging-io-pipes=<r>,<w>`, added by the helper.

### 3.2 Addresses and origins
An **origin** is `scheme://host:port` in lower case with the default port left out. **Local** means `localhost`, `*.localhost`, `127.0.0.0/8` or `[::1]`.

| Target | Rule |
| :--- | :--- |
| Any scheme but `http`, `https` (`file:`, `chrome:`, `edge:`, `devtools:`, `view-source:`, `data:`, `javascript:`, `blob:`, …) at top level | Refused before `Page.navigate`, for agents and for the user. `about:blank` is the only exception |
| URL with user name or password | Refused |
| `blocked_origins` | Refused always, and at the proxy for every subresource |
| Zeal's bridge port, on any loopback address | Refused always |
| Link-local, metadata (`169.254.0.0/16`, `fe80::/10`, `fd00:ec2::254`), unspecified, multicast | Refused always |
| Private (RFC 1918, CGNAT `100.64/10`, ULA) | Refused, unless the exact host is in `allowed_origins` |
| Local | Allowed only while the **local gate** is open |
| Other public hosts | Allowed at the proxy; top-level navigation needs approval (§3.3) |

**Local gate:** a public page must not reach development servers on this computer. The gate (`NetProxy::set_loopback`) is open only while every page of that browser shows `about:blank` or a local origin. Before a page leaves for a non-local origin, the gate closes. To go from a public page to a local one, `open` first navigates to `about:blank`, waits for the commit, opens the gate and then navigates. If another session's page keeps the gate closed, the tool says so. A link or redirect from a public page to a local address is refused. If a page does not close, or service workers cannot be stopped, the gate stays closed until the browser is closed; the page status and the error of `open` say so.

**Redirects:** `Fetch.enable` for `Document` requests pauses every top-level hop. Each hop is checked against the table and against the origins approved for the session. An unapproved hop ends with `Fetch.failRequest(BlockedByClient)`, and the tool result says which URL needs `browser_open`. Page events never create a permission prompt, so a page cannot flood the user with them.

### 3.3 Permissions
`PermissionBroker::evaluate_browser` decides by action and origin. "Approved" means opened with approval in this session, local, or in `allowed_origins`.

| Action | Plan | Supervised | Auto-Workspace | YOLO |
| :--- | :--- | :--- | :--- | :--- |
| Read (snapshot, screenshot, scroll, logs) on approved origin | Local only | Allow | Allow | Allow |
| Read on other origin (after the user navigated there) | Deny | Ask | Ask | Ask |
| Open approved origin | Deny | Ask | Allow | Allow |
| Open other origin | Deny | Ask | Ask | Ask |
| Click, type on local or `allowed_origins` | Deny | Ask | Allow | Allow |
| Click, type on other approved origin | Deny | Ask | Ask | Allow |
| Eval on approved origin | Deny | Ask | Ask | Allow |
| Anything the table of §3.2 refuses | Deny | Deny | Deny | Deny |

- Eval asks in Auto-Workspace also on local pages: a script can send data to any public host, which opening that host would ask about.
- The logs belong to the origin that is shown: they are emptied when the page moves to another one.
- "Allow for session" is stored per action group and origin: `browser_open@<origin>`, `browser_read@<origin>`, `browser_act@<origin>`, `browser_eval@<origin>`.
- The check runs in one place, the dispatcher in `engine/browser.rs`: current or target origin → `pre_tool` hooks → broker → ask → audit → execution with `expected_origin`. If the page moved meanwhile, the call fails with "the page changed; take a new snapshot".
- Native calls skip the second question of the generic path; the dispatcher asks. Bridge calls may ask (limit 5 minutes) only for the root agent of an interactive turn. Sub-agents, queue tasks and reviewers get "this needs approval in an interactive session".
- An external CLI may also show its own prompt for `mcp__zeal__zeal_browser_*`. It is not answered automatically, since the server name can be imitated.
- `sandbox.allow_network = false` removes the browser tools from agents. With a network allowlist, the proxy of the browser uses the same list (plan 5B Task 5). The list only narrows: it approves no origin, and an entry of `allowed_origins` that it does not cover approves nothing either.
- `eval` runs in the script context of the checked document (`uniqueContextId`), and only if the origin of that context is the approved one. If the page moves in between, the call fails and nothing runs. Input events (click, type, scroll) cannot be bound to a document in CDP: the origin is checked again right before each of them, references of another document do not resolve, and only approved or local top-level requests are let through.

### 3.4 Page content is untrusted
- Everything from a page (title, URL, tree, console, results of `eval`) goes through `redact_secrets`, is limited in size (tree 40 000 characters, eval 20 000, log text 500 per entry, 200 entries kept) and wrapped with `frame("browser", Trust::Data, …)`.
- `taints_input` already returns `true` for unknown tools. A test pins it for `browser_*`, and the bridge emits `ContextTainted` for the calling session.
- Values of password fields are never in a snapshot. The query and fragment of URLs in logs, events, audit and prompts are replaced by `?…`; request headers and bodies are never recorded.
- Text the user types is `SecretText` and is never logged or stored. Frames are `SecretText` too, so `Debug` cannot print them.
- Downloads are denied, file choosers intercepted and cancelled, dialogs dismissed, permission requests of pages denied.
- Addresses inside log messages are cleaned like the `url` field, since Chromium's messages often hold full ones.
- A CDP message above 16 MiB, which a page can cause, is skipped without being kept. It fails only the call that it answers; the browser goes on.

### 3.5 `zeal-browser` crate
Depends on `zeal-protocol`, `zeal-process`, `zeal-sandbox`. Modules: `detect`, `launch` (arguments, pure), `host` (helper), `cdp` (client), `url_policy` (pure), `snapshot` (tree rendering, pure), `logs`, `page`, `manager`.

- **References** in snapshots are accessibility backend node ids (`[ref=123]`). Click: `DOM.scrollIntoViewIfNeeded`, `DOM.getBoxModel`, mouse events in the middle. Type: `DOM.focus`, `Input.insertText`, Enter with `submit`.
- **Viewports:** desktop 1280×800 at scale 1; mobile 390×844 at scale 3 with touch.
- **Load wait:** `Page.loadEventFired` or 15 s, then the result says that loading continues. Every CDP call has a limit of 10 s.
- **Automatic diagnostics:** with `attach_errors`, up to 20 console errors, exceptions and failed requests since the last call are added to the results of open, click and type.

### 3.6 Images
New `ContentBlock::Image { media_type, data_base64 }`, after all tool results in the same user message. Anthropic: `image` block; OpenAI: `image_url` with data URL in a user message; Gemini: `inlineData`. Fixed estimate 1 600 tokens; the first thing `fit` drops, replaced by `[screenshot removed]`. An image of the last message goes only when nothing else makes it fit, since the model has not seen it yet. The event log stores the text only. The bridge returns MCP `image` content.

### 3.7 Protocol 13, all in plan 5A Task 1
Commands, **all privileged**: `BrowserNavigate`, `BrowserUserInput`, `BrowserTakeover`, `WatchBrowser`, `CloseBrowser`, `ClearBrowserProfile`, `GetBrowserInfo`; for 5C `CheckForUpdate`, `ShutdownDaemon`. Reads are privileged as well, because pages can show private data.
Events, **never stored** and all privileged except `DaemonStopping`: `BrowserStatus`, `BrowserFrame`, `BrowserConsoleEvent`, `BrowserInfo`; for 5C `UpdateStatus`, `DaemonStopping`.
Browser events use their own bounded channel like the terminal (capacity 32). A slow client loses frames, and then gets a new `BrowserStatus`. **Phase 5 has no SQLite migration.**

### 3.8 Live View and Take Control
- `Page.startScreencast` (JPEG, quality 60, at most viewport size) runs only while a client watches. The acknowledgement of a frame waits until 80 ms after the previous one (about 12 per second). Frames above 512 KiB are dropped.
- **Take Control:** Deliberate user input (`BrowserUserInput` other than hover, button release, or `Reload`) claims control automatically before dispatching, and `BrowserTakeover { take: true }` remains supported. Agent tools then fail with "the user has control of the browser", including calls that waited for approval. The user may open any public or local address without a prompt; the refusals of §3.2 still apply. Giving back (`BrowserTakeover { take: false }`, via **Resume agent** or double-`Escape`) starts with a new snapshot: references from before are invalid.
- `BrowserStatus.click` is the page point of the agent's last click, until the page scrolls, changes or is taken over. The GUI marks it.
- The GUI maps pointer positions to page pixels, sends typed text, and keeps one frame. The previous frame is removed from the image cache, or memory would grow with every frame.

### 3.9 Settings
`[browser]`, global config only: `enabled = true`, `executable` (none = automatic), `viewport = "desktop"|"mobile"`, `headless = true`, `ephemeral_profile = false`, `allowed_origins = []`, `blocked_origins = []`, `attach_errors = true`. Entries of the lists use the host patterns of plan 5B Task 1. An entry that cannot be read is a config error. Changes apply at the next browser start; list changes apply at once.

---

## 4. Testing without a browser (CI: `windows-latest`)
- A **fake browser** test binary speaks CDP over its inherited pipes; a second fake runs in memory on `tokio::io::duplex`. Recorded accessibility trees in `crates/zeal-browser/tests/fixtures/`.
- Arguments for all three systems, address rules, tree rendering, log cleaning and pointer mapping are pure functions and tested on every OS.
- GUI: state and reducer tests only. One ignored test (`real_browser_smoke`) is for developers with Chrome.

## 5. Known Limits and Open Risks
| Risk | Fallback |
| :--- | :--- |
| Company policy forbids remote debugging | Launch error with the reason; browser tools report it, nothing else changes |
| A Chromium version drops `--remote-debugging-io-pipes` | No reply in 10 s → launch error. No fallback to a port |
| Subresources of an approved page can go to any public host | Documented; use the network allowlist of 5B |
| A frame or script of a public site inside a *local* page can reach local servers, because the gate looks at top-level pages | Documented; the same is true in any browser without local network checks. `blocked_origins` or the allowlist of 5B keep such content out |
| Linux without user namespaces: Chromium's sandbox fails | Launch error; never `--no-sandbox` |
| Codex and others may end a bridge call after 60 s while Zeal asks | The call fails and does nothing; "Allow for session" still counts when the agent repeats it |
| Same-origin frames only; closed shadow roots missing | Stated in the tool description |
- **Open, not verified:** a `fetch(…, { keepalive: true })` or `sendBeacon` of a public page outlives it. If the public server answers late with a redirect to `localhost`, after the gate has opened, the proxy cannot tell that the request came from a public page. Whether Chromium follows such a redirect can only be seen with a real browser and a public origin: serve a page from a host that is not loopback (a second machine, listed in `allowed_origins`) that sends the request and whose endpoint waits before it redirects to a logging server on this computer; then close that page, or open a local one, and see whether the log gets the request.
