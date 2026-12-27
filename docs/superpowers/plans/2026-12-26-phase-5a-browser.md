# Phase 5A — Browser Tools, Live View and Take Control Implementation Plan

Steps use checkboxes (`- [ ]`). Work task by task; each task ends with a commit that leaves the workspace green and the TUI usable.

**Goal:** Agents open, read and operate web pages in an isolated browser under the permission broker, and the user watches and can take over in the Right Pane.

**Architecture:** `zeal-browser` starts an installed Chromium browser through the helper `zeal browser-host`, speaks CDP over pipes, and sends all traffic through the proxy of `zeal-sandbox`. `zeal-core` owns permissions and the tool dispatcher. The GUI only sends commands and shows events of protocol 13.

**Tech Stack:** Rust 2024, tokio, serde_json, `url`, `base64`, `windows-sys` / `libc`, gpui 0.2.2. No CDP library.

**Spec:** `docs/superpowers/specs/2026-12-26-phase-5a-design.md`. Read it first; `§` below refers to it.

## Global Constraints

- **Crates:** `zeal-browser` depends only on `zeal-protocol`, `zeal-process`, `zeal-sandbox`. `zeal-core` depends on it. Frontends never do. `zeal-cli` depends on it only for the helper.
- **Versions:** `PROTOCOL_VERSION = 13` for all of Phase 5, set in Task 1. `SCHEMA_VERSION` stays 10. No later task changes either.
- **Never:** `--no-sandbox`, `--remote-debugging-port`, an inheritable CDP handle in the daemon, a stored browser event, a log line with page text, typed text, a query string or a header.
- **Limits:** CDP call 10 s; first reply 10 s; load wait 15 s; bridge question 5 min; idle close 10 min; snapshot 40 000 characters; eval result 20 000; log entry 500; 200 log entries; 20 attached entries; frame 512 KiB; 80 ms between frames; event channel 32.
- **Errors:** `thiserror`; no `.unwrap()` / `.expect()` outside tests. `tracing` only.
- **Tests:** every wait in `tokio::time::timeout`; no sleeps (use `tokio::time::pause` for idle and frame timing); own `TempDir`; no installed browser, window or internet.
- **Text:** no tool attribution in code, documents or commits. Sources use LF.

**Checks before every commit**, the last two at the same time, output to files below `target`:

```bash
cargo fmt --all -- --check
CARGO_TARGET_DIR=target/clippy cargo clippy --workspace --all-targets -j 3 -- -D warnings > target/clippy.log 2>&1 &
cargo test --workspace -j 3 > target/test.log 2>&1; wait
```

Expected: no format difference, no warning, `0 failed` in every `test result:` line.

## Cross-Plan Order (5A, 5B, 5C)

Tasks are written as `A1` (this plan, Task 1), `B1` (network policies plan), `C1` (release plan). Everything in one wave can run side by side, each task in its own worktree cut from the merged result of the wave before.

| Wave | Stream A | Stream B | Stream C | Extra |
| :--- | :--- | :--- | :--- | :--- |
| 0 | A1 Foundation | – | – | A2 Settings view split |
| 1 | A3 Host and CDP | B1 Rules and proxy | C1 Update library | A4 Pure page logic |
| 2 | A5 Pages and manager | B2 System call filter | C2 Update command, daemon stop | A6 Images |
| 3 | A7 Permissions and engine | B3 Launcher, Linux, macOS | C3 Installer and workflow | – |
| 4 | A8 Live View | B4 AppContainer | C4 Performance | – |
| 5 | A9 Browser settings | B5 Core wiring | C5 Keybindings | – |
| 6 | – | B6 Health, settings, documents | C6 Themes, update notice | – |

**Hard dependencies across plans:** A5 needs B1. B5 needs A7. C2 needs C1 and A1. All others stay within their stream. If a stream is late, its later tasks move back one wave; check the owner table again before starting.

**One owner per shared file and wave** (a task may edit only shared files listed for it):

| File | W0 | W1 | W2 | W3 | W4 | W5 | W6 |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| `zeal-protocol/src/lib.rs` | A1 | – | – | – | – | – | – |
| root `Cargo.toml`, `Cargo.lock` | A1 | – | – | – | C4 | – | – |
| `zeal-core/src/engine.rs` | A1 | – | C2 | A7 | – | B5 | – |
| `zeal-core/src/config.rs` | A1 | – | – | A7 | – | B5 | C6 (one comment) |
| `zeal-core/src/{bridge,native_agent,context}.rs`, `engine/bridge_dispatch.rs` | – | – | A6 | A7 | – | – | – |
| `zeal-daemon/src/server.rs` | A1 | – | C2 | A7 | – | – | – |
| `zeal-cli/src/main.rs` | – | A3 | C2 | A7 | B4 | – | B6 |
| `zeal-cli/src/hidden.rs` (from A3) | – | A3 | – | B3 | – | – | – |
| `zeal-gui/src/state.rs` | A1 | – | – | – | A8 | C5 | C6 |
| `zeal-gui/src/settings_model.rs` | – | – | – | – | – | A9 | – |
| `zeal-gui/src/views/settings.rs` | A2 | – | – | – | – | – | – |
| `zeal-gui/src/views/settings/*.rs` | A2 | – | – | – | – | A9 `browser`, C5 `keybindings` | B6 `permissions`, C6 `general` |
| `zeal-tui/src/settings_view.rs` | A1 | – | – | – | – | A9 | C6 |
| `zeal-gui/src/views/mod.rs` | – | – | – | – | A8 | C5 | – |
| `AGENTS.md` | A1 | – | – | – | – | – | B6 |
| `README.md`, `docs/ARCHITECTURE_SPEC.md` | – | – | – | C3 | A8 | C5 | B6 |

