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
for name in hack hack-rust assets/native/hack-native assets/native/hack-vmm assets/native/hack-image-store assets/native/libkrun.dylib assets/native/libkrunfw.5.dylib hack-config-compiler hack-lifecycle-supervisor; do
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
unset HACK_NATIVE_HOME HACK_NATIVE_BINARY HACK_RUNTIME_BACKEND HACK_ASSETS_DIR
unset HACK_GLOBAL_CONFIG_PATH HACK_NATIVE_VMM HACK_VMM_BINARY HACK_VMM_LIBKRUN
unset HACK_VM_AGENT_BINARY HACK_IMAGE_STORE_BINARY HACK_CANDIDATE_DEFAULT
mkdir -p "$HOME"
# The slim installer skips host dependency setup and installs the same relative
# runtime files as the standard archive installer. Verify the installed bytes.
bash "$release/install-codex-slim.sh"
bash scripts/check-installed-release-cli.sh "$release" "$HACK_INSTALL_BIN/hack-real"
test "$(stat -f %Lp "$HACK_INSTALL_ASSETS/native/hack-vm-agent")" = 755
# Install a second time: a reinstall must replace the installed files, including
# the witness that has no owner write permission, and keep bytes and modes.
bash "$release/install-codex-slim.sh"
bash scripts/check-installed-release-cli.sh "$release" "$HACK_INSTALL_BIN/hack-real"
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
# The hosted runner need not support nested virtualization. A complete
# archive must still be recognized and selection must not perform setup.
expected=compose
reason=vm_unverified
case "$(/usr/sbin/sysctl -n kern.hv_support 2>/dev/null || true)" in
  1) expected=native; reason=eligible ;;
  0) reason=vm_unavailable ;;
esac
check_default() {
  "$1" config get --global runtime.engine --json |
    jq -e --arg expected "$expected" --arg reason "$reason" '
      .data.engine == $expected and .data.engine_source == "default"
      and .data.engine_reason == $reason and .data.native_available'
}
check_default "$release/hack-rust"
check_default "$release/hack"
check_default "$hack"
check_default "$HACK_INSTALL_BIN/hack"
test ! -e "$HACK_HOME/native-runtime"
# Exercise install.sh as well as the slim wrapper. Only system tools are on
# PATH, the install bin is already listed, and stdin declines global setup.
standard="$work/standard"
(
  export HOME="$standard"
  export HACK_HOME="$HOME/.hack"
  export HACK_INSTALL_BIN="$HACK_HOME/bin" HACK_INSTALL_ASSETS="$HACK_HOME/assets"
  mkdir -p "$HOME"
  if [ "$expected" = compose ]; then
    unset HACK_INSTALL_NONINTERACTIVE
  fi
  PATH="$HACK_INSTALL_BIN:/usr/bin:/bin" /bin/bash "$release/install.sh" <<< n > "$work/install-output"
  bash scripts/check-installed-release-cli.sh "$release" "$HACK_INSTALL_BIN/hack"
  if [ "$expected" = native ]; then
    grep -Fxq 'Next: hack native setup' "$work/install-output"
    if grep -q 'global install did not finish' "$work/install-output"; then
      exit 1
    fi
  else
    grep -Fxq 'Next: hack global install' "$work/install-output"
  fi
  # Even a runner without virtualization can check the noninteractive native path.
  HACK_INSTALL_NONINTERACTIVE=1 HACK_RUNTIME_BACKEND=native \
    PATH="$HACK_INSTALL_BIN:/usr/bin:/bin" /bin/bash "$release/install.sh" > "$work/install-native"
  grep -Fxq 'Next: hack native setup' "$work/install-native"
  bash scripts/check-installed-release-cli.sh "$release" "$HACK_INSTALL_BIN/hack"
  cmp "$release/assets/native/SHA256SUMS" "$HACK_INSTALL_ASSETS/native/SHA256SUMS"
  check_default "$HACK_INSTALL_BIN/hack"
  test ! -e "$HACK_HOME/native-runtime"
  test ! -e "$HOME/.hack-next"
)
HACK_RUNTIME_BACKEND=compose "$hack" config get --global runtime.engine --json |
  jq -e '.data.engine == "compose" and .data.engine_source == "environment"'
