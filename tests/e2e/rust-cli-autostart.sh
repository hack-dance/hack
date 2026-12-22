#!/usr/bin/env bash
# Compare login progress with a standalone TypeScript reference.
# Never capture host process state or contact a host daemon.
set -euo pipefail
if [[ $# != 3 || ! -x $1 || ! -f $1 || ! -f $3 || ! -x $3 ]]; then
  echo "Usage: bash tests/e2e/rust-cli-autostart.sh RUST_CLI LOCAL_IMAGE REFERENCE_CLI" >&2
  exit 2
fi
compiler="$(dirname "$3")/hack-config-compiler"
test -x "$compiler"

unset DOCKER_HOST DOCKER_CONFIG DOCKER_CONTEXT DOCKER_TLS_VERIFY DOCKER_CERT_PATH
image=$(docker image inspect --format '{{.Id}}' "$2")
[[ "$image" =~ ^sha256:[0-9a-f]{64}$ ]]
docker run --rm --init -i --pull=never --network none --read-only --cap-drop ALL --security-opt no-new-privileges --pids-limit 120 --cpus 2 --user "$(id -u):$(id -g)" --tmpfs "/tmp:exec,rw,nosuid,nodev,size=512m,mode=1777" \
  --mount type=bind,src="$(realpath "$1")",dst=/opt/rust/hack,readonly \
  --mount type=bind,src="$(realpath "$3")",dst=/opt/ref/hack,readonly \
  --mount type=bind,src="$(realpath "$compiler")",dst=/opt/ref/hack-config-compiler,readonly \
  --mount type=bind,src="$(command -v bun)",dst=/opt/bun,readonly \
  -w /tmp -e HOME=/tmp/user -e HACK_HOME=/tmp/user/.hack -e HACK_SYSTEMD_DISABLE=1 -e HACK_NO_INTERACTIVE=1 -e HACK_DAEMON_AUTOSTART_DISABLE=1 -e HACK_HOST_PROBES_DISABLE=1 -e HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK=1 -e NO_COLOR=1 "$image" timeout 75 /bin/sh -eu <<'PEER'
umask 077
mkdir -p "$HOME" "$HOME/work"
cd "$HOME/work"
printf '%s\n' 'import assert from "node:assert/strict";
function read(filename){
 return JSON.parse(require("node:fs").readFileSync(filename,"utf8"),(k,v)=>["at","startedAt","started_at","runId"].includes(k)&&v!==null?"recorded":v)
}
for (const suffix of ["-result","-record"]){
 let a=read("ref"+suffix),b=read("rust"+suffix);
 assert.deepEqual(b,a);
 if(suffix==="-result")assert.equal(a.ok,true);
 else if(process.argv[2]==="waiting"){
   assert.equal(a.autostartGlobal.loginRun.waitingForEngine,true)
   assert.equal(a.projects[0].autostart.lastAttemptBootId,null)
 }else if(["live","runtime_unknown"].includes(process.argv[2])){
   const marker=a.projects[0].autostart
   assert.ok(marker.lastAttemptBootId)
   if(process.argv[2]==="live")assert.equal(marker.lastResult.status,"already_running")
   else assert.equal(marker.lastResult.reason,"runtime_unknown")
 }else{
   assert.equal(a.projects[0].autostart.lastResult.reason,process.argv[2])
   assert.equal(a.projects[0].autostart.lastAttemptBootId,null)
 }
}' > compare.js
scenario(){
  echo "$1"
  export HACK_HOME="$HOME/.hack"
  mkdir -p "$HACK_HOME/bin" "$HOME/.docker" "$HOME/project/.hack"
  printf '{"name":"autodemo","internal":{"dns":false,"tls":false}}\n' > "$HOME/project/.hack/hack.config.json"
  printf 'services:\n  api:\n    image: scratch\n' > "$HOME/project/.hack/docker-compose.yml"
  printf '{"version":1,"projects":[{"id":"auto","name":"autodemo","repoRoot":"%s/project","projectDir":"%s/project/.hack","projectDirName":".hack","createdAt":"2026-02-03T00:00:00Z","autostart":{"branch":null,"paused":false,"lastAttemptBootId":null,"lastResult":null}}]}\n' "$HOME" "$HOME" > input
}
compare(){
  for side in ref rust;do
    cp input "$HACK_HOME/projects.json"
    "/opt/$side/hack" autostart run --no-interactive --json --engine-wait-ms 50 >"$side-result" 2>"$side-err" || { head -c 200 "$side-result";exit 3; }
    cp "$HACK_HOME/projects.json" "$side-record"
  done
  /opt/bun compare.js "$1"
}
scenario 'writable program'
touch "$HACK_HOME/bin/unsafe"
chmod 622 "$HACK_HOME/bin/unsafe"
compare executable_path_untrusted
chmod 600 "$HACK_HOME/bin/unsafe"
scenario 'custom plugins'
printf '{"cliPluginsExtraDirs":[]}\n' > "$HOME/.docker/config.json"
compare docker_config_untrusted
scenario 'unknown context'
printf '{"currentContext":"foreign"}\n' > "$HOME/.docker/config.json"
compare docker_config_untrusted
printf '{}\n' > "$HOME/.docker/config.json"
project="$HOME/project"
dir="$project/.hack"
scenario 'lifecycle hook'
printf '{"name":"autodemo","lifecycle":{"up":{"before":["exit 63"]}}}\n' > "$dir/hack.config.json"
compare host_commands_require_manual_start
scenario 'native'
printf '{"name":"autodemo","runtime":{"engine":"native"}}\n' > "$dir/hack.config.json"
compare native_unsupported
scenario 'external command provider'
printf '{"name":"autodemo","controlPlane":{"secrets":{"backend":"command"}}}\n' > "$dir/hack.config.json"
compare command_provider_requires_manual_start
scenario 'docker build'
printf 'services:\n  app:\n    build: .\n' > "$dir/docker-compose.yml"
compare image_build_requires_manual_start
scenario 'host path mount'
printf 'services:\n  app:\n    image: scratch\n    volumes: ["./host:/src"]\n' > "$dir/docker-compose.yml"
compare compose_inputs_require_manual_start
scenario 'dependency install'
printf 'services:\n  app:\n    image: scratch\n    command: [npm, run, ci]\n' > "$dir/docker-compose.yml"
compare host_commands_require_manual_start
scenario 'externally supplied env'
printf 'services:\n  app:\n    image: scratch\n    env_file: .env\n' > "$dir/docker-compose.yml"
compare compose_inputs_require_manual_start
scenario 'legacy dotenv'
printf 'EXAMPLE=demo\n' > "$project/.env"
compare pending_env_migration
: > "$project/.env"
scenario 'unsupported managed provider'
printf 'version: 2\nsecretsprovider: cloud\nvalues: {}\n' > "$dir/hack.env.base.yaml"
compare command_provider_requires_manual_start
scenario 'runtime control input'
printf 'version: 2\nsecretsprovider: project_key\nvalues:\n  app:\n    GIT_CONFIG: reserved\n' > "$dir/hack.env.base.yaml"
compare compose_inputs_require_manual_start
scenario 'writable config'
chmod 622 "$dir/hack.config.json"
compare checkout_untrusted
chmod 600 "$dir/hack.config.json"
scenario 'writable generated input'
mkdir -p "$dir/.internal/nested"
touch "$dir/.internal/nested/metadata.json"
chmod 622 "$dir/.internal/nested/metadata.json"
compare checkout_untrusted
chmod 600 "$dir/.internal/nested/metadata.json"
printf 'version: 2\nsecretsprovider: project_key\nvalues: {}\n' > "$dir/hack.env.base.yaml"
if command -v docker >/dev/null;then
  echo 'A fixture image without a system docker command is required.' >&2
  exit 9
fi
rm "$dir/hack.env.base.yaml" "$project/.env"
cat > "$HACK_HOME/bin/docker" <<'DOCKER'
#!/bin/sh
set -eu
test "$HACK_AUTOSTART_LOGIN" = 1
test "$HACK_NO_INTERACTIVE" = 1
test "$HACK_DAEMON_AUTOSTART_DISABLE" = 1
test "$HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK" = 1
test -z "${FAKE_SENTINEL+x}${COMPOSE_PROFILES+x}${DOCKER_HOST+x}"
echo "$1" >> "$HOME/calls"
mode=$(cat "$HOME/mode")
case "$mode:$1" in
  paused:info|contended:inspect|changed:inspect)
    touch "$HOME/$mode-start"
    for n in $(seq 1 400);do
      test ! -e "$HOME/$mode-release" || break
      sleep .01
    done
    test -e "$HOME/$mode-release" ;;
esac
case "$1" in
  info)
    case "$(cat "$HOME/mode")" in
      down) exit 1;;
      slow) sleep 20;;
      *) echo docker-fake;;
    esac ;;
  ps)
    test "$*" = 'ps -a --filter label=com.docker.compose.project=autodemo --filter label=com.docker.compose.oneoff=False --format {{.ID}}'
    test "$(cat "$HOME/mode")" != unknown || exit 2
    printf '%s\n' 0123456789ab ;;
  inspect)
    test "$4" = 0123456789ab
    printf '%s\n' 'api|running|0' ;;
  *) echo unexpected >> "$HOME/extra";exit 81;;
