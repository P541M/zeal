Zeal for Linux (x86_64)
========================

Quick Install (Per-User, No Root Required)
------------------------------------------
Desktop tarball (zeal-<version>-x86_64-unknown-linux-gnu.tar.gz):
  ./install.sh

Lightweight CLI/TUI tarball (zeal-<version>-x86_64-unknown-linux-gnu-cli.tar.gz):
  ./install-cli.sh

Both install to ~/.local/bin/zeal (desktop also installs
~/.local/share/applications/zeal.desktop and the Zeal icon) and preserve ~/.config/zeal,
~/.local/state/zeal, and Secret Service keyring entries on upgrade.

Uninstall:
  ./uninstall.sh

Verify Integrity
----------------
Compare the downloaded files with SHA256SUMS before installing:
  sha256sum -c --ignore-missing SHA256SUMS

Runtime Dependencies
--------------------
Full desktop build:
  - glibc (built on Ubuntu runner; check distro baseline in docs/LINUX_DISTRIBUTION.md)
  - libdbus-1-3, libasound2t64 | libasound2, libfontconfig1
  - libwayland-client0, libxkbcommon0, libxkbcommon-x11-0
  - libxcb1, libxcb-xkb1, libxcb-shape0, libxcb-xfixes0
  - libvulkan1 (plus a working Vulkan driver for GPU rendering)

Lightweight CLI/TUI build:
  - No X11, Wayland, Vulkan, or GPUI dependencies required.

Recommended tools:
  - git >= 2.32 (required for shadow checkpoints and worktrees)
  - bubblewrap (bwrap) for Linux filesystem and network sandboxing
  - Secret Service provider (gnome-keyring, kwallet, or keepassxc) for OS keyring storage

For headless Secret Service setup, Ubuntu 23.10+/24.04 AppArmor user-namespace
notes for bwrap, .deb installation, and troubleshooting, see:
  https://github.com/P541M/zeal/blob/main/docs/LINUX_DISTRIBUTION.md
