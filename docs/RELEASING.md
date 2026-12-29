# Releasing Zeal

Zeal releases are automated by [`.github/workflows/release.yml`](../.github/workflows/release.yml) with two distinct channels:

- **Nightly (rolling prerelease):** Triggered automatically after **CI** succeeds on a push to `main`. Publishes the `nightly` prerelease (`--prerelease`, `--latest=false`) without production secrets, without `release.json`/`release.json.sig`, and never served by `zeal update`.
- **Stable (signed release):** Triggered when `[workspace.package].version` in `Cargo.toml` (and matching `Cargo.lock`) increases on `main` and CI succeeds—or when a verified `v<version>` tag is pushed for a commit whose `main` push CI passed. Held as a **draft** until `vars.ZEAL_AUTO_PUBLISH_STABLE` is set to `'true'`.
- **Manual dry-run (`workflow_dispatch`):** Builds artifacts only (`stable` or `nightly`). Never creates tags, never enters the `release` environment, never reads signing secrets, and never publishes.

## GitHub Secrets, Variables, and Environments

| Name | Kind | Scope | Required | Purpose |
| :--- | :--- | :--- | :--- | :--- |
| `release` | Environment | Repo | Yes (stable signing/promotion) | Protects signing secrets; configure required reviewers before/during rollout. |
| `ZEAL_UPDATE_SIGNING_KEY` | Secret | Environment `release` | Yes (stable) | Ed25519 PKCS#8 private key (base64) used to sign `release.json`. |
| `ZEAL_UPDATE_PUBLIC_KEY` | Variable | Repo | Yes (stable) | Matching Ed25519 public key (base64), embedded in stable binaries and used to verify `release.json.sig`. |
| `WINDOWS_CERTIFICATE` | Secret | Environment `release` | Optional | Base64-encoded Authenticode PFX certificate. Must be set together with `WINDOWS_CERTIFICATE_PASSWORD` or left unset. |
| `WINDOWS_CERTIFICATE_PASSWORD` | Secret | Environment `release` | Optional | Password for `WINDOWS_CERTIFICATE`. Must be set together with `WINDOWS_CERTIFICATE` or left unset. |
| `ZEAL_AUTO_PUBLISH_STABLE` | Variable | Repo | Optional (`false` default) | When `'true'`, promotes verified stable drafts to **Latest** automatically after `sign` and Defender checks pass. Keep unset/false until the first release is verified. |
| `ZEAL_RELEASE_PAUSED` | Variable | Repo | Optional (`false` default) | Kill switch. When `'true'`, pauses both nightly publishing and stable signing/promotion cleanly while still allowing dry-run checks. |

## Owner Setup (One-Time)

1. **Generate the Ed25519 update key pair:**
   ```powershell
   cargo run -p zeal-update --example release_tool -- keygen <new-file-outside-repo>
   ```
   - Store the private key (contents of the file) as secret `ZEAL_UPDATE_SIGNING_KEY` inside the `release` GitHub environment.
   - Store the printed public key as repository variable `ZEAL_UPDATE_PUBLIC_KEY`.
   - Store an offline backup of the private key. **If lost, already-installed copies cannot auto-update.**
2. **Protect the `release` environment and `v*` tags:**
   - Configure the `release` environment in GitHub Settings (recommended: required reviewer for the first release).
   - Add a tag protection rule/ruleset for `v*` so permanent version tags cannot be rewritten or deleted.
3. **Optional Authenticode code signing:**
   - Set **both** `WINDOWS_CERTIFICATE` (base64 PFX) and `WINDOWS_CERTIFICATE_PASSWORD` in the `release` environment, or leave **both** unset. Setting only one fails the `sign` job closed.
   - Without a certificate, release notes explicitly disclose **Unsigned** status and Windows SmartScreen may warn.
4. **Keep auto-publish off initially:**
   - Leave `ZEAL_AUTO_PUBLISH_STABLE` unset (or `false`) until the first stable release is tested and published manually.

## Release Channels

### Nightly Channel

