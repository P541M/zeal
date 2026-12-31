# macOS Distribution & Homebrew Guide

This document covers native macOS packaging, code signing and notarization, Homebrew installation, upgrades, uninstall, and runtime verification for Zeal (`io.github.p541m.zeal`).

## Supported Architectures

| Architecture | Target Triple | Status |
| :--- | :--- | :--- |
| **Apple Silicon (M1 or later)** | `aarch64-apple-darwin` | **Primary prebuilt target** (`Zeal.app`, `.dmg`, standalone binary, optional CLI tarball, Homebrew cask) |
| **Intel (x86_64)** | `x86_64-apple-darwin` | **Build from source only** (no prebuilt release packages at this time) |

**Minimum OS:** macOS 13.0 (**Ventura**) or newer (`LSMinimumSystemVersion = 13.0`, Homebrew `depends_on macos: ">= :ventura"`).

### Intel (`x86_64-apple-darwin`) Policy

GitHub Actions retired standard Apple-hosted free Intel runners in favor of Apple Silicon (`macos-latest`), and Apple Silicon accounts for the vast majority of active macOS development machines. To keep release CI fast, reliable, and free of unverified cross-compilation artifacts, Zeal currently ships prebuilt macOS packages for **Apple Silicon only**.

Intel Mac users can build from source (requires Xcode Command Line Tools and Metal toolchain):

```bash
xcrun metal --version || xcodebuild -downloadComponent MetalToolchain
cargo build --release -p zeal-cli --locked
```

If Intel demand warrants prebuilt packages in the future, re-evaluate cross-compiling `x86_64-apple-darwin` or shipping a universal (`lipo`) binary on a dedicated Intel runner.

## Unsigned Nightly Builds vs. Signed Stable Releases

| Channel | Signing & Notarization | Gatekeeper Behavior |
| :--- | :--- | :--- |
| **Nightly / Dev / PR** | **Unsigned** (ad-hoc `-s -` only so Apple Silicon executes the Mach-O locally) | Gatekeeper warns or blocks quarantine-tagged downloads from browsers. Verify `SHA256SUMS.macos` first. |
| **Official Stable** (with Apple credentials configured) | Signed with **Developer ID Application** + Hardened Runtime (`--options runtime --timestamp`) and **notarized & stapled** via `xcrun notarytool` / `xcrun stapler` | Opens cleanly without Gatekeeper warnings (`spctl --assess` passes). |
| **Official Stable** (without Apple credentials, `REQUIRE_MACOS_SIGNING != true`) | **Unsigned** (workflow emits an explicit warning) | Same Gatekeeper warning as nightly. |

Setting repository variable `REQUIRE_MACOS_SIGNING=true` (or passing `--require-signing` to `packaging/macos/build.sh`) **fails closed** whenever any required Apple credential is missing. Partial credentials always fail closed even without `REQUIRE_MACOS_SIGNING`.

If you intentionally test an **unsigned** nightly or dev build downloaded via a browser, inspect its SHA-256 against `SHA256SUMS.macos` before clearing the quarantine attribute:

```bash
shasum -a 256 -c SHA256SUMS.macos --ignore-missing
xattr -dr com.apple.quarantine /Applications/Zeal.app
```

Never clear quarantine on a file whose checksum you have not verified.

## Artifacts Produced

`packaging/macos/build.sh` writes artifacts into `target/release-files/` (configurable via `--out-dir`):

| File | Description |
| :--- | :--- |
| `zeal-<version>-aarch64-apple-darwin` | Standalone full desktop+CLI Mach-O binary (`zeal-update` target naming; no `.exe` suffix) |
| `Zeal-<version>-aarch64-apple-darwin.dmg` | Drag-and-drop disk image containing `Zeal.app` and an `/Applications` symlink |
| `Zeal-<version>-aarch64-apple-darwin.app.zip` | Lossless `ditto` archive of `Zeal.app` preserving executable bits and symlinks |
| `zeal-<version>-aarch64-apple-darwin-cli.tar.gz` | Optional lightweight `--no-default-features` CLI/TUI archive (`zeal`, `install-cli.sh`, `LICENSE-APACHE`, `LICENSE-MIT`; no `zeal-gui` / `gpui` / Metal; AppKit is linked only for desktop notifications) |
| `macos-signing-status.txt` | Machine-readable macOS signing & notarization status (`signed=true\|false`, `notarized=true\|false`) |
| `SHA256SUMS.macos` | Standard `<64-hex>  <filename>` SHA-256 checksums for all emitted artifacts |

