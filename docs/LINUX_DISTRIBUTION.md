# Linux Distribution Guide (`x86_64-unknown-linux-gnu`)

Zeal ships prebuilt Linux `x86_64` packages built by `.github/workflows/release.yml` using [`packaging/linux/build.sh`](../packaging/linux/build.sh). For building from source or comparing full desktop vs. lightweight builds, see [Build Options](BUILD_OPTIONS.md).

## Release Artifacts

| Artifact | Purpose | Self-update (`zeal update`) |
| :--- | :--- | :--- |
| `zeal-<version>-x86_64-unknown-linux-gnu` | Standalone full desktop binary (`zeal gui`, `zeal`, `zeal run`, daemon) | Yes (verified via `release.json` + `release.json.sig` when writable) |
| `zeal-<version>-x86_64-unknown-linux-gnu.tar.gz` | Full desktop archive (`zeal`, `zeal.desktop`, `zeal.png`, `install.sh`, `uninstall.sh`, licenses, `README-LINUX.txt`) | Yes (per-user install into `~/.local/bin/zeal`) |
| `zeal-<version>-x86_64-unknown-linux-gnu-cli.tar.gz` | Lightweight `--no-default-features` CLI/TUI/daemon archive (zero X11/Wayland/Vulkan/GPUI deps) | No (do not run `zeal update` to avoid replacing it with a full desktop binary if you need a GUI-free binary; reinstall the `-cli` tarball) |
| `zeal_<version>_amd64.deb` | System-wide Debian/Ubuntu package (`/usr/bin/zeal`, `/usr/share/applications/zeal.desktop`, hicolor icon) | No (`/usr/bin/zeal` is root-owned; upgrade via `apt`/`dpkg`) |
| `SHA256SUMS` | Combined lowercase SHA-256 checksums for all release artifacts | — |

> **Note:** Local Linux packaging builds produce `SHA256SUMS.linux` so shared output directories do not overwrite Windows `SHA256SUMS`. The release workflow merges `SHA256SUMS.linux` into the published `SHA256SUMS`.

## Supported Distributions & glibc Baseline

Prebuilt binaries are compiled on GitHub Actions `ubuntu-latest` (x86_64). Dynamic binaries depend on the **build runner's glibc version or newer** — older distributions with an older glibc cannot execute the prebuilt binary and should [build from source](BUILD_OPTIONS.md).

`packaging/linux/build.sh --verify-only` prints the highest required `GLIBC_*` symbol version from `objdump -T` in CI build logs so each release's exact baseline is visible.

| Distribution | Typical status | Notes |
| :--- | :--- | :--- |
| **Ubuntu 24.04 LTS** | Supported | Matches modern `ubuntu-latest` runner; see AppArmor `bwrap` notes below. Uses `libasound2t64`. |
| **Ubuntu 22.04 LTS** | Verify glibc baseline | Works only when the runner glibc matches or is older than 2.35; otherwise build from source. Uses `libasound2`. |
| **Debian 12+ (Bookworm / Trixie)** | Verify glibc baseline | Debian 12 ships glibc 2.36; build from source if the release binary requires a newer glibc. |
| **Fedora / Arch Linux** | Supported | Rolling/current glibc; install equivalent runtime libraries listed below. |
| **Other architectures (`aarch64`, musl)** | Build from source | No prebuilt release packages yet. |

## Runtime Dependencies

### Full Desktop Build (`zeal gui` + TUI + CLI)

Install the shared libraries required by GPUI, Vulkan, Wayland/X11, font rendering, audio, and D-Bus:

- **Debian / Ubuntu:**

  ```bash
  sudo apt-get update
  sudo apt-get install -y \
    libdbus-1-3 libfontconfig1 libwayland-client0 \
    libxkbcommon0 libxkbcommon-x11-0 \
    libxcb1 libxcb-xkb1 libxcb-shape0 libxcb-xfixes0 \
    libvulkan1
  # Audio library (24.04+ uses libasound2t64; 22.04 / Debian 12 use libasound2):
  sudo apt-get install -y libasound2t64 || sudo apt-get install -y libasound2
  ```

- **Fedora:**

  ```bash
  sudo dnf install -y dbus-libs alsa-lib fontconfig wayland-client libxkbcommon libxkbcommon-x11 libxcb vulkan-loader
  ```

