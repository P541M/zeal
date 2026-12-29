#!/usr/bin/env bash
# Builds, optionally signs/notarizes, and verifies Zeal macOS release artifacts.
#
# Primary target: Apple Silicon (aarch64-apple-darwin).
#
# Usage:
#   ./packaging/macos/build.sh --version <x.y.z> [options]
#
# Options:
#   --version <ver>       Workspace semver version (required, verified via cargo metadata)
#   --channel <ch>        stable (default) or nightly
#   --commit-sha <sha>    Commit SHA for nightly metadata (default: git short SHA)
#   --build-date <date>   UTC YYYY-MM-DD build date for nightly metadata (default: today)
#   --target <triple>     Rust target triple (default: aarch64-apple-darwin)
#   --out-dir <dir>       Output directory (default: target/release-files)
#   --require-signing     Fail closed if any signing/notarization credential is missing
#   --skip-dmg            Do not create Zeal-<version>-<target>.dmg
#   --skip-cli-archive    Do not build the lightweight --no-default-features CLI tarball
#   --clean-app-dir       Remove unpacked Zeal.app after producing .dmg and .app.zip
#   --sign-only           Verify checksums, sign/notarize prebuilt artifacts (no Cargo build)
#   --verify-only         Verify bundle metadata, --version, CLI tarball, health, IPC perms, and sums
#   -h, --help            Show this help message
#
# Signing / notarization environment variables (all 6 required together when signing):
#   APPLE_CERTIFICATE_P12       Base64-encoded Developer ID Application .p12 certificate
#   APPLE_CERTIFICATE_PASSWORD  Password for the .p12 certificate
#   APPLE_SIGNING_IDENTITY      Exact codesign identity (e.g. "Developer ID Application: ...")
#   APPLE_NOTARY_KEY_ID         App Store Connect API Key ID
#   APPLE_NOTARY_ISSUER_ID      App Store Connect Issuer ID (UUID)
#   APPLE_NOTARY_PRIVATE_KEY    App Store Connect .p8 private key (PEM text or base64)

set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd -- "$SCRIPT_DIR/../.." && pwd)"
PLIST_TEMPLATE="$SCRIPT_DIR/Info.plist.template"
ENTITLEMENTS="$SCRIPT_DIR/entitlements.plist"
SUMS_FILE="SHA256SUMS.macos"
SIGNING_STATUS_FILE="macos-signing-status.txt"

VERSION=""
CHANNEL="stable"
COMMIT_SHA=""
BUILD_DATE=""
TARGET="aarch64-apple-darwin"
OUT_DIR=""
REQUIRE_SIGNING="${REQUIRE_MACOS_SIGNING:-false}"
SKIP_DMG=false
SKIP_CLI_ARCHIVE=false
CLEAN_APP_DIR=false
SIGN_ONLY=false
VERIFY_ONLY=false

TMP_DIR=""
TMP_KEYCHAIN=""
ORIG_KEYCHAINS=()

die() {
  printf 'build.sh: error: %s\n' "$*" >&2
  exit 1
}

log() {
  printf 'build.sh: %s\n' "$*"
}

usage() {
  sed -n '2,32p' "$0" | sed 's/^# \{0,1\}//'
}