esac
DOCKER
chmod 700 "$HACK_HOME/bin/docker"
scenario 'engine timeout'
export FAKE_SENTINEL=test
echo down > "$HOME/mode"
compare waiting
for state in running unknown;do
  echo "$state" > "$HOME/mode"
  scenario "engine $state"
  for side in ref rust;do
    : > "$HOME/calls"
    cp input "$HACK_HOME/projects.json"
    "/opt/$side/hack" autostart run --no-interactive --json --engine-wait-ms 2500 > "$side-result" 2>"$side-err"
    cp "$HACK_HOME/projects.json" "$side-record"
    cp "$HOME/calls" "$side-calls"
    "/opt/$side/hack" autostart run --no-interactive --json --engine-wait-ms 2500 > again
    cmp "$side-result" again
    cmp "$HOME/calls" "$side-calls"
    cmp "$HACK_HOME/projects.json" "$side-record"
  done
  cmp ref-calls rust-calls
  if test "$state" = running;then
    /opt/bun compare.js live
  else
    /opt/bun compare.js runtime_unknown
  fi
done
test ! -e "$HOME/extra"
echo 'late cancellation while waiting for Docker'
echo slow > "$HOME/mode"
cp input "$HACK_HOME/projects.json"
: > "$HOME/calls"
/opt/rust/hack autostart run --json --engine-wait-ms 30000 > cancelled &
pid=$!
for n in $(seq 1 300);do
  test -s "$HOME/calls" && break
  kill -0 "$pid"
  sleep .01
