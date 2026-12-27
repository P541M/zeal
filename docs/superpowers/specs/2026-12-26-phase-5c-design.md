# Phase 5C Design — Packaging, Signed Updates, Performance, Keybindings and Themes

**Date:** 2026-12-26
**Status:** Approved
**Architecture Spec:** `docs/ARCHITECTURE_SPEC.md` (§9.2 budgets, §10.1 rows 2, 3 and 15, §12 Phase 5)
**Depends On:** Phase 4C; protocol 13 from plan 5A Task 1.

---

## 1. Intent & Exit Criteria

1. One command builds the release files for Windows x86_64: `zeal.exe` as a single file and a per-user installer. The release workflow does the same and stops at a **draft** release.
2. `zeal update` installs a newer version only if its signature and hash are right. It handles a running daemon and the locked `zeal.exe`, and restores the old version on failure.
3. Without a published release, a release key or a network, every part gives a clear message and changes nothing.
4. The budgets of §9.2 are measured by a repeatable command, and recorded.
5. The presets Vim and Emacs differ from Standard, and conflicts are shown.
6. Main text and accent text of the default theme have a contrast of at least 4.5:1 on its backgrounds, and so does the text made from any accent of the user (§3.9).

**Out of scope:** Linux and macOS packages (CI does not build them; the updater says so there), winget/Homebrew, delta updates, silent installation in the background, crash reports.

---

## 2. Approaches Considered

### A. Integrity of updates
1. **Signed release manifest (Ed25519, key built into the program) with SHA-256 per file — Selected.** Independent of the account that hosts the files, no paid certificate needed.
2. Checksums on the release page — Rejected: whoever replaces the file replaces the checksum.
3. Authenticode only — Rejected as the base: needs a certificate that may not exist. It is an optional extra step for SmartScreen.

### B. Who installs
1. **`zeal update` in the CLI; the daemon and GUI only tell about a new version — Selected.** Installing stops the daemon and replaces the program, so it needs a clear request.
2. Installing in the background — Rejected: would interrupt running agents.

### C. Installer
1. **Inno Setup, per user — Selected.** No administrator rights, one script, usual on Windows runners. 2. MSI/WiX, MSIX — Rejected: more parts, MSIX needs a certificate.

---

## 3. Component Design

### 3.1 `zeal-update` crate
Leaf crate: `reqwest`, `ring`, `semver`, `sha2`, `base64`, `serde`, `tokio`, `thiserror`. No Zeal crate. Used by `zeal-core` (check) and `zeal-cli` (install).

**Files of a release** `v<version>`: `zeal-<version>-x86_64-pc-windows-msvc.exe` (the program itself), `zeal-<version>-setup.exe`, `SHA256SUMS`, `release.json`, `release.json.sig` (base64 of 64 bytes).

**`release.json`:** `{"schema":1,"version":"0.2.0","published":"2027-01-15","artifacts":[{"target":"x86_64-pc-windows-msvc","file":"zeal-0.2.0-x86_64-pc-windows-msvc.exe","size":12345678,"sha256":"<64 hex>"}]}`

**Rules**
- The public key (32 bytes, base64) comes from `option_env!("ZEAL_UPDATE_PUBLIC_KEY")` at build time. **Missing or malformed → `NoKey` before any request.** No setting or environment variable at run time can replace the key or the address.
- The signature covers the exact bytes of `release.json` and is checked before the JSON is parsed. Unknown `schema` → error with advice to install by hand.
- Only a version greater than the running one is accepted. Pre-releases are ignored. So an old signed release cannot be used for a downgrade.
- Addresses are built from constants: `https://github.com/P541M/zeal/releases/latest/download/release.json` and `…/releases/download/v<version>/<file>`. `file` must match the expected name exactly. Redirects: HTTPS only, at most 5.
- Limits: manifest 64 KiB, signature 1 KiB, program 300 MiB and exactly `size` bytes; connection 10 s, no data for 30 s → error.
- 404 on `release.json` → `NoRelease`: "No release has been published yet." This is not an error for `--check` (exit 0).
- Requests carry `User-Agent: zeal-updater` and nothing else about the user, computer or project.
- A withheld update cannot be detected (no expiry date). Documented limit.