`Cargo.lock` changes only in A1, which declares every dependency of the phase. If a task needs another one, it stops and reports. A task that finds it must edit a file of another owner reports this too, instead of editing it. Exception: one new match arm or struct field that the compiler demands.

## File Structure

| File | Purpose | Task |
| :--- | :--- | :--- |
| `crates/zeal-browser/src/lib.rs` | Module list, `BrowserError` | 1 |
| `…/src/{detect,launch,host,cdp}.rs`, `tests/{host,cdp}.rs`, `tests/support/` | Find and start the browser, CDP client, fakes | 3 |
| `…/src/{url_policy,snapshot,logs}.rs`, `tests/fixtures/*.json` | Pure page logic | 4 |
| `…/src/{page,manager}.rs`, `tests/manager.rs` | Page operations, lifetime, screencast | 5 |
| `crates/zeal-llm/**`, `crates/zeal-agents/src/lib.rs` | Image blocks | 6 |
| `crates/zeal-core/src/engine/browser.rs`, `tests/browser_engine.rs` | Tools, permission path, commands | 7 |
| `crates/zeal-gui/src/{browser_model,right_pane}.rs`, `views/browser.rs` | Live View | 8 |
| `crates/zeal-gui/src/views/settings/browser.rs` | Settings section | 9 |

## Review Focus

1. **A public page that reaches `localhost`** by link, redirect, `fetch`, WebSocket, a changed DNS answer, or while another session's local page is open (Tasks 4 and 5).
2. **The page changes between approval and execution**, or the user takes control while a question is open: nothing is clicked or typed (Task 7).
3. **A browser that dies, hangs or floods** (no first reply, no load event, 10 000 console lines, 5 MiB frame): the turn ends, memory stays bounded, no process is left (Tasks 3 and 5).
4. **Typed passwords and query tokens** searched for in the event log, audit table, database file and captured log output (Tasks 4 and 7).
5. **A client without the control token, or a descendant of the browser,** sends every new command and receives every new event kind: refused, nothing delivered (Tasks 1 and 7).

---

### Task 1: Foundation — protocol 13, configuration, crate skeletons

**Wave 0. Parallel with Task 2. Everything else waits for it.**

**Files:** Modify `Cargo.toml`, `crates/zeal-protocol/src/lib.rs`, `crates/zeal-protocol/tests/protocol_roundtrip.rs`, `crates/zeal-core/src/{config,engine}.rs`, `crates/zeal-core/Cargo.toml`, `crates/zeal-cli/Cargo.toml`, `crates/zeal-daemon/src/server.rs`, `crates/zeal-tui/src/{app,settings_view}.rs`, `crates/zeal-gui/src/state.rs`, `AGENTS.md`, every other exhaustive `match`. Create `crates/zeal-browser/{Cargo.toml,src/*.rs}`, `crates/zeal-update/{Cargo.toml,src/lib.rs}`. Test: `crates/zeal-core/tests/config_and_paths.rs`.

**Interfaces — Produces:**

```rust
// zeal-protocol, PROTOCOL_VERSION = 13
pub enum BrowserMouseKind { Move, Down, Up }
pub enum BrowserKey { Enter, Tab, Escape, Backspace, Delete, Left, Right, Up, Down, Home, End, PageUp, PageDown, SelectAll }
pub enum BrowserInput {
    Mouse { kind: BrowserMouseKind, x: i32, y: i32, click_count: u8 },   // CSS pixels of the page
    Wheel { x: i32, y: i32, dy: i32 },
    Text { text: SecretText },
    Key { key: BrowserKey, shift: bool },
    Back, Forward, Reload,
}
pub enum BrowserLogKind { Console, Exception, Request }
pub struct BrowserLogEntry { pub seq: u64, pub kind: BrowserLogKind, pub level: String, pub text: String, pub url: String, pub status: Option<u16> }
pub enum BrowserPhase { Starting, Ready, Loading, Closed, Failed }

ClientCommand::{
    BrowserNavigate { session_id: String, url: SecretText },
    BrowserUserInput { session_id: String, input: BrowserInput },
    BrowserTakeover { session_id: String, take: bool },
    WatchBrowser { session_id: String, watch: bool },
    CloseBrowser { session_id: String },
    ClearBrowserProfile { workspace_root: String },
    GetBrowserInfo { workspace_root: Option<String> },
    CheckForUpdate,
    ShutdownDaemon { force: bool },
}
ServerEvent::{
    BrowserStatus { session_id: String, phase: BrowserPhase, url: SecretText, title: SecretText, taken_over: bool, message: Option<String> },
    BrowserFrame { session_id: String, frame_seq: u64, width: u32, height: u32, data: SecretText },  // base64 JPEG
    BrowserConsoleEvent { session_id: String, entry: BrowserLogEntry },
    BrowserInfo { detected: Vec<DetectedBrowser>, profile_bytes: Option<u64> },
    UpdateStatus { current_version: String, latest_version: Option<String>, message: String },
    DaemonStopping { reason: String },
}
pub struct DetectedBrowser { pub name: String, pub path: String }

// zeal-core::config, both global only
pub struct BrowserSettings { pub enabled: bool, pub executable: Option<PathBuf>, pub viewport: BrowserViewport,
    pub headless: bool, pub ephemeral_profile: bool, pub allowed_origins: Vec<String>, pub blocked_origins: Vec<String>, pub attach_errors: bool }
pub enum BrowserViewport { Desktop, Mobile }           // snake_case, default Desktop
pub struct UpdateSettings { pub channel: UpdateChannel }
pub enum UpdateChannel { Off, Stable }                 // default Off
// ZealConfig gets: pub browser: BrowserSettings, pub updates: UpdateSettings
```

