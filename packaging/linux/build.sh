#!/usr/bin/env bash
# Builds and verifies Zeal Linux (x86_64-unknown-linux-gnu) release artifacts.
#
# Artifacts written to --out-dir (default: target/release-files):
#   - zeal-<version>-x86_64-unknown-linux-gnu          (full desktop binary)
#   - zeal-<version>-x86_64-unknown-linux-gnu.tar.gz   (desktop tarball)
#   - zeal-<version>-x86_64-unknown-linux-gnu-cli.tar.gz (lightweight CLI/TUI tarball)
#   - zeal_<version>_amd64.deb                         (optional Debian package)
#   - SHA256SUMS.linux                                 (standard sha256sum format)

set -euo pipefail

target="x86_64-unknown-linux-gnu"
script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd "$script_dir/../.." && pwd)"
target_dir="${CARGO_TARGET_DIR:-$repo_root/target}"
out_dir="$repo_root/target/release-files"

version=""
channel="${ZEAL_BUILD_CHANNEL:-stable}"
commit_sha="${ZEAL_BUILD_COMMIT:-}"
build_date="${ZEAL_BUILD_DATE:-}"
skip_cli=false
skip_deb=false
require_deb=false
verify_only=false

usage() {
  cat <<'EOF'
Usage: ./packaging/linux/build.sh --version <x.y.z> [options]

Options:
  --version <ver>      Expected workspace version (required)
  --channel <ch>       Build channel: stable or nightly (default: stable)
  --commit-sha <sha>   Commit SHA for nightly metadata (default: git HEAD short SHA)
  --build-date <date>  Build date yyyy-mm-dd for nightly metadata (default: UTC today)
  --out-dir <dir>      Output directory (default: target/release-files)
  --skip-cli           Skip building the lightweight --no-default-features CLI tarball
  --skip-deb           Skip building the .deb package
  --require-deb        Fail if dpkg-deb is unavailable instead of warning and skipping
  --verify-only        Verify existing artifacts without rebuilding
  -h, --help           Show this help message
EOF
}

die() {
  printf 'build.sh: %s\n' "$1" >&2
  exit 1
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --version)
      [[ $# -ge 2 ]] || die "--version requires a value"
      version="$2"
      shift 2
      ;;
    --channel)
      [[ $# -ge 2 ]] || die "--channel requires a value"
      channel="$2"
      shift 2
      ;;
    --commit-sha)
      [[ $# -ge 2 ]] || die "--commit-sha requires a value"
      commit_sha="$2"
      shift 2
      ;;
    --build-date)
      [[ $# -ge 2 ]] || die "--build-date requires a value"
      build_date="$2"
      shift 2
      ;;
    --out-dir)
      [[ $# -ge 2 ]] || die "--out-dir requires a value"
      out_dir="$2"
      shift 2
      ;;
    --skip-cli)
      skip_cli=true
      shift
      ;;
    --skip-deb)
      skip_deb=true
      shift
      ;;
    --require-deb)
      require_deb=true
      shift
      ;;
    --verify-only)
      verify_only=true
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

[[ -n "$version" ]] || die "--version is required"
channel="$(printf '%s' "$channel" | tr '[:upper:]' '[:lower:]')"
case "$channel" in
  stable|nightly) ;;
  *) die "invalid --channel '$channel'; expected 'stable' or 'nightly'" ;;
esac

if [[ "$skip_deb" == true && "$require_deb" == true ]]; then
  die "--skip-deb and --require-deb cannot be combined"
fi

command -v cargo >/dev/null 2>&1 || die "cargo is required"
command -v sha256sum >/dev/null 2>&1 || die "sha256sum is required"
command -v python3 >/dev/null 2>&1 || die "python3 is required"

cd "$repo_root"

# Validate version against zeal-cli in the workspace metadata.
actual_version="$(cargo metadata --format-version 1 --no-deps | python3 -c '
import json, sys
data = json.load(sys.stdin)
for pkg in data.get("packages", []):
    if pkg.get("name") == "zeal-cli":
        print(pkg.get("version", ""))
        break
')"
if [[ "$version" != "$actual_version" ]]; then
  die "workspace version is '$actual_version', not '$version'"