done
test "$(cat "$HOME/calls")" = info
kill -TERM "$pid"
wait "$pid" && exit 4 || test "$?" = 1
test ! -s cancelled
/opt/bun -e '
const data=require(process.env.HACK_HOME+"/projects.json"), g=data.autostartGlobal.loginRun
if(g.inProgress||g.waitingForEngine||g.pending.length||data.projects[0].autostart.lastAttemptBootId!==null)process.exit(1)'


# Hold an observation, then change the registry or inputs while the pass is running.
run_rust(){
  /opt/rust/hack autostart run --no-interactive --json --engine-wait-ms 5000
}
for testname in paused contended changed; do
  scenario "$testname"
  echo "$testname" > "$HOME/mode"
  cp input "$HACK_HOME/projects.json"
  : > "$HOME/calls"
  run_rust > first &
  first=$!
  for n in $(seq 1 300); do
    test -e "$HOME/$testname-start" && break
    kill -0 "$first"
    sleep .01
  done
  test -e "$HOME/$testname-start"
  case "$testname" in
    paused) /opt/rust/hack autostart pause --json > paused ;;
    contended) run_rust > second ;;
    changed) printf 'services:\n  other:\n    image: scratch\n' > "$dir/docker-compose.yml" ;;
  esac
  touch "$HOME/$testname-release"
  wait "$first"
  /opt/bun -e '
const assert=require("node:assert/strict")
const data=require(process.env.HACK_HOME+"/projects.json"), g=data.autostartGlobal.loginRun
const p=data.projects[0].autostart
assert.equal(g.inProgress,false)
assert.equal(g.waitingForEngine,false)
assert.deepEqual(g.pending,[])
if(process.argv[1]==="paused"){
 assert.equal(data.autostartGlobal.paused,true)
 assert.equal(p.lastAttemptBootId,null)
 assert.equal(p.lastResult,null)
}else{
 assert.ok(p.lastAttemptBootId)
 if(process.argv[1]==="changed") assert.equal(p.lastResult.reason,"target_changed")
 else assert.equal(p.lastResult.status,"already_running")
}' "$testname"
  if test "$testname" = paused;then
    test "$(cat "$HOME/calls")" = info
  else
    test "$(grep -c '^ps$' "$HOME/calls")" = 1
    test "$(grep -c '^inspect$' "$HOME/calls")" = 1
  fi
done
test ! -e "$HOME/extra"
echo 'autostart history and output agree'
PEER
