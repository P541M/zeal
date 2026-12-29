#!/usr/bin/env bash
# Per-user installer for the lightweight Zeal Linux CLI/TUI tarball (no root required).
#
# Installs:
#   ~/.local/bin/zeal
#
# Upgrades replace the binary atomically while preserving ~/.config/zeal,
# ~/.local/state/zeal, and Secret Service keyring entries.

set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
bin_dir="${XDG_BIN_HOME:-$HOME/.local/bin}"
source_bin="$script_dir/zeal"
force_stop=false

usage() {
  cat <<'EOF'
Usage: ./install-cli.sh [options]

Options:
  --bin-dir <dir>  Install binary into <dir> (default: ~/.local/bin)
  --source <path>  Path to the zeal binary to install (default: ./zeal)
  --force          Pass --force when stopping a busy zeal daemon
  -h, --help       Show this help message
EOF
}

die() {
  printf 'install-cli.sh: %s\n' "$1" >&2
  exit 1
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --bin-dir)
      [[ $# -ge 2 ]] || die "--bin-dir requires a value"
      bin_dir="$2"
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

[[ -f "$source_bin" ]] || die "source binary not found: $source_bin"

mkdir -p "$bin_dir"
[[ -w "$bin_dir" ]] || die "binary directory is not writable: $bin_dir"

dest_bin="$bin_dir/zeal"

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
    printf 'install-cli.sh: warning: daemon stop returned %d: %s\n' "$stop_status" "$stop_output" >&2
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

printf 'Installed Zeal CLI/TUI binary to %s\n' "$dest_bin"
printf 'Config (~/.config/zeal), state (~/.local/state/zeal), and Secret Service keyring entries were preserved.\n'

case ":$PATH:" in
  *":$bin_dir:"*) ;;
  *)
    printf '\nNote: %s is not currently in your PATH.\n' "$bin_dir"
    printf 'Add this line to your shell profile (~/.profile or ~/.bashrc):\n'
    printf '  export PATH="%s:$PATH"\n' "$bin_dir"
    ;;
esac