`zeal-browser` has the modules `detect, launch, host, cdp, url_policy, snapshot, logs, page, manager`, each with only its doc comment, so that Tasks 3 to 5 never edit `lib.rs`. It also has:

```rust
#[derive(Debug, thiserror::Error)]
pub enum BrowserError {
    #[error("no supported browser was found")] NotFound,
    #[error("browser could not start: {0}")] Launch(String),
    #[error("browser stopped")] Closed,
    #[error("browser did not answer in time")] Timeout,
    #[error("{0}")] Refused(String),
    #[error("the page changed; take a new snapshot")] PageChanged,
    #[error("the user has control of the browser")] TakenOver,
    #[error("browser error: {0}")] Cdp(String),
}
```

Dependencies to declare now: `zeal-browser`: `base64 = "0.22"`, `serde`, `serde_json`, `thiserror`, `tokio`, `tokio-util`, `tracing`, `url`, `libc` (Unix), `windows-sys` 0.59 (Windows), dev `tempfile`. `zeal-update`: `base64`, `reqwest`, `ring = "0.17"`, `semver = "1"`, `serde`, `serde_json`, `sha2`, `thiserror`, `tokio`, `tracing`, dev `tempfile`. `zeal-sandbox`: `serde_json`, `sha2`, `uuid`, and the tokio features `net`, `sync`, `io-util`. `zeal-core`: both new crates and `base64`. `zeal-cli`: both new crates; dev `ratatui`. `zeal-gui`: `base64`.

- [x] **Step 1: Write the failing tests**
  - `protocol_version_is_13`.
  - `phase_5_commands_and_events_round_trip`: every variant above through JSON.
  - `every_phase_5_command_and_event_is_privileged`: all nine commands, all six events except `DaemonStopping`, which every client may get.
  - `browser_text_and_frames_are_not_in_debug_output`: `BrowserInput::Text`, `BrowserFrame`, `BrowserStatus.url` with `hunter2` inside; `format!("{:?}")` does not contain it.
  - `browser_and_updates_sections_have_safe_defaults`: empty TOML gives `enabled`, `headless`, `attach_errors` true, `ephemeral_profile` false, empty lists, `UpdateChannel::Off`; `updates.channel = "nightly"` is an error.
  - `project_config_cannot_set_browser_or_updates`: a trusted project file with both sections changes nothing.
  - `settings_know_when_they_take_text` in `settings_view.rs`: `pub(crate) fn takes_text(&self) -> bool` is true for key entry and any open editor, else false (used by C5).
- [x] **Step 2:** Run `cargo test -p zeal-protocol -p zeal-core --test protocol_roundtrip --test config_and_paths`. Expected: does not compile, missing variants.
- [x] **Step 3: Implement.** Match arms: the engine answers new browser and update commands with `CommandRejected { reason: "not available yet" }` until Tasks 7 and C2; the event store refuses to append the six events (as for terminal events); TUI ignores them; the GUI state ignores them. In `AGENTS.md`: the nine commands in the D18 list; in §2 `zeal-browser` ("CDP client, browser processes. Depends only on `zeal-protocol`, `zeal-process`, and `zeal-sandbox`."), `zeal-update` ("Signed update check and installation. Depends on no other Zeal crate."), and both in the lines of `zeal-core` and `zeal-cli`.
- [x] **Step 4:** Run the checks. Expected: all pass; `git diff Cargo.lock` shows no new download except the two workspace crates (all versions are already locked).
- [x] **Step 5:** `git commit -m "feat(protocol): add protocol 13 with browser and update messages"`

### Task 2: Split the settings view

**Wave 0. Parallel with Task 1. No change in behaviour.**

**Files:** Modify `crates/zeal-gui/src/views/settings.rs`. Create `crates/zeal-gui/src/views/settings/{browser,general,keybindings,permissions}.rs`.

**Interfaces — Produces:** `pub(super) fn render_browser_section`, `render_general_section`, `render_keybindings_section`, `render_permissions_section`, each `(app: &ZealGuiApp, tokens: ThemeTokens, cx: &mut Context<ZealGuiApp>) -> impl IntoElement`, moved with the helpers only they use. Shared helpers stay in `settings.rs` as `pub(super)`.

- [x] **Step 1:** Run `cargo test -p zeal-gui` and note the number of tests.
- [x] **Step 2:** Move the four functions; rename `render_browser_placeholder` to `render_browser_section`. If a present signature lacks `cx`, add it.
- [x] **Step 3:** `cargo test -p zeal-gui`: same number, all pass. `git diff --color-moved=dimmed-zebra` shows moves only, except paths and visibility.
- [x] **Step 4:** Run the checks, then `git commit -m "refactor(gui): move four settings sections to their own files"`

### Task 3: Find and start the browser, CDP client