fi

if [[ "$channel" == "nightly" ]]; then
  if [[ -z "$commit_sha" ]]; then
    commit_sha="$(git rev-parse --short=7 HEAD 2>/dev/null || printf 'unknown')"
  fi
  if [[ -z "$build_date" ]]; then
    build_date="$(date -u +%F)"
  fi
  if [[ ! "$build_date" =~ ^[0-9]{4}-[0-9]{2}-[0-9]{2}$ ]]; then
    die "invalid --build-date '$build_date'; expected yyyy-mm-dd"
  fi
fi

desktop_name="zeal-${version}-${target}"
desktop_bin="${out_dir}/${desktop_name}"
desktop_tar="${out_dir}/${desktop_name}.tar.gz"
cli_name="${desktop_name}-cli"
cli_tar="${out_dir}/${cli_name}.tar.gz"
deb_name="zeal_${version}_amd64.deb"
deb_path="${out_dir}/${deb_name}"
sums_path="${out_dir}/SHA256SUMS.linux"

assert_reported_version() {
  local bin_path="$1"
  local reported
  reported="$("$bin_path" --version | tr -d '\r')"
  if [[ "$channel" == "nightly" ]]; then
    local escaped_ver
    escaped_ver="$(printf '%s' "$version" | sed 's/[.[*^$()+?{|\\]/\\&/g')"
    if [[ ! "$reported" =~ ^zeal\ ${escaped_ver}\ \(nightly\ [A-Za-z0-9._-]+\ [0-9]{4}-[0-9]{2}-[0-9]{2}\)$ ]]; then
      die "nightly binary reports '$reported' (expected 'zeal ${version} (nightly <sha> <yyyy-mm-dd>)')"
    fi
  else
    if [[ "$reported" != "zeal ${version}" ]]; then
      die "stable binary reports '$reported' (expected 'zeal ${version}')"
    fi
  fi
}

print_glibc_requirement() {
  local bin_path="$1"
  if command -v objdump >/dev/null 2>&1; then
    local max_glibc
    max_glibc="$(objdump -T "$bin_path" 2>/dev/null \
      | grep -oE 'GLIBC_[0-9]+\.[0-9]+(\.[0-9]+)?' \
      | sort -Vu \
      | tail -n 1 || true)"
    if [[ -n "$max_glibc" ]]; then
      printf 'Max required glibc symbol (%s): %s\n' "$(basename "$bin_path")" "$max_glibc"
    fi
  fi
}

check_ldd() {
  local bin_path="$1"
  local forbid_gui="${2:-false}"
  if ! command -v ldd >/dev/null 2>&1; then
    printf 'build.sh: warning: ldd not found; skipping dynamic library check\n' >&2
    return 0
  fi
  local ldd_out
  ldd_out="$(ldd "$bin_path" 2>&1 || true)"
  if printf '%s\n' "$ldd_out" | grep -q 'not found'; then
    printf '%s\n' "$ldd_out" >&2
    die "missing shared libraries detected for $bin_path"
  fi
  if [[ "$forbid_gui" == true ]]; then
    if printf '%s\n' "$ldd_out" | grep -Eqi 'lib(vulkan|wayland|xcb|X11|xkbcommon)'; then
      printf '%s\n' "$ldd_out" >&2
      die "lightweight CLI binary unexpectedly links GUI libraries"
    fi
  fi
  print_glibc_requirement "$bin_path"
}

verify_checksums_file() {
  [[ -f "$sums_path" ]] || die "SHA256SUMS.linux not found: $sums_path"
  local count=0
  local has_desktop=false
  local line
  while IFS= read -r line || [[ -n "$line" ]]; do
    [[ -n "$line" ]] || continue
    if [[ ! "$line" =~ ^[0-9a-f]{64}\ \ ([^/\\]+)$ ]]; then
      die "invalid SHA256SUMS.linux line: $line"
    fi
    local fname="${BASH_REMATCH[1]}"
    if [[ "$fname" == *".."* ]]; then
      die "unsafe filename in SHA256SUMS.linux: $fname"
    fi
    if [[ "$fname" == "$desktop_name" ]]; then
      has_desktop=true
    fi
    count=$((count + 1))
  done < "$sums_path"
  [[ "$count" -gt 0 ]] || die "SHA256SUMS.linux is empty"
  [[ "$has_desktop" == true ]] || die "SHA256SUMS.linux does not list $desktop_name"
  (cd "$out_dir" && sha256sum -c "$(basename "$sums_path")")
}

