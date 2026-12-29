#!/usr/bin/env bash
# Per-user uninstaller for Zeal on Linux.
#
# Removes only the installed binary, updater leftovers in the same directory,
# and the desktop entry. Preserves ~/.config/zeal, ~/.local/state/zeal, and
# Secret Service keyring entries.

set -euo pipefail

bin_dir="${XDG_BIN_HOME:-$HOME/.local/bin}"
desktop_dir="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
force_stop=false

usage() {
  cat <<'EOF'
Usage: ./uninstall.sh [options]

Options:
  --bin-dir <dir>      Directory containing zeal binary (default: ~/.local/bin)
  --desktop-dir <dir>  Directory containing zeal.desktop (default: ~/.local/share/applications)
  --force              Pass --force when stopping a busy zeal daemon
  -h, --help           Show this help message
EOF
}

die() {
  printf 'uninstall.sh: %s\n' "$1" >&2
  exit 1
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --bin-dir)
      [[ $# -ge 2 ]] || die "--bin-dir requires a value"
      bin_dir="$2"
      shift 2
      ;;
    --desktop-dir)
      [[ $# -ge 2 ]] || die "--desktop-dir requires a value"
      desktop_dir="$2"
      shift 2
      ;;
    --force)
      force_stop=true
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

dest_bin="$bin_dir/zeal"
dest_desktop="$desktop_dir/zeal.desktop"
dest_icon="$(dirname "$desktop_dir")/icons/hicolor/512x512/apps/zeal.png"

if [[ -x "$dest_bin" ]]; then
  stop_args=(daemon stop)
  if [[ "$force_stop" == true ]]; then
    stop_args+=(--force)
  fi
  stop_status=0
  stop_output="$("$dest_bin" "${stop_args[@]}" 2>&1)" || stop_status=$?
  if [[ "$stop_status" -ne 0 ]]; then
    if [[ "$stop_status" -eq 3 ]]; then
      die "Zeal daemon is busy with active work. Stop it with '$dest_bin daemon stop --force' or re-run with --force."
    fi
    printf 'uninstall.sh: warning: daemon stop returned %d: %s\n' "$stop_status" "$stop_output" >&2
  fi
fi

removed_any=false
if [[ -e "$dest_bin" || -L "$dest_bin" ]]; then
  rm -f "$dest_bin"
  printf 'Removed %s\n' "$dest_bin"
  removed_any=true
fi

# Clean up updater leftovers alongside the binary.
if [[ -d "$bin_dir" ]]; then
  shopt -s nullglob
  for leftover in "$bin_dir"/zeal.old-* "$bin_dir"/.zeal-update-*.tmp "$bin_dir"/zeal-update.lock; do
    rm -f "$leftover"
    printf 'Removed %s\n' "$leftover"
    removed_any=true
  done
  shopt -u nullglob
fi

if [[ -e "$dest_icon" || -L "$dest_icon" ]]; then
  rm -f "$dest_icon"
  printf 'Removed %s\n' "$dest_icon"
  removed_any=true
fi

if [[ -e "$dest_desktop" || -L "$dest_desktop" ]]; then
  rm -f "$dest_desktop"
  printf 'Removed %s\n' "$dest_desktop"
  removed_any=true
  if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$desktop_dir" >/dev/null 2>&1 || true
  fi
fi

if [[ "$removed_any" == false ]]; then
  printf 'No Zeal files were found in %s or %s.\n' "$bin_dir" "$desktop_dir"
fi

printf '\nPreserved user data:\n'
printf '  - Configuration: %s/zeal\n' "${XDG_CONFIG_HOME:-$HOME/.config}"
printf '  - Sessions/state: %s/zeal\n' "${XDG_STATE_HOME:-$HOME/.local/state}"
printf '  - API keys: Secret Service keyring entries under service "zeal"\n'
printf '\nTo delete retained data manually, remove those directories and clear keys with:\n'
printf '  zeal auth clear-key anthropic|openai|gemini\n'
