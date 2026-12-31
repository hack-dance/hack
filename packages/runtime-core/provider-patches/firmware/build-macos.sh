#!/usr/bin/env bash
# Validate both Linux outputs before compiling anything on the signing host.
set -euo pipefail
umask 077
[[ $# = 2 && ! -e $2 && ! -L $2 ]] || { echo "Expected a firmware directory and new library path" >&2; exit 2; }
src=$(cd "$1" && pwd -P) || exit 1
[[ -f $src/kernel.config && ! -L $src/kernel.config && -f $src/kernel.c && ! -L $src/kernel.c ]] || {
  echo 'Expected regular kernel.config and kernel.c files' >&2
  exit 1
}
(
  cd "$src" || exit 1
  shasum -a 256 -c - <<'HASHES'
30b5a9433e54fd7aaa4fb06948bee4fbb886fdfdda52f212317022cb4f15e7b0  kernel.config
55621c47bd15e0738239aff0c22013cf4d9bc2b5079303e893166ef83223d835  kernel.c
HASHES
) || { echo 'Firmware input verification failed' >&2; exit 1; }
[[ $(uname -sm) = 'Darwin arm64' ]] || { echo 'Use an Apple Silicon builder' >&2; exit 2; }
# The linker adds the local ad hoc signature required for the ABI check.
xcrun clang -arch arm64 -mmacosx-version-min=11 -fPIC -DABI_VERSION=5 -dynamiclib \
  -Wl,-install_name,@rpath/libkrunfw.5.dylib -Wl,-adhoc_codesign \
  "$src/kernel.c" -o "$2"
/usr/bin/codesign --verify --strict "$2"
