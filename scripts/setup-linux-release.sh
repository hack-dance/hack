#!/usr/bin/env bash
# Linux release jobs run this once before Cargo. Local builds can pass the
# build command as arguments and use the pinned Zig already on PATH.
set -euo pipefail
repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
case "$(uname -sm)" in
  "Linux x86_64"|"Linux amd64") arch=x86_64 ;;
  "Linux aarch64"|"Linux arm64") arch=aarch64 ;;
  *) echo "Expected a Linux x86_64 or arm64 build host" >&2; exit 69 ;;
esac

linker="$repo/scripts/zig-linux-cc"
test -x "$linker"
cargo_var="CARGO_TARGET_${arch^^}_UNKNOWN_LINUX_GNU_LINKER"
cc_var="CC_${arch}_unknown_linux_gnu"
if (( $# )); then
  test "$(zig version)" = 0.15.2
  exec env "$cargo_var=$linker" "$cc_var=$linker" "$@"
fi

bash "$repo/scripts/setup-cli-zig.sh"
printf '%s=%s\n' "$cargo_var" "$linker" "$cc_var" "$linker" >> "${GITHUB_ENV:?}"
