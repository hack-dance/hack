#!/usr/bin/env bash
# Both installers rename the archive's two CLI executables. For the slim
# installer, pass hack-real here because bin/hack is a shell wrapper.
set -euo pipefail
release=$1
frontend=$2
companion="$(dirname "$frontend")/hack-cli-compat"
test -x "$frontend"
test -x "$companion"
cmp "$release/hack-rust" "$frontend"
cmp "$release/hack" "$companion"
