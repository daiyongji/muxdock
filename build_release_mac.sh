#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")"

readonly MACOS_TARGETS=(
  "aarch64-apple-darwin"
  "x86_64-apple-darwin"
)
readonly MACOS_MINIMUM_VERSION="12.0"
readonly STABLE_UPDATE_ENDPOINT='https://www.muxdock.com/channels/{{channel}}/latest.json'
readonly LINUX_HELPER_TARGETS=(
  "aarch64-unknown-linux-musl"
  "x86_64-unknown-linux-musl"
)
readonly UPDATER_REQUIRED_ENV=(
  "MUXDOCK_UPDATE_PUBKEY"
  "CARGO_PACKAGER_SIGN_PRIVATE_KEY"
  "CARGO_PACKAGER_SIGN_PRIVATE_KEY_PASSWORD"
)
readonly PACKAGER_VERSION="0.11.8"

fail() {
  printf 'error: %s\n' "$*" >&2
  exit 1
}

macho_minimum_version() {
  otool -l "$1" | awk '
    $1 == "Load" && $2 == "command" { in_minimum_command = 0 }
    $1 == "cmd" && ($2 == "LC_BUILD_VERSION" || $2 == "LC_VERSION_MIN_MACOSX") {
      in_minimum_command = 1
    }
    in_minimum_command && ($1 == "minos" || $1 == "version") && minimum == "" {
      minimum = $2
    }
    END { print minimum }
  '
}

verify_macho_minimum_version() {
  local binary="$1"
  local label="$2"
  local actual
  actual="$(macho_minimum_version "$binary")"
  [[ "$actual" == "$MACOS_MINIMUM_VERSION" ]] || \
    fail "${label} deployment target is ${actual:-missing}; expected ${MACOS_MINIMUM_VERSION}"
}

native_signed=true
updater_mode="default"
detached_updater_signing=false
for argument in "$@"; do
  case "$argument" in
    --unsigned)
      native_signed=false
      ;;
    --detached-updater-signing)
      detached_updater_signing=true
      ;;
    --with-updater)
      [[ "$updater_mode" != "disabled" ]] || \
        fail "--with-updater and --without-updater cannot be combined"
      updater_mode="enabled"
      ;;
    --without-updater)
      [[ "$updater_mode" != "enabled" ]] || \
        fail "--with-updater and --without-updater cannot be combined"
      updater_mode="disabled"
      ;;
    *)
      fail "usage: ./build_release_mac.sh [--unsigned] [--with-updater|--without-updater] [--detached-updater-signing]"
      ;;
  esac
done

# Detached signing builds updater-enabled archives here but leaves their .sig
# files to the machine that holds the updater private key (ADR-0166).
if $detached_updater_signing; then
  [[ "$updater_mode" != "disabled" ]] || \
    fail "--detached-updater-signing and --without-updater cannot be combined"
  updater_mode="enabled"
fi

if [[ "$updater_mode" == "default" ]]; then
  if $native_signed; then
    updater_enabled=true
  else
    updater_enabled=false
  fi
elif [[ "$updater_mode" == "enabled" ]]; then
  updater_enabled=true
else
  updater_enabled=false
fi

command -v cargo >/dev/null 2>&1 || fail "cargo is not installed"
command -v rustup >/dev/null 2>&1 || fail "rustup is not installed"
command -v cargo-packager >/dev/null 2>&1 || \
  fail "cargo-packager is missing; install version ${PACKAGER_VERSION}"
command -v cargo-zigbuild >/dev/null 2>&1 || \
  fail "cargo-zigbuild is missing; install it before cross-building Linux helpers"
command -v lipo >/dev/null 2>&1 || fail "lipo is not installed"
command -v otool >/dev/null 2>&1 || fail "otool is not installed"
command -v plutil >/dev/null 2>&1 || fail "plutil is not installed"
[[ "$(uname -s)" == "Darwin" ]] || fail "this script must run on macOS"

actual_packager_version="$(cargo packager --version | awk '{print $2}')"
[[ "$actual_packager_version" == "$PACKAGER_VERSION" ]] || \
  fail "cargo-packager ${PACKAGER_VERSION} is required (found ${actual_packager_version})"

