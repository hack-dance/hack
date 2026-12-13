#!/bin/sh
# Visible Services-tab usage drive (read-only fixture, HACK-3538).
#
#   scripts/usage-drive/run.sh <hack-desktop binary> [passes]
#
# Opens a visible fixture window (never `--hidden`, because per-service usage
# polling intentionally pauses while hidden; see `run-hidden.sh` for hidden
# suppression). Each pass creates a private temp HOME, HACK_HOME and fixture
# checkouts under /tmp. The fake hackd serves two running Compose projects
# ("demo" with a "preview" branch instance, and "partial" for the missing-sample
# negative control). A stand-in `hack` records every invocation and answers
# only read-only commands:
#   - `usage --json --by-service --path ...` (per-service + branch isolation)
#   - `ps --json [--branch ...] --path ...` (emulated flag + branch isolation)
#   - `usage --json --details --no-host` (legitimate background stats sampler)
#   - `doctor --help` / `doctor --json` (startup capability probe)
#   - `version --json`, `daemon status --json`, `update --check --json --observe`, `env list --json`, `logs`
# Also verifies switched-away suppression: no `usage --by-service` or `ps`
# command may run after switching to the Env tab for >5 s. No Docker, no real
# CLI, nothing outside the temp directory. Needs python3.
set -u
APP=${1:?usage: run.sh <hack-desktop binary> [passes]}
PASSES=${2:-1}
HERE=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
pass=0
fail=0
n=0
while [ "$n" -lt "$PASSES" ]; do
  n=$((n + 1))
  T=$(mktemp -d /tmp/used.XXXXXX)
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
      *" --by-service "*"$T/partial"*)
        echo '{"ok":true,"data":{"schema":"hack.usage.by-service.v1","project":"partial","backend":"compose","services":[{"composeProject":"partial","service":"api","containers":1,"cpuPercent":2.0,"memUsedBytes":134217728,"memLimitBytes":null},{"composeProject":"partial","service":"db","containers":1,"cpuPercent":null,"memUsedBytes":null,"memLimitBytes":null}]}}'
        ;;
      *" --by-service "*)
        echo '{"ok":true,"data":{"schema":"hack.usage.by-service.v1","project":"demo","backend":"compose","services":[{"composeProject":"demo","service":"api","containers":1,"cpuPercent":3.2,"memUsedBytes":222298112,"memLimitBytes":2147483648},{"composeProject":"demo","service":"db","containers":1,"cpuPercent":1.4,"memUsedBytes":406847488,"memLimitBytes":null},{"composeProject":"demo--preview","service":"api","containers":1,"cpuPercent":50.0,"memUsedBytes":1073741824,"memLimitBytes":null},{"composeProject":"demo--preview","service":"db","containers":1,"cpuPercent":4.0,"memUsedBytes":134217728,"memLimitBytes":null}]}}'
        ;;
      *)
        echo '{"ok":false,"error":{"code":"E_FAKE","message":"unexpected usage args"}}'
        exit 1
        ;;
    esac
    ;;
  ps)
    case " \$* " in
      *" --branch preview "*)
        echo '{"ok":true,"data":{"items":[{"Service":"api","State":"running"},{"Service":"db","State":"running","emulated":true}]}}'
        ;;
      *"$T/partial"*)
        echo '{"ok":true,"data":{"items":[{"Service":"api","State":"running"},{"Service":"db","State":"running"}]}}'
        ;;
      *)
        echo '{"ok":true,"data":{"items":[{"Service":"api","State":"running","emulated":true},{"Service":"db","State":"running"}]}}'
        ;;
    esac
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
    "$APP" --drive "$HERE/usage.steps" 2>&1 | grep '@drive')
  kill "$FD" 2>/dev/null
  wait "$FD" 2>/dev/null
  ok=1
  echo "$out" | grep -q '@drive result pass' || ok=0
  grep -qx "usage --json --by-service --path $T/proj" "$T/calls" \
    || { echo "pass $n: no by-service usage read for demo"; ok=0; }
  grep -qx "usage --json --by-service --path $T/partial" "$T/calls" \
    || { echo "pass $n: no by-service usage read for missing-sample control (partial)"; ok=0; }
  grep -qx "ps --json --path $T/proj" "$T/calls" \
    || { echo "pass $n: no base ps read for emulated flag"; ok=0; }
  grep -qx "ps --json --branch preview --path $T/proj" "$T/calls" \
    || { echo "pass $n: no branch-scoped ps read for preview"; ok=0; }
  grep -qx "usage --json --details --no-host" "$T/calls" \
    || { echo "pass $n: legitimate machine stats sample did not run"; ok=0; }
  grep -qx "doctor --help" "$T/calls" \
    || { echo "pass $n: expected doctor --help capability probe"; ok=0; }
  grep -q "^env list --json.*--path $T/partial" "$T/calls" \
    || { echo "pass $n: switched-away env tab did not open"; ok=0; }
  # Switched-away suppression: no per-service usage or ps read after switching
  # from partial's Services tab to Env (`env list --json ... --path $T/partial`),
  # while legitimate machine-wide stats sampling continues during the 7.5 s wait.
  after_env=$(awk -v marker="$T/partial" 'seen && (/^usage --json --by-service / || /^ps --json /) { print } /^env list --json/ && index($0, marker) { seen = 1 }' "$T/calls")
  [ -z "$after_env" ] \
    || { echo "pass $n: per-service usage/ps ran while switched away: $after_env"; ok=0; }
  awk -v marker="$T/partial" 'seen && /^usage --json --details --no-host$/ { found = 1 } /^env list --json/ && index($0, marker) { seen = 1 } END { exit !found }' "$T/calls" \
    || { echo "pass $n: legitimate machine stats sample did not continue while switched away"; ok=0; }
  # Read-only allowlist: per-service usage, legitimate machine stats, ps,
  # startup reads (version, daemon status, doctor --help/json), env list, logs.
  bad=$(grep -v \
    -e '^usage --json --by-service --path ' \
    -e '^usage --json --details --no-host$' \
    -e '^ps --json ' \
    -e '^version --json$' \
    -e '^daemon status --json$' \
    -e '^doctor --help$' \
    -e '^doctor --json' \
    -e '^update --check --json --observe$' \
    -e '^env list --json' \
    -e '^logs ' "$T/calls")
  [ -z "$bad" ] || { echo "pass $n: unexpected commands: $bad"; ok=0; }
  if [ "$ok" = 1 ]; then pass=$((pass + 1)); else fail=$((fail + 1)); echo "$out"; cat "$T/calls"; fi
  rm -rf "$T"
done
echo "usage drive (visible): pass=$pass fail=$fail"
[ "$fail" = 0 ]