- **When it runs:** Automatically after `CI` completes with `conclusion == success` on `event == push` to `main` (never PRs, forks, or failed runs).
- **Concurrency & recency guard:** `cancel-in-progress: false` plus `packaging/scripts/check-release.py check-nightly-recency` (checked in both `plan` and `publish-nightly`) prevents older runs from overwriting a newer nightly commit.
- **Version string:** Nightly binaries embed build metadata via `crates/zeal-cli/build.rs` and report `zeal <version> (nightly <short-sha> <yyyy-mm-dd>)` on `zeal --version`. Stable builds report `zeal <version>`.
- **Artifacts:** `zeal-<version>-x86_64-pc-windows-msvc.exe`, `zeal-<version>-setup.exe`, `SHA256SUMS`, `defender-scan-report.json`, and `defender-scan-report.txt`.
- **Immutable releases fallback:** If the repository enables GitHub **immutable releases**, updating or replacing assets on the rolling `nightly` tag will be rejected by GitHub. In that case, switch nightly publishing to versioned prerelease tags (`nightly-<yyyy-mm-dd>-<short-sha>`) with `--prerelease --latest=false` instead of overwriting `nightly`.
- **Installing a nightly:** Download from the `nightly` prerelease on [GitHub Releases](https://github.com/P541M/zeal/releases/tag/nightly), verify `Get-FileHash` against `SHA256SUMS`, and run the installer or standalone binary. `zeal update` ignores prereleases and never installs nightlies.

### Stable Channel

1. Raise `version` under `[workspace.package]` in `Cargo.toml`, run `cargo build` (or `cargo check --workspace`) so `Cargo.lock` matches every workspace crate, and merge to `main`.
2. After **CI** passes on `main`, `release.yml` automatically:
   - Verifies `Cargo.toml` == `Cargo.lock`, stable semver (no prerelease/build metadata), and version strictly greater than the latest published `v*` release.
   - Builds Windows release files (`ZEAL_UPDATE_PUBLIC_KEY` embedded) and `release_tool.exe` without secrets.
   - Runs Microsoft Defender (`packaging/windows/defender-scan.ps1`) on both executables (`-Scan -ScanType 3 -File <path> -DisableRemediation`) and writes `defender-scan-report.json` + `.txt`. Fails closed if either scan fails or detects a threat.
   - Enters the `release` environment (`sign` job): optionally Authenticode-signs both executables (rebuilding the installer, `SHA256SUMS`, and re-running Defender on the signed binaries), verifies `SHA256SUMS`, generates and verifies `release.json` + `release.json.sig`, creates permanent tag `v<version>` at the exact verified SHA (never overwriting a conflicting tag), and creates/updates the **draft** release.
3. **Manual dry-run (optional):** Run Actions → *Release* → *Run workflow* (`channel: stable` or `nightly`) to produce workflow artifacts without touching tags, secrets, or releases.
4. **First-release hold & activation:**
   - Download and verify the draft release using the checklist below.
   - Publish the first stable release manually from GitHub Releases.
   - Once verified (and after confirming `zeal update --check` / `zeal update` behavior), optionally set repository variable `ZEAL_AUTO_PUBLISH_STABLE` to `true` so subsequent verified version bumps auto-promote to **Latest**.

## Release Files

| File | Channel | Content |
| :--- | :--- | :--- |
| `zeal-<version>-x86_64-pc-windows-msvc.exe` | Stable, Nightly | Standalone executable (`zeal update` target on Windows x64) |
| `zeal-<version>-setup.exe` | Stable, Nightly | Per-user Inno Setup installer (no administrator prompt) |
| `SHA256SUMS` | Stable, Nightly | Lowercase SHA-256 checksums (`<hex>  <filename>\n`) |
| `defender-scan-report.json` | Stable, Nightly | Machine-readable Microsoft Defender scan evidence (engine/signature versions, exit codes, hashes) |
| `defender-scan-report.txt` | Stable, Nightly | Human-readable Microsoft Defender scan summary |
| `release.json` | Stable only | Signed manifest listing platform artifact sizes and SHA-256 hashes |
| `release.json.sig` | Stable only | Base64 Ed25519 signature over the exact bytes of `release.json` |

Do not edit `release.json` or replace assets of a published stable release: installed copies reject anything that does not match the embedded Ed25519 signature.

## Building & Scanning Locally

Local runs of `packaging/scripts/check-release.py` require **Python 3.11+** (for stdlib `tomllib`).

```powershell
# Build Windows artifacts (pass -Channel nightly for nightly metadata)
./packaging/windows/build.ps1 -Version <version> -SkipInstaller

# Verify existing binary version output and SHA256SUMS without rebuilding
./packaging/windows/build.ps1 -Version <version> -VerifyOnly

# Run Microsoft Defender scan and generate report files
./packaging/windows/defender-scan.ps1 `
  -Files target/release-files/zeal-<version>-x86_64-pc-windows-msvc.exe `
  -ReportDir target/release-files `
  -Version <version> `
  -Channel stable
```

On non-admin local machines where `MpCmdRun.exe -SignatureUpdate` cannot update definitions, pass `-SkipSignatureUpdate` for a smoke check (recorded explicitly in the report).

## First-Release Verification Checklist

Download the draft files onto a clean Windows account or VM without Zeal:

1. Compare `Get-FileHash` of both executables with `SHA256SUMS`.
2. Inspect `defender-scan-report.txt` and `defender-scan-report.json`: confirm `all_passed: true`, exit code `0`, matching SHA-256 hashes, scan date, and Defender signature version. Optionally re-scan locally with updated Microsoft Defender definitions before running.
3. Verify the update manifest signature:
   ```powershell
   cargo run -p zeal-update --example release_tool -- verify release.json release.json.sig <public-key>
   ```
4. Run `zeal-<version>-setup.exe`: confirm no administrator prompt appears. Launch Zeal from the Start menu and confirm one window opens without a persistent console window.
5. In a new terminal, confirm `zeal --version` reports `zeal <version>`.
6. Keep a window open with a running turn and run the installer again: confirm it prompts before interrupting work.
7. Uninstall and confirm the program, Start menu entry, and `PATH` entry are removed while settings, sessions, and keys remain.
8. After publishing, test `zeal update --check` and `zeal update` from the previous version.

### Windows 10 (1903+) & Windows 11 Validation

- [ ] `zeal health` reports expected Windows version/build, enforced capabilities (`process_tree_kill`, `resource_quotas`), default FS/network limitation notice, `NUL device in a container` status (`no` on Windows 10, `yes` on Windows 11), and experimental AppContainer notice.
- [ ] TUI (`zeal`) restores raw mode, alternate screen, mouse capture, and cursor visibility cleanly on normal quit (`Ctrl+C`) and daemon stop (`zeal daemon stop --force`).
- [ ] Cancelling a running shell/turn and stopping the daemon (`zeal daemon stop --force`) terminate spawned child and grandchild processes promptly (no orphaned background processes).
- [ ] Opening a workspace whose path contains spaces, `&`, Unicode characters, or nested files exceeding 260 characters works across shell commands, file browsing/reading, and owner-only state files.
- [ ] If testing experimental `app_container = true`: unsupported combinations (`read_only`, interactive terminal) fail closed with actionable remediation messages, profile folders are removed after exit, and `zeal sandbox revoke` restores recorded ACL grants cleanly.

## Pause, Rollback, and Recovery

- **Pause all publishing:** Set repository variable `ZEAL_RELEASE_PAUSED` to `true`. In-progress drafts and existing published releases remain untouched.
- **Stop auto-promotion only:** Set or delete `ZEAL_AUTO_PUBLISH_STABLE` so future stable releases stay as drafts for manual review.
- **Resuming a failed draft:** If `sign` fails after creating tag `v<version>` or a draft release, fix the issue and re-run the workflow for the **exact same commit SHA**. `check-release.py inspect` recognizes the matching tag SHA and resumes cleanly without overwriting a different commit.
- **Rolling back a bad published release:** Never overwrite a published `v<version>` tag or `release.json`. Delete or mark the bad release as prerelease (so `/releases/latest` points back to the previous verified release), or ship a fixed higher patch version (`v<x.y.(z+1)>`).
- **Lost or stolen update key:** Installed versions accept only the embedded public key. Generate a new key pair, remove unauthorized releases, replace `ZEAL_UPDATE_SIGNING_KEY` and `ZEAL_UPDATE_PUBLIC_KEY`, release a new version, and instruct users to install manually via the installer.

## Limits & Future Platforms

- An update that is withheld cannot be noticed: the manifest has no expiry date.
- Packages target Windows `x86_64`, Linux `x86_64` (`x86_64-unknown-linux-gnu`), and macOS Apple Silicon (`aarch64-apple-darwin`) in `.github/workflows/release.yml`. See [Linux Distribution Guide](LINUX_DISTRIBUTION.md) for Linux artifacts, runtime dependencies, `bwrap`/AppArmor notes, and verification steps, and [macOS Distribution & Homebrew Guide](MACOS_DISTRIBUTION.md) for Apple Developer prerequisites, secrets, Gatekeeper notes, Homebrew cask rendering, and verification.
- Windows package-manager manifests (Winget `P541M.Zeal` and Scoop template) are rendered and validated as workflow artifacts by [`.github/workflows/windows-packages.yml`](../.github/workflows/windows-packages.yml); see [Windows Package Managers](WINDOWS_PACKAGE_MANAGERS.md).
- The uninstaller is not code signed.