cleanup() {
  local exit_code=$?
  if [[ -n "$TMP_KEYCHAIN" ]]; then
    if [[ ${#ORIG_KEYCHAINS[@]} -gt 0 ]]; then
      security list-keychains -d user -s "${ORIG_KEYCHAINS[@]}" >/dev/null 2>&1 || true
    fi
    security delete-keychain "$TMP_KEYCHAIN" >/dev/null 2>&1 || true
    TMP_KEYCHAIN=""
  fi
  if [[ -n "$TMP_DIR" && -d "$TMP_DIR" ]]; then
    rm -rf "$TMP_DIR"
    TMP_DIR=""
  fi
  exit "$exit_code"
}
trap cleanup EXIT

ensure_tmp_dir() {
  if [[ -z "$TMP_DIR" ]]; then
    umask 077
    TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/zeal-macos-build.XXXXXX")"
  fi
}

sha256_file() {
  local file="$1"
  if command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$file" | awk '{print tolower($1)}'
  elif command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$file" | awk '{print tolower($1)}'
  else
    die "neither shasum nor sha256sum is available"
  fi
}

write_signing_status() {
  local dir="$1"
  local signed="$2"
  local notarized="$3"
  printf 'signed=%s\nnotarized=%s\n' "$signed" "$notarized" > "$dir/$SIGNING_STATUS_FILE"
  log "Wrote $SIGNING_STATUS_FILE (signed=$signed, notarized=$notarized)"
}

write_checksums() {
  local dir="$1"
  local sums_path="$dir/$SUMS_FILE"
  local candidates=(
    "zeal-${VERSION}-${TARGET}"
    "Zeal-${VERSION}-${TARGET}.dmg"
    "Zeal-${VERSION}-${TARGET}.app.zip"
    "zeal-${VERSION}-${TARGET}-cli.tar.gz"
  )
  local tmp_sums="$sums_path.tmp"
  : > "$tmp_sums"
  local count=0
  for name in "${candidates[@]}"; do
    if [[ -f "$dir/$name" ]]; then
      local hash
      hash="$(sha256_file "$dir/$name")"
      printf '%s  %s\n' "$hash" "$name" >> "$tmp_sums"
      count=$((count + 1))
    fi
  done
  if [[ "$count" -eq 0 ]]; then
    rm -f "$tmp_sums"
    die "no release artifacts found in $dir to checksum"
  fi
  mv -f "$tmp_sums" "$sums_path"
  log "Wrote $SUMS_FILE ($count artifact(s))"
}

verify_checksums() {
  local dir="$1"
  local sums_path="$dir/$SUMS_FILE"
  [[ -f "$sums_path" ]] || die "$SUMS_FILE does not exist in $dir"
  local line_count=0
  while IFS= read -r line || [[ -n "$line" ]]; do
    [[ -z "$line" ]] && continue
    if [[ ! "$line" =~ ^([0-9a-fA-F]{64})\ \ (.+)$ ]]; then
      die "invalid $SUMS_FILE line: $line"
    fi
    local expected="${BASH_REMATCH[1]}"
    local name="${BASH_REMATCH[2]}"
    expected="$(printf '%s' "$expected" | tr '[:upper:]' '[:lower:]')"
    case "$name" in
      */*|*\\*|*..*)
        die "unsafe filename in $SUMS_FILE: $name"
        ;;
    esac
    [[ -f "$dir/$name" ]] || die "file listed in $SUMS_FILE is missing: $dir/$name"
    local actual
    actual="$(sha256_file "$dir/$name")"
    if [[ "$actual" != "$expected" ]]; then
      die "checksum mismatch for $name: expected $expected, got $actual"
    fi
    line_count=$((line_count + 1))
  done < "$sums_path"
  [[ "$line_count" -gt 0 ]] || die "$SUMS_FILE is empty"
  log "Verified $line_count checksum entry(ies) in $SUMS_FILE"
}

check_signing_config() {
  # Sets SIGNING_MODE to "developer_id" or "unsigned". Fails closed when
  # signing is required with missing creds OR when only partial creds exist.
  local vars=(
    APPLE_CERTIFICATE_P12
    APPLE_CERTIFICATE_PASSWORD
    APPLE_SIGNING_IDENTITY
    APPLE_NOTARY_KEY_ID
    APPLE_NOTARY_ISSUER_ID
    APPLE_NOTARY_PRIVATE_KEY
  )
  local set_count=0
  local missing=()
  for name in "${vars[@]}"; do
    if [[ -n "${!name:-}" ]]; then
      set_count=$((set_count + 1))
    else
      missing+=("$name")
    fi
  done

  if [[ "$REQUIRE_SIGNING" == "true" ]]; then
    if [[ ${#missing[@]} -gt 0 ]]; then
      die "signing is required (--require-signing / REQUIRE_MACOS_SIGNING=true), missing: ${missing[*]}"
    fi
    SIGNING_MODE="developer_id"
  elif [[ "$set_count" -eq ${#vars[@]} ]]; then
    SIGNING_MODE="developer_id"
  elif [[ "$set_count" -gt 0 ]]; then
    die "partial Apple signing/notarization credentials configured; missing: ${missing[*]}"
  else
    SIGNING_MODE="unsigned"
  fi
}

assert_reported_version() {
  local bin="$1"
  local reported
  reported="$("$bin" --version | tr -d '\r')"
  if [[ "$CHANNEL" == "nightly" ]]; then
    local escaped_ver
    escaped_ver="$(printf '%s' "$VERSION" | sed 's/[.[\*^$()+?{|]/\\&/g')"
    local pattern="^zeal ${escaped_ver} \\(nightly [A-Za-z0-9._-]+ [0-9]{4}-[0-9]{2}-[0-9]{2}\\)$"
    if [[ ! "$reported" =~ $pattern ]]; then
      die "nightly binary reported '$reported' (expected pattern: $pattern)"
    fi
  else
    if [[ "$reported" != "zeal $VERSION" ]]; then
      die "binary reported '$reported' (expected 'zeal $VERSION')"
    fi
  fi
  log "Version check passed: $reported"
}

assert_workspace_version() {
  command -v cargo >/dev/null 2>&1 || die "cargo not found on PATH"
  local actual
  actual="$(cargo metadata --format-version 1 --no-deps | python3 -c '
import json, sys
meta = json.load(sys.stdin)
for pkg in meta["packages"]:
    if pkg["name"] == "zeal-cli":
        print(pkg["version"])
        break
')"
  if [[ "$actual" != "$VERSION" ]]; then
    die "workspace zeal-cli version is '$actual', expected '$VERSION'"
  fi
}

render_info_plist() {
  local dest="$1"
  local display_version
  if [[ "$CHANNEL" == "nightly" ]]; then
    display_version="Zeal $VERSION (nightly $COMMIT_SHA $BUILD_DATE)"
  else
    display_version="Zeal $VERSION"
  fi
  # Keep CFBundleVersion strictly 3-segment semver for Apple/LaunchServices compatibility.
  python3 - "$PLIST_TEMPLATE" "$dest" "$VERSION" "$VERSION" "$display_version" <<'PY'
import pathlib, plistlib, sys
from xml.sax.saxutils import escape

tpl_path, dest_path, version, bundle_version, display_version = sys.argv[1:6]
text = pathlib.Path(tpl_path).read_text(encoding="utf-8")
text = (
    text.replace("@VERSION@", escape(version))
        .replace("@BUNDLE_VERSION@", escape(bundle_version))
        .replace("@DISPLAY_VERSION@", escape(display_version))
)
plistlib.loads(text.encode("utf-8"))
pathlib.Path(dest_path).write_text(text, encoding="utf-8", newline="\n")
PY
}

pack_cli_tarball() {
  local cli_bin="$1"
  local cli_tar="$2"
  ensure_tmp_dir
  local cli_stage="$TMP_DIR/cli-pack"
  rm -rf "$cli_stage"
  mkdir -p "$cli_stage"
  cp "$cli_bin" "$cli_stage/zeal"
  chmod 755 "$cli_stage/zeal"
  cp "$REPO_ROOT/LICENSE-APACHE" "$cli_stage/LICENSE-APACHE"
  cp "$REPO_ROOT/LICENSE-MIT" "$cli_stage/LICENSE-MIT"
  cp "$SCRIPT_DIR/install-cli.sh" "$cli_stage/install-cli.sh"
  chmod 755 "$cli_stage/install-cli.sh"
  COPYFILE_DISABLE=1 tar -czf "$cli_tar" -C "$cli_stage" \
    zeal install-cli.sh LICENSE-APACHE LICENSE-MIT
  rm -rf "$cli_stage"
  log "Created $cli_tar"
}

create_app_bundle() {
  local standalone_bin="$1"
  local app_dir="$2"
  rm -rf "$app_dir"
  mkdir -p "$app_dir/Contents/MacOS" "$app_dir/Contents/Resources"
  cp "$standalone_bin" "$app_dir/Contents/MacOS/zeal"
  chmod 755 "$app_dir/Contents/MacOS/zeal"
  render_info_plist "$app_dir/Contents/Info.plist"
  cp "$REPO_ROOT/assets/brand/zeal.icns" "$app_dir/Contents/Resources/zeal.icns"
  printf 'APPL????' > "$app_dir/Contents/PkgInfo"
  cat > "$app_dir/Contents/Resources/README.txt" <<TXT
Zeal $VERSION ($TARGET, $CHANNEL)
https://github.com/P541M/zeal

CLI symlink helper:
  Use install-cli.sh or symlink Contents/MacOS/zeal onto PATH.
TXT
  log "Assembled $app_dir"
}

create_dmg() {
  local app_dir="$1"
  local dmg_path="$2"
  ensure_tmp_dir
  local stage_dir="$TMP_DIR/dmg-stage"
  rm -rf "$stage_dir" "$dmg_path"
  mkdir -p "$stage_dir"
  ditto "$app_dir" "$stage_dir/Zeal.app"
  ln -s /Applications "$stage_dir/Applications"
  hdiutil create \
    -volname "Zeal" \
    -srcfolder "$stage_dir" \
    -ov \
    -format UDZO \
    "$dmg_path" >/dev/null
  rm -rf "$stage_dir"
  log "Created $dmg_path"
}

pack_app_zip() {
  local app_dir="$1"
  local zip_path="$2"
  rm -f "$zip_path"
  ditto -c -k --keepParent "$app_dir" "$zip_path"
  log "Created $zip_path"
}

setup_ephemeral_keychain() {
  ensure_tmp_dir
  local p12_path="$TMP_DIR/dev-id.p12"
  local kc_pass
  kc_pass="$(openssl rand -hex 32)"
  TMP_KEYCHAIN="$TMP_DIR/zeal-signing.keychain-db"

  printf '%s' "$APPLE_CERTIFICATE_P12" | base64 --decode > "$p12_path"
  chmod 600 "$p12_path"

  # Snapshot existing user keychain search list so EXIT trap restores it.
  while IFS= read -r line; do
    line="$(printf '%s' "$line" | sed -e 's/^[[:space:]]*//' -e 's/^"//' -e 's/"$//')"
    [[ -n "$line" ]] && ORIG_KEYCHAINS+=("$line")
  done < <(security list-keychains -d user)

  security create-keychain -p "$kc_pass" "$TMP_KEYCHAIN"
  security set-keychain-settings -lut 21600 "$TMP_KEYCHAIN"
  security unlock-keychain -p "$kc_pass" "$TMP_KEYCHAIN"
  security import "$p12_path" \
    -k "$TMP_KEYCHAIN" \
    -P "$APPLE_CERTIFICATE_PASSWORD" \
    -T /usr/bin/codesign \
    -T /usr/bin/security >/dev/null
  security set-key-partition-list \
    -S apple-tool:,apple:,codesign: \
    -s -k "$kc_pass" \
    "$TMP_KEYCHAIN" >/dev/null
  security list-keychains -d user -s "$TMP_KEYCHAIN" "${ORIG_KEYCHAINS[@]}"
  rm -f "$p12_path"
  log "Imported signing identity into ephemeral keychain"
}

write_notary_key() {
  ensure_tmp_dir
  NOTARY_KEY_PATH="$TMP_DIR/AuthKey_${APPLE_NOTARY_KEY_ID}.p8"
  if printf '%s' "$APPLE_NOTARY_PRIVATE_KEY" | grep -q -- '-----BEGIN'; then
    printf '%s\n' "$APPLE_NOTARY_PRIVATE_KEY" > "$NOTARY_KEY_PATH"
  else
    printf '%s' "$APPLE_NOTARY_PRIVATE_KEY" | base64 --decode > "$NOTARY_KEY_PATH"
  fi
  chmod 600 "$NOTARY_KEY_PATH"
}

submit_notary() {
  local artifact="$1"
  local label="$2"
  log "Submitting $label for notarization"
  local json_out
  json_out="$(xcrun notarytool submit "$artifact" \
    --key "$NOTARY_KEY_PATH" \
    --key-id "$APPLE_NOTARY_KEY_ID" \
    --issuer "$APPLE_NOTARY_ISSUER_ID" \
    --output-format json \
    --wait)"
  printf '%s\n' "$json_out"
  python3 - "$label" "$json_out" <<'PY'
import json, sys
label, raw = sys.argv[1], sys.argv[2]
try:
    data = json.loads(raw)
except json.JSONDecodeError as exc:
    sys.exit(f"notarytool returned non-JSON output for {label}: {exc}")
status = data.get("status")
if status != "Accepted":
    sys.exit(f"notarization failed for {label}: status={status!r}, message={data.get('message')!r}")
PY
  log "Notarization accepted for $label"
}

codesign_and_notarize() {
  local standalone_bin="$1"
  local app_dir="$2"
  local dmg_path="$3"
  local app_zip="$4"
  local cli_tar="$5"

  ensure_tmp_dir
  setup_ephemeral_keychain
  write_notary_key

  log "Signing standalone binary and Zeal.app with Hardened Runtime"
  codesign --force --options runtime --timestamp \
    --entitlements "$ENTITLEMENTS" \
    --sign "$APPLE_SIGNING_IDENTITY" \
    "$standalone_bin"
  codesign --verify --strict --verbose=2 "$standalone_bin"

  codesign --force --options runtime --timestamp \
    --entitlements "$ENTITLEMENTS" \
    --sign "$APPLE_SIGNING_IDENTITY" \
    "$app_dir/Contents/MacOS/zeal"
  codesign --force --options runtime --timestamp \
    --entitlements "$ENTITLEMENTS" \
    --sign "$APPLE_SIGNING_IDENTITY" \
    "$app_dir"
  codesign --verify --deep --strict --verbose=2 "$app_dir"

  # Re-sign and repack lightweight CLI tarball (preserving licenses and install-cli.sh).
  if [[ -f "$cli_tar" ]]; then
    local cli_stage="$TMP_DIR/cli-resign"
    rm -rf "$cli_stage"
    mkdir -p "$cli_stage"
    tar -xzf "$cli_tar" -C "$cli_stage"
    if [[ -f "$cli_stage/zeal" ]]; then
      codesign --force --options runtime --timestamp \
        --entitlements "$ENTITLEMENTS" \
        --sign "$APPLE_SIGNING_IDENTITY" \
        "$cli_stage/zeal"
      codesign --verify --strict --verbose=2 "$cli_stage/zeal"
      pack_cli_tarball "$cli_stage/zeal" "$cli_tar"
      local cli_zip="$TMP_DIR/zeal-cli-notarize.zip"
      ditto -c -k "$cli_stage/zeal" "$cli_zip"
      submit_notary "$cli_zip" "lightweight CLI binary"
      rm -f "$cli_zip"
    fi
    rm -rf "$cli_stage"
  fi

  # Notarize standalone binary (standalone Mach-O binaries cannot be stapled).
  local bin_zip="$TMP_DIR/zeal-bin-notarize.zip"
  ditto -c -k "$standalone_bin" "$bin_zip"
  submit_notary "$bin_zip" "standalone binary"
  rm -f "$bin_zip"

  # Notarize and staple Zeal.app, then recreate app.zip from the stapled bundle.
  pack_app_zip "$app_dir" "$app_zip"
  submit_notary "$app_zip" "Zeal.app"
  xcrun stapler staple "$app_dir"
  xcrun stapler validate "$app_dir"
  spctl --assess --type exec --verbose=4 "$app_dir"
  pack_app_zip "$app_dir" "$app_zip"

  # Rebuild DMG from the notarized & stapled Zeal.app, sign, notarize, and staple it.
  if [[ "$SKIP_DMG" != "true" ]]; then
    create_dmg "$app_dir" "$dmg_path"
    codesign --force --timestamp \
      --sign "$APPLE_SIGNING_IDENTITY" \
      "$dmg_path"
    submit_notary "$dmg_path" "DMG"
    xcrun stapler staple "$dmg_path"
    xcrun stapler validate "$dmg_path"
    spctl --assess --type open --context context:primary-signature --verbose=4 "$dmg_path"
  fi
}

adhoc_sign_unsigned() {
  local standalone_bin="$1"
  local app_dir="$2"
  log "WARNING: Unsigned $CHANNEL build (no Apple Developer ID credentials configured)."
  log "WARNING: Gatekeeper will warn on downloaded unsigned builds."
  if command -v codesign >/dev/null 2>&1; then
    codesign --force -s - "$standalone_bin"
    codesign --force -s - "$app_dir/Contents/MacOS/zeal"
    codesign --force --deep -s - "$app_dir"
    codesign --verify --deep --strict "$app_dir"
    log "Applied ad-hoc signature for local Apple Silicon execution"
  fi
}

verify_cli_tarball() {
  local cli_tar="$1"
  [[ -f "$cli_tar" ]] || return 0
  ensure_tmp_dir
  local cli_dir="$TMP_DIR/verify-cli"
  rm -rf "$cli_dir"
  mkdir -p "$cli_dir"
  tar -xzf "$cli_tar" -C "$cli_dir"

  for required in zeal install-cli.sh LICENSE-APACHE LICENSE-MIT; do
    [[ -f "$cli_dir/$required" ]] || die "CLI tarball missing required file: $required"
  done
  [[ -x "$cli_dir/zeal" ]] || die "CLI tarball binary zeal is not executable"
  assert_reported_version "$cli_dir/zeal"

  local gui_out="$cli_dir/gui.out"
  local gui_rc=0
  "$cli_dir/zeal" gui >"$gui_out" 2>/dev/null || gui_rc=$?
  if [[ "$gui_rc" -eq 0 ]]; then
    die "lightweight CLI binary unexpectedly succeeded on 'zeal gui'"
  fi
  if [[ -s "$gui_out" ]]; then
    die "lightweight CLI binary wrote to stdout on 'zeal gui'"
  fi

  if command -v otool >/dev/null 2>&1; then
    local libs
    libs="$(otool -L "$cli_dir/zeal")"
    # AppKit is expected: mac-notification-sys links it for desktop notifications.
    if grep -q 'Metal\.framework' <<<"$libs"; then
      die "lightweight CLI binary unexpectedly links the Metal framework"
    fi
    log "Verified lightweight CLI binary has no Metal linkage"
  fi
  rm -rf "$cli_dir"
  log "Verified CLI tarball: $cli_tar"
}

verify_artifacts() {
  local standalone_bin="$1"
  local app_dir="$2"
  local dmg_path="$3"
  local app_zip="$4"
  local cli_tar="$5"
  local extracted_app=false

  [[ -f "$standalone_bin" ]] || die "missing standalone binary: $standalone_bin"
  [[ -x "$standalone_bin" ]] || die "standalone binary is not executable: $standalone_bin"
  assert_reported_version "$standalone_bin"

  if [[ ! -d "$app_dir" ]]; then
    if [[ -f "$app_zip" ]]; then
      ensure_tmp_dir
      ditto -x -k "$app_zip" "$TMP_DIR/verify-app"
      app_dir="$TMP_DIR/verify-app/Zeal.app"
      extracted_app=true
    else
      die "neither $app_dir nor $app_zip exists"
    fi
  fi

  [[ -x "$app_dir/Contents/MacOS/zeal" ]] || die "missing executable Contents/MacOS/zeal"
  if command -v file >/dev/null 2>&1; then
    local bin_type
    bin_type="$(file -b "$app_dir/Contents/MacOS/zeal")"
    case "$bin_type" in
      *Mach-O*) ;;
      *) die "Contents/MacOS/zeal must be a Mach-O executable, got: $bin_type" ;;
    esac
  fi
  [[ -f "$app_dir/Contents/Info.plist" ]] || die "missing Contents/Info.plist"
  [[ -s "$app_dir/Contents/Resources/zeal.icns" ]] || die "missing Contents/Resources/zeal.icns"
  if command -v plutil >/dev/null 2>&1; then
    plutil -lint "$app_dir/Contents/Info.plist"
  else
    python3 -c 'import plistlib, sys; plistlib.loads(open(sys.argv[1],"rb").read())' "$app_dir/Contents/Info.plist"
  fi
  assert_reported_version "$app_dir/Contents/MacOS/zeal"

  if command -v codesign >/dev/null 2>&1; then
    codesign --verify --deep --strict "$app_dir"
  fi

  verify_cli_tarball "$cli_tar"

  # Health check in isolated config/state directories (no daemon needed).
  ensure_tmp_dir
  local check_cfg="$TMP_DIR/cfg"
  local check_state="$TMP_DIR/state"
  mkdir -p "$check_cfg" "$check_state"
  chmod 700 "$check_state"
  ZEAL_CONFIG_DIR="$check_cfg" ZEAL_STATE_DIR="$check_state" \
    "$standalone_bin" health --no-daemon >/dev/null
  log "Health check (--no-daemon) passed"

  # Smoke-test daemon Unix socket IPC creation and 0600 permissions.
  local ipc_state="$TMP_DIR/ipc-state"
  local ipc_sock="$ipc_state/daemon.sock"
  mkdir -p "$ipc_state"
  chmod 700 "$ipc_state"
  ZEAL_CONFIG_DIR="$check_cfg" ZEAL_STATE_DIR="$ipc_state" ZEAL_IPC_ENDPOINT="$ipc_sock" \
    "$standalone_bin" daemon >"$TMP_DIR/daemon.log" 2>&1 &
  local daemon_pid=$!
  local sock_ok=false
  for _ in $(seq 1 40); do
    if [[ -S "$ipc_sock" ]]; then
      sock_ok=true
      break
    fi
    if ! kill -0 "$daemon_pid" >/dev/null 2>&1; then
      break
    fi
    sleep 0.25
  done
  if [[ "$sock_ok" == "true" ]]; then
    local mode
    if stat -f '%Lp' "$ipc_sock" >/dev/null 2>&1; then
      mode="$(stat -f '%Lp' "$ipc_sock")"
    else
      mode="$(stat -c '%a' "$ipc_sock")"
    fi
    if [[ "$mode" != "600" ]]; then
      kill "$daemon_pid" >/dev/null 2>&1 || true
      wait "$daemon_pid" >/dev/null 2>&1 || true
      die "expected daemon.sock mode 600, got $mode"
    fi
    log "Verified Unix socket IPC permissions: $ipc_sock ($mode)"
  else
    kill "$daemon_pid" >/dev/null 2>&1 || true
    wait "$daemon_pid" >/dev/null 2>&1 || true
    cat "$TMP_DIR/daemon.log" >&2 || true
    die "daemon did not create Unix socket at $ipc_sock"
  fi
  ZEAL_CONFIG_DIR="$check_cfg" ZEAL_STATE_DIR="$ipc_state" ZEAL_IPC_ENDPOINT="$ipc_sock" \
    "$standalone_bin" daemon stop --force >/dev/null 2>&1 || true
  wait "$daemon_pid" >/dev/null 2>&1 || true

  if [[ "$SKIP_DMG" != "true" && -f "$dmg_path" ]]; then
    log "DMG present: $dmg_path ($(wc -c < "$dmg_path" | tr -d ' ') bytes)"
  fi

  verify_checksums "$OUT_DIR"

  if [[ "$extracted_app" == "true" ]]; then
    rm -rf "$TMP_DIR/verify-app"
  fi
  log "Note: macOS Keychain interactive access and GUI window launch require a logged-in desktop session; see docs/MACOS_DISTRIBUTION.md."
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --version)
      [[ $# -ge 2 ]] || die "--version requires a value"
      VERSION="$2"
      shift 2
      ;;
    --channel)
      [[ $# -ge 2 ]] || die "--channel requires a value"
      CHANNEL="$2"
      shift 2
      ;;
    --commit-sha)
      [[ $# -ge 2 ]] || die "--commit-sha requires a value"
      COMMIT_SHA="$2"
      shift 2
      ;;
    --build-date)
      [[ $# -ge 2 ]] || die "--build-date requires a value"
      BUILD_DATE="$2"
      shift 2
      ;;
    --target)
      [[ $# -ge 2 ]] || die "--target requires a value"
      TARGET="$2"
      shift 2
      ;;
    --out-dir)
      [[ $# -ge 2 ]] || die "--out-dir requires a value"
      OUT_DIR="$2"
      shift 2
      ;;
    --require-signing)
      REQUIRE_SIGNING="true"
      shift
      ;;
    --skip-dmg)
      SKIP_DMG=true
      shift
      ;;
    --skip-cli-archive)
      SKIP_CLI_ARCHIVE=true
      shift
      ;;
    --clean-app-dir)
      CLEAN_APP_DIR=true
      shift
      ;;
    --sign-only)
      SIGN_ONLY=true
      shift
      ;;
    --verify-only)
      VERIFY_ONLY=true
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

[[ -n "$VERSION" ]] || die "--version is required"
case "$CHANNEL" in
  stable|nightly) ;;
  *) die "invalid --channel '$CHANNEL'; expected 'stable' or 'nightly'" ;;