**Wave 1. Needs Task 1. Parallel with Task 4, B1, C1.**

**Files:** Create `crates/zeal-browser/src/{detect,launch,host,cdp}.rs`, `tests/{host,cdp}.rs`, `tests/support/{mod,fake_cdp}.rs`. Create `crates/zeal-cli/src/hidden.rs`. Modify `crates/zeal-cli/src/main.rs`, `crates/zeal-cli/tests/cli_modes.rs`.

**Interfaces — Produces:**

```rust
// detect.rs
pub struct Installed { pub name: &'static str, pub path: PathBuf }
pub fn candidates(os: Os, env: &dyn Fn(&str) -> Option<OsString>) -> Vec<(&'static str, PathBuf)>; // pure; enum Os { Windows, MacOs, Linux }
pub fn detect() -> Vec<Installed>;                       // Chrome, Edge, Brave, Chromium in this order
// launch.rs
pub struct LaunchSpec { pub executable: PathBuf, pub profile_dir: PathBuf, pub proxy_port: u16, pub headless: bool }
pub fn browser_args(spec: &LaunchSpec) -> Vec<OsString>; // exactly the list of §3.1
// host.rs
pub const HOST_SUBCOMMAND: &str = "browser-host";
pub fn run_host(args: impl Iterator<Item = OsString>) -> i32;    // argv: <executable> <browser args…>
pub struct BrowserProcess { /* ManagedChild */ }
pub struct ProcessCallbacks { pub on_spawn: Arc<dyn Fn(u32) + Send + Sync>, pub on_exit: Arc<dyn Fn(u32) + Send + Sync> }
pub fn spawn_browser(host_exe: &Path, spec: &LaunchSpec, callbacks: &ProcessCallbacks) -> Result<(BrowserProcess, ChildStdin, ChildStdout), BrowserError>;
impl BrowserProcess { pub async fn wait(&mut self); pub fn kill_tree(&mut self); }
// cdp.rs
pub struct CdpClient; // Clone
impl CdpClient {
    pub fn start<R, W>(reader: R, writer: W) -> (Self, mpsc::Receiver<CdpEvent>);
    pub async fn call(&self, session: Option<&str>, method: &str, params: Value) -> Result<Value, BrowserError>;
    pub fn is_closed(&self) -> bool;
}
pub struct CdpEvent { pub session: Option<String>, pub method: String, pub params: Value }
// zeal-cli/src/hidden.rs: helper subcommands, called as the first line of main(), before clap, config and logging
pub fn dispatch(args: &[OsString]) -> Option<i32>;       // Some(exit code) if args[1] is a helper subcommand
```

Message limit 16 MiB; a larger one closes the client. The event channel holds 1 024; when full, `Page.screencastFrame` and `Runtime.consoleAPICalled` are dropped (and counted), others wait. `run_host` runs before configuration and logging and writes nothing to stdout except CDP bytes of the browser.

- [x] **Step 1: Write the failing tests**
  - `launch::arguments_are_exact_and_never_weaken_the_browser`: equals the list of §3.1; none starts with `--no-sandbox`, `--remote-debugging-port`, `--disable-web-security`.
  - `detect::candidates_for_each_system`: fixed environment → exact paths for the three values of `Os`.
  - `cdp::replies_are_matched_by_id_in_any_order`, `cdp::an_error_reply_is_an_error`, `cdp::end_of_stream_fails_open_calls` (`Closed`), `cdp::a_silent_peer_times_out` (paused time, `Timeout`), `cdp::an_oversized_message_closes_the_client`, `cdp::a_console_flood_does_not_block_replies` (10 000 events, then a reply arrives).
  - `host::the_fake_browser_answers_through_the_helper`: the test binary acts as helper and fake browser (re-executed with a marker argument as in `zeal-mcp/tests/support/fake_mcp.rs`); `Browser.getVersion` is answered over the real pipes.
  - `host::killing_the_helper_ends_the_browser` and `host::closing_the_pipes_ends_the_browser`: wait for the end of the fake's PID.
  - `host::only_the_two_pipes_are_inherited` (Windows): the parent holds another inheritable event handle; the fake reports `GetHandleInformation` failing for that number.
  - `host::zeal_variables_do_not_reach_the_browser`.
  - `cli_modes::browser_host_without_arguments_exits_2_and_prints_nothing_to_stdout`.
- [x] **Step 2:** `cargo test -p zeal-browser` → does not compile.
- [x] **Step 3: Implement** after §2 B and §3.1. Windows: `DuplicateHandle` with inherit, `CreateProcessW` with `EXTENDED_STARTUPINFO_PRESENT | CREATE_NO_WINDOW`, handle list = read, write, `NUL`; then close own copies. Unix: `dup2` in `pre_exec`, `CLOEXEC` for the rest. The helper is not listed in `--help`.
- [x] **Step 4:** Targeted tests, then the checks. Expected: pass.
- [x] **Step 5:** `git commit -m "feat(browser): start a browser through a helper and speak cdp over pipes"`

### Task 4: Address rules, snapshots and logs (pure)

**Wave 1. Needs Task 1. Parallel with Task 3, B1, C1.**

**Files:** Create `crates/zeal-browser/src/{url_policy,snapshot,logs}.rs`, `tests/{url_policy,snapshot}.rs`, `tests/fixtures/{ax_form,ax_large,ax_password}.json`.

**Interfaces — Produces:**