### 3.2 Install steps (`zeal update`)
1. Check. Not newer → "Zeal <v> is up to date."
2. Load into `<dir of exe>/.zeal-update-<version>.tmp`, hashing on the way. Wrong size or hash → delete, error. Directory not writable → error that names the installer.
3. Run the new file with `--version` (10 s). It must print the expected version.
4. If a daemon runs: `ShutdownDaemon { force }`. A busy daemon refuses with the number of running turns, tasks and terminals; the user can repeat with `--force`. Wait up to 15 s for the end of the process.
5. Replace. **Windows:** a running program cannot be overwritten but can be renamed: `zeal.exe` → `zeal.exe.old-<pid>`, new file → `zeal.exe`. If the second rename fails, the first is undone. **Unix:** `rename` over the old file, mode kept.
6. `zeal.exe.old-<digits>` next to the program is removed at the next start of the daemon if possible; files in use are left.

A `zeal-update.lock` file (created new, removed at the end, taken over after 1 hour) keeps two updates apart. Open windows keep running the old version. When they lose the daemon and meet a newer one, they show "Zeal was updated. Close this window and open it again." instead of the raw version error.

### 3.3 Stopping the daemon
`ShutdownDaemon` (privileged) is answered in `zeal-daemon`, since an in-process engine has no daemon: there it is rejected. Order: refuse new commands → `DaemonStopping` to all clients → `CoreEngine::shutdown()` (terminals, browsers, MCP servers, sandbox proxies, children) → end. `run_daemon` calls `shutdown()` on Ctrl+C too, which it does not do today. CLI: `zeal daemon stop [--force]`.

### 3.4 Check for updates
`[updates] channel = "off" | "stable"`, default **`off`**: no request unless asked. With `stable`, the daemon checks 60 s after the start and then every 24 hours, and sends `UpdateStatus`. `CheckForUpdate` (privileged) does it on request. Clients show "Zeal <v> is available. Run `zeal update`." The last result is `<state_dir>/update.json`, so that restarts do not cause more requests. A failed check is not stored and is repeated after an hour.

### 3.5 Release workflow
`.github/workflows/release.yml`, triggers **only** `push: tags: ['v*']` and `workflow_dispatch`.
- Job `build` (`contents: read`, no secrets): the tag must equal `v<workspace version>`; checks, release build with `ZEAL_UPDATE_PUBLIC_KEY` from a repository *variable*, installer, `SHA256SUMS`; files as workflow artifacts.
- Job `sign` (`environment: release`, `contents: write`, only for a tag): Authenticode only if the certificate secrets exist, else a warning. The manifest is signed with the secret `ZEAL_UPDATE_SIGNING_KEY`; then `gh release create --draft`. **Without key or variable: no manifest and no draft**, only workflow artifacts and a notice. Authenticode changes the files, so installer, hashes and manifest are made after it.
- `workflow_dispatch` never creates a release. Nothing publishes the draft: the owner does. All actions are pinned to full commit hashes.

### 3.6 Installer
`packaging/windows/zeal.iss`: `PrivilegesRequired=lowest`, `{localappdata}\Programs\Zeal`, Start menu entry (`zeal gui`), optional entry in the user's `PATH` (added once, removed at uninstall), fixed `AppId`. Before copying and before uninstalling it runs `zeal daemon stop`; when the daemon is busy, it asks. Settings, sessions and keys stay after uninstall, and the last page says where. `zeal.exe` is a console program, so `zeal gui` releases its console window when it is the only process in it; a short flash stays. The program has no icon yet (needs artwork from the owner).

### 3.7 Performance
- Release profile: `lto = "thin"`, `codegen-units = 1`, `strip = "symbols"`. Unwinding stays: a panic in one task must not end the daemon.
- `cargo bench -p zeal-cli --bench budgets` (`harness = false`, no new dependency, no network, fake backend) prints median and 95th percentile. `-- --enforce` exits 1 over budget. CI only compiles it, since timing on shared runners is not reliable.

| Measurement | Budget (p95) |
| :--- | :--- |
| Attach to a running daemon: connect, `Hello`, session list | 100 ms |
| Attach to a session with 2 000 events, until `ReplayComplete` | 250 ms |
| TUI: key press to finished frame, 500 messages, 120×40 | 16 ms |
| GUI: apply 1 000 `TokenDelta` events to the state | 16 ms |

- Results with date and hardware class go to `docs/PERFORMANCE.md`. Only values over budget are improved, in the same task if the change stays within one crate; else recorded with cause.

