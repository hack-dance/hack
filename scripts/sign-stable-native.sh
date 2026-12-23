#!/usr/bin/env bash
# Run on the isolated Apple Silicon release runner after the files are staged.
set -euo pipefail
umask 077

release=$1
scripts=$(cd "$(dirname "$0")" && pwd -P)

require_dir_not_symlink() {
  local target=$1
  local label=$2
  if [ -L "$target" ]; then
    echo "Refusing symlinked $label: $target" >&2
    exit 1
  fi
  if [ ! -d "$target" ]; then
    echo "Missing directory $label: $target" >&2
    exit 1
  fi
}

require_regular_single_link_file() {
  local target=$1
  local label=$2
  if [ -L "$target" ]; then
    echo "Refusing symlinked $label: $target" >&2
    exit 1
  fi
  if [ ! -f "$target" ]; then
    echo "Missing regular file $label: $target" >&2
    exit 1
  fi
  local nlink
  if [ -x /usr/bin/stat ] && nlink=$(/usr/bin/stat -f %l "$target" 2>/dev/null); then
    :
  else
    nlink=$(stat -c %h "$target")
  fi
  if [ "$nlink" != 1 ]; then
    echo "Refusing hardlinked $label (nlink=$nlink): $target" >&2
    exit 1
  fi
}

require_absent_output() {
  local target=$1
  local label=$2
  if [ -e "$target" ] || [ -L "$target" ]; then
    echo "Refusing existing or symlinked output $label: $target" >&2
    exit 1
  fi
}

# Validate the entire bundle layout, all ancestor directories, every input
# binary, and all receipt output destinations before creating the signing
# keychain or modifying any file.
require_dir_not_symlink "$release" "release directory"

if [ -e "$release/assets" ] || [ -L "$release/assets" ]; then
  require_dir_not_symlink "$release/assets" "assets directory"
fi
if [ -e "$release/assets/native" ] || [ -L "$release/assets/native" ]; then
  require_dir_not_symlink "$release/assets/native" "assets/native directory"
fi

cli_bin=
if [ -e "$release/hack" ] || [ -L "$release/hack" ]; then
  require_regular_single_link_file "$release/hack" "CLI executable"
  cli_bin=hack-rust
  compat_bin=hack
elif [ -e "$release/hack-cli" ] || [ -L "$release/hack-cli" ]; then
  require_regular_single_link_file "$release/hack-cli" "CLI executable"
  cli_bin=hack-cli
  compat_bin=hack-cli-compat
else
  echo "Missing CLI executable ($release/hack or $release/hack-cli)" >&2
  exit 1
fi

native_bin=
if [ -e "$release/assets/native/hack-native" ] || [ -L "$release/assets/native/hack-native" ]; then
  require_dir_not_symlink "$release/assets" "assets directory"
  require_dir_not_symlink "$release/assets/native" "assets/native directory"
  require_regular_single_link_file "$release/assets/native/hack-native" "native runtime executable"
  native_bin=assets/native/hack-native
elif [ -e "$release/hack-native" ] || [ -L "$release/hack-native" ]; then
  require_regular_single_link_file "$release/hack-native" "native runtime executable"
  native_bin=hack-native
else
  echo "Missing native runtime executable ($release/assets/native/hack-native or $release/hack-native)" >&2
  exit 1
fi

require_regular_single_link_file "$release/$cli_bin" "Rust CLI executable"
require_regular_single_link_file "$release/$compat_bin" "compatibility CLI executable"
for helper in hack-config-compiler hack-lifecycle-supervisor; do
  require_regular_single_link_file "$release/$helper" "helper binary $helper"
done

# A bundle that carries either hack-vmm or hack-image-store must carry both, and
# both are then signed and notarized.
has_vmm=false
if [ -e "$release/assets/native/hack-vmm" ] || [ -L "$release/assets/native/hack-vmm" ] ||
  [ -e "$release/assets/native/hack-image-store" ] || [ -L "$release/assets/native/hack-image-store" ]; then
  require_dir_not_symlink "$release/assets" "assets directory"
  require_dir_not_symlink "$release/assets/native" "assets/native directory"
  require_regular_single_link_file "$release/assets/native/hack-vmm" "hack-vmm binary"
  require_regular_single_link_file "$release/assets/native/hack-image-store" "hack-image-store binary"
  has_vmm=true
fi

# When any libkrun/libkrunfw dylib is staged, both must be present as regular
# single-link files alongside hack-vmm so every shipped dylib is signed and notarized.
has_vmm_dylibs=false
vmm_dylibs=(assets/native/libkrun.dylib assets/native/libkrunfw.5.dylib)
for dylib in "${vmm_dylibs[@]}"; do
  if [ -e "$release/$dylib" ] || [ -L "$release/$dylib" ]; then
    has_vmm_dylibs=true
    break
  fi
done
if [ "$has_vmm_dylibs" = true ]; then
  if [ "$has_vmm" != true ]; then
    echo "Refusing libkrun dylibs without hack-vmm and hack-image-store" >&2
    exit 1
  fi
  require_dir_not_symlink "$release/assets" "assets directory"
  require_dir_not_symlink "$release/assets/native" "assets/native directory"
  for dylib in "${vmm_dylibs[@]}"; do
    require_regular_single_link_file "$release/$dylib" "VMM dylib $(basename "$dylib")"
  done
fi

require_absent_output "$release/notarization.json" "notarization receipt"
require_absent_output "$release/notarized-binaries.sha256" "notarized binary checksums"

