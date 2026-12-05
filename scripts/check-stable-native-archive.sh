#!/usr/bin/env bash
# Exercise the same relocatable, signed archive used by the stable release.
set -euo pipefail
work=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/hack-stable-check.XXXXXX")
trap 'rm -rf "$work"' EXIT
tar -xzf "$1" -C "$work"
archives=("$work"/hack-*-release)
test "${#archives[@]}" = 1
release=${archives[0]}
(cd "$release" && shasum -a 256 --check notarized-binaries.sha256)
test "$(plutil -extract status raw "$release/notarization.json")" = Accepted
for name in hack assets/native/hack-native hack-config-compiler hack-lifecycle-supervisor; do
  codesign --verify --strict "$release/$name"
done
test "$(stat -f %Lp "$release/assets/native")" = 700
test -x "$release/assets/native/hack-relay-guest"
test -x "$release/assets/native/hack-storage-root-witness"
test -s "$release/assets/native/native-storage-tool.json"
printf '%s  %s\n' "$(jq -er .smolvm.archive_sha256 "$release/assets/native/provider-pins.json")" \
  "$release/assets/native/native-provider.tar.gz" | shasum -a 256 --check

export HOME="$work/home"
export HACK_HOME="$HOME/.hack"
export HACK_INSTALL_BIN="$HACK_HOME/bin"
export HACK_INSTALL_ASSETS="$HACK_HOME/assets"
export HACK_INSTALL_NONINTERACTIVE=1
export HACK_DAEMON_AUTOSTART_DISABLE=1
unset HACK_NATIVE_HOME HACK_NATIVE_BINARY HACK_RUNTIME_BACKEND
mkdir -p "$HOME"
# The slim installer skips host dependency setup and installs the same relative
# runtime files as the standard archive installer. Verify the installed bytes.
bash "$release/install-codex-slim.sh"
# Install a second time: a reinstall must replace the installed files, including
# the witness that has no owner write permission, and keep bytes and modes.
bash "$release/install-codex-slim.sh"
for name in hack-native hack-relay-guest hack-storage-root-witness native-storage-tool.json provider-pins.json native-provider.tar.gz; do
  cmp "$release/assets/native/$name" "$HACK_INSTALL_ASSETS/native/$name"
  test "$(stat -f %Lp "$HACK_INSTALL_ASSETS/native/$name")" = "$(stat -f %Lp "$release/assets/native/$name")"
done
test "$(find "$HACK_INSTALL_ASSETS/native" -mindepth 1 | wc -l | tr -d ' ')" = 6
test "$(stat -f %Lp "$HACK_INSTALL_ASSETS/native")" = 700
bun -e '
  import { join } from "node:path";
  import { resolveNativeAuthoredStorageTool } from "./src/backends/native-authored-storage-tool.ts";
  const tool = await resolveNativeAuthoredStorageTool(join(process.env.HACK_INSTALL_ASSETS, "native/hack-native"));
  await tool.close();
'
hack="$HACK_INSTALL_BIN/hack-real"
"$hack" config get --global runtime.engine --json | jq -e \
  '.data.engine == "native" and .data.engine_source == "default-native" and .data.engine_reason == "apple_silicon_bundled_native" and .data.native_available'
"$hack" config set --global runtime.engine compose --json | jq -e \
  '.data.engine == "compose" and .data.engine_source == "global" and .data.engine_reason == "global_config"'
"$hack" config set --global runtime.engine native --json | jq -e \
  '.data.engine == "native" and .data.engine_source == "global" and .data.engine_reason == "global_config"'
if "$hack" native setup --json > "$work/setup.json"; then
  echo 'Expected the fresh install to request download consent' >&2
  exit 1
fi
jq -e '.error.code == "E_INTERACTIVE_REQUIRED"' "$work/setup.json"
test ! -e "$HOME/.hack-next"

# Check the existing asset-directory override when binaries and assets have
# unrelated install paths. There is no relative native path beside this copy.
mkdir "$work/relocated-bin" "$work/relocated-assets"
cp "$hack" "$work/relocated-bin/hack"
cp -pR "$HACK_INSTALL_ASSETS/native" "$work/relocated-assets/native"
HACK_ASSETS_DIR="$work/relocated-assets" HOME="$work/other-home" HACK_HOME="$work/other-hack-home" \
  "$work/relocated-bin/hack" config get --global runtime.engine --json |
  jq -e '.data.engine == "native" and .data.engine_source == "default-native" and .data.native_available'
