#!/usr/bin/env bash
# Exercise the native local API and control commands against a matching standalone TypeScript release.
# All sockets, registrations and process state stay in this container.
set -euo pipefail
if [[ $# != 3 || ! -x $1 || ! -f $1 || ! -f $3 || ! -x $3 ]]; then
  echo "Usage: bash tests/e2e/rust-cli-daemon.sh RUST_CLI LOCAL_IMAGE REFERENCE_CLI" >&2
  exit 2
fi
compiler="$(dirname "$3")/hack-config-compiler"
test -x "$compiler"

tmp=$(mktemp -d)
trap 'rm -f -- "$tmp/hack-peer"; rmdir "$tmp"' EXIT
rustc -O --edition 2024 -o "$tmp/hack-peer" "$(dirname "$0")/fixtures/daemon-stop.rs"

unset DOCKER_HOST DOCKER_CONFIG DOCKER_CONTEXT DOCKER_TLS_VERIFY DOCKER_CERT_PATH
image=$(docker image inspect --format '{{.Id}}' "$2")
[[ "$image" =~ ^sha256:[0-9a-f]{64}$ ]]
docker run --rm --init -i --pull=never --network none --read-only --cap-drop ALL --security-opt no-new-privileges --pids-limit 120 --cpus 2 --user "$(id -u):$(id -g)" --tmpfs "/tmp:exec,rw,nosuid,nodev,size=512m,mode=1777" \
  --mount type=bind,src="$(realpath "$1")",dst=/opt/rust/hack,readonly \
  --mount type=bind,src="$(realpath "$3")",dst=/opt/ref/hack,readonly \
  --mount type=bind,src="$(realpath "$compiler")",dst=/opt/ref/hack-config-compiler,readonly \
  --mount type=bind,src="$(realpath "$tmp/hack-peer")",dst=/opt/hack-peer,readonly \
  --mount type=bind,src="$(command -v bun)",dst=/opt/bun,readonly \
  -w /tmp -e HOME=/tmp/user -e HACK_HOME=/tmp/user/.hack -e HACK_SYSTEMD_DISABLE=1 -e HACK_NO_INTERACTIVE=1 -e HACK_DAEMON_AUTOSTART_DISABLE=1 -e HACK_HOST_PROBES_DISABLE=1 -e HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK=1 -e NO_COLOR=1 "$image" timeout 120 /bin/sh -eu <<'PEER'
umask 077
mkdir -p "$HACK_HOME" "$HOME/work"
cd "$HOME/work"
cli=/opt/rust/hack
ref=/opt/ref/hack
"$cli" --version
"$ref" --version
"$cli" daemon status --json > before || test "$?" -eq 1
grep -q '"status": "stopped"' before
"$ref" daemon start --foreground >server-out 2>server-err &
owner=$!
finish(){
 if [ -n "$owner" ] && kill -0 "$owner" 2>/dev/null;then kill -TERM "$owner";wait "$owner" || true;fi
}
trap finish EXIT
for n in $(seq 1 80); do
  if ! kill -0 "$owner" 2>/dev/null;then
     wc -c server-out server-err
     echo "foreground exited before readiness";exit 6
  fi
  if test -S "$HACK_HOME/daemon/hackd.sock" && "$cli" daemon status --json > during;then break;fi
  sleep 0.1
done
test -s during
grep -q '"status": "running"' during
grep -q '"api_compatible": true' during
grep -q '"process_running": true' during
grep -q "\"pid\": $owner," during
"$ref" daemon status --json > refduring
cmp during refduring
"$cli" daemon metrics > metrics
test -s metrics
"$ref" daemon metrics > other
test -s other
for mode in full summary; do
  set --
  if test "$mode" = summary; then set -- --summary; fi
  "$cli" projects --json --timings "$@" > "rust-$mode" 2>"timing-$mode"
  grep -Eq '"source":[[:space:]]*"daemon"' "timing-$mode"
  grep -Eq '"projects":[[:space:]]*\[' "rust-$mode"
  if grep -Eq '(state_token|profiling)' "rust-$mode"; then exit 1; else test "$?" = 1; fi
  "$ref" projects --json --timings "$@" > "ref-$mode" 2>"other-$mode"
  grep -Eq '"source":[[:space:]]*"daemon"' "other-$mode"
  grep -Eq '"projects":[[:space:]]*\[' "ref-$mode"
done
"$cli" status --json > status
grep -q '"provider":' status
echo 'real daemon returned project list, summary and status'
mkdir -p demo/.hack
printf '{"name":"dashboard","internal":{"tls":false,"dns":false}}\n' > demo/.hack/hack.config.json
printf 'name: dashboard\nservices:\n  web:\n    image: scratch\n' > demo/.hack/docker-compose.yml
(cd demo && "$cli" projects --json --no-daemon > ../registered)
grep -q '"dashboard"' registered
fresh=
for n in $(seq 1 12);do
 "$cli" projects --json --project dashboard --timings > listed 2>timer
 if grep -Eq '"source":[[:space:]]*"daemon"' timer && grep -q '"dashboard"' listed;then fresh=yes;break;fi
 sleep 1
done
test "$fresh" = yes
"$cli" autostart add dashboard --branch qa --json > enabled
"$cli" projects --json --project dashboard --timings > with-intent 2>timer
grep -Eq '"source":[[:space:]]*"daemon"' timer
grep -Eq '"branch":[[:space:]]*"qa"' with-intent
"$cli" autostart pause dashboard --json > paused
"$cli" projects --json --project dashboard --timings > with-pause 2>timer
grep -Eq '"source":[[:space:]]*"daemon"' timer
grep -Eq '"paused":[[:space:]]*true' with-pause
"$cli" status --project dashboard --json > details
grep -q '"routes":' details
echo 'live registration, filtered cache, updated intent and status passed'
"$cli" daemon status --json > again
cmp again during
"$cli" daemon clear >clear.out 2>clear.err && exit 9 || test "$?" = 1
kill -0 "$owner"
test -S "$HACK_HOME/daemon/hackd.sock"
saved=$HACK_HOME
export HACK_HOME="$HOME/second home"
mkdir -p "$HACK_HOME/daemon"
printf '%s\n' "$owner" > "$HACK_HOME/daemon/hackd.pid"
"$cli" daemon stop --json > foreign && exit 10 || test "$?" = 1
grep -q '"code": "E_DAEMON_SERVICE"' foreign
kill -0 "$owner"
test -s "$HACK_HOME/daemon/hackd.pid"
printf '%s\n' "$$" > "$HACK_HOME/daemon/hackd.pid"
"$cli" daemon stop --json > reused
test ! -f "$HACK_HOME/daemon/hackd.pid"
kill -0 "$$"
grep -q '"action": "none"' reused
printf '9007199254740991\n' > "$HACK_HOME/daemon/hackd.pid"
touch "$HACK_HOME/daemon/hackd.sock"
"$cli" daemon clear > stale
test ! -e "$HACK_HOME/daemon/hackd.pid"
test ! -e "$HACK_HOME/daemon/hackd.sock"
export HACK_HOME=$saved
"$cli" daemon status --json > still
cmp during still
echo "clear refused the live PID, stop refused a different home and preserved a reused PID"
"$cli" daemon stop --json > stopped
grep -q '"action": "stopped"' stopped
wait "$owner" || true
owner=''
"$cli" daemon stop --json > empty
"$ref" daemon stop --json > refempty
cmp empty refempty
start(){
 "$ref" daemon start --foreground >server-out 2>server-err &
 owner=$!
 for n in $(seq 1 80);do
   kill -0 "$owner"
   if test -S "$HACK_HOME/daemon/hackd.sock" && "$cli" daemon status --json > resumed;then
     grep -q "\"pid\": $owner," resumed
     return
   fi
   sleep 0.1
 done
 exit 11
}
start
"$ref" daemon stop --json > refstop
wait "$owner" || true
owner=''
cmp stopped refstop
start
mv "$HACK_HOME/daemon/hackd.pid" witness
"$cli" daemon clear > orphan
wait "$owner" || true
owner=''
test ! -e "$HACK_HOME/daemon/hackd.pid"
test ! -S "$HACK_HOME/daemon/hackd.sock"
echo "stop matched reference with and without a PID, clear found the orphan by listener"
"$cli" daemon status --json > after || test "$?" -eq 1
grep -q '"status": "stopped"' after
test ! -S "$HACK_HOME/daemon/hackd.sock"
echo "real reference daemon, same UID and PID, compatible API, byte-identical status, metrics, shutdown passed"
export HACK_HOME=$saved
"$cli" daemon start --foreground > foreground.log 2> foreground.err &
owner=$!
for n in $(seq 1 80);do
   kill -0 "$owner"
   if test -S "$HACK_HOME/daemon/hackd.sock" && "$cli" daemon status --json > started;then break;fi
   sleep 0.1
done
grep -q "\"pid\": $owner," started
"$ref" daemon status --json > check
cmp started check
echo 'Rust foreground daemon is compatible with reference client'
"$cli" daemon start --json > duplicate
grep -q '"action": "none"' duplicate
grep -q "\"pid\": $owner," duplicate
"$ref" daemon metrics > observed
grep -q '"refresh_count"' observed
for tool in "$cli" "$ref";do
  "$tool" projects --json --timings > online 2> time
  grep -Eq '"source":[[:space:]]*"daemon"' time
  grep -q '"dashboard"' online
done
echo 'Rust and reference clients read native project inventory'
/opt/bun - <<'PROTOCOL'
import {strict as assert} from "node:assert";
const unix = process.env.HACK_HOME + "/daemon/hackd.sock";
async function get(path, code=200){
  const reply=await fetch("http://localhost/v1/"+path,{unix,signal:AbortSignal.timeout(5000)});
  assert.equal(reply.status,code);
  return reply.json();
}
const current=await get("projects?summary=true&profile=true");
assert.equal(current.detail_level,"summary");
assert.match(current.state_token,/^[0-9a-f]{32}$/);
assert.equal(current.profiling.source,"daemon");
const wait=get("projects?summary=true&wait="+current.state_token+"&wait_timeout_ms=1000");
const status=await get("status");
assert.equal(status.status,"ok");
const after=await wait;
assert.equal(after.state_token,current.state_token);
assert.equal((await get("projects?summary=1&include_meta=1",400)).error,"summary_incompatible_with_meta");
assert.equal((await get("projects?wait=oops",400)).error,"invalid_wait");
assert.equal((await get("ps",400)).error,"missing_compose_project");
assert.deepEqual((await get("ps?compose_project=absent")).items,[]);
console.log("summary, stable token, wait, concurrent status and invalid query checks passed");
PROTOCOL
"$cli" daemon restart --json > restart
grep -q '"action": "restarted"' restart
wait "$owner"
old=$owner
owner=$(cat "$HACK_HOME/daemon/hackd.pid")
test "$owner" != "$old"
kill -0 "$owner"
"$ref" daemon status --json > detached
grep -q "\"pid\": $owner," detached
"$cli" daemon stop --json > final
grep -q '"action": "stopped"' final
owner=''
test ! -e "$HACK_HOME/daemon/hackd.pid"
test ! -e "$HACK_HOME/daemon/hackd.sock"
test -s "$HACK_HOME/daemon/hackd.log"
echo 'Rust foreground, duplicate, detached restart and shutdown passed'
export HACK_HOME="$saved/deep/user state/$(printf '%0120d' 0)"
"$cli" daemon start --json > long
owner=$(cat "$HACK_HOME/daemon/hackd.pid")
short=$(cat "$HACK_HOME/daemon/hackd.socket-path")
test -S "$short"
test "$(stat -c %a "$short")" = 700
"$cli" daemon status --json > longstatus
grep -q "\"pid\": $owner," longstatus
"$ref" daemon status --json > longref
cmp longstatus longref
"$cli" daemon stop --json > longstop
test ! -e "$short"
test ! -e "$HACK_HOME/daemon/hackd.socket-path"
test ! -e "$HACK_HOME/daemon/hackd.pid"
owner=''
echo 'long home and private redirected API passed'
"$ref" daemon start --foreground >ref-start 2>ref-errors &
owner=$!
for n in $(seq 1 80);do
  kill -0 "$owner"
  if test -s "$HACK_HOME/daemon/hackd.socket-path" && "$cli" daemon status --json > longstatus;then break;fi
  sleep 0.1
done
grep -q "\"pid\": $owner," longstatus
"$cli" daemon stop --json > stopped-long
wait "$owner" || true
owner=''
echo 'reference daemon with redirected socket stopped'
export HACK_HOME="$saved/solo"
"$cli" daemon start --foreground >solo-out 2>solo-err &
owner=$!
for n in $(seq 1 80);do
  kill -0 "$owner"
  if test -S "$HACK_HOME/daemon/hackd.sock" && "$cli" daemon status --json > solo;then break;fi
  sleep 0.1
done
grep -q "\"pid\": $owner," solo
printf '9007199254740991\n' > replacement
mv replacement "$HACK_HOME/daemon/hackd.pid"
wait "$owner" && exit 14 || test "$?" = 1
owner=''
test "$(cat "$HACK_HOME/daemon/hackd.pid")" = 9007199254740991
test ! -e "$HACK_HOME/daemon/hackd.sock"
echo 'replaced running record preserved and old listener shut down'
export HACK_HOME="$saved/events"
mkdir -p "$HOME/bin"
export PATH="$HOME/bin:$PATH"
cat > "$HOME/bin/docker" <<'TRANSPORT'
#!/bin/sh
case "$1" in
  info) echo Linux;;
  context) echo default;;
  events)
    while ! test -f "$HOME/raise";do sleep 0.05;done
    printf '%s\n' '{"Action":"exec_start: fixed"}' '{"Action":"create"}' '{"Action":"start"}'
    exec sleep 60;;
  ps)
    if test -f "$HOME/raise";then
      echo '{"ID":"aaaaaaaaaaaa","Names":"one","State":"running","Status":"Up","Ports":"80/tcp","Labels":"com.docker.compose.project=event-test,com.docker.compose.service=web"}'
    fi
    ;;
  inspect) echo '[]';;
  *) exit 1;;