```rust
// url_policy.rs
pub struct Origin(String);                               // as_str(), Display; "https://example.com", "http://localhost:3000"
pub struct PageUrl { pub url: url::Url, pub origin: Origin, pub local: bool }
pub fn parse_page_url(text: &str) -> Result<PageUrl, BrowserError>;     // Refused(..) for everything in §3.2 rows 1 and 2
pub fn is_local_host(host: &url::Host<&str>) -> bool;
pub fn display_url(url: &str) -> String;                 // query and fragment → "?…", credentials removed, max 300 characters
pub enum Hop { Continue, CloseGateFirst, Refuse(String) }
pub fn decide_hop(current: Option<&PageUrl>, next: &str, approved: &dyn Fn(&Origin) -> bool, user_control: bool) -> Hop;
// snapshot.rs
pub fn render_tree(nodes: &serde_json::Value, max_chars: usize) -> String;
// logs.rs
pub struct PageLog;                                      // ring of 200
impl PageLog { pub fn push(&mut self, kind: BrowserLogKind, level: &str, text: &str, url: &str, status: Option<u16>) -> BrowserLogEntry;
    pub fn console(&self) -> Vec<BrowserLogEntry>; pub fn requests(&self) -> Vec<BrowserLogEntry>;
    pub fn take_new_errors(&mut self, max: usize) -> Vec<BrowserLogEntry>; }
pub fn from_cdp(event: &str, params: &Value) -> Option<(BrowserLogKind, String, String, String, Option<u16>)>;
```

`decide_hop`: a non-local page to a local address → `Refuse`, with or without user control (the user opens local pages through the URL bar, which goes through `about:blank`). Local to approved non-local → `CloseGateFirst`. Not approved → `Refuse` with "call browser_open for <display_url>". Under user control every public origin counts as approved.

Tree line: two spaces per level, `role "name" [ref=ID] value="…" (checked|disabled|focused)`. Ignored nodes are skipped and their children lifted. Refs only for focusable or clickable roles. Text of `protected` fields and `autocomplete` password fields → `value=[hidden]`.

- [ ] **Step 1: Write the failing tests**
  - `page_urls_that_are_refused`: `file:///C:/x`, `chrome://version`, `edge://settings`, `devtools://x`, `view-source:http://a`, `data:text/html,x`, `javascript:1`, `blob:http://a/1`, `ftp://a`, `http://user:pw@a/`, ` JaVaScRiPt:1`, empty. `about:blank` passes.
  - `origins_are_normalised`: `HTTP://Example.COM:80/x` → `http://example.com`; `http://0x7f.1/` and `http://2130706433/` are local; `http://localhost.evil.com` is not local.
  - `hops`: a table with all rows of the paragraph above.
  - `display_url_hides_query_and_credentials`: `token=abc` is absent.
  - `snapshot_lists_roles_names_and_refs`: exact text for `ax_form.json`. `snapshot_hides_password_values`: `hunter2` absent. `snapshot_is_cut_with_a_notice`: at most 40 000 characters, ends with `[cut: N more nodes]`.
  - `log_keeps_200_entries_and_redacts`: after 10 000 pushes 200 remain, `seq` continues; an API key pattern becomes the marker of `redact_secrets`.
  - `new_errors_are_attached_once`: second call empty.
- [ ] **Step 2:** `cargo test -p zeal-browser --test url_policy --test snapshot` → does not compile.
- [ ] **Step 3: Implement.** Use `url::Url` for all parsing, no own string rules for hosts.
- [ ] **Step 4:** Checks. Expected: pass.
- [ ] **Step 5:** `git commit -m "feat(browser): add address rules, page snapshots and page logs"`

### Task 5: Pages, manager and screencast

**Wave 2. Needs Tasks 3, 4 and B1.**

**Files:** Create `crates/zeal-browser/src/{page,manager}.rs`, `tests/manager.rs`; extend `tests/support/fake_cdp.rs`.

**Interfaces**
- Consumes (B1): `zeal_sandbox::net_policy::{HostPattern, NetPolicy, NetDefault}`, `zeal_sandbox::proxy::NetProxy::{start, port, set_loopback, set_policy}`.
- Produces:

