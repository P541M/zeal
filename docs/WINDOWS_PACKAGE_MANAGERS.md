# Windows Package Managers (Winget & Scoop)

This document covers installing, upgrading, and uninstalling Zeal through Windows package managers, how Zeal prevents conflicts with its built-in self-updater (`zeal update`), the Scoop evaluation, and maintainer procedures for generating and submitting manifests.

> **Status:** Templates, generators, installer tracking, and CI artifact validation are ready in this repository. Packages are **not yet published** to `microsoft/winget-pkgs` or any Scoop bucket until the first stable GitHub Release (`v<x.y.z>`) is published and validated.

## Winget (`P541M.Zeal`)

### User commands

```powershell
# Install (per-user, no administrator rights required)
winget install --id P541M.Zeal --exact

# Upgrade
winget upgrade --id P541M.Zeal --exact

# Uninstall
winget uninstall --id P541M.Zeal --exact
```

### Installer behavior & silent flags

Winget runs Zeal's per-user Inno Setup installer (`zeal-<version>-setup.exe`, `AppId` `{8E1C4B57-3A6F-4D2B-9C1E-5F7A0D4B2E96}_is1`):

- **Interactive:** passes `/INSTALLSOURCE=winget` (`InstallerSwitches.Custom`).
- **Silent:** `/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /SP-` plus `/INSTALLSOURCE=winget`.
- **Silent with progress:** `/SILENT /SUPPRESSMSGBOXES /NORESTART /SP-` plus `/INSTALLSOURCE=winget`.
- **Running work safety:** If the daemon is idle or stopped, `zeal daemon stop` exits `0` and the silent upgrade proceeds. If turns, tasks, or terminals are still running (`EXIT_BUSY = 3`), the confirmation dialog defaults to **No** under `/SUPPRESSMSGBOXES`, so the upgrade aborts cleanly instead of interrupting active work. Stop Zeal (`zeal daemon stop`) or finish running work and retry.
- **Data preservation:** Upgrades and uninstalls preserve:
  - Settings: `%USERPROFILE%\.config\zeal`
  - Session database, checkpoints, browser profiles, and state: `%USERPROFILE%\.local\state\zeal`
  - API keys and secrets: Windows Credential Manager (service `zeal`)

## Built-in Updater Conflict Prevention (`.install-source`)

To prevent `zeal update` from overwriting a package-manager-owned binary and drifting from the package manager database:

1. **Inno Setup (`packaging/windows/zeal.iss`)** writes a small marker file `{app}\.install-source` beside `zeal.exe`:
   - Passing `/INSTALLSOURCE=<source>` (lowercase `[a-z0-9_-]`, max 32 chars) writes `<source>`.
   - Fresh installs without `/INSTALLSOURCE=` default to `manual`.
   - Upgrades without `/INSTALLSOURCE=` preserve the existing `.install-source` value (so manually re-running `setup.exe` over a Winget install keeps `winget`).
   - Uninstall deletes `{app}\.install-source` via `[UninstallDelete]`.
2. **Scoop (`packaging/scoop/zeal.json.template`)** writes `scoop` to `$dir\.install-source` in `post_install`.
3. **`zeal update` (`crates/zeal-cli/src/update.rs`)** reads `.install-source` (bounded to 64 bytes) beside the running executable (and, for macOS `.app` bundles `*.app/Contents/MacOS/<exe>` only, also checks `state_dir/.install-source` for `homebrew`/`brew` so standalone installs are never falsely blocked):
   - `winget` -> blocks self-replace (even with `--force`), exits `1`, directs user to `winget upgrade P541M.Zeal`.
   - `scoop` -> blocks self-replace (even with `--force`), exits `1`, directs user to `scoop update zeal`.
   - `homebrew` / `brew` -> blocks self-replace (even with `--force`), exits `1`, directs user to `brew upgrade --cask zeal`.
   - `zeal update --check` still reports whether a newer stable version exists, and notes that upgrades are managed by the package manager.
   - `manual`, missing, or unrecognized markers keep normal built-in self-update behavior so direct and portable installs are unaffected.

## Scoop Evaluation

**Verdict: Support via a low-maintenance manifest template (and optional self-hosted bucket); defer submitting to `ScoopInstaller/Main`.**