if $updater_enabled; then
  if [[ -z "${MUXDOCK_UPDATE_ENDPOINT:-}" ]]; then
    export MUXDOCK_UPDATE_ENDPOINT="$STABLE_UPDATE_ENDPOINT"
  fi
  [[ "$MUXDOCK_UPDATE_ENDPOINT" == "$STABLE_UPDATE_ENDPOINT" ]] || \
    fail "official releases require MUXDOCK_UPDATE_ENDPOINT=${STABLE_UPDATE_ENDPOINT}"
  if $detached_updater_signing; then
    [[ -n "${MUXDOCK_UPDATE_PUBKEY:-}" ]] || \
      fail "required environment variable MUXDOCK_UPDATE_PUBKEY is empty"
    [[ "$MUXDOCK_UPDATE_PUBKEY" != *$'\n'* ]] || \
      fail "MUXDOCK_UPDATE_PUBKEY must be a single line"
    for name in CARGO_PACKAGER_SIGN_PRIVATE_KEY CARGO_PACKAGER_SIGN_PRIVATE_KEY_PASSWORD; do
      [[ -z "${!name:-}" ]] || \
        fail "${name} must not be set with --detached-updater-signing; sign on the key holder"
    done
  else
    for name in "${UPDATER_REQUIRED_ENV[@]}"; do
      [[ -n "${!name:-}" ]] || fail "required environment variable ${name} is empty"
    done
  fi
  export MUXDOCK_UPDATE_ENDPOINT MUXDOCK_UPDATE_PUBKEY
else
  unset MUXDOCK_UPDATE_ENDPOINT MUXDOCK_UPDATE_PUBKEY
  unset CARGO_PACKAGER_SIGN_PRIVATE_KEY CARGO_PACKAGER_SIGN_PRIVATE_KEY_PASSWORD
fi

if $native_signed; then
  [[ -n "${MUXDOCK_MACOS_SIGNING_IDENTITY:-}" ]] || \
    fail "required environment variable MUXDOCK_MACOS_SIGNING_IDENTITY is empty"
  if [[ -z "${APPLE_KEYCHAIN_PROFILE:-}" ]]; then
    if [[ -n "${APPLE_ID:-}" || -n "${APPLE_PASSWORD:-}" || -n "${APPLE_TEAM_ID:-}" ]]; then
      [[ -n "${APPLE_ID:-}" && -n "${APPLE_PASSWORD:-}" && -n "${APPLE_TEAM_ID:-}" ]] || \
        fail "APPLE_ID, APPLE_PASSWORD, and APPLE_TEAM_ID must be set together"
    elif [[ -n "${APPLE_API_KEY:-}" || -n "${APPLE_API_ISSUER:-}" || -n "${APPLE_API_KEY_PATH:-}" ]]; then
      [[ -n "${APPLE_API_KEY:-}" && -n "${APPLE_API_ISSUER:-}" && -n "${APPLE_API_KEY_PATH:-}" ]] || \
        fail "APPLE_API_KEY, APPLE_API_ISSUER, and APPLE_API_KEY_PATH must be set together"
    else
      fail "set APPLE_KEYCHAIN_PROFILE, Apple ID credentials, or App Store Connect API credentials for notarization"
    fi
  fi

  case "$MUXDOCK_MACOS_SIGNING_IDENTITY" in
    *'"'*|*'\'*|*$'\n'*) fail "MUXDOCK_MACOS_SIGNING_IDENTITY contains unsupported TOML characters" ;;
  esac
else
  printf 'Building unsigned, unnotarized macOS artifacts; OS trust warnings are expected.\n'
fi
if $detached_updater_signing; then
  printf 'Updater archives are enabled; their .sig files must be created on the key holder.\n'
elif $updater_enabled; then
  printf 'Updater archives and .sig files are enabled.\n'
else
  printf 'Updater archives are disabled; this build is for direct download only.\n'
fi

configured_minimum_version="$(
  awk -F '"' '/^minimum-system-version[[:space:]]*=/ { print $2; exit }' Packager.toml
)"
[[ "$configured_minimum_version" == "$MACOS_MINIMUM_VERSION" ]] || \
  fail "Packager.toml minimum is ${configured_minimum_version:-missing}; expected ${MACOS_MINIMUM_VERSION}"
export MACOSX_DEPLOYMENT_TARGET="$MACOS_MINIMUM_VERSION"

printf 'Installing Rust release targets...\n'
rustup target add "${MACOS_TARGETS[@]}" "${LINUX_HELPER_TARGETS[@]}"

printf 'Building and packaging embedded helpers...\n'
for target in "${LINUX_HELPER_TARGETS[@]}"; do
  cargo zigbuild --release -p muxdock-helper --target "$target" --bin muxdock-helper
  cargo xtask package-helper "$target"
done
for target in "${MACOS_TARGETS[@]}"; do
  cargo build --release -p muxdock-helper --target "$target" --bin muxdock-helper
  verify_macho_minimum_version \
    "target/${target}/release/muxdock-helper" \
    "${target} helper"
  cargo xtask package-helper "$target"
done