esac
case "$REQUIRE_SIGNING" in
  true|false) ;;
  *) die "invalid REQUIRE_MACOS_SIGNING '$REQUIRE_SIGNING'; expected 'true' or 'false'" ;;
esac

if [[ -z "$OUT_DIR" ]]; then
  OUT_DIR="$REPO_ROOT/target/release-files"
fi
STANDALONE_BIN="$OUT_DIR/zeal-${VERSION}-${TARGET}"
APP_DIR="$OUT_DIR/Zeal.app"
DMG_PATH="$OUT_DIR/Zeal-${VERSION}-${TARGET}.dmg"
APP_ZIP="$OUT_DIR/Zeal-${VERSION}-${TARGET}.app.zip"
CLI_TAR="$OUT_DIR/zeal-${VERSION}-${TARGET}-cli.tar.gz"

cd "$REPO_ROOT"

if [[ "$CHANNEL" == "nightly" ]]; then
  if [[ -z "$COMMIT_SHA" ]]; then
    COMMIT_SHA="$(git rev-parse --short=7 HEAD 2>/dev/null || printf 'unknown')"
  fi
  if [[ -z "$BUILD_DATE" ]]; then
    BUILD_DATE="$(date -u +%F)"
  fi
  if [[ ! "$BUILD_DATE" =~ ^[0-9]{4}-[0-9]{2}-[0-9]{2}$ ]]; then
    die "invalid --build-date '$BUILD_DATE'; expected YYYY-MM-DD"
  fi
