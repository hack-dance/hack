#!/usr/bin/env bash
# Run on the isolated Apple Silicon release runner after the files are staged.
set -euo pipefail
umask 077

release=$1
scripts=$(cd "$(dirname "$0")" && pwd -P)
work=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/hack-stable-sign.XXXXXX")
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

cli_bin=
if [ -f "$release/hack" ] && [ ! -L "$release/hack" ]; then
  cli_bin=hack
elif [ -f "$release/hack-cli" ] && [ ! -L "$release/hack-cli" ]; then
  cli_bin=hack-cli
else
  echo "Missing CLI executable ($release/hack or $release/hack-cli)" >&2
  exit 1
fi

native_bin=
if [ -f "$release/assets/native/hack-native" ] && [ ! -L "$release/assets/native/hack-native" ]; then
  native_bin=assets/native/hack-native
elif [ -f "$release/hack-native" ] && [ ! -L "$release/hack-native" ]; then
  native_bin=hack-native
else
  echo "Missing native runtime executable ($release/assets/native/hack-native or $release/hack-native)" >&2
  exit 1
fi

codesign "${sign[@]}" --entitlements "$scripts/cli.entitlements" "$release/$cli_bin"
for name in "$native_bin" hack-config-compiler hack-lifecycle-supervisor; do
  codesign "${sign[@]}" --preserve-metadata=entitlements "$release/$name"
done

notarized_bins=("$cli_bin" "$native_bin" hack-config-compiler hack-lifecycle-supervisor)
if [ -L "$release/assets/native/hack-vmm" ]; then
  echo "Refusing symlinked hack-vmm binary: $release/assets/native/hack-vmm" >&2
  exit 1
fi
if [ -f "$release/assets/native/hack-vmm" ]; then
  codesign "${sign[@]}" --entitlements "$scripts/vmm.entitlements" "$release/assets/native/hack-vmm"
  codesign --display --entitlements - --xml "$release/assets/native/hack-vmm" > "$work/vmm-entitlements.plist"
  test "$(/usr/libexec/PlistBuddy -c 'Print :com.apple.security.hypervisor' "$work/vmm-entitlements.plist")" = true
  notarized_bins+=(assets/native/hack-vmm)
fi

# Keep hack and hack-native free of the hypervisor entitlement.
for name in "$cli_bin" "$native_bin"; do
  entitlements_file="$work/entitlements-$(basename "$name").plist"
  codesign --display --entitlements - --xml "$release/$name" > "$entitlements_file"
  if [ -s "$entitlements_file" ] &&
    /usr/libexec/PlistBuddy -c 'Print :com.apple.security.hypervisor' "$entitlements_file" >/dev/null 2>&1; then
    echo "Unexpected hypervisor entitlement on $name" >&2
    exit 1
  fi
done

mkdir "$work/bin"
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

# Raw executables cannot be stapled. Keep their hashes with Apple's receipt so
# the archived bytes can be matched to the submission.
cp "$work/notary.json" "$release/notarization.json"
(cd "$release" && shasum -a 256 "${notarized_bins[@]}" > notarized-binaries.sha256)