# Even with a complete installation in HOME, a partial relocation cannot
# borrow its helpers from there.
mkdir -p "$work/incomplete/native"
cp -p "$release/assets/native/hack-native" "$work/incomplete/native/"
HACK_ASSETS_DIR="$work/incomplete" "$hack" config get --global runtime.engine --json |
  jq -e '.data.engine == "compose" and .data.engine_reason == "bundle_missing"
    and (.data.native_available | not)'
# Test selection through the normal installed CLI without a VM or daemon.
mkdir -p "$work/fakes" "$work/new/.hack" "$work/old/.hack"
cat > "$work/fakes/docker" <<'DOCKER'
#!/bin/sh
echo "$1" >> "$HOME/docker-calls"
test -z "$APP_VALUE" || exit 98
case "$1" in
  info) test ! -f "$HOME/offline" || exit 1; echo fixture-id ;;
  compose) exit 96 ;;
  ps) exit 0 ;;
  volume) test "$4" = label=com.docker.compose.project=example || exit 97
          echo '"example"' ;;
  *) exit 99 ;;
esac
DOCKER
chmod 700 "$work/fakes/docker"
echo '{"schema_version":1,"name":"example","services":{}}' > "$work/new/.hack/hack.project.json"
echo '{"name":"example"}' > "$work/old/.hack/hack.config.json"
printf 'name: example\nservices: {}\nvolumes:\n  db: {}\n' > "$work/old/.hack/docker-compose.yml"
project_engine() {
  (cd "$1" && PATH="$work/fakes:/usr/bin:/bin" APP_VALUE=fixture \
    "$standard/.hack/bin/hack" config get runtime.engine --json)
}
project_engine "$work/new" | jq -e --arg expected "$expected" '.data.engine == $expected'
test ! -e "$HOME/docker-calls"
# Explicit settings win even if no current bundle can be used. An explicit
# selection must not trigger fallback preflight or examine project inventory.
HACK_NATIVE_VMM=invalid HACK_ASSETS_DIR="$work/incomplete" HACK_RUNTIME_BACKEND=native project_engine "$work/old" |
  jq -e '.data.engine_source == "environment" and .data.engine == "native"
    and .data.native_available == false'
HACK_ASSETS_DIR="$work/incomplete" HACK_RUNTIME_BACKEND=compose project_engine "$work/new" |
  jq -e '.data.engine == "compose" and .data.native_available == false'
test ! -e "$HOME/docker-calls"
# An offline listing cannot use the uninspected machine default for this row.
jq -n --arg root "$work/old" '{version:1,projects:[{id:"id-example",name:"example",
  repoRoot:$root,projectDir:($root+"/.hack"),projectDirName:".hack",
  createdAt:"2026-01-01T00:00:00.000Z",lastSeenAt:"2026-01-01T00:00:00.000Z"}]}' \
  > "$HACK_HOME/projects.json"
HACK_NATIVE_VMM=invalid PATH="$work/fakes:/usr/bin:/bin" \
  "$standard/.hack/bin/hack" projects --project example --observe --json |
  jq -e '.data.runtime_requested == false and (.data.projects | length) == 1
    and .data.projects[0].engine != "native" and .data.projects[0].engine_reason == null'
HACK_NATIVE_VMM=invalid PATH="$work/fakes:/usr/bin:/bin" \
  "$standard/.hack/bin/hack" projects --observe --json |
  jq -e '.data.runtime_requested == false'
test ! -e "$HOME/docker-calls"
project_engine "$work/old" |
  jq -e '.data.engine == "compose" and .data.engine_reason == "compose_data"'