### 3.8 Keybinding presets
Presets change the six GUI shortcuts and movement in lists and in the conversation. `[keybindings.bindings]` still replaces single shortcuts. No shortcut uses `Ctrl+C`, `Ctrl+V` or `Ctrl+S`. As a movement key, `Ctrl+V` works only where no text can be typed.

| Action | Standard | Vim | Emacs |
| :--- | :--- | :--- | :--- |
| settings | Ctrl+, | Ctrl+, | Ctrl+, |
| palette | Ctrl+K | Ctrl+P | Ctrl+Shift+X |
| new_session | Ctrl+N | Ctrl+T | Ctrl+Shift+N |
| left_pane | Ctrl+B | Ctrl+H | Ctrl+Shift+B |
| right_pane | Ctrl+J | Ctrl+L | Ctrl+Shift+J |
| focus_mode | Ctrl+Shift+F | Ctrl+Shift+F | Ctrl+Shift+F |

| Movement (never while typing text) | Vim | Emacs |
| :--- | :--- | :--- |
| Down / up | `j` / `k` | Ctrl+N / Ctrl+P |
| Page down / up | Ctrl+D / Ctrl+U | Ctrl+V / Alt+V |
| First / last | `g` / `G` | Alt+< / Alt+> |

- In the TUI the movement keys work in lists and drawers (sessions, mode, handoff, rewind, trust, diff, queue, settings lists). The global `Ctrl+…` keys of the TUI stay as documented in all presets, except that an open list gets its movement keys first. Arrow and page keys always work. A letter that a list already uses keeps its meaning.
- **Conflicts:** a changed shortcut that is taken falls back to the preset's own; every problem is shown in Settings → Keybindings, by name. A test proves that no preset conflicts with itself, with reserved keys, or between lists and movement keys.

### 3.9 Themes
The theme presets (`crates/zeal-gui/src/theme.rs`) set their own colours, and those stay as designed.

- `accent` is for borders, fills and icons. `accent_text` is the accent as a text colour.
- When the user sets an accent, `accent_text` is made from it and mixed with black (light) or white (dark) in steps of 2 % until it reaches 4.5:1 on chrome, canvas and raised surface. This holds for all presets, both surface styles and every window opacity. Translucent surfaces are calculated over a mid-grey backdrop (`#808080`), because the real one is unknown.
- `text_primary` and `accent_text` of the default theme reach 4.5:1 with solid surfaces.
- **Not reached:** `text_muted` in all presets, and `text_secondary`, `success`, `warning` and `danger` in several of them, are below 4.5:1. The default theme has 2.7:1 (dark) and 4.3:1 (light) for `text_muted`, and 3.8:1 for `warning` in the light mode. Text that the user must read, such as notes and errors about the browser, therefore does not use `text_muted`.

---

## 4. Owner setup (only the repository owner can do this)
1. Create the key pair: `cargo run -p zeal-update --example release_tool -- keygen <new file outside the repository>`. Put the private key into the secret `ZEAL_UPDATE_SIGNING_KEY` of the environment `release`, the public key into the repository variable `ZEAL_UPDATE_PUBLIC_KEY`. Keep an offline copy: **after losing it, installed versions cannot update any more.**
2. Protect the environment `release` with a required reviewer, and tags `v*` with a rule.
3. Optional: code signing certificate as `WINDOWS_CERTIFICATE` (base64 PFX) and `WINDOWS_CERTIFICATE_PASSWORD`. Without it Windows SmartScreen warns about the installer.
4. Raise the version, push the tag, check the draft and publish it. No task of the plan does this.
5. Decide whether `updates.channel` becomes `stable` by default once a release exists.

## 5. Testing (CI: `windows-latest`)
- Update: test key made at run time, fake HTTP server on loopback through an injected `ReleaseSource`; replacement with ordinary files, and on Windows with a running copy of a small test program.
- Workflow: a test reads `release.yml` and checks triggers, permissions, `--draft` and pinned actions. The installer script is compiled by the workflow only.

## 6. Open Risks
| Risk | Fallback |
| :--- | :--- |
| Inno Setup missing on the runner image | Workflow installs a fixed version with Chocolatey; if that fails, the job fails and no release exists |
| Antivirus blocks renaming or the new file | Undo, message, installer as the other way |
| Key lost or stolen | New key needs a manual installation of one version; documented in `docs/RELEASING.md` |
| GPUI frame time is not measured without a window | Only the state part is measured; check by hand with the steps in `docs/PERFORMANCE.md` |
