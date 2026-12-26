#!/bin/sh
# Development only: build the libkrun that a Linux Direct VM bundle needs. The
# source is the commit in packages/runtime-core/provider-patches/hack-vmm.json
# with Hack's patch, plus one later upstream fix. It installs nothing.
set -eu
umask 022
if [ "$#" -ne 1 ]; then
  echo 'Usage: scripts/build-linux-libkrun.sh /absolute/new/directory' >&2
  exit 64
fi
out=$1
case "$out" in /*) ;; *) echo 'The output must be an absolute path' >&2; exit 64 ;; esac
[ "$(uname -s)" = Linux ] || { echo 'This script builds on Linux only' >&2; exit 69; }
if [ -e "$out" ] || [ -L "$out" ]; then
  echo 'Refusing to replace an existing output path' >&2
  exit 73
fi
case "$(rustc --version)" in "rustc 1.97.1 "*) ;; *) echo 'Pinned Rust 1.97.1 is required' >&2; exit 69 ;; esac
repo=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd -P)
recipe=$repo/packages/runtime-core/provider-patches
source=https://github.com/smol-machines/libkrun.git
commit=477593c9e2cc4aaac3effa228244aaf4ab6f6970
# "virtio: handle buffers across adjacent guest memory regions". The x86_64
# firmware splits guest RAM into regions that touch. Without this fix, libkrun
# drops a disk read that crosses such a boundary and the guest waits forever.
fix=39cd605e05e18541f23e153b339f5d184d0828f5
grep -q "\"commit\": \"$commit\"" "$recipe/hack-vmm.json" || {
  echo 'The provider recipe pins another libkrun commit. Review both pins first.' >&2
  exit 65
}
mkdir "$out"
git -C "$out" init -q source
cd "$out/source"
git fetch -q --depth 1 "$source" "$commit"
git checkout -q --detach FETCH_HEAD
[ "$(git rev-parse HEAD)" = "$commit" ]
git apply "$recipe"/libkrun/0001-*.patch
git fetch -q --depth 2 "$source" "$fix"
git diff "$fix^" "$fix" | git apply
RUSTFLAGS="--remap-path-prefix=$out=/build" CARGO_TARGET_DIR="$out/target" \
  cargo build --locked --release --jobs "${HACK_LINUX_DIRECT_JOBS:-4}" \
  -p libkrun --features blk,net
install -m 644 "$out/target/release/libkrun.so" "$out/libkrun.so"
printf '%s\n' "$out/libkrun.so"