```rust
pub struct BrowserOptions { pub executable: Option<PathBuf>, pub mobile: bool, pub headless: bool, pub ephemeral: bool,
    pub attach_errors: bool, pub allowed: Vec<HostPattern>, pub blocked: Vec<HostPattern>, pub default: NetDefault, pub internal_deny: Vec<u16> }
pub trait Launcher: Send + Sync { fn launch<'a>(&'a self, spec: LaunchSpec) -> BoxFuture<'a, Result<Launched, BrowserError>>; }
pub struct ProcessLauncher { pub host_exe: PathBuf, pub callbacks: ProcessCallbacks }   // production; tests use an in-memory fake
pub struct Launched { pub client: CdpClient, pub events: mpsc::Receiver<CdpEvent>, pub process: Option<BrowserProcess> }
pub enum PageEvent { Status { session_id: String, phase: BrowserPhase, url: String, title: String, taken_over: bool, message: Option<String> },
    Frame { session_id: String, frame_seq: u64, width: u32, height: u32, jpeg_base64: String }, Log { session_id: String, entry: BrowserLogEntry } }
pub struct BrowserManager;
impl BrowserManager {
    pub fn new(state_dir: PathBuf, launcher: Arc<dyn Launcher>, events: mpsc::Sender<PageEvent>) -> Arc<Self>;
    pub fn set_options(&self, options: BrowserOptions);
    pub fn origin(&self, session: &str) -> Option<PageUrl>;
    pub fn is_approved(&self, session: &str, origin: &Origin) -> bool;
    pub async fn open(&self, session: &str, workspace: &Path, target: &PageUrl, by_user: bool) -> Result<OpenResult, BrowserError>;
    pub async fn act(&self, session: &str, expected: &Origin, action: PageAction) -> Result<ActionResult, BrowserError>;
    pub async fn user_input(&self, session: &str, input: BrowserInput) -> Result<(), BrowserError>;
    pub async fn set_takeover(&self, session: &str, take: bool) -> Result<(), BrowserError>;
    pub async fn watch(&self, session: &str, watch: bool);
    pub async fn close(&self, session: &str); pub async fn close_all(&self);
    pub async fn clear_profile(&self, workspace: &Path) -> Result<u64, BrowserError>;  // Refused while the browser runs
    pub fn profile_bytes(&self, workspace: &Path) -> Option<u64>;
}
pub enum PageAction { Snapshot, Screenshot, Click { r#ref: i64 }, Type { r#ref: i64, text: String, submit: bool }, Scroll { dy: i32, r#ref: Option<i64> }, Eval { expression: String }, Console, Requests }
pub struct OpenResult { pub url: String, pub title: String, pub loading: bool, pub errors: Vec<BrowserLogEntry> }
pub struct ActionResult { pub text: String, pub image: Option<(String /*media type*/, String /*base64*/)>, pub errors: Vec<BrowserLogEntry> }
```

- [ ] **Step 1: Write the failing tests** (all with the in-memory fake)
  - `opening_starts_one_browser_per_workspace`: two sessions, one launch, two targets; the second workspace starts another.
  - `the_gate_closes_before_a_public_page_loads`: order seen by fake and proxy: gate closed → `Fetch.continueRequest`.
  - `from_public_to_local_goes_through_a_blank_page`: `about:blank` committed → gate opens → `Page.navigate`.
  - `a_public_page_of_another_session_keeps_local_pages_closed`: `Refused`, text names the other page.
  - `a_redirect_to_an_unapproved_origin_is_blocked`: `Fetch.failRequest` with `BlockedByClient`; result contains `browser_open`.
  - `actions_fail_when_the_page_moved`: `PageChanged`, and the fake got no input event.
  - `takeover_stops_agent_actions_and_old_refs`: `TakenOver`; after giving back, an old ref → `PageChanged`.
  - `user_input_needs_takeover`: `Refused` without it.
  - `popups_downloads_dialogs_and_file_choosers_are_refused`: exact CDP calls; a new page target is closed.
  - `frames_only_while_watched_and_not_faster_than_80_ms` (paused time), `a_large_frame_is_dropped_but_acknowledged`.
  - `a_dead_browser_reports_closed_and_can_start_again`, `no_first_reply_is_a_launch_error` (names a profile in use).
  - `idle_browsers_close_after_10_minutes`, `clear_profile_refuses_while_running_and_stays_in_the_browser_folder`.
  - `a_missing_load_event_returns_after_15_seconds_as_loading`.
- [ ] **Step 2:** `cargo test -p zeal-browser --test manager` → does not compile.
- [ ] **Step 3: Implement** §3.1, §3.2, §3.5, §3.8. Setup order for a page: `Fetch.enable`, `Page.enable`, `Runtime.enable`, `Network.enable`, `Log.enable`, `Emulation.*`, `Page.setInterceptFileChooserDialog`, and only then the first navigation. Never hold a lock across a CDP call; actions of one page run one after another. Add the ignored test `real_browser_smoke`.
- [ ] **Step 4:** Checks. Expected: pass, 1 ignored.
- [ ] **Step 5:** `git commit -m "feat(browser): manage pages, network gate, takeover and live frames"`

### Task 6: Images in tool results

**Wave 2. Needs Task 1. Parallel with Task 5, B2, C2.**

**Files:** Modify `crates/zeal-llm/src/{lib,anthropic,openai,gemini}.rs`, `crates/zeal-agents/src/lib.rs`, `crates/zeal-core/src/{context,native_agent,bridge,extensions}.rs`, `crates/zeal-core/src/engine/bridge_dispatch.rs`, and tests with literals (`native_mcp.rs`, `internal_mcp_bridge.rs`).

**Interfaces — Produces:**

```rust
ContentBlock::Image { media_type: String, data_base64: String }                    // zeal-llm
pub struct ToolImage { pub media_type: String, pub data_base64: String }           // zeal-agents; Debug prints only the size
pub struct ExternalToolOutput { pub content: String, pub is_error: bool, pub image: Option<ToolImage> }
impl ExternalToolOutput { pub fn text(content: impl Into<String>) -> Self; pub fn error(content: impl Into<String>) -> Self; }
pub struct BridgeToolOutput { pub value: Value, pub image: Option<ToolImage> }     // zeal-core::bridge; impl From<Value>
// BridgeDispatcher::call_tool -> Result<BridgeToolOutput, String>
```