verify_artifacts() {
  [[ -f "$desktop_bin" && -x "$desktop_bin" ]] || die "desktop binary missing or not executable: $desktop_bin"
  assert_reported_version "$desktop_bin"
  check_ldd "$desktop_bin" false

  local tmp_dir
  tmp_dir="$(mktemp -d)"
  # Expand tmp_dir eagerly so RETURN trap stays safe under set -u.
  # shellcheck disable=SC2064
  trap "rm -rf -- '$tmp_dir'" RETURN

  local cfg="$tmp_dir/config"
  local st="$tmp_dir/state"
  mkdir -p "$cfg" "$st"

  env -u DISPLAY -u WAYLAND_DISPLAY \
    ZEAL_CONFIG_DIR="$cfg" \
    ZEAL_STATE_DIR="$st" \
    ZEAL_IPC_ENDPOINT="$st/daemon.sock" \
    "$desktop_bin" --help >/dev/null

  env -u DISPLAY -u WAYLAND_DISPLAY \
    ZEAL_CONFIG_DIR="$cfg" \
    ZEAL_STATE_DIR="$st" \
    ZEAL_IPC_ENDPOINT="$st/daemon.sock" \
    "$desktop_bin" health --no-daemon >/dev/null

  if [[ -f "$desktop_tar" ]]; then
    local tar_listing
    tar_listing="$(tar -tzf "$desktop_tar")"
    local required
    for required in zeal zeal.desktop zeal.png install.sh uninstall.sh LICENSE-APACHE LICENSE-MIT README-LINUX.txt; do
      if ! printf '%s\n' "$tar_listing" | grep -qx "${desktop_name}/${required}"; then
        die "desktop tarball missing ${desktop_name}/${required}"
      fi
    done
  fi

  if [[ -f "$cli_tar" ]]; then
    tar -xzf "$cli_tar" -C "$tmp_dir"
    local cli_bin="$tmp_dir/$cli_name/zeal"
    [[ -f "$cli_bin" && -x "$cli_bin" ]] || die "CLI binary missing inside $cli_tar"
    assert_reported_version "$cli_bin"
    check_ldd "$cli_bin" true

    env -u DISPLAY -u WAYLAND_DISPLAY \
      ZEAL_CONFIG_DIR="$cfg" \
      ZEAL_STATE_DIR="$st" \
      ZEAL_IPC_ENDPOINT="$st/daemon.sock" \
      "$cli_bin" health --no-daemon >/dev/null

    local gui_out="$tmp_dir/gui.stdout"
    local gui_err="$tmp_dir/gui.stderr"
    if env -u DISPLAY -u WAYLAND_DISPLAY \
      ZEAL_CONFIG_DIR="$cfg" \
      ZEAL_STATE_DIR="$st" \
      ZEAL_IPC_ENDPOINT="$st/daemon.sock" \
      "$cli_bin" gui >"$gui_out" 2>"$gui_err"; then
      die "lightweight CLI binary unexpectedly succeeded on 'zeal gui'"
    fi
    if [[ -s "$gui_out" ]]; then
      die "lightweight CLI 'zeal gui' wrote unexpected output to stdout"
    fi
    if ! grep -q 'without desktop GUI support' "$gui_err"; then
      cat "$gui_err" >&2
      die "lightweight CLI 'zeal gui' stderr missing expected message"
    fi
  fi

  verify_checksums_file
  rm -rf "$tmp_dir"
  trap - RETURN
  printf 'Verified Linux artifacts in %s (%s)\n' "$out_dir" "$channel"
}

if [[ "$verify_only" == true ]]; then
  verify_artifacts
  exit 0
fi

mkdir -p "$out_dir"

# Clean only prior Linux artifacts for this target so shared directories keep Windows/macOS files.
rm -f "$out_dir"/zeal-*-"${target}" \
      "$out_dir"/zeal-*-"${target}".tar.gz \
      "$out_dir"/zeal-*-"${target}"-cli.tar.gz \
      "$out_dir"/zeal_*_amd64.deb \
      "$sums_path"

