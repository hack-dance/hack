#!/usr/bin/env bash
# Reuse the exact runtime pin. Re-signing any member would invalidate the pin.
set -euo pipefail
bundle=$1
pins=packages/runtime-core/provider-pins.json
url=$(jq -er .smolvm.url "$pins")
digest=$(jq -er .smolvm.archive_sha256 "$pins")
size=$(jq -er .smolvm.size_bytes "$pins")
archive="$bundle/native-provider.tar.gz"
curl --fail --silent --show-error --location --proto '=https' --proto-redir '=https' \
  --retry 3 --max-time 180 --max-filesize "$size" --output "$archive" "$url"
test "$(wc -c < "$archive" | tr -d '[:space:]')" = "$size"
printf '%s  %s\n' "$digest" "$archive" | shasum -a 256 --check
work=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/hack-native-provider.XXXXXX")
trap 'rm -rf "$work"' EXIT
tar -xzf "$archive" -C "$work"
provider="$work/$(jq -er .smolvm.directory "$pins")"
codesign --verify --strict "$provider/smolvm-bin"
codesign --verify --strict "$provider/lib/libkrun.dylib"
codesign --display --entitlements - --xml "$provider/smolvm-bin" > "$work/entitlements.plist"
test "$(/usr/libexec/PlistBuddy -c 'Print :com.apple.security.hypervisor' "$work/entitlements.plist")" = true