work=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/hack-stable-sign.XXXXXX")
chmod 700 "$work"
keychain="$work/signing.keychain-db"
cleanup() {
  security delete-keychain "$keychain" >/dev/null 2>&1 || true
  rm -rf "$work"
}
trap cleanup EXIT

: "${APPLE_CERTIFICATE_P12:?Missing Apple signing certificate}"
: "${APPLE_CERTIFICATE_PASSWORD:?Missing Apple certificate password}"
: "${APPLE_ID:?Missing Apple notarization account}"
: "${APPLE_ID_PASSWORD:?Missing Apple notarization password}"
: "${APPLE_TEAM_ID:?Missing Apple team ID}"
password=$(openssl rand -hex 32)
security create-keychain -p "$password" "$keychain"
security set-keychain-settings -lut 7200 "$keychain"
security unlock-keychain -p "$password" "$keychain"
printf '%s' "$APPLE_CERTIFICATE_P12" | base64 -D > "$work/identity.p12"
security import "$work/identity.p12" -k "$keychain" -P "$APPLE_CERTIFICATE_PASSWORD" -T /usr/bin/codesign
rm "$work/identity.p12"
security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$password" "$keychain" >/dev/null
security list-keychains -d user -s "$keychain" "$HOME/Library/Keychains/login.keychain-db"
identity=$(security find-identity -v -p codesigning "$keychain" |
  awk -v team="($APPLE_TEAM_ID)\"" '!selected && /"Developer ID Application: / && $NF == team {print $2; selected = 1}')
# An explicit exit: the macOS runners run this under the system bash 3.2, where
# a failed [[ ]] on its own line does not stop a `set -e` script.
if ! [[ "$identity" =~ ^[[:xdigit:]]{40}$ ]]; then
  echo "No valid Developer ID Application identity for the requested team" >&2
  exit 1
fi
sign=(--force --timestamp --options runtime --sign "$identity" --keychain "$keychain")
sign_dylib=(--force --timestamp --sign "$identity" --keychain "$keychain")

codesign "${sign[@]}" --entitlements "$scripts/cli.entitlements" "$release/$compat_bin"
codesign "${sign[@]}" "$release/$cli_bin"
for name in "$native_bin" hack-config-compiler hack-lifecycle-supervisor; do
  codesign "${sign[@]}" --preserve-metadata=entitlements "$release/$name"
done

notarized_bins=("$cli_bin" "$compat_bin" "$native_bin" hack-config-compiler hack-lifecycle-supervisor)
plain_bins=("$cli_bin" "$compat_bin" "$native_bin" hack-config-compiler hack-lifecycle-supervisor)
if [ "$has_vmm" = true ]; then
  codesign "${sign[@]}" "$release/assets/native/hack-image-store"
  codesign "${sign[@]}" --entitlements "$scripts/vmm.entitlements" "$release/assets/native/hack-vmm"
  codesign --display --entitlements - --xml "$release/assets/native/hack-vmm" > "$work/vmm-entitlements.plist"
  test "$(/usr/libexec/PlistBuddy -c 'Print :com.apple.security.hypervisor' "$work/vmm-entitlements.plist")" = true
  test "$(/usr/libexec/PlistBuddy -c 'Print :com.apple.security.cs.disable-library-validation' "$work/vmm-entitlements.plist")" = true
  notarized_bins+=(assets/native/hack-vmm assets/native/hack-image-store)
  plain_bins+=(assets/native/hack-image-store)
fi
if [ "$has_vmm_dylibs" = true ]; then
  for dylib in "${vmm_dylibs[@]}"; do
    codesign "${sign_dylib[@]}" "$release/$dylib"
    notarized_bins+=("$dylib")
    plain_bins+=("$dylib")
  done
fi

# Keep hack, hack-native, helpers, and hack-image-store free of the hypervisor entitlement.
for name in "${plain_bins[@]}"; do
  entitlements_file="$work/entitlements-$(basename "$name").plist"
  codesign --display --entitlements - --xml "$release/$name" > "$entitlements_file"
  if [ -s "$entitlements_file" ] &&
    /usr/libexec/PlistBuddy -c 'Print :com.apple.security.hypervisor' "$entitlements_file" >/dev/null 2>&1; then
    echo "Unexpected hypervisor entitlement on $name" >&2
    exit 1
  fi
done

mkdir -m 700 "$work/bin"
for name in "${notarized_bins[@]}"; do
  codesign --verify --strict "$release/$name"
  cp -p "$release/$name" "$work/bin/"
done
ditto -c -k --keepParent "$work/bin" "$work/binaries.zip"
xcrun notarytool submit "$work/binaries.zip" --apple-id "$APPLE_ID" --password "$APPLE_ID_PASSWORD" \
  --team-id "$APPLE_TEAM_ID" --wait --timeout 30m --output-format json > "$work/notary.json"
status=$(plutil -extract status raw "$work/notary.json")
id=$(plutil -extract id raw "$work/notary.json")
printf 'Apple notarization %s: %s\n' "$id" "$status"
test "$status" = Accepted

# Raw executables cannot be stapled. Keep their final signed hashes with
# Apple's receipt so the archived bytes can be matched to the submission.
# Write via noclobber (O_CREAT|O_EXCL) so preexisting symlinks are never followed.
(cd "$release" && shasum -a 256 "${notarized_bins[@]}" > "$work/notarized-binaries.sha256")
require_absent_output "$release/notarization.json" "notarization receipt"
require_absent_output "$release/notarized-binaries.sha256" "notarized binary checksums"
(set -C; cat "$work/notary.json" > "$release/notarization.json")
(set -C; cat "$work/notarized-binaries.sha256" > "$release/notarized-binaries.sha256")