stage_root="$(mktemp -d)"
cleanup() {
  rm -rf "$stage_root"
}
trap cleanup EXIT

cargo_jobs_args=()
if [[ -n "${CARGO_BUILD_JOBS:-}" ]]; then
  cargo_jobs_args+=(--jobs "$CARGO_BUILD_JOBS")
fi

# Build full desktop binary first (before CLI build reuses target/<triple>/release/zeal).
(
  if [[ "$channel" == "nightly" ]]; then
    export ZEAL_BUILD_CHANNEL="nightly"
    export ZEAL_BUILD_COMMIT="$commit_sha"
    export ZEAL_BUILD_DATE="$build_date"
  else
    export ZEAL_BUILD_CHANNEL="stable"
    unset ZEAL_BUILD_COMMIT ZEAL_BUILD_DATE
  fi
  cargo build --release --locked -p zeal-cli --target "$target" "${cargo_jobs_args[@]}"
)

cp "$target_dir/$target/release/zeal" "$desktop_bin"
chmod 0755 "$desktop_bin"
assert_reported_version "$desktop_bin"

# Assemble full desktop tarball.
desktop_stage="$stage_root/$desktop_name"
mkdir -p "$desktop_stage"
cp "$desktop_bin" "$desktop_stage/zeal"
cp "$script_dir/zeal.desktop" "$desktop_stage/zeal.desktop"
cp "$repo_root/assets/brand/zeal-icon-512.png" "$desktop_stage/zeal.png"
cp "$script_dir/install.sh" "$desktop_stage/install.sh"
cp "$script_dir/uninstall.sh" "$desktop_stage/uninstall.sh"
cp "$repo_root/LICENSE-APACHE" "$desktop_stage/LICENSE-APACHE"
cp "$repo_root/LICENSE-MIT" "$desktop_stage/LICENSE-MIT"
cp "$script_dir/README-LINUX.txt" "$desktop_stage/README-LINUX.txt"
chmod 0755 "$desktop_stage/zeal" "$desktop_stage/install.sh" "$desktop_stage/uninstall.sh"
chmod 0644 "$desktop_stage/zeal.desktop" "$desktop_stage/zeal.png" "$desktop_stage/LICENSE-APACHE" "$desktop_stage/LICENSE-MIT" "$desktop_stage/README-LINUX.txt"
tar -C "$stage_root" -czf "$desktop_tar" "$desktop_name"

sum_files=("$desktop_name" "${desktop_name}.tar.gz")

# Optional lightweight --no-default-features CLI/TUI binary and tarball.
if [[ "$skip_cli" == false ]]; then
  tree_output="$(cargo tree -p zeal-cli --no-default-features --locked -e normal --prefix none)"
  if printf '%s\n' "$tree_output" | grep -Eq '^(zeal-gui|gpui) v'; then
    die "lightweight zeal-cli dependency graph unexpectedly includes zeal-gui or gpui"
  fi
  (
    if [[ "$channel" == "nightly" ]]; then
      export ZEAL_BUILD_CHANNEL="nightly"
      export ZEAL_BUILD_COMMIT="$commit_sha"
      export ZEAL_BUILD_DATE="$build_date"
    else
      export ZEAL_BUILD_CHANNEL="stable"
      unset ZEAL_BUILD_COMMIT ZEAL_BUILD_DATE
    fi
    cargo build --release --locked -p zeal-cli --no-default-features --target "$target" "${cargo_jobs_args[@]}"
  )

  cli_stage="$stage_root/$cli_name"
  mkdir -p "$cli_stage"
  cp "$target_dir/$target/release/zeal" "$cli_stage/zeal"
  cp "$script_dir/install-cli.sh" "$cli_stage/install-cli.sh"
  cp "$script_dir/uninstall.sh" "$cli_stage/uninstall.sh"
  cp "$repo_root/LICENSE-APACHE" "$cli_stage/LICENSE-APACHE"
  cp "$repo_root/LICENSE-MIT" "$cli_stage/LICENSE-MIT"
  cp "$script_dir/README-LINUX.txt" "$cli_stage/README-LINUX.txt"
  chmod 0755 "$cli_stage/zeal" "$cli_stage/install-cli.sh" "$cli_stage/uninstall.sh"
  chmod 0644 "$cli_stage/LICENSE-APACHE" "$cli_stage/LICENSE-MIT" "$cli_stage/README-LINUX.txt"
  assert_reported_version "$cli_stage/zeal"
  tar -C "$stage_root" -czf "$cli_tar" "$cli_name"
  sum_files+=("${cli_name}.tar.gz")
