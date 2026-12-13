#!/bin/sh
# Hidden-window usage suppression drive (offscreen fixture, HACK-3538).
#
#   scripts/usage-drive/run-hidden.sh <hack-desktop binary> [passes]
#
# Runs the app with `--hidden` against the same private fixture as `run.sh`.
# Verifies:
#   1. Zero `usage --json --by-service` calls while hidden (base, branch, and
#      switched-away tabs).
#   2. Zero `ps --json` calls while hidden.
#   3. At least one legitimate machine-wide `usage --json --details --no-host`
#      stats sample ran for the running Compose services (proving the sampler
#      loop is live and suppression is specific to per-service/ps reads).
#   4. `doctor --help` and read-only startup probes succeed with zero unexpected
#      or mutating commands.
# Safe to run headless/offscreen; never opens a visible window. Needs python3.
set -u
APP=${1:?usage: run-hidden.sh <hack-desktop binary> [passes]}
PASSES=${2:-1}
HERE=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
pass=0
fail=0
n=0
while [ "$n" -lt "$PASSES" ]; do
  n=$((n + 1))
  T=$(mktemp -d /tmp/useh.XXXXXX)
  chmod 700 "$T"
  T=$(CDPATH= cd -- "$T" && pwd -P)
  mkdir -p "$T/bin" "$T/userhome/.hack/daemon" "$T/proj/.hack" "$T/partial/.hack"
  chmod 700 "$T/userhome/.hack/daemon"
  printf 'services:\n  api:\n    image: example.invalid/fixture:1\n  db:\n    image: example.invalid/fixture:1\n' > "$T/proj/.hack/docker-compose.yml"
  printf 'services:\n  api:\n    image: example.invalid/fixture:1\n  db:\n    image: example.invalid/fixture:1\n' > "$T/partial/.hack/docker-compose.yml"
  cat > "$T/bin/hack" <<STANDIN
#!/bin/sh
printf '%s\n' "\$*" >> "$T/calls"
case "\$1" in
  version)
    echo '{"ok":true,"data":{"schema":"hack.version.v1","version":"5.0.0"}}'
    ;;
  daemon)
    echo '{"running":true,"status":"running","version":"5.0.0","api_ok":true}'
    ;;
  update)
    if [ "\${2:-}" = "--check" ] && [ "\${3:-}" = "--json" ] && [ "\${4:-}" = "--observe" ] && [ \$# -eq 4 ]; then
      echo '{"ok":true,"data":{"updateAvailable":false}}'
    else
      echo '{"ok":false,"error":{"code":"E_FAKE","message":"only read-only update --check --json --observe is allowed"}}'
      exit 1
    fi
    ;;
  doctor)
    if [ "\${2:-}" = "--help" ]; then
      printf '  --browser-url <url>\n'
    else
      echo '{"ok":true,"data":{"schema":1,"checks":[{"id":"docker","status":"ok","message":"ok"}]}}'
    fi
    ;;
  usage)
    case " \$* " in
      *" --details "*)
        echo '{"runtime_ok":true,"containers":[{"containerId":"demo-api-0001","project":"demo","service":"api","startedAt":"2026-01-01T00:00:00Z","cpuPercent":3.2,"memUsedBytes":222298112}]}'
        ;;
      *" --by-service "*)
        echo '{"ok":true,"data":{"schema":"hack.usage.by-service.v1","project":"demo","backend":"compose","services":[{"composeProject":"demo","service":"api","containers":1,"cpuPercent":3.2,"memUsedBytes":222298112,"memLimitBytes":2147483648}]}}'
        ;;
      *)
        echo '{"ok":false,"error":{"code":"E_FAKE","message":"unexpected usage args"}}'
        exit 1
        ;;
    esac
    ;;
  ps)
    echo '{"ok":true,"data":{"items":[{"Service":"api","State":"running","emulated":true},{"Service":"db","State":"running"}]}}'
    ;;
  env)
    case "\$2" in
      list)
        echo '{"overlays":[{"name":"base"}],"vars":[]}'
        ;;
      *)
        echo '{"ok":false,"error":{"code":"E_FAKE","message":"write env not allowed in read-only drive"}}'
        exit 1
        ;;
    esac
    ;;
  logs)
    printf 'api | fixture log line\r\n'
    case " \$* " in
      *" --no-follow "*) ;;
      *) exec sleep 600 ;;
    esac
    ;;
  *)
    echo '{"ok":false,"error":{"code":"E_FAKE","message":"not in the stand-in"}}'
    exit 1
    ;;
esac
STANDIN
  chmod 755 "$T/bin/hack"
  python3 -I "$HERE/fakehackd.py" "$T/userhome/.hack/daemon/hackd.sock" "$T/proj" "$T/partial" 5.0.0 &
  FD=$!
  i=0
  while [ ! -S "$T/userhome/.hack/daemon/hackd.sock" ] && [ "$i" -lt 50 ]; do sleep 0.1; i=$((i + 1)); done
  out=$(env -i PATH="$T/bin:/usr/bin:/bin" HOME="$T/userhome" HACK_HOME="$T/userhome/.hack" \
    HACK_DAEMON_AUTOSTART_DISABLE=1 SHELL=/bin/sh TERM=xterm-256color \
    XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-}" WAYLAND_DISPLAY="${WAYLAND_DISPLAY:-}" \
    DISPLAY="${DISPLAY:-}" \
    "$APP" --drive "$HERE/hidden.steps" --hidden 2>&1 | grep '@drive')
  kill "$FD" 2>/dev/null
  wait "$FD" 2>/dev/null
  ok=1
  echo "$out" | grep -q '@drive result pass' || ok=0
  if grep -q '^usage --json --by-service ' "$T/calls"; then
    echo "pass $n: by-service usage ran while hidden"
    ok=0
  fi
  if grep -q '^ps --json ' "$T/calls"; then
    echo "pass $n: ps ran while hidden"
    ok=0
  fi
  grep -qx "usage --json --details --no-host" "$T/calls" \
    || { echo "pass $n: legitimate machine stats sample did not run while hidden"; ok=0; }
  grep -qx "doctor --help" "$T/calls" \
    || { echo "pass $n: expected doctor --help capability probe"; ok=0; }
  bad=$(grep -v \
    -e '^usage --json --details --no-host$' \
    -e '^version --json$' \
    -e '^daemon status --json$' \
    -e '^doctor --help$' \
    -e '^doctor --json' \
    -e '^update --check --json --observe$' \
    -e '^env list --json' \
    -e '^logs ' "$T/calls")
  [ -z "$bad" ] || { echo "pass $n: unexpected commands while hidden: $bad"; ok=0; }
  if [ "$ok" = 1 ]; then pass=$((pass + 1)); else fail=$((fail + 1)); echo "$out"; cat "$T/calls"; fi
  rm -rf "$T"
done
echo "usage drive (hidden suppression): pass=$pass fail=$fail"
[ "$fail" = 0 ]