grep -qx volume "$HOME/docker-calls"
# The standard CLI reads the registry beside the caller's global config.
# Prove that both other homes contain a usable, conflicting registration.
(
  source_registry="$HACK_HOME/projects.json"
  export HOME="$work/registry-user"
  export HACK_HOME="$HOME/cli"
  export HACK_NATIVE_HOME="$HOME/runtime"
  export HACK_GLOBAL_CONFIG_PATH="$HOME/selected/hack.config.json"
  unset HACK_INSTALL_BIN HACK_INSTALL_ASSETS
  mkdir -m 700 "$HOME"
  cd "$HOME"
  for name in selected cli runtime; do
    dir="$HOME/$name"
    mkdir -m 700 "$dir"
    if [ "$name" = selected ]; then
      cp "$source_registry" "$dir/projects.json"
      chmod 600 "$dir/projects.json"
    else
      jq --arg id "$name" --arg other "$work/new" '
        .projects[0] |= (.id = $id | .repoRoot = $other |
          .projectDir = ($other + "/.hack") |
          .autostart = {branch:null,paused:false,lastResult:null,lastAttemptBootId:null})
      ' "$source_registry" > "$dir/projects.json"
      chmod 400 "$dir/projects.json"
    fi
    cp "$dir/projects.json" "$HOME/$name.before"
    stat -f '%u:%g:%Lp' "$dir/projects.json" > "$HOME/$name.mode"
  done
  for name in cli runtime; do
    HACK_HOME="$HOME/$name" HACK_GLOBAL_CONFIG_PATH= PATH="$work/fakes:/usr/bin:/bin" \
      "$standard/.hack/bin/hack" projects --project example --observe --json |
      jq -e --arg id "$name" --arg root "$work/new" '
        (.data.projects | length == 1) and (.data.projects[0] |
          .project_id == $id and .repo_root == $root and
          .autostart.enabled == true and .autostart.state == "on")'
  done
  test ! -e "$HOME/docker-calls"
  PATH="$work/fakes:/usr/bin:/bin" "$standard/.hack/bin/hack" \
    config get runtime.engine --project example --json |
    jq -e '.data.engine == "compose" and .data.engine_reason == "compose_data"'
  grep -qx volume "$HOME/docker-calls"
  : > "$HOME/docker-calls"
  PATH="$work/fakes:/usr/bin:/bin" "$standard/.hack/bin/hack" \
    projects --project example --observe --runtime --json |
    jq -e --arg root "$work/old" '
      .data.runtime_requested and (.data.projects | length == 1) and
      (.data.projects[0] | .repo_root == $root and .project_id == "id-example"
       and .engine_reason == "compose_data" and .engine == "compose"
       and .autostart.enabled == false)'
  grep -qx volume "$HOME/docker-calls"
  for name in selected cli runtime; do
    file="$HOME/$name/projects.json"
    cmp "$HOME/$name.before" "$file"
    stat -f '%u:%g:%Lp' "$file" | cmp - "$HOME/$name.mode"
  done
  test ! -e "$HOME/.hack/projects.json"
)
touch "$HOME/offline"
if project_engine "$work/old" > "$work/refusal.json"; then
  echo 'Offline Docker inventory must refuse implicit selection' >&2
  exit 1
fi
jq -e '.error.code == "E_COMPOSE_FAILED"' "$work/refusal.json"
calls=$(wc -l < "$HOME/docker-calls")
echo '{"name":"example","runtime":{"engine":"compose"}}' > "$work/old/.hack/hack.config.json"
HACK_NATIVE_VMM=invalid project_engine "$work/old" |
  jq -e '.data.engine_source == "project" and .data.engine == "compose"'
HACK_NATIVE_VMM=invalid HACK_RUNTIME_BACKEND=native project_engine "$work/old" |
  jq -e '.data.engine_source == "environment" and .data.engine == "native"'
HACK_RUNTIME_BACKEND=compose project_engine "$work/new" |
  jq -e '.data.engine_source == "environment" and .data.engine == "compose"'
test "$calls" = "$(wc -l < "$HOME/docker-calls")"
"$hack" config set --global runtime.engine native --json | jq -e \
  '.data.engine == "native" and .data.engine_source == "global"'
HACK_NATIVE_VMM=invalid project_engine "$work/new" |
  jq -e '.data.engine_source == "global" and .data.engine == "native"'
HACK_NATIVE_VMM=invalid project_engine "$work/old" |
  jq -e '.data.engine_source == "project" and .data.engine == "compose"'
test "$calls" = "$(wc -l < "$HOME/docker-calls")"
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
  check_default "$work/relocated-bin/hack"
