#!/usr/bin/env bash
# Installs or removes a `zeal` CLI symlink on macOS.
#
# Usage:
#   ./packaging/macos/install-cli.sh [options]
#
# Options:
#   --source <path>       Path to the zeal binary (default: /Applications/Zeal.app/Contents/MacOS/zeal-bin)
#   --install-dir <dir>   Target bin directory (default: /opt/homebrew/bin, /usr/local/bin, or ~/.local/bin)
#   --force               Replace an existing zeal symlink or file at the destination
#   --uninstall           Remove the zeal symlink from --install-dir
#   -h, --help            Show this help message
#
# Note: For DMG / .app upgrades, replace /Applications/Zeal.app (or run
# `brew upgrade --cask zeal` for Homebrew installs) rather than `zeal update`,
# which would invalidate the signed .app bundle signature.

set -euo pipefail

SOURCE=""
INSTALL_DIR=""
FORCE=false
UNINSTALL=false

die() {
  printf 'install-cli.sh: error: %s\n' "$*" >&2
  exit 1
}

usage() {
  sed -n '2,15p' "$0" | sed 's/^# \{0,1\}//'
}

pick_default_install_dir() {
  if [[ -d /opt/homebrew/bin && -w /opt/homebrew/bin ]]; then
    printf '/opt/homebrew/bin'
  elif [[ -d /usr/local/bin && -w /usr/local/bin ]]; then
    printf '/usr/local/bin'
  else
    printf '%s/.local/bin' "$HOME"
  fi
}

pick_default_source() {
  if [[ -x /Applications/Zeal.app/Contents/MacOS/zeal-bin ]]; then
    printf '/Applications/Zeal.app/Contents/MacOS/zeal-bin'
  elif [[ -x /Applications/Zeal.app/Contents/MacOS/zeal ]]; then
    printf '/Applications/Zeal.app/Contents/MacOS/zeal'
  elif [[ -x "$HOME/Applications/Zeal.app/Contents/MacOS/zeal-bin" ]]; then
    printf '%s/Applications/Zeal.app/Contents/MacOS/zeal-bin' "$HOME"
  else
    printf '/Applications/Zeal.app/Contents/MacOS/zeal-bin'
  fi
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --source)
      [[ $# -ge 2 ]] || die "--source requires a value"
      SOURCE="$2"
      shift 2
      ;;
    --install-dir)
      [[ $# -ge 2 ]] || die "--install-dir requires a value"
      INSTALL_DIR="$2"
      shift 2
      ;;
    --force)
      FORCE=true
      shift
      ;;
    --uninstall)
      UNINSTALL=true
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      die "unknown option: $1"
      ;;
  esac
done

if [[ -z "$INSTALL_DIR" ]]; then
  INSTALL_DIR="$(pick_default_install_dir)"
fi
LINK_PATH="$INSTALL_DIR/zeal"

if [[ "$UNINSTALL" == "true" ]]; then
  if [[ -L "$LINK_PATH" ]]; then
    rm -f "$LINK_PATH"
    printf 'Removed symlink %s\n' "$LINK_PATH"
  elif [[ -e "$LINK_PATH" ]]; then
    die "refusing to remove non-symlink $LINK_PATH; remove it manually if intended"
  else
    printf 'No symlink found at %s\n' "$LINK_PATH"
  fi
  exit 0
fi

if [[ -z "$SOURCE" ]]; then
  SOURCE="$(pick_default_source)"
fi
[[ -x "$SOURCE" ]] || die "source binary not found or not executable: $SOURCE"

mkdir -p "$INSTALL_DIR"
if [[ -e "$LINK_PATH" || -L "$LINK_PATH" ]]; then
  if [[ "$FORCE" != "true" && ! -L "$LINK_PATH" ]]; then
    die "$LINK_PATH exists and is not a symlink; re-run with --force to replace it"
  fi
  rm -f "$LINK_PATH"
fi

ln -s "$SOURCE" "$LINK_PATH"
printf 'Installed %s -> %s\n' "$LINK_PATH" "$SOURCE"

case ":${PATH}:" in
  *":${INSTALL_DIR}:"*) ;;
  *)
    printf '\nAdd %s to your PATH, for example in ~/.zshrc:\n  export PATH="%s:$PATH"\n' "$INSTALL_DIR" "$INSTALL_DIR"
    ;;
esac
