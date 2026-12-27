#!/bin/bash
set -euo pipefail
umask 077
# Use a local, unprivileged image. With a third argument, test lifecycle
# ownership across standalone Rust and the separately installed reference.
if [[ ( $# -lt 2 || $# -gt 4 ) || ! -x $1 || ! -f $1 ]]; then
  echo "Usage: bash tests/e2e/rust-cli-compose.sh CLI LOCAL_IMAGE [REFERENCE [supervisor|mux]]" >&2
  exit 2
fi
cli=$(realpath "$1")
image=$2
runner=hack
ref=
controller=${4:-supervisor}
if [[ "$controller" == mux ]]; then
  test -x /usr/bin/tmux
  backend=tmux
elif [[ "$controller" == supervisor ]]; then
  backend=supervisor
else
  exit 2
fi
if [[ $# -ge 3 ]]; then
  ref=$(realpath "$3")
  test -x "$ref"
fi
unset DOCKER_HOST DOCKER_CONFIG DOCKER_CONTEXT DOCKER_TLS_VERIFY DOCKER_CERT_PATH
scratch=$(realpath -e "${TMPDIR:-/tmp}")
base=$(mktemp -d "$scratch/hack-live.XXXXXXXX")
trap 'rm -r -- "$base"' EXIT
project="$base/project"
mkdir -m 700 "$project" "$project/.hack" "$base/isolated" "$base/tmp" "$base/isolated/.hack" "$base/isolated/.hack/bin"
export HOME="$base/isolated" TMPDIR="$base/tmp"
name=h5r$(basename "$base"|tr '[:upper:]' '[:lower:]'|tr -dc a-z0-9)
cd "$project"
image=$(docker image inspect --format '{{.Id}}' "$image")
[[ "$image" =~ ^sha256:[0-9a-f]{64}$ ]]
docker image inspect --format '{{json .Config.Volumes}}' "$image" | jq -e 'length == 0' > /dev/null
assert_clean() {
  local containers networks
  containers=$(docker ps -aq --filter "label=com.docker.compose.project=$name")
  networks=$(docker network ls -q --filter "label=com.docker.compose.project=$name")
  test -z "$containers"
  test -z "$networks"
}
assert_clean
volume="${name}_data"
owned_volume() {
  docker volume inspect --format '{{ index .Labels "org.hack.cli-rehearsal" }} {{ index .Labels "com.docker.compose.project" }} {{ index .Labels "com.docker.compose.volume" }}' "$volume" 2>/dev/null | grep -Fxq "$name $name data"
}
absent_volume() {
  local matches
  matches=$(docker volume ls -q --filter "name=^$volume$")
  test -z "$matches"
}
absent_volume

# Always isolate the client, including any project listing that probes tmux.
workspace=0
tmux_client() { /usr/bin/tmux -f /dev/null -S "$HOME/workspace.sock" "$@"; }
if [[ -x /usr/bin/tmux ]]; then
  workspace=1
  cat > "$HOME/.hack/bin/tmux" <<'CLIENT'
#!/bin/sh
exec /usr/bin/tmux -f /dev/null -S "$HOME/workspace.sock" "$@"
CLIENT
else
  printf '#!/bin/sh\nexit 1\n' > "$HOME/.hack/bin/tmux"
fi
chmod 700 "$HOME/.hack/bin/tmux"

# A project-owned directory masks the checkout cache, including on
# one-off runs. Compare both clients on the same Docker volume.
local_key=hack-local-src-node-modules-8ecfeda9
local_volume="${name}_$local_key"
local_owned() {
  docker volume inspect "$local_volume" 2>/dev/null | jq -e --arg project "$name" --arg key "$local_key" '
    length == 1 and (.[0].Labels |
      .["com.docker.compose.project"] == $project and
      .["com.docker.compose.volume"] == $key and
      .["hack.local-directory"] == "src/node_modules" and
      .["hack.cache.disposable"] == "true")' >/dev/null
}
local_armed=0
cache_armed=0
cleanup() {
  local rc=$? id
  if [[ "$workspace" == 1 && -S "$HOME/workspace.sock" ]]; then
    tmux_client kill-server >/dev/null 2>&1 || true
  fi
  if [ "$rc" != 0 ]; then
    if [[ -n "$ref" && -f .hack/.internal/lifecycle/state.json ]];then
      timeout -k 10 70 "${iso[@]}" hack --no-interactive down --json --target local --expect-compose-project "$name" 3< <(printf '%s\n' "$fixture_key") >"$base/rescue.json" 2>/dev/null || echo "controller cleanup not confirmed"
    fi
    echo "failed $step" >&2
  fi
  for id in $(docker ps -aq --no-trunc --filter label=com.docker.compose.project="$name" --filter label=org.hack.cli-rehearsal="$name"); do
    if test "$(docker inspect --format '{{index .Config.Labels "com.docker.compose.project.working_dir"}}' "$id")" = "$project/.hack";then
      docker rm -f "$id" >/dev/null
    fi
  done
  assert_clean
  if [[ "$local_armed" == 1 ]] && local_owned; then docker volume rm "$local_volume" >/dev/null;fi
  if [[ "$cache_armed" == 1 ]];then cache_remove;fi
  if owned_volume; then docker volume rm "$volume" >/dev/null; fi
  absent_volume
  if [[ "${HACK_TEST_COMPOSE_BUILD:-}" == 1 ]]; then
    if test "$(docker image inspect --format '{{index .Config.Labels "org.hack.cli-rehearsal"}}' "$name-web:local" 2>/dev/null)" = "$name";then
      docker image rm "$name-web:local" >/dev/null
    fi
    if test "$(docker image inspect --format '{{.Id}}' "$name-base:local" 2>/dev/null)" = "$image";then
      docker image rm "$name-base:local" >/dev/null
    fi
  fi
  echo "clean"
  cd /
  rm -r -- "$base"
  exit "$rc"
}
step=prepare
trap 'cleanup' EXIT
printf '{"name":"%s","dev_host":"%s.hack","internal":{"dns":false,"tls":false}}\n' "$name" "$name" > .hack/hack.config.json
cat >.hack/docker-compose.yml <<DOC
name: $name
services:
  web:
    image: $image
    pull_policy: never
    labels:
      org.hack.cli-rehearsal: "$name"
    network_mode: none
    stop_grace_period: 1s
    user: "65534:65534"
    read_only: true
    cap_drop: [ALL]
    security_opt: [no-new-privileges:true]
    command: ["/bin/sh","-c","echo rehearsal-ready; exec sleep 600"]
DOC
install -m700 "$cli" "$HOME/.hack/bin/hack"
iso=(/usr/bin/env -i HACK_OP_PATH="$HOME/.hack/bin/fixture-op" HOME="$HOME" HACK_HOME="$HOME/.hack" PATH="$HOME/.hack/bin:/usr/bin:/bin" TMPDIR="$TMPDIR" HACK_NO_INTERACTIVE=1 HACK_HOST_PROBES_DISABLE=1 HACK_DAEMON_AUTOSTART_DISABLE=1 HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK=1 GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1 NO_COLOR=1)
# Synthetic v2 key for this run only. Pass it on a pipe so it never
# appears in an argv vector or a file, even in the isolated home.
fixture_key="hack-env-key-v2:$(head -c 32 /dev/urandom | base64 | tr '+/' '-_' | tr -d '=\n')"
# The inner shell reads descriptor 3 after env clears the parent environment.
# shellcheck disable=SC2016
iso+=(/bin/bash -ec 'IFS= read -r HACK_ENV_SECRET_KEY <&3
  exec 3<&-
  export HACK_ENV_SECRET_KEY
  exec "$@"' harness)
runhack(){
  step=$1
  shift
  echo "$step"
  timeout -k 10 100 "${iso[@]}" "$runner" --no-interactive "$@" 3< <(printf '%s\n' "$fixture_key") > "$base/$step.out" 2> "$base/$step.err"
}
life(){
  runhack "$@" --json --target local --expect-compose-project "$name"
  jq -e '.ok == true' "$base/$step.out" >/dev/null
}
intent(){
  jq -e --arg root "$project" --argjson paused "$1" '
    [.projects[] | select(.repoRoot == $root)] | length == 1 and
    .[0].autostart.branch == null and .[0].autostart.paused == $paused
  ' "$HOME/.hack/projects.json" >/dev/null
}
observed(){ docker ps --no-trunc -q --filter label=com.docker.compose.project="$name" --filter label=org.hack.cli-rehearsal="$name" --filter label=com.docker.compose.service=web; }
step=local-setup
local_existing=$(docker volume ls -q --filter "name=^$local_volume$")
test -z "$local_existing"
local_armed=1
cp .hack/hack.config.json "$base/pre-local.json"
cp .hack/docker-compose.yml "$base/pre-local.yml"
mkdir src
chmod 755 src
echo source > src/visible
chmod 644 src/visible
if [[ -n "$ref" ]]; then
  mkdir src/node_modules
  chmod 755 src/node_modules
  echo host > src/node_modules/hidden
  chmod 644 src/node_modules/hidden
fi
jq '.localDirectories=["src/node_modules"]' "$base/pre-local.json" >.hack/hack.config.json
echo '    volumes: ["../src:/app:ro"]' >>.hack/docker-compose.yml
local_check='test "$(cat /app/visible)" = source && test ! -e /app/node_modules/hidden'
life local-up up -d
local_owned
local_born=$(docker volume inspect --format '{{.CreatedAt}}' "$local_volume")
check_local_volume() {
  local id
  id=$(observed)
  [[ "$id" =~ ^[0-9a-f]{64}$ ]]
  local_owned
  test "$(docker volume inspect --format '{{.CreatedAt}}' "$local_volume")" = "$local_born"
  docker inspect "$id" | jq -e --arg name "$local_volume" '
    .[0].Mounts | any(.Type=="bind" and .Destination=="/app" and .RW==false)
    and any(.Type=="volume" and .Destination=="/app/node_modules" and .Name==$name and .RW==false)' >/dev/null
  runhack local-exec exec web -- /bin/sh -ec "$local_check"
  runhack local-run run web -- /bin/sh -ec "$local_check"
}
check_local_volume
if [[ -n "$ref" ]]; then
  runner=$ref life local-ts-restart restart
  runner=$ref check_local_volume
fi
life local-restart restart
check_local_volume
life local-stop down
assert_clean
local_owned
if [[ -n "$ref" ]]; then
  test "$(cat src/node_modules/hidden)" = host
else
  test "$(stat -c %u src/node_modules)" = "$(id -u)"
  test "$(stat -c %a src/node_modules)" = 700
fi
docker volume rm "$local_volume" >/dev/null
local_existing=$(docker volume ls -q --filter "name=^$local_volume$")
test -z "$local_existing"
local_armed=0
mv "$base/pre-local.json" .hack/hack.config.json
mv "$base/pre-local.yml" .hack/docker-compose.yml
echo 'local directory mount, access, labels and reuse passed'
if [[ -n "$ref" ]]; then
if [[ "$backend" == supervisor ]]; then
  install -m700 "$(dirname "$cli")/hack-lifecycle-supervisor" "$HOME/.hack/bin/hack-lifecycle-supervisor"
fi
test ! -e "$HOME/.hack/bin/hack-cli-compat"
helper_node=$(command -v node)
helper_port=$("$helper_node" -e 'const s=require("net").createServer();s.listen(0,"127.0.0.1",()=>{console.log(s.address().port);s.close()})')
claim="$HOME/.hack/shared-helpers/issuer-$helper_port/issuer.claim.json"
cat > .hack/helper.cjs <<'NODE'
const http=require('node:http');
const fs=require('node:fs');
if(process.env.GLOBAL_ONLY!=='visible'||process.env.HOST_HELPER!=='yes'||process.env.HOST_ONLY||process.env.WEB_ONLY||process.env.HACK_ENV_SECRET_KEY||process.env.MASKED)process.exit(73)
const port=Number(process.argv[2]);
const server=http.createServer((req,res)=>{
  if(req.url!=='/__hack/identity'){res.writeHead(404);res.end();return}
  res.end(JSON.stringify({helper:'issuer',pid:process.pid,upstream:'visible'}))
});
server.listen(port,'127.0.0.1',()=>fs.appendFileSync('helper-launches',process.pid+'\n'));
const expires=Date.now()+600000;
setInterval(()=>{if(Date.now()>expires||!fs.existsSync('.hack/helper.cjs'))process.exit(1)},500)
NODE
owned_helper(){
  jq -e --arg project "$name" --argjson pid "$(tail -1 helper-launches)" \
    '.version == 1 and .ownership == "owned" and .phase == "ready" and .holders == [$project] and .pid == $pid' "$claim" >/dev/null
}
cat > .hack/hack.config.json <<DOC
{"name":"$name","dev_host":"$name.hack","internal":{"dns":false,"tls":false},
 "ownership":{"mode":"local"},"localDirectories":[],"lifecycle":{"runner":"$controller",
 "sharedHelpers":[{"name":"issuer","port":$helper_port,"upstreamEnv":"GLOBAL_ONLY","env":["GLOBAL_ONLY","HOST_HELPER"],"command":["$helper_node",".hack/helper.cjs","$helper_port"]}],
 "up":{"before":[{"name":"agent","persistent":true,"command":"exec /bin/sh .hack/worker agent"},{"name":"check","command":"echo checked >> hooks"}]},
 "processes":[{"name":"preview","command":"exec /bin/sh worker preview","cwd":".hack"}]}}
DOC
cat > .hack/worker <<'WORK'
set -eu
test -z "${HACK_ENV_SECRET_KEY+x}${WEB_ONLY+x}"
test "$GLOBAL_ONLY" = visible && test "$HOST_ONLY" = scoped
echo "$1" >> "$HOME/traces"
echo "$1-ready"
if test -n "${MASKED+x}";then
  printf 'hidden-%s\n' "$MASKED"
  printf 'short-%s\n' "$MASKED" >&2
fi
exec /bin/sleep 540
WORK
cat > .hack/hack.env.default.yaml <<DOC
version: 1
environment: default
secretsprovider: project_key
values:
  global:
    GLOBAL_ONLY: visible
  host:
    HOST_ONLY: scoped
    HOST_HELPER: "yes"
  web:
    WEB_ONLY: service
DOC
journal=.hack/.internal/lifecycle/state.json
log=".hack/.internal/lifecycle/$name.log"
snap(){
  owned_helper
  jq -e --arg project "$name" --arg backend "$backend" '.entries | length == 1 and .[0].composeProject == $project and .[0].backend == $backend and (.[0].processes | map(.name) | sort) == ["agent","preview"]' "$journal" >/dev/null
  cp "$journal" "$base/$1.record"
  grep -q 'preview-ready' "$log"
  grep -q 'agent-ready' "$log"
  test "$(observed | wc -l)" = 1
}
same_owner(){
  if ! jq -s -e '.[0].entries[0] as $a | .[1].entries[0] as $b | $a.ownershipToken == $b.ownershipToken and $a.cleanupEpoch != $b.cleanupEpoch and $a.definitionHash==$b.definitionHash and $a.supervisorPid==$b.supervisorPid and ($a.processes|sort_by(.name)) == ($b.processes|sort_by(.name))' "$base/$1.record" "$base/$2.record" >/dev/null ;then
    jq -s '.[0].entries[0] as $a | .[1].entries[0] as $b | {epoch:($a.cleanupEpoch != $b.cleanupEpoch),hash:($a.definitionHash == $b.definitionHash), pid:($a.supervisorPid == $b.supervisorPid), services:(($a.processes|sort_by(.name)) == ($b.processes|sort_by(.name))), session:($a.sessionName==$b.sessionName), starts:($a.projectName==$b.projectName)}' "$base/$1.record" "$base/$2.record"
    return 1
  fi
}
life boot up -d --wait --always
intent false
snap first
runhack ps ps --json
runhack exec exec web -- /bin/sh -c 'test "$WEB_ONLY" = service && test -z "$HOST_ONLY$HOST_HELPER"'
runhack one-off run web -- /bin/sh -c 'test "$WEB_ONLY" = service && test -z "$HOST_ONLY$HOST_HELPER"'
cmp "$journal" "$base/first.record"
runner=$ref life ts-adopt up -d
snap adopted
same_owner first adopted
life rs-readopt up -d
snap readopted
same_owner adopted readopted
test "$(wc -l < "$HOME/traces")" = 2
test "$(wc -l < hooks)" = 3
life reboot restart
intent false
snap reboot
jq -s -e '.[0].entries[0].ownershipToken != .[1].entries[0].ownershipToken' "$base/first.record" "$base/reboot.record" >/dev/null
test "$(wc -l < "$HOME/traces")" = 4
test "$(wc -l < helper-launches)" = 1
runner=$ref life tsstop down
intent true
test ! -e "$claim"
jq -e '.entries==[]' "$journal" >/dev/null
assert_clean
runner=$ref life ts-start up -d
intent false
snap tsfirst
life adopt-ts up -d
snap fromts
same_owner tsfirst fromts
test "$(wc -l < helper-launches)" = 2
life rsstop down
intent true
test ! -e "$claim"
jq -e '.entries==[]' "$journal" >/dev/null
test "$(wc -l < "$HOME/traces")" = 6
assert_clean
runhack sealed env set --local --env default --secret --key-env HACK_ENV_SECRET_KEY --value-stdin MASKED < <(printf 'synthetic-protected-value\n')
life masked up -d
intent false
snap masked
runhack healthy doctor --json
jq -e '.ok and any(.data.checks[]; .id=="lifecycle hygiene" and .status=="ok")' "$base/healthy.out" >/dev/null
cmp "$journal" "$base/masked.record"
if [[ "${HACK_TEST_ORPHAN:-}" == 1 ]]; then
  # Let a real session pass the orphan grace interval without editing the
  # ownership journal or overriding the clock. A live replica prevents repair.
  echo "Waiting out the lifecycle grace period"
  sleep 302
  runhack protect-live doctor --fix
  cmp "$journal" "$base/masked.record"
  owned_helper
  id=$(observed)
  [[ "$id" =~ ^[0-9a-f]{64}$ ]]
  test "$(docker inspect --format '{{index .Config.Labels "com.docker.compose.project.working_dir"}}' "$id")" = "$project/.hack"
  docker stop --time 1 "$id" >/dev/null
  runhack orphan doctor --json
  jq -e '.ok and any(.data.checks[]; .id=="lifecycle hygiene" and .status=="warn" and (.detail|contains("owned lifecycle session")))' "$base/orphan.out" >/dev/null
  cmp "$journal" "$base/masked.record"
  runhack fix doctor --fix
  grep -q 'lifecycle repair: removed 1 of 1' "$base/fix.out"
  jq -e '.entries==[]' "$journal" >/dev/null
  test "$(docker inspect --format '{{.State.Status}}' "$id")" = exited
  owned_helper
  echo "$backend verified live protection, read-only orphan detection and repair"
fi
life end down
intent true
test ! -e "$claim"
test "$(wc -l < helper-launches)" = 3
assert_clean
grep -q 'hidden-\*\*\*' "$log"
grep -q 'short-\*\*\*' "$log"
if grep -q 'synthetic-protected-value' "$log" "$base/masked.out" "$base/masked.err" "$base/masked.record" "$base/healthy.out";then exit 1;else test "$?" = 1;fi
test "$(wc -l < "$HOME/traces")" = 8
jq -e '.entries==[]' "$journal" >/dev/null
echo "$backend Rust/TypeScript and helper adoption and shutdown with separate service scope and log masking passed"
exit 0
fi

runhack version --version

cat > "$HOME/.hack/bin/fixture-op" <<'PROVIDER'
#!/bin/sh
set -eu
[ "$#" = 4 ] && [ "$1" = read ] && [ "$2" = --no-newline ] && [ "$3" = -- ] || exit 31
printf x >> "$HOME/provider.calls"
case "$4" in
  op://fixture/one/text) printf 'sample-first-%s' "fixture";;
  op://fixture/two/text) printf 'sample-next-%s' "fixture";;
  *) exit 32;;
esac
PROVIDER
chmod 700 "$HOME/.hack/bin/fixture-op"
layer(){
cat > .hack/hack.env.default.yaml <<DOC
version: 1
environment: default
secretsprovider: project_key
values:
  global:
    PUBLIC: visible
    EXAMPLE: {ref: op://fixture/$1/text}
  web:
    REPEATED: {ref: op://fixture/$1/text}
  host:
    HOST_ONLY: {ref: op://fixture/never/text}
DOC
}
layer one
runhack one-off run web -- /bin/sh -ec 'test "$EXAMPLE" = "$REPEATED" && test "$PUBLIC" = visible && test -z "$HOST_ONLY"'
test "$(cat "$HOME/provider.calls")" = x
life first up -d --wait
test "$(cat "$HOME/provider.calls")" = xx
test -n "$(observed)"
runhack same exec web -- /bin/sh -ec 'test "$EXAMPLE" = "$REPEATED" && test -z "$HOST_ONLY"'
! grep -Fq 'changed since it started' "$base/same.err" || exit 12
layer two
runhack changed exec web -- /bin/sh -ec 'case "$EXAMPLE" in *first*) exit 0;; *) exit 1;;esac'
grep -Fq 'changed since it started' "$base/changed.err"
runhack log logs web --no-follow
test "$(cat "$HOME/provider.calls")" = xx
life restarted restart web
runhack updated exec web -- /bin/sh -ec 'case "$EXAMPLE" in *next*) exit 0;; *) exit 1;;esac'
! grep -Fq 'changed since it started' "$base/updated.err" || exit 13
life stop down
test "$(cat "$HOME/provider.calls")" = xxx
assert_clean
if grep -rlE 'sample-(first|next)-fixture' .hack "$HOME/.hack" "$base"/*.out "$base"/*.err >/dev/null;then exit 14;fi
echo "live external reference workflow passed"
rm -- .hack/hack.env.default.yaml

# A non-root initializer gets a writable cache, a read-only installer and a
# single verified transition to ready. Never touch a matching existing cache.
cp .hack/docker-compose.yml "$base/ordinary-cache.yml"
cache_prefix="hack-cache-$name-modules-"
cache_list() {
  docker volume ls -q --filter "name=^$cache_prefix"
}
cache_owned() {
  [[ "$1" =~ ^hack-cache-$name-modules-[a-f0-9]{16}$ ]] &&
    docker volume inspect --format '{{ index .Labels "org.hack.cli-rehearsal" }} {{ index .Labels "com.docker.compose.project" }} {{ index .Labels "com.docker.compose.volume" }}' "$1" 2>/dev/null | grep -Fxq "$name $name modules"
}
cache_remove() {
  local key
  while read -r key;do
    test -n "$key" || continue
    cache_owned "$key" || return 1
    docker volume rm "$key" >/dev/null
  done < <(cache_list)
}
unrelated=$(cache_list)
test -z "$unrelated"
cache_armed=1
platform=$(docker image inspect --format '{{.Os}}/{{.Architecture}}' "$image")
[[ "$platform" =~ ^linux/[a-z0-9_]+$ ]]
printf 'one\n' > bun.lock
cat > .hack/docker-compose.yml <<DOC
name: $name
services:
  deps:
    image: $image
    pull_policy: never
    platform: $platform
    labels:
      org.hack.cli-rehearsal: "$name"
      hack.dependencies.cache-volume: modules
      hack.dependencies.cache-protocol: locked-v1
      hack.dependencies.cache-verify: '["/bin/sh","-ec","test -f /tmp/deps-ready"]'
    network_mode: none
    user: "65534:65534"
    read_only: true
    cap_drop: [ALL]
    security_opt: [no-new-privileges:true]
    entrypoint: []
    command: ["/bin/sh","-ec","test ! -e /tmp/deps-ready && touch /tmp/deps-ready"]
    volumes: [modules:/tmp]
  web:
    image: $image
    pull_policy: never
    labels:
      org.hack.cli-rehearsal: "$name"
    network_mode: none
    stop_grace_period: 1s
    user: "65534:65534"
    read_only: true
    cap_drop: [ALL]
    security_opt: [no-new-privileges:true]
    command: ["/bin/sh","-c","echo rehearsal-ready; exec sleep 600"]
    volumes: [modules:/tmp:ro]
    depends_on:
      deps:
        condition: service_completed_successfully
  api:
    image: $image
    pull_policy: never
    labels:
      org.hack.cli-rehearsal: "$name"
    network_mode: none
    stop_grace_period: 1s
    user: "65534:65534"
    read_only: true
    cap_drop: [ALL]
    security_opt: [no-new-privileges:true]
    command: ["/bin/sh","-c","echo rehearsal-ready; exec sleep 600"]
    volumes: [modules:/tmp:ro]
    depends_on:
      deps:
        condition: service_completed_successfully
volumes:
  modules:
    labels:
      org.hack.cli-rehearsal: "$name"
DOC
runhack cache-init run deps
grep -Fq 'Dependency cache initialized (locked-v1).' "$base/cache-init.out"
selected_cache=$(cache_list)
cache_owned "$selected_cache"
runhack cache-ready run deps
grep -Fq 'Dependency cache ready (locked-v1).' "$base/cache-ready.out"
if runhack cache-override run deps /bin/sh -c 'touch /tmp/not-allowed';then exit 1;fi
grep -Fq 'Dependency cache command override refused' "$base/cache-override.err"
test "$(cache_list)" = "$selected_cache"
runhack cache-run run web /bin/sh -ec 'test -f /tmp/deps-ready'
grep -Fq 'Initializing dependency cache with deps' "$base/cache-run.err"
life cache-consumer up -d web api web
jq -e '.data.services.started==["api","web"]' "$base/cache-consumer.out" >/dev/null
test "$(grep -Fc 'Initializing dependency cache with deps' "$base/cache-consumer.err")" = 1
prior_web=$(observed)
test -n "$prior_web"
life cache-restart restart api web api
jq -e '.data.services.started==["api","web"]' "$base/cache-restart.out" >/dev/null
test "$(grep -Fc 'Initializing dependency cache with deps' "$base/cache-restart.err")" = 1
test "$prior_web" != "$(observed)"
prior_web=$(observed)
test -n "$prior_web"
printf 'two\n' > bun.lock
sed 's/test ! -e \/tmp\/deps-ready .*/exit 33"]/' .hack/docker-compose.yml > "$base/failing-install.yml"
mv "$base/failing-install.yml" .hack/docker-compose.yml
if runhack cache-failure restart web api web --json --target local --expect-compose-project "$name";then exit 1;fi
jq -e '.error.code=="E_DEPENDENCY_BOOTSTRAP_FAILED" and .error.detail.services==["web","api"]' "$base/cache-failure.out" >/dev/null
test "$(observed)" = "$prior_web"
life cache-stop down
assert_clean
cache_remove
test -z "$(cache_list)"
cache_armed=0
mv bun.lock "$base/cache-lock"
mv "$base/ordinary-cache.yml" .hack/docker-compose.yml
assert_clean
echo 'locked dependency cache passed'

# Match package registry references against only the installer service.
# No package manager or network is needed. The label marks the synthetic service.
cp .hack/docker-compose.yml "$base/ordinary.yml"
sed -i '/^    labels:$/a\      hack.dependencies.bootstrap: "true"' .hack/docker-compose.yml
printf 'registry=${REGISTRY_SITE}\n' > .npmrc
if runhack missing-registry up -d --json;then exit 1;fi
jq -e '.error.code=="E_ENV_KEY_MISSING" and .error.detail.keys==["REGISTRY_SITE"]' "$base/missing-registry.out" >/dev/null
assert_clean
printf 'version: 1\nenvironment: default\nsecretsprovider: project_key\nvalues:\n  web:\n    REGISTRY_SITE: registry.example.test\n' >.hack/hack.env.default.yaml
life registry up -d
started=$(observed)
test "$(docker exec "$started" /usr/bin/printenv REGISTRY_SITE)" = registry.example.test
runhack run-registry run web /usr/bin/printenv REGISTRY_SITE
grep -Fxq registry.example.test "$base/run-registry.out"
printf 'registry=${ANOTHER_SITE}\n' > .npmrc
if runhack refuse-registry restart --json;then exit 1;fi
jq -e '.error.code=="E_ENV_KEY_MISSING" and .error.detail.keys==["ANOTHER_SITE"]' "$base/refuse-registry.out" >/dev/null
test "$started" = "$(observed)"
if runhack refuse-run-registry run web /usr/bin/true;then exit 1;fi
grep -Fq 'Missing package-registry credential' "$base/refuse-run-registry.err"
life registry-stop down
assert_clean
mv .npmrc "$base/registry"
mv .hack/hack.env.default.yaml "$base/registry-env"
if [[ -e .hack/.internal/compose.env.override.yml ]];then
  mv .hack/.internal/compose.env.override.yml "$base/registry-references"
fi
mv "$base/ordinary.yml" .hack/docker-compose.yml
# Saving a project preference changes neither services nor the running
# target. Include a managed project here with no network or external host.
cp .hack/hack.config.json "$base/preference-original"
jq '.min_cli_version="4.0.0" | .remotes={db:{default:"local",targets:{local:{service:"web",port:5432},other:{hostname:"other.example",port:6432}}}}' "$base/preference-original" > .hack/hack.config.json
runhack preference use db=other
grep -Fq 'db → other' "$base/preference.out"
runhack pending use
grep -Fq 'db · running: stopped · pending: other (checkout) · other.example:6432' "$base/pending.out"
assert_clean
docker compose -p "$name" -f .hack/docker-compose.yml up -d --no-build --pull never
test -n "$(observed)"
if runhack active use db=local; then exit 1; fi
grep -Fq 'The Compose copy is active' "$base/active.err"
jq -e '.db=="other"' .hack/.internal/use.json >/dev/null
docker compose -p "$name" -f .hack/docker-compose.yml down
assert_clean
runhack switch use db=local
jq -e '.db=="local"' .hack/.internal/use.json >/dev/null
# The backing service runs only for the local choice. Changing the
# checkout preference cannot rewrite the target recorded on the container.
cp .hack/docker-compose.yml "$base/web.yml"
cp .hack/hack.config.json "$base/unbound"
sed -n '/^  web:$/,$p' "$base/web.yml" | sed 's/^  web:$/  storage:/' >> .hack/docker-compose.yml
jq '.remotes.db={default:"local",env:{STORAGE_URL:"{host}:{port}",DOCKER_HOST:"tcp://{host}:{port}"},targets:{local:{service:"storage",port:5432},other:{hostname:{env_ref:"STORAGE_HOST"},port:6432,confirm:true}}}' "$base/unbound" > .hack/hack.config.json
printf 'version: 1\nenvironment: default\nsecretsprovider: project_key\nvalues:\n  global:\n    STORAGE_HOST: global.example.test\n  web:\n    STORAGE_HOST: service.example.test\n' >.hack/hack.env.default.yaml
life local-target up -d
test "$(docker exec "$(observed)" /usr/bin/printenv STORAGE_URL)" = storage:5432
storage() { docker ps -q --filter label=com.docker.compose.project="$name" --filter label=org.hack.cli-rehearsal="$name" --filter label=com.docker.compose.service=storage; }
test -n "$(storage)"
runhack local-observe use
grep -Fq 'running: local (checkout)' "$base/local-observe.out"
life other-target up -d --use db=other
test -z "$(storage)"
test "$(docker exec "$(observed)" /usr/bin/printenv STORAGE_URL)" = service.example.test:6432
test "$(docker exec "$(observed)" /usr/bin/printenv DOCKER_HOST)" = tcp://service.example.test:6432
runhack observed-target ps --json
jq -e '.remotes[0].target == "other" and .remotes[0].address.name == "STORAGE_HOST"' "$base/observed-target.out" >/dev/null
runhack pending-target use
grep -Fq 'running: other (--use) · pending: local (checkout)' "$base/pending-target.out"
if grep -Fq 'service.example.test' .hack/.internal/compose.remote.override.*.yml; then exit 1; fi
if runhack restricted restart;then exit 1;fi
grep -q E_REMOTE_START_UNSUPPORTED "$base/restricted.err"
life remote-down down
assert_clean
# Retire this fixture's generated references with the managed document.
# The attached test below starts with a plain checkout.
if [[ -e .hack/.internal/compose.env.override.yml ]]; then
  if grep -Fq 'service.example.test' .hack/.internal/compose.env.override.yml; then exit 1; fi
  mv .hack/.internal/compose.env.override.yml "$base/previous-remote-env"
fi
mv .hack/hack.env.default.yaml "$base/managed-remote"
cp "$base/web.yml" .hack/docker-compose.yml
mv .hack/.internal/use.json "$base/preferences"
cp "$base/preference-original" .hack/hack.config.json
# Compose must accept the generated volume, keep existing data declarations
# and retain the final byte of an unterminated scalar. No catalog images run.
step=catalog
(
  mkdir -p "$base/catalog/.hack"
  cd "$base/catalog"
  file=.hack/docker-compose.yml
  printf 'volumes:\n  previous: {}\n' > "$file"
  ln -s "$base/catalog" "$base/catalog-link"
  runhack preview service add redis --path "$base/catalog-link/future" --dry-run --json
  revision=$(jq -er '.data.revision' "$base/preview.out")
  runhack save service add redis --path "$base/catalog-link" --expect-revision "$revision" --json
  # Compose omits unused declarations from the normalized project.
  grep -Fxq '  previous: {}' "$file"
  docker compose -p "$name" -f "$file" config --format json |
    jq -e '.services.redis.image and .volumes["redis-data"] and (.services | length == 1)' >/dev/null
  printf 'services:\n  app:\n    image: example/web\n    environment:\n      MESSAGE: |\n        hello' > "$file"
  runhack preserve service add mongodb --json
  docker compose -p "$name" -f "$file" config --format json |
    jq -e '.services.app.environment.MESSAGE == "hello" and (.services.mongodb.volumes | length == 2)' >/dev/null
)
# Build a tiny local derivative in an isolated, synthetic context. This
# test needs the local Docker driver so the builder uses the exact base.
if [[ "${HACK_TEST_COMPOSE_BUILD:-}" == 1 ]]; then
  step=local-build
  # Drain buildx output. Early pipe closure can cause a failure under pipefail.
  docker buildx inspect | grep -E '^Driver:[ ]+docker$' >/dev/null
  test -z "$(docker image ls -q "$name-base:local")"
  test -z "$(docker image ls -q "$name-web:local")"
  docker image tag "$image" "$name-base:local"
  cp .hack/docker-compose.yml "$base/original"
  sed -i "s#^    image: .*#    image: $name-web:local#" .hack/docker-compose.yml
  cat >>.hack/docker-compose.yml <<'DOC'
    build:
      context: ..
      dockerfile: Custom
      network: none
DOC
  cat > Custom <<DOC
FROM $name-base:local
LABEL org.hack.cli-rehearsal="$name"
COPY --chmod=0444 marker /rehearsal
DOC
  printf 'non-secret marker\n' >marker
  mkdir .hack-staging
  printf '**\n' >.dockerignore
  printf '/.hack/\n' >Custom.dockerignore
  life built up -d
  jq -se --arg file "$project/Custom.dockerignore" '
    map(select(.code == "compose_build_private_files")) |
    length == 1 and .[0].findings == [{service:"web", ignoreFile:$file, lines:["/.hack-staging"], hasExceptions:false}]' \
    < <(grep 'compose_build_private_files' "$base/built.err") >/dev/null
  test -n "$(observed)"
  test "$(docker image inspect --format '{{index .Config.Labels "org.hack.cli-rehearsal"}}' "$name-web:local")" = "$name"
  printf '/.hack-staging\n' >>Custom.dockerignore
  life rebuilt restart
  ! grep -q 'compose_build_private_files' "$base/rebuilt.err" || exit 1
  runhack local-run run web /bin/sh -ec 'grep -qx "non-secret marker" /rehearsal'
  life unbuilt down
  assert_clean
  mv "$base/original" .hack/docker-compose.yml
  rmdir .hack-staging
  rm Custom Custom.dockerignore .dockerignore marker
fi
# An unmanaged dotenv stays with Compose. Run to completion attached,
# then use a second CLI invocation to remove the stopped service.
cp .hack/docker-compose.yml "$base/long-running"
sed -i '/^    command:/d' .hack/docker-compose.yml
cat >>.hack/docker-compose.yml <<'DOC'
    env_file: [.env]
    restart: "no"
    command: ["/bin/sh","-ec",'/usr/bin/printenv PLAIN_COLOR | grep -qx jade && echo attached-ready']
DOC
printf 'PLAIN_COLOR=jade\n' > .hack/.env
cp .hack/hack.config.json "$base/unhooked"
# Only a successful attached exit should run this last hook.
jq '.lifecycle={up:{before:["echo before >> hooks"],after:["echo after >> hooks"]}}' "$base/unhooked" > .hack/hack.config.json
runhack attached up
printf 'before\nafter\n' | cmp - hooks
test "$(stat -c %a ".hack/.internal/lifecycle/$name.log")" = 600
cp "$base/unhooked" .hack/hack.config.json
grep -q 'attached-ready' "$base/attached.out"
test ! -e .hack/hack.env.local.yaml
test ! -e .hack/hack.env.default.yaml
test ! -e .hack/.internal/compose.env.override.yml
grep -qx PLAIN_COLOR=jade .hack/.env
# The old generated override contained literal strings. It is never an
# input for down. Simulate one such file without using any secret material.
printf 'services:\n  web:\n    environment:\n      PREVIOUS: old-example\n' > .hack/.internal/compose.env.override.yml
runhack attached-stop down --json
test ! -e .hack/.internal/compose.env.override.yml
jq -e '.ok == true' "$base/attached-stop.out" >/dev/null
assert_clean
mv .hack/.env "$base/old-env"
mv "$base/long-running" .hack/docker-compose.yml

runhack layer env overlay add qa --json
printf 'violet\n' > "$base/first"
runhack initial env set --local --env qa --service web --value-stdin UI_COLOR < "$base/first"
test "$(stat -c %a .hack/hack.env.qa.local.yaml)" = 600

# Enter a workspace during a cold start. The selected service value must
# reach both the isolated tmux server and the real container.
if [[ "$workspace" == 1 ]]; then
  step=workspace
  jq -e --arg project "$name" 'any(.projects[]; .name==$project)' "$HOME/.hack/projects.json" >/dev/null
  runhack workspace session start "$name" --env qa --service web --up -d
  grep -Fq "Created workspace: $name.env-qa.svc-web" "$base/workspace.out"
  test "$(tmux_client show-environment UI_COLOR)" = UI_COLOR=violet
  test -n "$(observed)"
  runhack workspace-exec exec web /usr/bin/printenv UI_COLOR
  grep -qx violet "$base/workspace-exec.out"
  tmux_client kill-server
  life workspace-down down
  assert_clean
fi

runhack sealed env set --local --env qa --service web --secret --key-env HACK_ENV_SECRET_KEY --value-stdin BADGE < <(printf 'marigold\n')
grep -q 'secure: v2:' .hack/hack.env.qa.local.yaml
life boot up -d --wait --env qa --always
intent false
jq -e '.entries|length==1' .hack/.internal/runtime-state.json >/dev/null
first=$(observed)
test "${#first}" = 64
test "$(docker inspect --format '{{.HostConfig.NetworkMode}}' "$first")" = "none"
runhack grouped usage --by-service --json
jq -e --arg name "$name" '.ok and .data.schema=="hack.usage.by-service.v1" and .data.project==$name and .data.backend=="compose" and any(.data.services[]; .composeProject==$name and .service=="web" and .containers==1 and (.cpuPercent|type)=="number" and (.memUsedBytes|type)=="number")' "$base/grouped.out" >/dev/null
runhack detail usage --details --no-host --project "$name" --json
jq -e --arg name "$name" --arg id "$first" '.runtime_ok and (.sampledAtUnixMs>0) and any(.containers[]; .project==$name and .service=="web" and (.containerId as $short | ($short|length)>=12 and ($id|startswith($short))) and (.startedAt|type)=="string" and .pids>=1)' "$base/detail.out" >/dev/null
test "$(observed)" = "$first"
runhack ps ps --json
jq -e 'any(.items[]; .Service == "web" and .State == "running")' "$base/ps.out" >/dev/null
runhack initialexec exec web /usr/bin/printenv UI_COLOR
grep -qx violet "$base/initialexec.out"
# The standalone client starts the command from the physical checkout.
# Reopen it through the symlink for reads, cancellation and stopped retries.
bg_link="$base/background-project"
ln -s "$project" "$bg_link"
for v in exec run; do
  # The service shell expands both variables.
  # shellcheck disable=SC2016
  runhack "sealed-$v" "$v" web /bin/sh -c 'test "$BADGE" = marigold && test -z "${HACK_ENV_SECRET_KEY+x}"'
  # The journal is shared across invocations. Do not pass the managed
  # value as an argument. Only the masked stream may reach the store.
  bgargs=("$v" --detach --request-key "first-$v" --json web /usr/bin/printenv BADGE)
  runhack "bg-$v" "${bgargs[@]}" </dev/null
  bgid=$(jq -er '.data | select(.reused == false) | .commandId' "$base/$step.out")
  runhack "bg-follow-$v" commands read "$bgid" --path "$bg_link" --follow --wait-ms 30000 --json
  jq -se '
    ([.[] | select(.type == "command.output" and .payload.stream == "stdout") | .payload.text] | join("")) == "********\n" and
    ([.[] | select(.type == "command.ended") | .payload.outcome] == ["succeeded"]) and
    .[-1].ended == true and .[-1].exitCode == 0' "$base/$step.out" >/dev/null
  runhack "bg-reuse-$v" "${bgargs[@]}" </dev/null
  jq -e --arg id "$bgid" '.data | .reused and .commandId == $id' "$base/$step.out" >/dev/null
  if grep -rFq -- marigold "$HOME/.hack/commands" "$base/bg-follow-$v.out"; then
    echo "Unexpected plaintext in background command state" >&2
    exit 1
  fi
  # Wait until the process inside the container has written a byte.
  # Acceptance or spawn alone cannot prove that cancellation reached it.
  runhack "long-$v" "$v" --detach --json --timeout-ms 30000 web /bin/sh -c 'echo started; exec sleep 45' </dev/null
  bgid=$(jq -er '.data.commandId' "$base/$step.out")
  runhack "started-$v" commands read "$bgid" --path "$bg_link" --wait-ms 500 --json
  for attempt in {1..35}; do
    if jq -se 'any(.[]; .type == "command.output" and .payload.text == "started\n")' "$base/$step.out" >/dev/null; then break; fi
    sleep .2
    runhack "started-$v-$attempt" commands read "$bgid" --path "$bg_link" --json
  done
  jq -se 'any(.[]; .type == "command.output" and .payload.text == "started\n")' "$base/$step.out" >/dev/null
  runhack "cancel-$v" commands cancel "$bgid" --path "$bg_link" --json
  jq -e '.data.outcome == "cancelled" and .data.confirmed.childExited and .data.confirmed.containerProcess == "stopped"' "$base/$step.out" >/dev/null
  runhack "after-$v" commands show "$bgid" --json
  jq -e '.data.ended.outcome == "cancelled"' "$base/$step.out" >/dev/null
  step="terminal-$v"
  echo "$step"
  timeout -k 5 35 "${iso[@]}" /usr/bin/script -q -e -c "hack --no-interactive $v web /usr/bin/tty" /dev/null </dev/null 3< <(printf '%s\n' "$fixture_key") > "$base/$step.out" 2>"$base/$step.err"
  grep -q '/dev/pts/' "$base/$step.out"
done
runhack rawlogs logs web --no-follow --tail 10
grep -q rehearsal-ready "$base/rawlogs.out"
runhack ephemeral run web /usr/bin/printenv UI_COLOR
grep -qx violet "$base/ephemeral.out"
printf 'amber\n' > "$base/second"
runhack update env set --local --env qa --service web --value-stdin UI_COLOR < "$base/second"
runhack prior exec web /usr/bin/printenv UI_COLOR
grep -qx violet "$base/prior.out"
grep -qi 'changed' "$base/prior.err"
runhack rotate env apply --service web --env qa --json
jq -e '.ok == true and .data.action == "restart"' "$base/rotate.out" >/dev/null
second=$(observed)
test "${#second}" = 64
test "$first" != "$second"
runhack changed exec web /usr/bin/printenv UI_COLOR
grep -qx amber "$base/changed.out"
# shellcheck disable=SC2016
runhack retained exec web /bin/sh -c 'test "$BADGE" = marigold'
if grep -rFq -- marigold .hack; then echo "Unexpected plaintext in managed state" >&2; exit 1; fi
# Stopping under another overlay must leave the launch selection intact.
saved_overlay(){ jq -e --arg p "$name" '[.entries[] | select(.composeProject == $p) | .envName] == ["qa"]' .hack/.internal/runtime-state.json >/dev/null; }
saved_overlay
life stop down --service web --env default
saved_overlay
intent false
test -z "$(observed)"
# A stopped service must neither hide an accepted request nor trigger a replay.
for v in exec run; do
  original=$(jq -er '.data.commandId' "$base/bg-$v.out")
  runhack "stopped-reuse-$v" "$v" --path "$bg_link" --detach --request-key "first-$v" --json web /usr/bin/printenv BADGE </dev/null
  jq -e --arg id "$original" '.data | .reused and .commandId == $id' "$base/$step.out" >/dev/null
done
test -z "$(observed)"
life different up -d web --env default
saved_overlay
jq -e --arg p "$name" '[.entries[] | select(.composeProject == $p) | .envFingerprint.services.web] == [null]' .hack/.internal/runtime-state.json >/dev/null
# A service started with the base environment sees neither overlay value.
# shellcheck disable=SC2016
runhack base-check exec web /bin/sh -c 'test -z "${UI_COLOR+x}" && test -z "${BADGE+x}"'
if grep -qi 'changed' "$base/base-check.err"; then exit 1; fi
life wake restart web --env qa
saved_overlay
runhack wake-check exec web /usr/bin/printenv UI_COLOR
grep -qx amber "$base/wake-check.out"
if grep -qi 'changed' "$base/wake-check.err"; then exit 1; fi
jq -e --arg p "$name" '[.entries[] | select(.composeProject == $p) | .envFingerprint.services.web | type] == ["string"]' .hack/.internal/runtime-state.json >/dev/null
third=$(observed)
test "${#third}" = 64
# Matching generated bytes still need private permissions.
chmod 0644 .hack/.internal/compose.{runtime,env}.override.yml
life replace restart --env qa
for path in .hack/.internal/compose.{runtime,env}.override.yml; do
  test "$(stat -c %a "$path")" = 600
done
fourth=$(observed)
test "${#fourth}" = 64
test "$third" != "$fourth"
life shutdown down
intent true
test -z "$(observed)"
assert_clean
jq -e '.entries==[]' .hack/.internal/runtime-state.json > /dev/null
# A dependency that completes successfully is distinct from a running
# service. Keep its profile when another start changes the selection.
cat >> .hack/docker-compose.yml <<DOC
    profiles: [preview]
    depends_on:
      prepare:
        condition: service_completed_successfully
  prepare:
    image: $image
    pull_policy: never
    labels:
      org.hack.cli-rehearsal: "$name"
    network_mode: none
    user: "65534:65534"
    read_only: true
    cap_drop: [ALL]
    security_opt: [no-new-privileges:true]
    command: ["/bin/sh","-c","exit 0"]
DOC
# Check the host hook order during a cold start, a restart with the
# original containers still present, and a whole-project shutdown.
jq '.lifecycle={up:{before:["echo pre >> cycle"],after:["echo post >> cycle"]},down:{before:["echo stopping >> cycle"],after:["echo stopped >> cycle"]}}' "$base/unhooked" > .hack/hack.config.json
life profiles up -d --profile preview --env qa
jq -e '.data.services.started==["web"] and .data.services.completed==["prepare"]' "$base/profiles.out" >/dev/null
jq -e '.entries[0].composeProfiles==["preview"]' .hack/.internal/runtime-state.json >/dev/null
life again restart --profile preview,more --env qa
jq -e '.data.services.completed==["prepare"]' "$base/again.out" >/dev/null
jq -e '.entries[0].composeProfiles==["preview","more"]' .hack/.internal/runtime-state.json >/dev/null
life switched down --profile another
printf 'pre\npost\nstopping\nstopped\npre\npost\nstopping\nstopped\n' | cmp - cycle
cp "$base/unhooked" .hack/hack.config.json
assert_clean
# A generated name is insufficient proof. The receipt also binds the
# project, declared logical volume key, and observed creation time.
sed -i '/^  web:$/a\    volumes: ["data:/data:ro"]' .hack/docker-compose.yml
cat >> .hack/docker-compose.yml <<DOC
volumes:
  data:
    labels:
      org.hack.cli-rehearsal: "$name"
DOC
life volumes up -d --profile preview --env qa
owned_volume
daemon=$(docker info --format '{{.ID}}')
created=$(docker volume inspect --format '{{.CreatedAt}}' "$volume")
volume_id=$(printf '["%s","volume","%s"]' "$daemon" "$volume" | sha256sum | cut -d' ' -f1)
volume_fp=$(printf '["%s","%s","data","%s"]' "$volume" "$name" "$created" | sha256sum | cut -d' ' -f1)
receipt="$HOME/.hack/resource-receipts/$volume_id.json"
test "$(stat -c %a "$receipt")" = 600
jq -e --arg fp "$volume_fp" --arg project "$project" '.fingerprint == $fp and .checkout == $project' "$receipt" > /dev/null
# Keep a shared engine out of the inventory fixture. Limit every listing
# to this run's unique label and supply a scoped df table, which Docker
# cannot filter by label. The containers, volume and inspections are real.
observe_owned() {
  local wrapper="$HOME/.hack/bin/docker"
  printf '%s\n' "$name" > "$HOME/scope"
  cat > "$wrapper" <<'SCRIPT'
#!/bin/bash
set -euo pipefail
read -r project < "$HOME/scope"
[[ "$project" =~ ^h5r[a-z0-9]+$ ]]
label="org.hack.cli-rehearsal=$project"
case "$1 $2" in
  'info --format'|'context show') exec /usr/bin/docker "$@" ;;
  'ps -a'|'ps -q'|'volume ls') exec /usr/bin/docker "$@" --filter "label=$label" ;;
  'inspect --format')
      allowed=$(/usr/bin/docker ps -aq --no-trunc --filter "label=$label")
      for id in "${@:4}"; do grep -Fxq -- "$id" <<<"$allowed"; done
      exec /usr/bin/docker "$@" ;;
  'volume inspect')
      test "${!#}" = "${project}_data"
      exec /usr/bin/docker "$@" ;;
  'system df')
      ids=$(/usr/bin/docker ps -aq --filter "label=$label" --filter "volume=${project}_data")
      links=0
      if test -n "$ids";then links=1;fi
      printf '{"Images":[],"Volumes":[{"Name":"%s_data","Links":"%s","Size":"0B"}]}\n' "$project" "$links" ;;
  *) exit 81 ;;
esac
SCRIPT
  chmod 700 "$wrapper"
  runhack "$@" --json
  unlink "$wrapper"
}
# The listing reads the same replicas. A successfully completed job does
# not degrade the running service. Observation must leave registration alone.
cp "$HOME/.hack/projects.json" "$base/before-listing"
observe_owned snapshot projects --observe --runtime
jq -e --arg project "$name" '
  .ok and .data.runtime_ok and .data.runtime_requested and
  any(.data.projects[]; .name == $project and .state == "running" and
    any(.services[]; .name == "web" and .ready == true) and
    any(.services[]; .name == "prepare" and .completed == true) and
    (.runtime.project == $project))
' "$base/snapshot.out" > /dev/null
cmp "$HOME/.hack/projects.json" "$base/before-listing"
observe_owned direct projects --no-daemon --project "$name"
jq -e --arg name "$name" '.runtime_ok and (.projects|length)==1 and .projects[0].name==$name and .projects[0].state=="running"' "$base/direct.out" > /dev/null
observe_owned current-status status --project "$name" --meta
jq -e '.projects[0].meta | (.git | type == "object") and any(.composeBuild.services[]; .service == "web")' "$base/current-status.out" >/dev/null
jq -e '.runtime_ok and .projects[0].env_freshness.stale==false and .projects[0].env_freshness.env_name=="qa" and .projects[0].routes[0].serving' "$base/current-status.out" >/dev/null
runhack next-ui env set --local --env qa --service web --value-stdin UI_COLOR < "$base/first"
observe_owned stale-status status --project "$name"
jq -e '.projects[0].env_freshness | .stale and .reason=="fingerprint_changed" and .stale_services==["web"] and .apply_command=="hack env apply --env qa"' "$base/stale-status.out" >/dev/null
! grep -Fq marigold "$base/current-status.out" "$base/stale-status.out"
runhack restore-ui env set --local --env qa --service web --value-stdin UI_COLOR < "$base/second"
observe_owned listed resources list
jq -e --arg name "$volume" --arg checkout "$project" '
  .ok and (.data.schema == "hack.resources.v1") and
  any(.data.rows[]; .backend == "compose" and .kind == "container" and
    any(.owners[]; .checkout == $checkout) and (.refusal != null)) and
  any(.data.rows[]; .kind == "volume" and .id == $name and
    any(.owners[]; .checkout == $checkout and .detached == false) and .refusal != null)
' "$base/listed.out" > /dev/null
life volumes-restart restart --profile preview --env qa
life volumes-down down
assert_clean
owned_volume
test "$(docker volume inspect --format '{{.CreatedAt}}' "$volume")" = "$created"
runhack export env materialize --service web --env qa
test "$(stat -c %a .hack/.env)" = 600
grep -qx BADGE=marigold .hack/.env
grep -qx UI_COLOR=amber .hack/.env
test "$(stat -c %a .hack/.env.state.json)" = 600
jq -e '.selectedOverlay == "qa" and .selectedService == "web"' .hack/.env.state.json >/dev/null
# The checkout is still registered, then absent. Prune only its record
# with every Docker read filtered to this run and no rm in the helper.
cd "$base"
registry="$HOME/.hack/projects.json"
jq -e --arg root "$project" 'any(.projects[]; .repoRoot == $root)' "$registry" > /dev/null
if runhack present resources remove "volume:$volume" --json --dry-run; then exit 1; fi
jq -e '.error.detail.reason == "registry_reference"' "$base/present.out" > /dev/null
mv "$project" "$base/archived"
observe_owned stale projects prune --dry-run --project "$name"
jq -e '.data.runtimeOk and .data.candidateContainerCount==0 and (.data.registryCandidates|length)==1' "$base/stale.out" >/dev/null
observe_owned prune projects prune --project "$name"
jq -e --arg root "$project" '.data.runtimeOk and .data.removedContainerCount==0 and .data.removedRegistryEntries[0].repoRoot==$root' "$base/prune.out" >/dev/null
jq -e '.projects == []' "$registry" >/dev/null
owned_volume
observe_owned detached-list resources list
jq -e --arg name "$volume" '
   any(.data.rows[]; .kind == "volume" and .id == $name and
      (.owners[0].detached == true) and (.refusal == null))
' "$base/detached-list.out" > /dev/null
runhack preview resources remove "volume:$volume" --json --dry-run
token=$(jq -er '.data | select(.removed == false) | .token' "$base/preview.out")
[[ "$token" =~ ^[0-9a-f]{64}$ ]]
if runhack wrong resources remove "volume:$volume" --json --confirm stale; then exit 1; fi
jq -e '.error.detail.reason == "confirmation_stale"' "$base/wrong.out" > /dev/null
owned_volume
runhack remove resources remove "volume:$volume" --json --confirm "$token"
jq -e '.data.removed == true' "$base/remove.out" > /dev/null
absent_volume
test ! -e "$receipt"
echo "live workflow passed"
