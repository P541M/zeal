# Phase 5C — Packaging, Signed Updates, Performance, Keybindings and Themes Implementation Plan

Steps use checkboxes (`- [ ]`). Work task by task; each task ends with a commit that leaves the workspace green and the TUI usable.

**Goal:** Zeal can be packed, installed and updated safely on Windows, its speed is measured, and presets and themes do what they promise.

**Architecture:** The leaf crate `zeal-update` checks and verifies; `zeal-cli` installs; the daemon only checks and tells. A release workflow builds and stops at a signed draft. Presets are tables in the two clients.

**Tech Stack:** Rust 2024, `ring` (Ed25519), `semver`, `sha2`, `reqwest` with rustls, GitHub Actions, Inno Setup 6 (only on the runner). No crate that is not in `Cargo.lock` already.

**Spec:** `docs/superpowers/specs/2026-12-26-phase-5c-design.md`. Read it first; `§` refers to it.

## Global Constraints

- **Nobody working on this plan** pushes a tag, runs the release workflow, creates or publishes a release, or creates a real signing key. Tests make keys at run time.
- **Fail closed:** no key in the build → no request. Wrong signature, hash, size, name, or a version that is not newer → nothing is changed on disk except the removed temporary file.
- **Privacy:** requests carry `User-Agent: zeal-updater` and no other information. No request unless the user asked or set `channel = "stable"`.
- **Crates:** `zeal-update` depends on no Zeal crate. No protocol, database or `Cargo.lock` change (plan 5A Task 1 did all).
- **Errors:** `thiserror` in libraries; no `.unwrap()` / `.expect()` outside tests.
- **Tests:** timeouts on every wait, no sleeps, no internet, own `TempDir`; never replace or rename the real test program or an installed `zeal.exe`.
- **Text:** no tool attribution in code, documents, workflow or commits. Sources use LF.

**Checks before every commit**, the last two at the same time:

```bash
cargo fmt --all -- --check
CARGO_TARGET_DIR=target/clippy cargo clippy --workspace --all-targets -j 3 -- -D warnings > target/clippy.log 2>&1 &
cargo test --workspace -j 3 > target/test.log 2>&1; wait
```

Expected: no format difference, no warning, `0 failed` in every `test result:` line.

## Order and Parallel Work

The waves and the owners of shared files for all three plans are in "Cross-Plan Order" of `2026-12-26-phase-5a-browser.md`. This stream is independent of the other two after wave 0.

| Task | Wave | Needs | Files it owns |
| :--- | :--- | :--- | :--- |
| 1 Update library | 1 | A1 | `zeal-update/**` |
| 2 Update command, daemon stop | 2 | 1 | `zeal-cli/src/{main,update}.rs`, `zeal-daemon/src/{server,client,lib}.rs`, `zeal-core/src/{engine,updates,lib}.rs` |
| 3 Installer and workflow | 3 | 2 | `.github/workflows/release.yml`, `packaging/**`, `docs/RELEASING.md`, `README.md`, `docs/ARCHITECTURE_SPEC.md` |
| 4 Performance | 4 | 2 | root `Cargo.toml` (profile only), `zeal-cli/{Cargo.toml,benches/**}`, `docs/PERFORMANCE.md`, code over budget in files no other task of the wave owns |
| 5 Keybindings | 5 | A2, A8 | `zeal-gui/src/{shortcuts,state}.rs`, `views/{mod,settings/keybindings}.rs`, `zeal-tui/src/{lib,app,keys}.rs`, `README.md`, `docs/ARCHITECTURE_SPEC.md` |
| 6 Themes, update notice | 6 | 2, 5 | `zeal-core/src/config.rs` (comment), `zeal-gui/src/{theme,state}.rs`, `views/{chat,composer,right_pane,settings/general}.rs`, `zeal-tui/src/{app,settings_view}.rs` |

Tasks 3, 4 and 5 do not need each other and may change places if the owner table allows it.

## Review Focus

