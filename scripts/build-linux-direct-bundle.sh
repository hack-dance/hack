#!/bin/sh
# Development only: assemble a private Direct VM bundle for this Linux host.
# It installs nothing, changes no permissions and starts no VM. libkrun and its
# firmware are inputs because Hack does not publish or pin a Linux build yet.
set -eu
umask 022
usage() {
  echo 'Usage: scripts/build-linux-direct-bundle.sh /absolute/new/directory --libkrun FILE --libkrunfw FILE' >&2
  exit 64
}
[ "$#" -eq 5 ] || usage
out=$1
shift
libkrun=
libkrunfw=
while [ "$#" -gt 0 ]; do
  case "$1" in
    --libkrun) libkrun=$2 ;;
    --libkrunfw) libkrunfw=$2 ;;
    *) usage ;;
  esac
  shift 2
done
case "$out" in /*) ;; *) usage ;; esac
if [ "$(uname -s)" != Linux ]; then
  echo 'This bundle runs on Linux only. Use build-native-candidate.sh on Apple Silicon.' >&2
  exit 69
fi
case "$(uname -m)" in
  x86_64|aarch64) arch=$(uname -m) ;;
  *) echo 'A Direct VM supports x86_64 and aarch64 Linux hosts' >&2; exit 69 ;;
esac
for file in "$libkrun" "$libkrunfw"; do
  case "$file" in /*) ;; *) usage ;; esac
  [ -f "$file" ] || { echo "Missing library: $file" >&2; exit 66; }
done
if [ -e "$out" ] || [ -L "$out" ]; then
  echo 'Refusing to replace an existing output path' >&2
  exit 73
fi
repo=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd -P)
cd "$repo"
case "$(rustc --version)" in "rustc 1.97.1 "*) ;; *) echo 'Pinned Rust 1.97.1 is required' >&2; exit 69 ;; esac
[ "$(zig version)" = 0.15.2 ] || { echo 'Pinned Zig 0.15.2 is required' >&2; exit 69; }
guest=$arch-unknown-linux-musl
set -- "$(rustc --print target-libdir --target "$guest")"/libstd-*.rlib
[ -f "$1" ] || { echo "Install the pinned toolchain's $guest standard library first" >&2; exit 69; }

target=${HACK_LINUX_DIRECT_TARGET_DIR:-$repo/.hack-local/linux-direct-target}
jobs=${HACK_LINUX_DIRECT_JOBS:-4}
build() {
  cargo build --locked --release --jobs "$jobs" --target-dir "$target" "$@"
}
build --manifest-path packages/hack-cli/Cargo.toml --bin hack
build --manifest-path packages/runtime-core/Cargo.toml --bin hack-native \
  --features installed-candidate,native-config-plan,native-http-probe,native-stream-relay,environment-launcher
build --manifest-path packages/hack-vmm/Cargo.toml --bin hack-vmm
build --manifest-path packages/hack-image-store/Cargo.toml --bin hack-image-store
build --manifest-path packages/hack-vm-agent/Cargo.toml --bin hack-vm-agent --target "$guest"

mkdir "$out" "$out/lib"
for name in hack hack-native hack-vmm hack-image-store; do
  install -m 755 "$target/release/$name" "$out/$name"
done
install -m 755 "$target/$guest/release/hack-vm-agent" "$out/hack-vm-agent"
# The loader resolves the firmware by its ABI name from libkrun's directory.
install -m 644 "$libkrun" "$out/lib/libkrun.so"
install -m 644 "$libkrunfw" "$out/lib/libkrunfw.so.5"
(
  cd "$out"
  # The runtime checks the guest agent against this manifest before each boot.
  sha256sum hack hack-native hack-vmm hack-image-store hack-vm-agent \
    lib/libkrun.so lib/libkrunfw.so.5 > SHA256SUMS
)
# Load both libraries exactly as a launch does. The exit status covers libkrun's
# symbols, and the report says separately if its firmware can load.
if ! report=$("$out/hack-vmm" inspect-abi --libkrun "$out/lib/libkrun.so"); then
  echo "This libkrun cannot run on this host. Do not use $out" >&2
  exit 65
fi
case "$report" in
  *'"krunfw_loadable": true'*) ;;
  *) echo "The firmware does not load with this libkrun. Do not use $out" >&2; exit 65 ;;
esac
printf '%s\n' "$out"