fi

# Optional Debian package (.deb).
if [[ "$skip_deb" == false ]]; then
  if command -v dpkg-deb >/dev/null 2>&1; then
    deb_stage="$stage_root/deb"
    mkdir -p "$deb_stage/DEBIAN" \
             "$deb_stage/usr/bin" \
             "$deb_stage/usr/share/applications" \
             "$deb_stage/usr/share/icons/hicolor/512x512/apps" \
             "$deb_stage/usr/share/doc/zeal"
    cp "$desktop_bin" "$deb_stage/usr/bin/zeal"
    cp "$script_dir/zeal.desktop" "$deb_stage/usr/share/applications/zeal.desktop"
    cp "$repo_root/assets/brand/zeal-icon-512.png" "$deb_stage/usr/share/icons/hicolor/512x512/apps/zeal.png"
    cp "$repo_root/LICENSE-APACHE" "$deb_stage/usr/share/doc/zeal/LICENSE-APACHE"
    cp "$repo_root/LICENSE-MIT" "$deb_stage/usr/share/doc/zeal/LICENSE-MIT"
    cp "$script_dir/README-LINUX.txt" "$deb_stage/usr/share/doc/zeal/README-LINUX.txt"
    chmod 0755 "$deb_stage/usr/bin/zeal"
    chmod 0644 "$deb_stage/usr/share/applications/zeal.desktop" \
               "$deb_stage/usr/share/icons/hicolor/512x512/apps/zeal.png" \
               "$deb_stage/usr/share/doc/zeal/LICENSE-APACHE" \
               "$deb_stage/usr/share/doc/zeal/LICENSE-MIT" \
               "$deb_stage/usr/share/doc/zeal/README-LINUX.txt"

    deb_version="${version//-/\~}"
    installed_kb="$(du -sk "$deb_stage/usr" | awk '{print $1}')"
    cat > "$deb_stage/DEBIAN/control" <<EOF
Package: zeal
Version: ${deb_version}
Section: devel
Priority: optional
Architecture: amd64
Maintainer: Zeal contributors <https://github.com/P541M/zeal>
Homepage: https://github.com/P541M/zeal
Installed-Size: ${installed_kb}
Depends: libc6, libgcc-s1, libstdc++6, libdbus-1-3, libasound2t64 | libasound2, libfontconfig1, libwayland-client0, libxkbcommon0, libxkbcommon-x11-0, libxcb1, libxcb-xkb1, libxcb-shape0, libxcb-xfixes0, libvulkan1
Recommends: bubblewrap, git (>= 1:2.32), gnome-keyring | kwalletd6 | kwalletd5 | keepassxc, libsecret-1-0
Description: Local-first AI coding assistant workspace
 Zeal provides a native desktop app, terminal UI, and scriptable CLI
 backed by a local session engine with permissions and checkpoints.
EOF
    chmod 0644 "$deb_stage/DEBIAN/control"
    dpkg-deb --root-owner-group --build "$deb_stage" "$deb_path"
    sum_files+=("$deb_name")
  elif [[ "$require_deb" == true ]]; then
    die "dpkg-deb not found and --require-deb was specified"
  else
    printf 'build.sh: warning: dpkg-deb not found; skipping %s\n' "$deb_name" >&2
  fi
fi

(cd "$out_dir" && sha256sum "${sum_files[@]}" > "$sums_path")

for fname in "${sum_files[@]}" "SHA256SUMS.linux"; do
  fpath="$out_dir/$fname"
  size_bytes="$(wc -c < "$fpath" | tr -d ' ')"
  printf '%s  %s bytes\n' "$fname" "$size_bytes"
done
