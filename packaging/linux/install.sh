#!/usr/bin/env bash
# Per-user installer for the Zeal Linux desktop tarball (no root required).
#
# Installs:
#   ~/.local/bin/zeal
#   ~/.local/share/applications/zeal.desktop
#   ~/.local/share/icons/hicolor/512x512/apps/zeal.png
#
# Upgrades replace the binary atomically while preserving ~/.config/zeal,
# ~/.local/state/zeal, and Secret Service keyring entries.

set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
bin_dir="${XDG_BIN_HOME:-$HOME/.local/bin}"
desktop_dir="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
source_bin="$script_dir/zeal"
source_desktop="$script_dir/zeal.desktop"
force_stop=false

usage() {
  cat <<'EOF'
Usage: ./install.sh [options]

Options:
  --bin-dir <dir>      Install binary into <dir> (default: ~/.local/bin)
  --desktop-dir <dir>  Install desktop entry into <dir> (default: ~/.local/share/applications)
  --source <path>      Path to the zeal binary to install (default: ./zeal)
  --force              Pass --force when stopping a busy zeal daemon
  -h, --help           Show this help message
EOF
}

die() {
  printf 'install.sh: %s\n' "$1" >&2
  exit 1
}

reject_control_chars() {
  local flag="$1"
  local value="$2"
  if [[ "$value" == *[[:cntrl:]]* ]]; then
    die "$flag must not contain newlines or control characters"
  fi
}

desktop_quote_exec() {
  local value="$1"
  # Escape literal '%' as '%%' per freedesktop Desktop Entry Spec.
  value="${value//%/%%}"
  if [[ "$value" == *[[:space:]\"\'\`\$\\\;\>\<\~\|\&\*\?\#\(\)%]* ]]; then
    value="${value//\\/\\\\}"
    value="${value//\"/\\\"}"
    value="${value//\$/\\\$}"
    value="${value//\`/\\\`}"
    printf '"%s"' "$value"
  else
    printf '%s' "$value"
  fi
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
    --source)
      [[ $# -ge 2 ]] || die "--source requires a value"
      source_bin="$2"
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

reject_control_chars "--bin-dir" "$bin_dir"
reject_control_chars "--desktop-dir" "$desktop_dir"
reject_control_chars "--source" "$source_bin"

[[ -f "$source_bin" ]] || die "source binary not found: $source_bin"
[[ -f "$source_desktop" ]] || die "desktop entry not found: $source_desktop"

mkdir -p "$bin_dir" "$desktop_dir"
[[ -w "$bin_dir" ]] || die "binary directory is not writable: $bin_dir"
[[ -w "$desktop_dir" ]] || die "desktop directory is not writable: $desktop_dir"

dest_bin="$bin_dir/zeal"
dest_desktop="$desktop_dir/zeal.desktop"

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
    printf 'install.sh: warning: daemon stop returned %d: %s\n' "$stop_status" "$stop_output" >&2
  fi
fi

tmp_bin="$(mktemp "$bin_dir/.zeal-install.XXXXXX")"
cleanup() {
  rm -f "$tmp_bin"
}
trap cleanup EXIT

cp "$source_bin" "$tmp_bin"
chmod 0755 "$tmp_bin"
mv -f "$tmp_bin" "$dest_bin"
trap - EXIT

exec_target="$(desktop_quote_exec "$dest_bin")"
tmp_desktop="$(mktemp "$desktop_dir/.zeal-desktop.XXXXXX")"
cleanup_desktop() {
  rm -f "$tmp_desktop"
}
trap cleanup_desktop EXIT

while IFS= read -r line || [[ -n "$line" ]]; do
  case "$line" in
    Exec=*)
      printf 'Exec=%s gui --launcher\n' "$exec_target"
      ;;
    TryExec=*)
      printf 'TryExec=%s\n' "$dest_bin"
      ;;
    *)
      printf '%s\n' "$line"
      ;;
  esac
done < "$source_desktop" > "$tmp_desktop"

chmod 0644 "$tmp_desktop"
mv -f "$tmp_desktop" "$dest_desktop"
trap - EXIT

# The icon theme sits beside the applications directory, so --desktop-dir moves both.
if [[ -f "$script_dir/zeal.png" ]]; then
  icon_dir="$(dirname "$desktop_dir")/icons/hicolor/512x512/apps"
  mkdir -p "$icon_dir"
  cp "$script_dir/zeal.png" "$icon_dir/zeal.png"
  chmod 0644 "$icon_dir/zeal.png"
  printf 'Installed icon to %s\n' "$icon_dir/zeal.png"
fi

if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database "$desktop_dir" >/dev/null 2>&1 || true
fi

printf 'Installed Zeal binary to %s\n' "$dest_bin"
printf 'Installed desktop entry to %s\n' "$dest_desktop"
printf 'Config (~/.config/zeal), state (~/.local/state/zeal), and Secret Service keyring entries were preserved.\n'

case ":$PATH:" in
  *":$bin_dir:"*) ;;
  *)
    printf '\nNote: %s is not currently in your PATH.\n' "$bin_dir"
    printf 'Add this line to your shell profile (~/.profile or ~/.bashrc):\n'
    printf '  export PATH="%s:$PATH"\n' "$bin_dir"
    ;;
esac
