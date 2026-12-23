#!/usr/bin/env bash
# The CLI embeds the Native HTTP probe and the managed environment launcher.
# In Actions add Zig to subsequent steps. Container build stages pass their
# own tool directory and set PATH only in the builder.
set -euo pipefail
repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
case "$(uname -sm)" in
  "Linux x86_64"|"Linux amd64")
    platform=x86_64-linux
    checksum=02aa270f183da276e5b5920b1dac44a63f1a49e55050ebde3aecc9eb82f93239
    ;;
  "Linux aarch64"|"Linux arm64")
    platform=aarch64-linux
    checksum=958ed7d1e00d0ea76590d27666efbf7a932281b3d7ba0c6b01b0ff26498f667f
    ;;
  "Darwin arm64")
    platform=aarch64-macos
    checksum=3cc2bab367e185cdfb27501c4b30b1b0653c28d9f73df8dc91488e66ece5fa6b
    ;;
  "Darwin x86_64")
    platform=x86_64-macos
    checksum=375b6909fc1495d16fc2c7db9538f707456bfc3373b14ee83fdd3e22b3d43f7f
    ;;
  *) echo "Unsupported Zig build host" >&2; exit 69 ;;
esac

dir=${1:-"${RUNNER_TEMP:?}/cli-zig"}
archive="zig-$platform-0.15.2.tar.xz"
bash "$repo/scripts/fetch-zig.sh" 0.15.2 "$archive" "$checksum" "$dir"
tar -xf "$dir/$archive" -C "$dir" --strip-components=1
test "$("$dir/zig" version)" = 0.15.2
if (( $# == 0 )); then
  printf '%s\n' "$dir" >> "${GITHUB_PATH:?}"
fi