for target in "${MACOS_TARGETS[@]}"; do
  out_dir="target/packager/${target}"
  config_path="${PWD}/Packager.macos.${target}.$$.${RANDOM}.toml"
  (umask 077; set -o noclobber; : >"$config_path") || \
    fail "cannot reserve temporary packager config ${config_path}"
  trap 'rm -f "$config_path"' EXIT

  if $updater_enabled && ! $detached_updater_signing; then
    packaging_hook="cargo xtask release-build --target ${target}"
  else
    # Detached signing embeds the exported endpoint and public key through the
    # same build; only xtask's private-key preflight is skipped.
    packaging_hook="env MUXDOCK_REQUIRE_HELPERS=1 cargo build --release -p muxdock --target ${target}"
  fi
  if $native_signed; then
    signing_identity="$MUXDOCK_MACOS_SIGNING_IDENTITY"
  else
    signing_identity=""
  fi

  awk \
    -v binaries_dir="target/${target}/release" \
    -v out_dir="$out_dir" \
    -v packaging_hook="$packaging_hook" \
    -v signing_identity="$signing_identity" '
      /^out-dir[[:space:]]*=/ {
        print "out-dir = \"" out_dir "\""
        next
      }
      /^binaries-dir[[:space:]]*=/ {
        print "binaries-dir = \"" binaries_dir "\""
        next
      }
      /^before-packaging-command[[:space:]]*=/ {
        print "before-packaging-command = \"" packaging_hook "\""
        next
      }
      /^\[macos\]$/ {
        print
        if (signing_identity != "") {
          print "signing-identity = \"" signing_identity "\""
        }
        next
      }
      { print }
    ' Packager.toml >"$config_path"

  printf 'Building and packaging %s...\n' "$target"
  cargo packager --config "$config_path" --target "$target" --formats app,dmg

  app_path="${out_dir}/MuxDock.app"
  case "$target" in
    aarch64-apple-darwin) expected_arch="arm64" ;;
    x86_64-apple-darwin) expected_arch="x86_64" ;;
    *) fail "unsupported macOS target ${target}" ;;
  esac
  [[ -d "$app_path" ]] || fail "packager did not create ${app_path}"
  executable_path="${app_path}/Contents/MacOS/muxdock"
  info_plist_path="${app_path}/Contents/Info.plist"
  [[ "$(lipo -archs "$executable_path")" == "$expected_arch" ]] || \
    fail "${app_path} contains the wrong executable architecture"
  verify_macho_minimum_version "$executable_path" "${target} application"
  bundle_minimum_version="$(
    plutil -extract LSMinimumSystemVersion raw "$info_plist_path" 2>/dev/null || true
  )"
  [[ "$bundle_minimum_version" == "$MACOS_MINIMUM_VERSION" ]] || \
    fail "${app_path} bundle minimum is ${bundle_minimum_version:-missing}; expected ${MACOS_MINIMUM_VERSION}"
  [[ -f "${app_path}/Contents/Resources/app-icon.icns" ]] || \
    fail "${app_path} is missing app-icon.icns"
  [[ "$(plutil -extract CFBundleIconFile raw "$info_plist_path")" == "app-icon.icns" ]] || \
    fail "${app_path} has the wrong CFBundleIconFile"
  if $native_signed; then
    codesign --verify --deep --strict "$app_path"
  fi
  if $updater_enabled; then
    LC_ALL=C grep -qF "$MUXDOCK_UPDATE_PUBKEY" "$executable_path" || \
      fail "${app_path} does not embed MUXDOCK_UPDATE_PUBKEY"
  fi
  if $detached_updater_signing; then
    # cargo-packager-updater expects a gzip tar whose first path component is
    # the app bundle. Keep macOS metadata out of the archive.
    archive_path="${out_dir}/MuxDock.app.tar.gz"
    rm -f "$out_dir"/*.tar.gz "$out_dir"/*.tar.gz.sig
    COPYFILE_DISABLE=1 tar --no-mac-metadata --no-xattrs \
      -czf "$archive_path" -C "$out_dir" MuxDock.app
    [[ "$(tar -tzf "$archive_path" | head -n 1)" == "MuxDock.app/" ]] || \
      fail "${archive_path} does not start with MuxDock.app/"
  fi

  rm -f "$config_path"
  trap - EXIT
done

printf 'macOS release artifacts:\n'
for out_dir in target/packager/aarch64-apple-darwin target/packager/x86_64-apple-darwin; do
  for artifact in "$out_dir"/*.app "$out_dir"/*.tar.gz "$out_dir"/*.sig "$out_dir"/*.dmg; do
    [[ -e "$artifact" ]] && printf '%s\n' "$artifact"
  done
done | sort
if $detached_updater_signing; then
  printf 'Sign each .app.tar.gz on the key holder, keeping the .sig beside it:\n'
  printf '  cargo packager signer sign <archive>\n'
fi
