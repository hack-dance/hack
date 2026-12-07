#!/usr/bin/env bash
set -euo pipefail

# shellcheck source=/dev/null
source dev-container-features-test-lib

check "pinned version matches 5.0.0-next.35" bash -c 'hack --version | grep -Fq "5.0.0-next.35"'
check "hack-v5 matches hack" bash -c '[ "$(hack --version)" = "$(hack-v5 --version)" ]'
check "hack doctor --json emits valid JSON shape" bash -c '
  set +e
  out=$(hack doctor --json)
  rc=$?
  set -e
  [ "$rc" -eq 0 ] || [ "$rc" -eq 1 ]
  printf "%s\n" "$out" | grep -Fq "\"checks\""
  printf "%s\n" "$out" | grep -Fq "\"summary\""
'

reportResults
