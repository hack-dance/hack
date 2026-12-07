#!/usr/bin/env bash
set -euo pipefail

# shellcheck source=/dev/null
source dev-container-features-test-lib

check "runs as non-root user vscode" bash -c '[ "$(id -un)" = "vscode" ]'
check "hack --version succeeds as vscode" bash -c 'hack --version | grep -Eq "^hack v?5\.0\.0-next\.[0-9]+"'
check "companion binaries are readable and executable as vscode" bash -c 'test -x /usr/local/bin/hack-lifecycle-supervisor && test -x /usr/local/bin/hack-config-compiler'
check "hack doctor --json emits valid JSON shape as vscode" bash -c '
  set +e
  out=$(hack doctor --json)
  rc=$?
  set -e
  [ "$rc" -eq 0 ] || [ "$rc" -eq 1 ]
  printf "%s\n" "$out" | grep -Fq "\"checks\""
  printf "%s\n" "$out" | grep -Fq "\"summary\""
'

reportResults