- **Arch Linux:**

  ```bash
  sudo pacman -S --needed dbus alsa-lib fontconfig wayland libxkbcommon libxkbcommon-x11 libxcb vulkan-icd-loader
  ```

A working Vulkan driver (`mesa-vulkan-drivers` / GPU vendor driver) is also required to render `zeal gui`.

### Lightweight Headless CLI / TUI (`-cli.tar.gz`)

Built with `--no-default-features`: links **zero** X11, Wayland, `xkbcommon`, `xcb`, or Vulkan libraries (`packaging/linux/build.sh --verify-only` checks this with `ldd`). Requires only standard glibc/libgcc runtime libraries, **Git 2.32+** (for shadow checkpoints and worktrees), and optionally `bubblewrap` and a Secret Service provider.

Running `zeal gui` on the lightweight binary exits non-zero, writes nothing to `stdout`, and explains on `stderr` that desktop GUI support is disabled.

## Secret Service (OS Keyring) & Headless Environments

Zeal stores provider API keys and named secrets via the OS keyring (`keyring` crate with `sync-secret-service`, service name `zeal`).

- **Desktop sessions:** Install and unlock a Secret Service provider such as **GNOME Keyring** (`gnome-keyring` + `libsecret-1-0`), **KWallet** (`kwalletd6`/`kwalletd5` with Secret Service enabled), or **KeePassXC** (Secret Service integration enabled).
- **Headless / SSH / CI sessions:** Without an active D-Bus session bus and unlocked Secret Service daemon, `zeal auth set-key` cannot reach the keyring. Options:
  1. Pass provider API keys via environment variables (`ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `GEMINI_API_KEY`), which take precedence over the keyring.
  2. Start an explicit D-Bus session with an unlocked keyring daemon (for example, `dbus-run-session -- ...` with `gnome-keyring-daemon --unlock`).
- **Verify status:** Run `zeal auth status` (never prints secret values).

## Bubblewrap (`bwrap`) Sandboxing & Ubuntu AppArmor Notes

Zeal uses `bubblewrap` (`bwrap`) on Linux to enforce workspace-scoped write isolation, `read_only` mode, `allow_network = false`, and `network_allowlist`.

```bash
sudo apt-get install -y bubblewrap   # Debian / Ubuntu
sudo dnf install -y bubblewrap       # Fedora
sudo pacman -S --needed bubblewrap   # Arch Linux
```

Run `zeal health` (or `zeal health --no-daemon --json`) to confirm what your system enforces. Without `bwrap`, Zeal still runs process-tree isolation, but refuses settings it cannot enforce (`read_only`, `allow_network = false`, `network_allowlist`).

### Ubuntu 23.10+ / 24.04 AppArmor User-Namespace Restriction

Ubuntu 23.10 and 24.04 restrict unprivileged user namespaces by default via AppArmor (`kernel.apparmor_restrict_unprivileged_userns = 1`). When restricted, `bwrap` cannot create namespaces unless an AppArmor profile permits it (Ubuntu ships `/etc/apparmor.d/bwrap-userns-restrict` in recent releases, or admins can install a local profile for `/usr/bin/bwrap`).

If `zeal health` reports that sandboxing cannot run:

1. Check the kernel setting:

   ```bash
   sysctl kernel.apparmor_restrict_unprivileged_userns
   ```

2. Verify whether `/usr/bin/bwrap` works directly in your environment and whether an AppArmor profile exists under `/etc/apparmor.d/`.
3. Never disable sandboxing globally as a workaround for missing AppArmor configuration unless you understand the security trade-off; prefer configuring the distribution's `bwrap` AppArmor profile.

## Verify Integrity (SHA-256)

Download your chosen artifact and `SHA256SUMS` from the same [GitHub Release](https://github.com/P541M/zeal/releases), then verify before installing:

```bash
sha256sum -c --ignore-missing SHA256SUMS
```

Confirm the output prints `OK` for every file you downloaded. For stable releases, you can also verify the signed update manifest (`release.json` + `release.json.sig`):

```bash
cargo run -p zeal-update --example release_tool -- verify release.json release.json.sig <public-key>
```

## Install, Upgrade & Uninstall

### 1. Desktop Tarball (Per-User, No Root)

```bash
tar -xzf zeal-<version>-x86_64-unknown-linux-gnu.tar.gz
cd zeal-<version>-x86_64-unknown-linux-gnu
./install.sh
```

- Installs `~/.local/bin/zeal`, `~/.local/share/applications/zeal.desktop` and `~/.local/share/icons/hicolor/512x512/apps/zeal.png`.
- Sets `Exec=` and `TryExec=` to the installed binary path so desktop launchers work even when `~/.local/bin` is not yet in the session `PATH`.
- **Upgrade:** Run `./install.sh` from a newer release tarball (or run `zeal update`). Stops a running daemon gracefully (fails cleanly if work is busy unless `--force` is passed) and atomically replaces the binary. **Preserves** `~/.config/zeal`, `~/.local/state/zeal`, and Secret Service keyring entries.
- **Uninstall:** Run `./uninstall.sh` (from the tarball or keep a copy). Removes only `~/.local/bin/zeal`, updater leftover files in the same folder, `~/.local/share/applications/zeal.desktop` and the icon. Preserves all config, sessions, and keyring entries.

### 2. Lightweight CLI / TUI Tarball (Per-User, No Root)

```bash
tar -xzf zeal-<version>-x86_64-unknown-linux-gnu-cli.tar.gz
cd zeal-<version>-x86_64-unknown-linux-gnu-cli
./install-cli.sh
```

- Installs only `~/.local/bin/zeal` (no `.desktop` file).
- **Upgrade:** Run `./install-cli.sh` from a newer `-cli` tarball. Preserves `~/.config/zeal`, `~/.local/state/zeal`, and keyring entries.
- **Uninstall:** Run `./uninstall.sh`.

### 3. Debian / Ubuntu Package (`.deb`)

```bash
sudo apt install ./zeal_<version>_amd64.deb
```

- Installs `/usr/bin/zeal`, `/usr/share/applications/zeal.desktop`, `/usr/share/icons/hicolor/512x512/apps/zeal.png`, and license/readme files under `/usr/share/doc/zeal/`.
- Declares runtime dependencies (including `libasound2t64 | libasound2`) and recommends `bubblewrap`, `git (>= 1:2.32)`, `libsecret-1-0`, and a Secret Service provider.
- **Upgrade:** Install the newer `.deb` with `sudo apt install ./zeal_<new-version>_amd64.deb`. (Because `/usr/bin/zeal` is root-owned, `zeal update` reports that the directory is not writable.)
- **Uninstall:** `sudo apt remove zeal` (leaves `~/.config/zeal`, `~/.local/state/zeal`, and keyring entries untouched).

### Removing Retained User Data (Optional)

```bash
zeal daemon stop
rm -rf ~/.config/zeal ~/.local/state/zeal
zeal auth clear-key anthropic   # repeat for openai, gemini if stored
```

## Live Desktop Verification vs. CI Smoke Tests

CI (`ubuntu-latest` in `.github/workflows/release.yml`) verifies:

- Release build (`--locked`) of both full desktop and lightweight `--no-default-features` binaries, plus `.deb` creation via `dpkg-deb`.
- Exact `--version` output for stable/nightly channels.
- `ldd` dynamic linkage (no missing shared libraries; zero GUI libraries in the lightweight binary) and max required `GLIBC_*` symbol printout.
- Headless execution (`env -u DISPLAY -u WAYLAND_DISPLAY zeal health --no-daemon`) in isolated temporary config/state directories.
- Lightweight `zeal gui` exits non-zero with empty stdout and an actionable stderr message.
- `SHA256SUMS.linux` format and checksum verification.
- Best-effort graphical startup check under `xvfb-run` (fails on missing `.so` or panic; warns if GPU/Vulkan surface initialization is unavailable on the headless runner).

Before declaring a desktop release fully verified on Linux, still test on a **physical desktop session** (both Wayland and X11):

- Launch **Zeal** from the application launcher (`zeal.desktop`) and verify GPU/Vulkan rendering, window resizing, DPI scaling, and font rendering.
- Verify Secret Service (`zeal auth set-key` / `zeal auth status`) persists across restarts.
- Verify `bwrap` sandboxing (`zeal health`) and turning on `read_only` / `network_allowlist` work with the host distribution's AppArmor configuration.
- Test upgrading an existing `~/.local/bin/zeal` install and confirm config, sessions, and keyring entries remain intact.
