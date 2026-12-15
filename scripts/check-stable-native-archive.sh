#!/usr/bin/env bash
# Exercise the same relocatable, signed archive used by the stable release.
set -euo pipefail
work=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/hack-stable-check.XXXXXX")
trap 'rm -rf "$work"' EXIT
# A restrictive extraction must still produce a bootable installed agent.
(umask 077; tar -xzf "$1" -C "$work")
archives=("$work"/hack-*-release)
test "${#archives[@]}" = 1
release=${archives[0]}
(cd "$release" && shasum -a 256 --check notarized-binaries.sha256)
test "$(plutil -extract status raw "$release/notarization.json")" = Accepted
for name in hack assets/native/hack-native assets/native/hack-vmm assets/native/hack-image-store assets/native/libkrun.dylib assets/native/libkrunfw.5.dylib hack-config-compiler hack-lifecycle-supervisor; do
  codesign --verify --strict "$release/$name"
done
codesign --display --entitlements - --xml "$release/assets/native/hack-vmm" > "$work/vmm-entitlements.plist"
test "$(/usr/libexec/PlistBuddy -c 'Print :com.apple.security.hypervisor' "$work/vmm-entitlements.plist")" = true
test "$(stat -f %Lp "$release/assets/native")" = 700
test -x "$release/assets/native/hack-relay-guest"
test -x "$release/assets/native/hack-storage-root-witness"
test -x "$release/assets/native/hack-vmm"
test -x "$release/assets/native/hack-image-store"
test "$(stat -f %Lp "$release/assets/native/hack-vm-agent")" = 700
test -s "$release/assets/native/native-storage-tool.json"
test -s "$release/assets/native/provider-pins.json"
test -s "$release/assets/native/libkrun.dylib"
test -s "$release/assets/native/libkrunfw.5.dylib"
test -s "$release/assets/native/storage-template.ext4.zst"
test -s "$release/assets/native/overlay-template.ext4.zst"
test -s "$release/assets/native/agent-rootfs.tar.gz"
if [ -f packages/runtime-core/src/provider/artifact.rs ]; then
  bash scripts/check-pinned-agent-rootfs.sh "$release/assets/native/agent-rootfs.tar.gz"
fi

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
test "$(stat -f %Lp "$HACK_INSTALL_ASSETS/native/hack-vm-agent")" = 755
# Install a second time: a reinstall must replace the installed files, including
# the witness that has no owner write permission, and keep bytes and modes.
bash "$release/install-codex-slim.sh"
for name in hack-native hack-relay-guest hack-storage-root-witness hack-vmm hack-image-store hack-vm-agent SHA256SUMS native-storage-tool.json provider-pins.json libkrun.dylib libkrunfw.5.dylib storage-template.ext4.zst overlay-template.ext4.zst agent-rootfs.tar.gz; do
  cmp "$release/assets/native/$name" "$HACK_INSTALL_ASSETS/native/$name"
  mode=$(stat -f %Lp "$release/assets/native/$name")
  if [ "$name" = hack-vm-agent ]; then
    test "$mode" = 700
    mode=755
  fi
  test "$(stat -f %Lp "$HACK_INSTALL_ASSETS/native/$name")" = "$mode"
done
test "$(find "$HACK_INSTALL_ASSETS/native" -mindepth 1 | wc -l | tr -d ' ')" = 14
(cd "$HACK_INSTALL_ASSETS/native" && shasum -a 256 hack-vm-agent | cmp - SHA256SUMS)
test "$(stat -f %Lp "$HACK_INSTALL_ASSETS/native")" = 700
# Verify the hardened-runtime signed hack-vmm loads both libkrun and libkrunfw.5.dylib
# without DYLD_LIBRARY_PATH (which macOS hardened runtime ignores).
env -u DYLD_LIBRARY_PATH \
  "$HACK_INSTALL_ASSETS/native/hack-vmm" inspect-abi --libkrun "$HACK_INSTALL_ASSETS/native/libkrun.dylib" |
  jq -e '.all_required_present == true and .krunfw_loadable == true'
bun -e '
  import { join } from "node:path";
  import { resolveNativeAuthoredStorageTool } from "./src/backends/native-authored-storage-tool.ts";
  const tool = await resolveNativeAuthoredStorageTool(join(process.env.HACK_INSTALL_ASSETS, "native/hack-native"));
  await tool.close();
'
hack="$HACK_INSTALL_BIN/hack-real"
"$hack" config get --global runtime.engine --json | jq -e \
  '.data.engine == "compose" and .data.engine_source == "default" and .data.native_available'
"$hack" config set --global runtime.engine native --json | jq -e \
  '.data.engine == "native" and .data.engine_source == "global"'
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
  jq -e '.data.native_available'
