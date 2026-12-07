#!/usr/bin/env bash
set -euo pipefail

# shellcheck source=/dev/null
source dev-container-features-test-lib

check "hack is on PATH" command -v hack
check "hack --version prints a Hack version" bash -c 'hack --version | grep -Eq "^hack v?[0-9]+\.[0-9]+\.[0-9]+"'
check "hack-v5 --version matches hack --version" bash -c '[ "$(hack --version)" = "$(hack-v5 --version)" ]'
check "companion binaries are installed" bash -c 'command -v hack-lifecycle-supervisor && command -v hack-config-compiler'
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