1. **A manipulated release:** old but validly signed manifest, right signature with another file name (`..\zeal.exe`), right hash with wrong size, signature of other bytes, endless download: nothing is installed (Task 1).
2. **Failure in the middle of replacing** (antivirus holds the new file, disk full, second rename fails): the old `zeal.exe` starts (Task 1).
3. **Daemon with running work** at `zeal update`, `zeal daemon stop` and the installer: refused without `--force`; with it, no child process stays (Task 2).
4. **A workflow run from a fork, a branch, a pull request or without secrets:** no secret in reach, no release (Task 3).
5. **Letters in a list that already have a meaning** (`m`, `x`, `r`, `f`, `c`, space, `y`) and text fields inside lists (key entry, editor, search) under Vim and Emacs: unchanged; approval cards never react to a movement key (Task 5).

---

### Task 1: Update library

**Files:** Create `crates/zeal-update/src/{manifest,source,install}.rs`, `crates/zeal-update/examples/release_tool.rs`, `crates/zeal-update/tests/{manifest,download,install}.rs`, `tests/support/mod.rs`. Modify `src/lib.rs`.

**Interfaces — Produces:**

```rust
pub enum UpdateError { NoKey, NoRelease, NoPackage /* for this system */, Network(String), BadSignature, BadManifest(String), BadDownload(String), NotWritable(PathBuf), Busy /* lock */, Install(String), RolledBack(String) }
pub struct ReleaseKey([u8; 32]);
impl ReleaseKey { pub fn embedded() -> Result<Self, UpdateError>; pub fn from_base64(text: &str) -> Result<Self, UpdateError>; }
pub struct Manifest { pub schema: u32, pub version: semver::Version, pub published: String, pub artifacts: Vec<Artifact> }
pub struct Artifact { pub target: String, pub file: String, pub size: u64, pub sha256: String }
pub fn verify_manifest(bytes: &[u8], signature_base64: &str, key: &ReleaseKey) -> Result<Manifest, UpdateError>;
pub enum Decision<'a> { UpToDate, Newer { version: semver::Version, artifact: &'a Artifact } }
pub fn decide<'a>(manifest: &'a Manifest, current: &semver::Version, target: &str) -> Result<Decision<'a>, UpdateError>;
pub trait ReleaseSource: Send + Sync {                               // production: GithubReleases, fixed addresses of §3.1
    fn manifest<'a>(&'a self) -> BoxFuture<'a, Result<(Vec<u8>, String), UpdateError>>;
    fn artifact<'a>(&'a self, version: &'a semver::Version, file: &'a str) -> BoxFuture<'a, Result<ByteStream, UpdateError>>;
}
pub struct GithubReleases;
pub fn http_source(base: reqwest::Url) -> impl ReleaseSource;        // #[doc(hidden)], loopback addresses only, for tests
pub async fn check(source: &dyn ReleaseSource, key: &ReleaseKey, current: &semver::Version) -> Result<Option<(semver::Version, Artifact)>, UpdateError>;
pub async fn download(source: &dyn ReleaseSource, version: &semver::Version, artifact: &Artifact, dir: &Path) -> Result<PathBuf, UpdateError>;
pub async fn verify_program(path: &Path, version: &semver::Version) -> Result<(), UpdateError>;   // runs --version
pub fn replace_program(new: &Path, exe: &Path) -> Result<(), UpdateError>;
pub fn remove_old_programs(exe: &Path) -> usize;
pub struct UpdateLock; impl UpdateLock { pub fn acquire(dir: &Path) -> Result<Self, UpdateError>; }
pub const TARGET: &str;                                              // only "x86_64-pc-windows-msvc" has packages
```