esac
TRANSPORT
chmod 700 "$HOME/bin/docker"
"$cli" daemon start --json > events
owner=$(cat "$HACK_HOME/daemon/hackd.pid")
/opt/bun - <<'RELOAD'
import {strict as assert} from "node:assert";
const unix=process.env.HACK_HOME+"/daemon/hackd.sock";
async function get(path) {
  const r=await fetch("http://localhost/v1/"+path,{unix,signal:AbortSignal.timeout(5500)});
  assert.equal(r.status,200);
  return r.json();
}
const route="projects?include_unregistered=true";
const before=await get(route);
assert.equal(before.projects.length,0);
const waiting=get(route+"&wait="+before.state_token+"&wait_timeout_ms=4000");
await Bun.sleep(100);
await Bun.write(process.env.HOME+"/raise","1");
const after=await waiting;
assert.notEqual(after.state_token,before.state_token);
assert.equal(after.projects.length,1);
const metrics=await get("metrics");
assert.equal(metrics.events_seen,3);
assert.equal(metrics.events_ignored,1);
assert.equal(metrics.events_relevant,2);
assert.equal(metrics.inspect_calls,1);
assert.equal(metrics.inspect_ids,1);
assert.equal(metrics.refresh_requests_coalesced,1);
const ps=await get("ps?compose_project=EVENT-test&branch=one");
assert.deepEqual(ps.items,[{Name:"one",Service:"web",Status:"Up",Ports:"80/tcp"}]);
assert.equal(ps.branch,"one");
RELOAD
"$cli" daemon stop --json > event-stop
owner=''
echo 'event burst refreshed inventory once, ignored exec noise and woke long poll'
for mode in change exec hold;do
  export HACK_HOME="$HOME/peer-$mode"
  dir="$HACK_HOME/daemon"
  mkdir -p "$dir"
  PEER="$mode" /opt/hack-peer daemon start --foreground &
  owner=$!
  for n in $(seq 1 100);do
    test -s "$dir/hackd.pid" && break
    sleep 0.02
  done
  test "$(cat "$dir/hackd.pid")" = "$owner"
  code=0
  "$cli" daemon stop --json > "result-$mode" || code=$?
  test -f "$dir/received"
  case "$mode" in
    hold)
      test "$code" = 0
      wait "$owner" && exit 13 || test "$?" = 137
      test ! -e "$dir/hackd.pid"
      test ! -e "$dir/hackd.sock"
      ;;
    *)
      test "$code" = 1
      kill -0 "$owner"
      test -S "$dir/hackd.sock"
      test -s "$dir/hackd.pid"
      if test "$mode" = change;then
        test "$(cat "$dir/hackd.pid")" = 9007199254740991
      else
        test "$(cat "/proc/$owner/comm")" = sleep
      fi
      kill -KILL "$owner"
      wait "$owner" || true
      ;;
  esac
  owner=''