- [ ] **Step 1: Write the failing tests**
  - One per provider: `an_image_follows_the_tool_results` with the exact request JSON of §3.6.
  - `context::an_image_costs_1600_tokens_and_is_dropped_first`: replaced by `[screenshot removed]`, tool results stay.
  - `native_agent_loop::images_come_after_all_tool_results_of_the_message`: two tools, one with image.
  - `native_agent_loop::images_are_not_stored`: the base64 text is not in any stored event.
  - `internal_mcp_bridge::an_image_is_returned_as_mcp_image_content`: `{"type":"image","mimeType":"image/jpeg","data":…}` after the text part.
- [ ] **Step 2:** Targeted tests → do not compile. **Step 3:** Implement.
- [ ] **Step 4:** Checks. **Step 5:** `git commit -m "feat(core): carry images from tools to models and the bridge"`

### Task 7: Permissions, tools and engine

**Wave 3. Needs Tasks 5 and 6.**

**Files:** Create `crates/zeal-core/src/engine/browser.rs`, `crates/zeal-core/tests/browser_engine.rs`. Modify `crates/zeal-core/src/{engine,permissions,config,bridge,native_agent,lib}.rs`, `engine/{bridge_dispatch,settings}.rs`, `crates/zeal-core/tests/permission_broker.rs`, `crates/zeal-daemon/src/server.rs`, `crates/zeal-core/src/transport.rs`, `crates/zeal-daemon/tests/daemon_ipc.rs`, `crates/zeal-cli/src/main.rs` (`build_engine` calls `with_browser`).

**Interfaces — Produces:**

```rust
// permissions.rs
pub enum BrowserActionKind { Read, Open, Act, Eval }     // grant prefix browser_read, browser_open, browser_act, browser_eval
pub struct BrowserAccess<'a> { pub session_id: &'a str, pub action: BrowserActionKind, pub origin: &'a str, pub local: bool, pub listed: bool, pub opened: bool }
impl PermissionBroker { pub fn evaluate_browser(&self, mode: AutonomyMode, access: &BrowserAccess<'_>, overlay: &PolicyOverlay) -> BrokerVerdict; }
// engine.rs
impl CoreEngine { pub fn with_browser(self, host_exe: PathBuf) -> Self;            // ProcessLauncher with process_callbacks()
    pub fn with_browser_launcher(self, launcher: Arc<dyn zeal_browser::manager::Launcher>) -> Self;   // tests
    pub fn subscribe_browser_events(&self) -> broadcast::Receiver<EventEnvelope>; }
// engine/browser.rs
pub(super) struct BrowserToolSet;                        // wraps ExternalToolSet like SpawnAgentToolSet
pub(super) async fn call_browser_tool(shared: &EngineShared, caller: BrowserCaller, tool: &str, args: Value, cancel: CancellationToken) -> ExternalToolOutput;
pub(super) struct BrowserCaller { pub session_id: String, pub workspace_root: PathBuf, pub mode: AutonomyMode, pub overlay: PolicyOverlay, pub may_ask: bool, pub backend: String }
```

Tool names and arguments (unknown fields refused): `browser_open {url}`, `browser_click {ref}`, `browser_type {ref, text, submit?}`, `browser_scroll {dy, ref?}`, `browser_screenshot {}`, `browser_dom_snapshot {}`, `browser_eval_js {expression}`, `browser_console_logs {}`, `browser_network_requests {}`; on the bridge with prefix `zeal_`. Not offered when `browser.enabled` is false, no browser is found, or `sandbox.allow_network` is false.

- [ ] **Step 1: Write the failing tests**
  - `permission_broker::browser_matrix`: every cell of §3.3, all four modes; `overlay` with Plan clamps.
  - `permission_broker::a_browser_grant_is_for_one_origin_and_one_group`: open on `http://a.test` allows neither act on it nor open on `https://a.test`.
  - `native_open_asks_once_and_audits`: one `PermissionRequested`, one audit row, URL without query.
  - `bridge_open_uses_the_same_question`, `a_sub_agent_gets_an_error_instead_of_a_question`, `an_unanswered_bridge_question_ends_after_5_minutes` (paused time).
  - `approval_after_the_page_moved_does_nothing`, `takeover_while_a_question_is_open_does_nothing`.
  - `a_pre_tool_hook_can_deny_a_browser_call` for native and bridge.
  - `browser_results_are_framed_and_taint_the_session`: native and bridge.
  - `typed_text_and_query_tokens_are_nowhere`: marker searched in events, audit, database file, log output.
  - `browser_events_are_not_stored`; `daemon_ipc::browser_events_need_the_control_token_and_a_subscription`; `daemon_ipc::browser_commands_are_refused_for_child_processes`.
  - `an_unreadable_origin_entry_is_a_config_error`: `allowed_origins = ["http://x"]`.
  - `changed_lists_apply_to_a_running_browser`, `shutdown_closes_browsers`.
  - `tools_are_hidden_without_browser_or_network`.
- [ ] **Step 2:** `cargo test -p zeal-core --test browser_engine --test permission_broker` → does not compile.
- [ ] **Step 3: Implement** §3.3, §3.4, §3.7. Copy the channel and `resync` pattern of `terminal.rs`; PID callbacks from `process_callbacks()`; `internal_deny` = port of the bridge, updated when `ensure_bridge` starts it. Native `on_permission` returns allow for `browser_*` without audit, because `call_browser_tool` decides; a comment says so, and `native_open_asks_once_and_audits` protects it. Config parses the lists with `HostPattern`.
- [ ] **Step 4:** Checks. Expected: pass.
- [ ] **Step 5:** `git commit -m "feat(core): offer browser tools behind the permission broker"`

### Task 8: Live View and Take Control