fi

if [[ "$VERIFY_ONLY" == "true" ]]; then
  verify_artifacts "$STANDALONE_BIN" "$APP_DIR" "$DMG_PATH" "$APP_ZIP" "$CLI_TAR"
  exit 0
fi

# Validate signing configuration early (fail closed before doing work).
check_signing_config

if [[ "$SIGN_ONLY" == "true" ]]; then
  [[ "$(uname -s)" == "Darwin" ]] || die "--sign-only must run on macOS"
  verify_checksums "$OUT_DIR"
  [[ -f "$STANDALONE_BIN" ]] || die "missing standalone binary: $STANDALONE_BIN"
  chmod 755 "$STANDALONE_BIN"
  if [[ ! -d "$APP_DIR" ]]; then
    [[ -f "$APP_ZIP" ]] || die "neither $APP_DIR nor $APP_ZIP exists in $OUT_DIR"
    ditto -x -k "$APP_ZIP" "$OUT_DIR"
  fi
  if [[ "$SIGNING_MODE" == "developer_id" ]]; then
    codesign_and_notarize "$STANDALONE_BIN" "$APP_DIR" "$DMG_PATH" "$APP_ZIP" "$CLI_TAR"
    write_signing_status "$OUT_DIR" true true
  else
    log "WARNING: --sign-only invoked with no Apple credentials; keeping unsigned artifacts."
    write_signing_status "$OUT_DIR" false false
  fi
  if [[ "$CLEAN_APP_DIR" == "true" ]]; then
    rm -rf "$APP_DIR"
  fi
  write_checksums "$OUT_DIR"
  exit 0