done
echo "TERM escalation rechecked the PID file, image and listener"
cli=/opt/rust/hack
ref=/opt/ref/hack
for action in 'install --json' 'uninstall' 'start --foreground --json' 'install' 'uninstall --json';do
  for kind in disabled isolated candidate;do
    export HACK_SYSTEMD_DISABLE=1 HACK_HOME="$HOME/.hack"
    unset HACK_CANDIDATE_ENTRYPOINT
    case $kind in
       isolated) unset HACK_SYSTEMD_DISABLE;export HACK_HOME="$HOME/private";;
       candidate) export HACK_CANDIDATE_ENTRYPOINT=hack-next;;
    esac
    echo "$kind $action"
    # shellcheck disable=SC2086
    "$ref" daemon $action >ref-out 2>ref-err && exit 15 || test "$?" = 1
    # shellcheck disable=SC2086
    "$cli" daemon $action >rust-out 2>rust-err && exit 16 || test "$?" = 1
    cmp ref-out rust-out
    cmp ref-err rust-err
  done
done
export HACK_CANDIDATE_ENTRYPOINT=hack-next HACK_RUNTIME_BACKEND=compose HACK_SYSTEMD_DISABLE=1
for action in start restart;do
  for binary in rust ref;do
    "/opt/$binary/hack" daemon "$action" --json >out 2>err && exit 17 || test "$?" = 1
    sed -e "s|/opt/$binary/hack|CLI|g" out err > "$binary-normal"
  done
  cmp ref-normal rust-normal