| Factor | Assessment |
| :--- | :--- |
| **Audience** | Windows developers who prefer portable, non-installer CLI tooling without Add/Remove Programs entries. |
| **Artifact fit** | Excellent: Zeal ships a statically linked single-file executable (`zeal-<version>-x86_64-pc-windows-msvc.exe`), which Scoop downloads directly and exposes as `zeal.exe` via `#/zeal.exe`. |
| **Pros** | No installer or registry entry needed; trivial `checkver`/`autoupdate` against GitHub `SHA256SUMS`; cleanly sets `.install-source` = `scoop` in `post_install`; zero extra build artifacts required. |
| **Cons** | `ScoopInstaller/Main` enforces strict popularity/star/maturity thresholds before accepting new apps; maintaining a second default channel adds triage overhead. |
| **Maintenance cost** | Very low for the template/generator (`packaging/scoop/`); automated artifact rendering runs alongside Winget in CI. |

Users can install from a local rendered manifest or a future self-hosted bucket (`scoop install path\to\zeal.json`).

## Generating & Validating Manifests Locally

Both generators use Python standard library only and **refuse prerelease/nightly versions**.

```powershell
# Run generator unit tests
python packaging/winget/test_manifests.py

# Render Winget manifests from a release's SHA256SUMS
python packaging/winget/render-manifests.py `
  --version 0.2.0 `
  --sha256sums path\to\SHA256SUMS `
  --release-date 2027-01-15 `
  --output-dir target\windows-packages\winget\0.2.0

# Validate with Winget CLI (Windows)
winget validate --manifest target\windows-packages\winget\0.2.0

# Render Scoop manifest from the same SHA256SUMS
python packaging/scoop/render-manifest.py `
  --version 0.2.0 `
  --sha256sums path\to\SHA256SUMS `
  --output target\windows-packages\scoop\zeal.json
```

## CI Workflow (`.github/workflows/windows-packages.yml`)

- Runs automatically when a **non-draft, non-prerelease** GitHub Release is published (manual UI publishes) or via `workflow_call` from `promote-stable` in `.github/workflows/release.yml` (since `GITHUB_TOKEN`-published releases suppress `release: [published]` triggers), or manually via `workflow_dispatch` (with optional inline `installer_sha256` and `binary_sha256` for offline dry-runs).
- On release-backed runs, when `vars.ZEAL_UPDATE_PUBLIC_KEY` is configured, downloads and verifies `release.json` + `release.json.sig` with `release_tool` and cross-checks the standalone Windows executable SHA-256 against `SHA256SUMS`.
- Runs unit tests, validates strict semver/date inputs, renders both Winget and Scoop manifests, executes `winget validate --manifest`, verifies Scoop JSON validity, and uploads `winget-manifests` and `scoop-manifest` workflow artifacts.
- Uses `permissions: contents: read` only. It **never** opens pull requests to `microsoft/winget-pkgs` or any external Scoop bucket.

## External Submission Prerequisites (`microsoft/winget-pkgs`)

Before opening the first pull request to [`microsoft/winget-pkgs`](https://github.com/microsoft/winget-pkgs):

1. Publish the first stable (non-draft, non-prerelease) GitHub Release `v<x.y.z>` with both `zeal-<x.y.z>-setup.exe` and `SHA256SUMS`.
2. Download the `winget-manifests` artifact from the **Windows package manifests** workflow (or render locally with `packaging/winget/render-manifests.py`).
3. Confirm `winget validate --manifest <dir>` passes and test installing, upgrading, and uninstalling locally with `winget install --manifest <dir>` (requires enabling local manifests: `winget settings --enable LocalManifestFiles`, then disable afterwards).
4. Submit a PR to `microsoft/winget-pkgs` placing the three YAML files under `manifests/p/P541M/Zeal/<x.y.z>/` using a maintainer account (never automated without explicit repository authorization).
5. Note on SmartScreen / Authenticode: `microsoft/winget-pkgs` checks installer integrity and malware scans; unsigned executables can receive additional scrutiny or delays, so configuring `WINDOWS_CERTIFICATE` (see [RELEASING.md](RELEASING.md)) is strongly recommended before submitting.
6. After the first PR is accepted, subsequent updates can be submitted with `wingetcreate update P541M.Zeal --version <x.y.z> --urls ...` or by uploading the CI-rendered manifests.