`BoxFuture` and `ByteStream` are type aliases in the crate over `std::pin` types. `release_tool`: `keygen <private file>` (refuses an existing file, prints the public key), `manifest <version> <date> <file>…` (to stdout), `sign <manifest>` (key from the environment variable `ZEAL_UPDATE_SIGNING_KEY`, base64 PKCS#8; prints the signature), `verify <manifest> <signature> <public key>`.

- [x] **Step 1: Write the failing tests**
  - `manifest`: `a_signed_manifest_is_accepted`; `one_changed_byte_is_refused`; `the_signature_is_checked_before_parsing` (invalid JSON with a bad signature → `BadSignature`); `an_unknown_schema_is_refused`; `equal_older_and_prerelease_versions_are_not_updates`; `file_names_must_match_exactly` (`../x`, `C:\x`, other version, upper case); `a_missing_target_is_no_package`; `keys_that_are_missing_or_malformed_give_no_key`.
  - `download`: `not_found_means_no_release`; `without_a_key_nothing_is_requested` (server counts 0 requests); `wrong_size_or_hash_leaves_no_file`; `more_bytes_than_announced_stops_early`; `a_silent_server_ends_with_an_error` (paused time); `a_redirect_to_http_is_refused`; `only_the_generic_user_agent_is_sent`: header list equals `host`, `accept`, `user-agent`, and `accept-encoding` if reqwest adds it.
  - `install`: `the_program_is_replaced_and_the_old_one_is_kept_aside`; `a_failed_second_rename_restores_the_old_program` (new file missing); Windows: `a_running_program_can_be_replaced` (copy of the test binary runs and waits on stdin); `old_programs_are_removed_by_exact_name_only` (`zeal.exe.old-12` yes; `zeal.exe.old-a`, `zeal.exe.older` no); `a_second_update_is_refused_and_an_old_lock_is_taken_over`; `a_program_with_another_version_is_refused`.
  - `release_tool_round_trip`: `keygen`, `manifest`, `sign`, `verify` in a `TempDir`; the private key is in no output.
- [x] **Step 2:** `cargo test -p zeal-update` → does not compile.
- [x] **Step 3: Implement** §3.1 and §3.2 steps 2, 3, 5, 6.
- [x] **Step 4:** Targeted tests, then the checks. Expected: pass.
- [x] **Step 5:** `git commit -m "feat(update): verify, download and install signed releases"`

### Task 2: Update command and stopping the daemon

**Files:** Create `crates/zeal-cli/src/update.rs`, `crates/zeal-cli/tests/update_cli.rs`, `crates/zeal-core/src/updates.rs`. Modify `crates/zeal-cli/src/main.rs`, `crates/zeal-daemon/src/{server,client,lib}.rs`, `crates/zeal-daemon/tests/daemon_ipc.rs`, `crates/zeal-core/src/{engine,lib}.rs`.

**Interfaces**
- Consumes: Task 1; `ShutdownDaemon`, `CheckForUpdate`, `UpdateStatus`, `DaemonStopping`, `UpdateSettings` (plan 5A Task 1).
- Produces:

```rust
// zeal-core
pub struct EngineActivity { pub turns: usize, pub tasks: usize, pub terminals: usize }
impl CoreEngine { pub fn activity(&self) -> EngineActivity; pub fn with_updates(self, checker: Arc<dyn UpdateCheck>) -> Self; }
pub trait UpdateCheck: Send + Sync { fn check<'a>(&'a self) -> Pin<Box<dyn Future<Output = UpdateOutcome> + Send + 'a>>; }
pub enum UpdateOutcome { UpToDate, Available(String), Unavailable(String) }  // text for the user
// zeal-daemon
impl DaemonClient { pub async fn stop_daemon(paths: &ZealPaths, force: bool, wait: Duration) -> Result<StopOutcome, DaemonError>; }
pub enum StopOutcome { NotRunning, Stopped, Busy(String) }
// zeal-cli
zeal update [--check] [--force]        // exit 0 done or up to date or no release; 1 error; 3 daemon busy
zeal daemon stop [--force]             // exit 0 stopped or not running; 3 busy
```

`zeal daemon` without a subcommand and `zeal daemon --background` keep working as they do now.

- [x] **Step 1: Write the failing tests**
  - `daemon_ipc::shutdown_ends_the_daemon_and_tells_clients`: second client gets `DaemonStopping`, `serve` returns, a new daemon can bind the same endpoint.
  - `daemon_ipc::a_busy_daemon_refuses_without_force`: echo turn that waits; the text has the counts; with `force` it ends, and the fake child process is gone.
  - `daemon_ipc::shutdown_needs_the_control_token`; `daemon_ipc::commands_after_shutdown_are_refused`.
  - `in_process_shutdown_is_rejected`: "There is no daemon to stop."
  - `ctrl_c_path_shuts_the_engine_down`: the function that `run_daemon` uses after `serve` closes terminals (test it directly, without a signal).
  - `daemon_ipc::a_newer_daemon_gives_a_clear_message`: `Hello` with version 12 or 14 → client text contains "Zeal was updated. Close this window and open it again."
  - `updates::off_makes_no_request`, `updates::stable_checks_after_60_seconds_and_then_daily` (paused time, counting `UpdateCheck`), `updates::the_last_result_survives_a_restart` (`update.json`), `updates::check_for_update_answers_the_asking_client`.
  - `update_cli::a_build_without_a_key_says_so_and_exits_1`; `update_cli::daemon_stop_without_a_daemon_exits_0`. The flow of §3.2 is tested as a function `run_update(source, key, exe, stop, …)` with a fake source and a fake `stop`: order download → verify → stop → replace; busy → exit 3 and the program unchanged; no release → exit 0 with the text of §3.1.
- [x] **Step 2:** Run these → do not compile.
- [x] **Step 3: Implement** §3.2 to §3.4. The daemon removes old programs at its start. `zeal gui`: on Windows call `FreeConsole` when `GetConsoleProcessList` returns 1, before the window opens and after the log file is set up.
- [x] **Step 4:** Checks. Expected: pass.
- [x] **Step 5:** `git commit -m "feat(cli): add zeal update and zeal daemon stop"`

### Task 3: Installer and release workflow

**Files:** Create `.github/workflows/release.yml`, `packaging/windows/zeal.iss`, `packaging/windows/build.ps1`, `crates/zeal-update/tests/release_workflow.rs`, `docs/RELEASING.md`. Modify `README.md` (install, update, uninstall), `docs/ARCHITECTURE_SPEC.md` (§3 crate table, §12 packaging).

**Interfaces — Produces:** `packaging/windows/build.ps1 -Version <x.y.z> [-SkipInstaller]` → `target/release-files/` with the names of §3.1; exit 1 if the version differs from `cargo metadata`; the same script runs locally and in the workflow.

- [x] **Step 1: Write the failing tests** (`release_workflow.rs` reads files as text; no YAML crate)
  - `the_workflow_runs_only_on_tags_and_by_hand`: the `on:` block equals exactly `push: tags: ['v*']` and `workflow_dispatch`; no `pull_request`, `schedule`, `branches`.
  - `the_build_job_has_no_secrets`: text between `build:` and `sign:` has no `secrets.`; the top-level permission is `contents: read`.
  - `a_release_is_only_a_draft`: every `gh release create` has `--draft` and `--verify-tag`; no `gh release edit`, no `--draft=false`; `sign` has `environment: release` and a condition on `refs/tags/v`.
  - `actions_are_pinned`: each `uses:` ends in `@` + 40 hex characters, followed by a comment with the version.
  - `the_installer_needs_no_administrator`: `PrivilegesRequired=lowest`, fixed `AppId`, `{localappdata}\Programs\Zeal`, and `daemon stop`.
- [x] **Step 2:** `cargo test -p zeal-update --test release_workflow` → fails, files missing.
- [x] **Step 3: Implement** §3.5 and §3.6. Look up commit hashes with `gh api repos/<owner>/<action>/commits/<tag> --jq .sha` (read only). Inno Setup: use `iscc` if present, else `choco install innosetup --version <fixed 6.x> -y`. Values from the tag reach scripts through `env:`, never by insertion into a command. Order in `sign`: Authenticode (if the secret exists) → installer → `SHA256SUMS` → manifest → signature → `release_tool verify` with the public key → draft. Without key or variable: `::notice::`, no draft.
- [x] **Step 4:** Run `pwsh -File packaging/windows/build.ps1 -Version 0.1.0 -SkipInstaller` (or `powershell`). Expected: one `.exe` and `SHA256SUMS` below `target/release-files`; `<exe> --version` prints 0.1.0. A release build takes long: run it once. If `iscc` is missing locally, say so in the report; the installer then stays untested until the first run of the workflow.
- [x] **Step 5:** `docs/RELEASING.md`: "Owner setup" from spec §4 word for word, steps of a release, lost key, how to test the draft. README: SmartScreen note, "Linux and macOS: build from source".
- [x] **Step 6:** Checks, then `git commit -m "build: add windows installer and draft release workflow"`

### Task 4: Performance

**Files:** Create `crates/zeal-cli/benches/budgets.rs`, `docs/PERFORMANCE.md`. Modify root `Cargo.toml` (`[profile.release]`), `crates/zeal-cli/Cargo.toml` (`[[bench]] name = "budgets", harness = false`).

**Interfaces — Produces:** `cargo bench -p zeal-cli --bench budgets [-- --enforce] [-- --json]`; four measurements with names `attach`, `attach_large_session`, `tui_frame`, `gui_deltas` and the budgets of §3.7; at least 50 samples each (10 for `attach_large_session`), first sample dropped.

- [x] **Step 1:** Write the bench: real `DaemonServer` and `DaemonClient` with an own endpoint and `TempDir`; echo backend; `TuiApp::render` on ratatui's `TestBackend` with 120×40; GUI state without a window. A unit test for the percentile function: `p95_of_1_to_100_is_95`.
- [x] **Step 2:** `cargo bench -p zeal-cli --bench budgets -- --json`. Expected: one JSON object with four names, each `median_ms`, `p95_ms`, `budget_ms`.
- [x] **Step 3:** Set the release profile of §3.7. Note size of `zeal.exe` and build time before and after. If `lto = "thin"` makes the build fail for lack of memory, use `lto = false` and record why.
- [x] **Step 4:** For each value over budget: find the cause with timings in the bench, fix it with a test that shows the unnecessary work (for example a count of renders or queries), measure again. A cause in a file that another task of this wave owns is only recorded.
- [x] **Step 5:** `docs/PERFORMANCE.md`: command, table with date, processor class and results, how to check GPUI frame time by hand. No names of people or computers.
- [x] **Step 6:** Checks, then `git commit -m "perf: measure attach and frame budgets and tune the release build"`

### Task 5: Keybinding presets

**Files:** Create `crates/zeal-tui/src/keys.rs`. Modify `crates/zeal-gui/src/{shortcuts,state}.rs`, `views/{mod,settings/keybindings}.rs`, `crates/zeal-tui/src/{lib,app}.rs`, `crates/zeal-gui/tests/settings_and_profile.rs`, comment of `KeybindingsConfig` stays for wave 6 (owner of `config.rs` in this wave is B5; name it in the report), `README.md`, `docs/ARCHITECTURE_SPEC.md` (§10 status, §10.1 row 15).

**Interfaces — Produces:**

```rust
// zeal-gui/src/shortcuts.rs
pub enum Preset { Standard, Vim, Emacs }  impl Preset { pub fn from_name(name: &str) -> Self; }   // unknown → Standard
impl Shortcuts { pub fn from_config(preset: Preset, bindings: &BTreeMap<String, String>) -> Self; }  // replaces from_bindings
pub enum Movement { Down, Up, PageDown, PageUp, First, Last }
pub fn movement_for(preset: Preset, key: &str, ctrl: bool, alt: bool, shift: bool) -> Option<Movement>;
// zeal-tui/src/keys.rs: the same enum names over crossterm
pub(crate) fn movement_for(preset: Preset, key: &KeyEvent) -> Option<Movement>;
```

- [x] **Step 1: Write the failing tests**
  - GUI: `presets_have_the_documented_shortcuts` (every cell of §3.8); `presets_never_use_reserved_keys_or_the_same_keys_twice`; `a_conflict_falls_back_to_the_preset_and_is_named`; `movement_is_ignored_while_typing` (composer, search, URL bar, terminal, browser under control); `a_changed_preset_applies_at_once`; `standard_has_no_letters_for_movement`.
  - TUI: `movement_keys_move_in_every_list` (sessions, mode, handoff, rewind, trust, diff, queue, settings; both presets); `letters_of_a_list_keep_their_meaning` (each key of Review Focus 5); `movement_never_answers_an_approval`; `typing_j_in_the_input_types_j`; `ctrl_d_pages_in_a_list_and_opens_the_diff_elsewhere` (Vim); `ctrl_p_moves_in_a_list_and_opens_the_mode_picker_elsewhere` (Emacs); `ctrl_c_always_quits`; `the_editor_and_key_entry_get_all_letters`.
- [x] **Step 2:** `cargo test -p zeal-gui -p zeal-tui` → does not compile.
- [x] **Step 3: Implement** §3.8. Emacs palette `Ctrl+Shift+X` is new as a default, so check it in the views for other uses. TUI: the check for movement runs before the global `Ctrl` keys only while a list is open, and never while a permission question is shown. In settings they become arrow and page keys unless `takes_text()` (plan 5A Task 1) is true. Both clients read the preset from the settings snapshot and from `SettingsReloaded`. The settings page shows shortcuts, movement keys and problems of the active preset.
- [x] **Step 4:** Checks. Documents: table of §3.8 in the README.
- [x] **Step 5:** `git commit -m "feat(ui): give the vim and emacs presets their own keys"`

### Task 6: Themes and update notice

**Files:** Modify `crates/zeal-gui/src/{theme,state}.rs`, `views/{chat,composer,right_pane}.rs` (only accent used as text colour), `views/settings/general.rs`, `crates/zeal-gui/tests/gui_state.rs`, `crates/zeal-tui/src/{app,settings_view}.rs`, `crates/zeal-core/src/config.rs` (comment of `KeybindingsConfig.preset`: "`standard`, `vim`, or `emacs`; see the README for the keys").

**Interfaces — Produces:** `ThemeTokens.accent_text: u32`; `pub fn contrast_ratio(fg: u32, bg: u32, backdrop: u32) -> f32` (WCAG 2, alpha blended over `backdrop`); `GuiState.update: Option<UpdateNotice>` with `pub struct UpdateNotice { pub latest: Option<String>, pub message: String }`.

- [ ] **Step 1: Write the failing tests**
  - `contrast_ratio_matches_known_values`: black on white 21.0; `#777777` on white 4.48 ± 0.01.
  - `text_is_readable_in_every_theme`: `text_primary`, `text_secondary`, `text_muted`, `success`, `warning`, `danger`, `accent_text` ≥ 4.5 on `bg_canvas`, `bg_surface`, `bg_surface_elevated`, four themes, backdrop `#808080`.
  - `accent_text_works_for_user_accents`: `#FFFF00`, `#000000`, `#FFFFFF`, `#0000FF` in all four.
  - `the_other_colours_are_unchanged`: the tokens marked "–" in §3.9.
  - `an_update_is_shown_once_and_never_installed`: `UpdateStatus` with a version gives the notice with `zeal update`; no command is sent; the same version again gives no second notice (GUI and TUI).
  - `check_now_sends_check_for_update`; `the_channel_is_saved_as_off_or_stable`.
- [ ] **Step 2:** Run → fail (`text_is_readable…` reports 3.48 to 3.98 for `text_muted` in the light solid theme).
- [ ] **Step 3: Implement** §3.4 (client part) and §3.9 with the exact values of the table. General settings: channel, version, "Check now", result text. TUI: one line in the Config tab.
- [ ] **Step 4:** Checks. **Step 5:** `git commit -m "feat(ui): raise text contrast and tell about new versions"`

---

## Spec Coverage

| Spec | Task | Spec | Task |
| :--- | :--- | :--- | :--- |
| §3.1 library | 1 | §3.6 installer | 3 |
| §3.2 install steps | 1, 2 | §3.7 performance | 4 |
| §3.3 stopping | 2 | §3.8 presets | 5 |
| §3.4 check | 2, 6 | §3.9 themes | 6 |
| §3.5 workflow | 3 | §4 owner setup | 3 (`docs/RELEASING.md`) |