### `Zeal.app` Bundle Layout

- `Contents/Info.plist`: `CFBundleIdentifier = io.github.p541m.zeal`, `CFBundleName = Zeal`, `CFBundleExecutable = zeal`, `LSMinimumSystemVersion = 13.0`, `NSHighResolutionCapable = true`, `CFBundlePackageType = APPL`, and 3-segment `CFBundleVersion`.
- `Contents/MacOS/zeal`: Compiled Rust Mach-O executable. On macOS, `zeal-cli` strips LaunchServices `-psn_*` flags and launches `gui --launcher` automatically when `XPC_SERVICE_NAME` starts with `application.` and no CLI arguments are provided (so Finder/Spotlight/Dock never treat `/` as a workspace).
- `Contents/Resources/README.txt`: Package metadata and CLI symlink hint.

### Entitlements

`packaging/macos/entitlements.plist` intentionally uses an empty `<dict/>` with Hardened Runtime enabled:

- No `allow-jit`, `allow-unsigned-executable-memory`, `disable-library-validation`, or `get-task-allow`.
- App Sandbox (`com.apple.security.app-sandbox`) is not enabled because Zeal launches user-approved shells, Git, MCP servers, and external coding-agent CLIs across arbitrary workspace directories.

## Installation

### 1. DMG / `Zeal.app`