done
echo 'candidate and isolated service refusals match reference'
export HACK_HOME="$HOME/candidate"
mkdir -p "$HOME/bundle" "$HACK_HOME/daemon"
cp "$cli" "$HOME/bundle/hack"
cli="$HOME/bundle/hack"
cat > "$HOME/bundle/hack-v5" <<'LAUNCH'
#!/bin/sh
echo launcher >> "$HOME/calls"
exec "$HOME/bundle/hack" "$@"
LAUNCH
chmod 700 "$HOME/bundle/hack-v5" "$cli"
dir="$HACK_HOME/daemon"
refused(){
 for action in start restart stop clear;do
   "$cli" daemon "$action" >attempt 2>&1 && exit 18 || test "$?" = 1
   if test "$action" = clear;then grep -q "^WARN:" attempt;else grep -Fq "$1" attempt;fi
   kill -0 "$owner"
   test ! -e "$dir/received"
 done
}
PEER=old /opt/hack-peer daemon start --foreground &
owner=$!
for n in $(seq 1 100);do test -s "$dir/hackd.pid" && break;sleep 0.02;done
test "$(cat "$dir/hackd.pid")" = "$owner"
refused 'version 0.0.0'
mv "$dir/hackd.pid" witness
refused 'without its pid file'
mv witness "$dir/hackd.pid"
kill -TERM "$owner"
wait "$owner"
owner=''
test -s "$dir/received"
test ! -e "$HOME/calls"
export HACK_HOME="$HOME/another"
dir="$HACK_HOME/daemon"
mkdir -p "$dir"
"$cli" daemon start --json > one
pid=$(cat "$dir/hackd.pid")
"$cli" daemon restart --json > two
owner=$(cat "$dir/hackd.pid")
test "$pid" != "$owner"
"$cli" daemon stop --json > stopped
owner=''
grep -q '"action": "stopped"' stopped
test "$(wc -l < "$HOME/calls")" = 2
echo 'candidate only restarted a verified launch, spared old and untracked owners'
PEER