fi

[[ "$(uname -s)" == "Darwin" ]] || die "macOS builds must run on macOS (found $(uname -s))"
assert_workspace_version

mkdir -p "$OUT_DIR"
rm -f "$STANDALONE_BIN" "$DMG_PATH" "$APP_ZIP" "$CLI_TAR" "$OUT_DIR/$SUMS_FILE" "$OUT_DIR/$SIGNING_STATUS_FILE"
rm -rf "$APP_DIR"

export ZEAL_BUILD_CHANNEL="$CHANNEL"
if [[ "$CHANNEL" == "nightly" ]]; then
  export ZEAL_BUILD_COMMIT="$COMMIT_SHA"
  export ZEAL_BUILD_DATE="$BUILD_DATE"
else
  unset ZEAL_BUILD_COMMIT ZEAL_BUILD_DATE || true
fi

TARGET_DIR="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"

log "Building full desktop zeal-cli for $TARGET ($CHANNEL)"
cargo build --release --locked -p zeal-cli --target "$TARGET"
cp "$TARGET_DIR/$TARGET/release/zeal" "$STANDALONE_BIN"
chmod 755 "$STANDALONE_BIN"

assert_reported_version "$STANDALONE_BIN"

if [[ "$SKIP_CLI_ARCHIVE" != "true" ]]; then
  cli_tree="$(cargo tree -p zeal-cli --no-default-features --locked --target "$TARGET" -e normal --prefix none)"
  if grep -Eq '^(zeal-gui|gpui) v' <<<"$cli_tree"; then
    die "lightweight zeal-cli dependency graph unexpectedly includes zeal-gui or gpui"
  fi
  log "Building lightweight CLI/TUI zeal-cli (--no-default-features) for $TARGET ($CHANNEL)"
  # Reuse $TARGET_DIR after copying out the full desktop binary above.
  cargo build --release --locked -p zeal-cli --no-default-features --target "$TARGET"
  pack_cli_tarball "$TARGET_DIR/$TARGET/release/zeal" "$CLI_TAR"
fi

create_app_bundle "$STANDALONE_BIN" "$APP_DIR"

if [[ "$SIGNING_MODE" == "developer_id" ]]; then
  codesign_and_notarize "$STANDALONE_BIN" "$APP_DIR" "$DMG_PATH" "$APP_ZIP" "$CLI_TAR"
  write_signing_status "$OUT_DIR" true true
else
  adhoc_sign_unsigned "$STANDALONE_BIN" "$APP_DIR"
  pack_app_zip "$APP_DIR" "$APP_ZIP"
  if [[ "$SKIP_DMG" != "true" ]]; then
    create_dmg "$APP_DIR" "$DMG_PATH"
  fi
  write_signing_status "$OUT_DIR" false false
fi

if [[ "$CLEAN_APP_DIR" == "true" ]]; then
  rm -rf "$APP_DIR"
fi

write_checksums "$OUT_DIR"
ls -lh "$OUT_DIR"