**Wave 4. Needs Task 7.**

**Files:** Create `crates/zeal-gui/src/browser_model.rs`, `crates/zeal-gui/src/views/browser.rs`, `crates/zeal-gui/tests/browser_state.rs`. Modify `crates/zeal-gui/src/{lib,right_pane,state}.rs`, `views/{mod,right_pane}.rs`, `README.md`, `docs/ARCHITECTURE_SPEC.md` (§3 crate table, §4.3 lists, §5.6 status, §7.3).

**Interfaces — Produces:** `RightPaneTab::Browser` (label "Browser");

```rust
pub struct BrowserView { pub phase: BrowserPhase, pub url: String, pub title: String, pub taken_over: bool, pub message: Option<String>,
    pub frame: Option<FrameImage>, pub console: VecDeque<BrowserLogEntry>, pub requests: VecDeque<BrowserLogEntry>, pub sub_tab: BrowserSubTab }
pub struct FrameImage { pub seq: u64, pub width: u32, pub height: u32, pub jpeg: Arc<Vec<u8>> }
pub enum BrowserSubTab { Page, Console, Network }
impl BrowserView { pub fn apply(&mut self, event: &ServerEvent) -> bool; }
pub fn to_page_point(pane: (f32, f32, f32, f32), frame: (u32, u32), at: (f32, f32)) -> Option<(i32, i32)>;  // letterboxed; None outside
pub fn key_to_input(key: &str, key_char: Option<&str>, ctrl: bool, shift: bool) -> Option<BrowserInput>;
pub fn complete_url(typed: &str) -> String;   // "localhost:3000" → "http://localhost:3000", "example.com" → "https://example.com"
```

- [ ] **Step 1: Write the failing tests:** `frames_replace_each_other_and_old_ones_are_ignored`; `logs_keep_200_entries`; `points_are_mapped_inside_the_letterbox` (edges, outside, 390×844 in a wide pane); `keys_become_input` (text, Enter, Ctrl+A, Ctrl+V left to paste); `watching_starts_and_stops_with_the_visible_tab` (exact `WatchBrowser` commands for tab change, pane closed, session change, window closed); `input_is_only_sent_after_takeover`; `urls_are_completed`; `a_bad_frame_keeps_the_last_picture`.
- [ ] **Step 2:** `cargo test -p zeal-gui --test browser_state` → does not compile.
- [ ] **Step 3: Implement** §3.8: URL bar, back/forward/reload, "Take control" / "Give back", sub-tabs, empty state for no browser, marker at the last agent click. Show frames as `Image::from_bytes(ImageFormat::Jpeg, …)`; when a new one arrives, call `remove_asset` for the old. While taken over, keys go to the page except the shortcut for the right pane and `Escape` twice, which gives control back; the bar shows this. Typed text in the URL bar is not kept after a session change.
- [ ] **Step 4:** Checks. Documents: README feature section, status row "In progress"; the limits of spec §5.
- [ ] **Step 5:** `git commit -m "feat(gui): show and control the browser in the right pane"`

### Task 9: Browser settings

**Wave 5. Needs Tasks 2 and 8.**

**Files:** Modify `crates/zeal-gui/src/settings_model.rs`, `crates/zeal-gui/src/views/settings/browser.rs`, `crates/zeal-gui/tests/settings_and_profile.rs`, `crates/zeal-tui/src/settings_view.rs`.

**Interfaces — Consumes:** `GetBrowserInfo`, `ClearBrowserProfile`, `BrowserInfo`, `set_config_value`. **Produces:** `SettingsSection::BrowserPreview` with label "Browser"; `SettingsViewState.browser_info: Option<(Vec<DetectedBrowser>, Option<u64>)>`; `pub fn check_origin_entry(text: &str) -> Result<(), String>` (quick client check: not empty, no scheme, no space; the daemon decides).

- [ ] **Step 1: Write the failing tests:** `the_browser_section_asks_for_browser_info`; `browser_info_fills_the_selector_with_automatic_first`; `origin_entries_are_checked_before_saving`; `clearing_the_profile_needs_a_second_click`; TUI `the_config_tab_shows_the_browser_section`. Update the assertion for "Browser (Phase 5)" in `settings_and_profile.rs` to "Browser" (the placeholder is replaced, so this is a planned change).
- [ ] **Step 2:** Run → fail. **Step 3:** Rows: enabled, browser, viewport, window or headless, ephemeral profile, allowed and blocked origins (add, remove), attach errors, clear profile with size; a note "Applies at the next browser start".
- [ ] **Step 4:** Checks. **Step 5:** `git commit -m "feat(gui): add browser settings"`

---

## Spec Coverage

| Spec | Task | Spec | Task |
| :--- | :--- | :--- | :--- |
| §3.1 process, D18 | 3, 5, 7 | §3.6 images | 6 |
| §3.2 addresses | 4, 5 (proxy: B1) | §3.7 protocol | 1, 7 |
| §3.3 permissions | 7 | §3.8 Live View | 5, 8 |
| §3.4 untrusted content | 4, 7 | §3.9 settings | 1, 7, 9 |
| §3.5 crate | 3, 4, 5 | §4 testing | all |

**Manual check at the end** (by whoever merges wave 5, on a desktop with a browser): `cargo test -p zeal-browser -- --ignored real_browser_smoke`; open a local page and a public page, take control, type a password, give back, close the daemon, and see no browser process left.