1. Download `Zeal-<version>-aarch64-apple-darwin.dmg` and `SHA256SUMS.macos` from [GitHub Releases](https://github.com/P541M/zeal/releases).
2. Verify the checksum:
   ```bash
   shasum -a 256 Zeal-<version>-aarch64-apple-darwin.dmg
   ```
3. Open the `.dmg` and drag **Zeal.app** into **Applications**.
4. Optional: install the `zeal` CLI symlink onto your `PATH`:
   ```bash
   ./packaging/macos/install-cli.sh
   ```
   Defaults to `/opt/homebrew/bin/zeal` (if writable), `/usr/local/bin/zeal` (if writable), or `~/.local/bin/zeal`. Pass `--install-dir <dir>` to override or `--uninstall` to remove the symlink.

### 2. Homebrew Cask

> **Note:** No cask is published to `homebrew-cask` or an external tap automatically. Publishing to a tap or submitting a PR to `homebrew-cask` requires explicit maintainer authorization after a signed & notarized stable release is published.

The cask template and renderer live in `packaging/homebrew/`:

```bash
python3 packaging/homebrew/render-cask.py \
  --version <x.y.z> \
  --sha256 <64-hex-dmg-sha256>
```

The renderer enforces strict stable semver (rejecting prereleases/build metadata), 64-hex lowercase SHA-256, and canonical GitHub stable release URLs.

Once published in a tap (e.g. `brew tap P541M/tap`), users install and manage Zeal via:

```bash
brew install --cask zeal
brew upgrade --cask zeal
brew uninstall --cask zeal
```

The cask:
- requires `arch: :arm64` and `macos: ">= :ventura"`,
- installs `Zeal.app` into `/Applications` and links `Contents/MacOS/zeal` as `zeal`,
- writes `homebrew` to `~/.local/state/zeal/.install-source` during `postflight`,
- removes `~/.local/state/zeal/.install-source` on normal uninstall while preserving `~/.config/zeal`, `~/.local/state/zeal`, and macOS Keychain entries,
- removes `~/.config/zeal` and `~/.local/state/zeal` only on `brew uninstall --zap --cask zeal`.

## Upgrading & Uninstalling

- **Homebrew:** Stop any active daemon (`zeal daemon stop`), then run `brew upgrade --cask zeal`. `zeal update` refuses to replace a program inside a `Zeal.app` bundle, as mutating `Contents/MacOS/zeal` in place invalidates the app signature.
- **DMG / `Zeal.app`:** Stop the daemon (`zeal daemon stop`), download the newer `.dmg`, and replace `/Applications/Zeal.app`.
- **Standalone CLI binary:** Standalone `zeal-<version>-aarch64-apple-darwin` installs can self-update with `zeal update` (verified via Ed25519 signature and SHA-256). The `-cli` tarball cannot: `zeal update` refuses, so reinstall the newer tarball.
- **Uninstall (DMG):** Run `zeal daemon stop`, remove `/Applications/Zeal.app`, and run `./packaging/macos/install-cli.sh --uninstall`. Your config (`~/.config/zeal`), sessions (`~/.local/state/zeal`), and macOS Keychain entries (`service: zeal`) are kept unless you explicitly delete them.

## Building & Verifying Locally on macOS

```bash
# Unsigned local build (Apple Silicon)
./packaging/macos/build.sh --version 0.1.0 --channel stable --target aarch64-apple-darwin

# Nightly metadata build
./packaging/macos/build.sh --version 0.1.0 --channel nightly --target aarch64-apple-darwin

# Verify existing artifacts (Info.plist, --version, health, IPC socket 0600, checksums)
./packaging/macos/build.sh --version 0.1.0 --channel stable --target aarch64-apple-darwin --verify-only

# Fail closed unless all 6 Apple credentials are exported
./packaging/macos/build.sh --version 0.1.0 --channel stable --require-signing
```

### Runtime & Security Verification Checklist (macOS Desktop)

CI (`build-macos-nightly` / `build-macos-stable`) automatically validates bundle structure, `plutil -lint`, `--version`, `zeal health --no-daemon`, Unix socket creation with `0600` permissions, and `SHA256SUMS.macos`. Before promoting a stable release, verify interactively on a clean Apple Silicon Mac:

- [ ] **Signature & Gatekeeper:** `codesign --verify --deep --strict --verbose=2 /Applications/Zeal.app`, `xcrun stapler validate /Applications/Zeal.app`, and `spctl --assess --type exec --verbose=4 /Applications/Zeal.app` succeed.
- [ ] **Finder launch:** Double-clicking **Zeal.app** opens the desktop GUI without treating `/` as a workspace and without spawning a stray Terminal window.
- [ ] **CLI & TUI:** Running `zeal --version`, `zeal health`, and `zeal` (TUI) works via the installed symlink and restores terminal state cleanly on exit.
- [ ] **Keychain access:** `zeal auth set-key anthropic` and `zeal auth status` read/write the macOS Keychain item (service `zeal`) without exposing secrets in logs.
- [ ] **IPC socket permissions:** `stat -f '%Lp' ~/.local/state/zeal/daemon.sock` reports `600` inside a `700` state directory.
- [ ] **macOS TCC & filesystem permissions:** Opening a workspace under `~/Desktop`, `~/Documents`, or `~/Downloads` prompts cleanly via macOS Privacy & Security (TCC) and handles denial gracefully.
- [ ] **Seatbelt sandbox:** `zeal health` reports workspace write isolation and network policy enforcement on macOS.

## Apple Developer Prerequisites & GitHub Configuration

To produce **signed and notarized** stable macOS releases, an organization owner needs:

1. An active **Apple Developer Program** membership ($99/year).
2. A **Developer ID Application** certificate (exported as a password-protected `.p12` file) and its exact common name identity string (e.g. `Developer ID Application: Example Corp (TEAMID1234)`).
3. An **App Store Connect API key** (`.p8` file, Key ID, and Issuer ID) with permission to submit notarizations.

Configure these in GitHub Settings:

| Name | Kind | Scope | Required | Description |
| :--- | :--- | :--- | :--- | :--- |
| `REQUIRE_MACOS_SIGNING` | Variable | Repo | Optional (`false` default) | Set to `true` to fail closed if any Apple credential below is missing. |
| `APPLE_CERTIFICATE_P12` | Secret | Environment `release` | For signing | Base64-encoded Developer ID Application `.p12` certificate. |
| `APPLE_CERTIFICATE_PASSWORD` | Secret | Environment `release` | For signing | Password for `APPLE_CERTIFICATE_P12`. |
| `APPLE_SIGNING_IDENTITY` | Secret | Environment `release` | For signing | Exact `codesign --sign` identity string. |
| `APPLE_NOTARY_KEY_ID` | Secret | Environment `release` | For signing | App Store Connect API Key ID. |
| `APPLE_NOTARY_ISSUER_ID` | Secret | Environment `release` | For signing | App Store Connect Issuer ID (UUID). |
| `APPLE_NOTARY_PRIVATE_KEY` | Secret | Environment `release` | For signing | App Store Connect `.p8` private key (raw PEM text or base64-encoded). |

During CI signing (`sign-macos` job), `packaging/macos/build.sh --sign-only` imports the certificate into an ephemeral temporary keychain with a random password, writes the `.p8` key under `umask 077`, and unconditionally deletes both and restores the keychain search list in an `EXIT` trap. Build jobs (`build-macos-nightly`, `build-macos-stable`) never receive Apple secrets or enter the `release` environment.
