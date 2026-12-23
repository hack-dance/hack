#!/usr/bin/env bash
# Compare diagnostic bundles with the same isolated Hack and Docker children.
# Never capture host process state or contact a host daemon.
set -euo pipefail
if [[ $# != 3 || ! -x $1 || ! -f $1 || ! -f $3 || ! -x $3 ]]; then
  echo "Usage: bash tests/e2e/rust-cli-crash.sh RUST_CLI LOCAL_IMAGE REFERENCE_CLI" >&2
  exit 2
fi
compiler="$(dirname "$3")/hack-config-compiler"
test -x "$compiler"

unset DOCKER_HOST DOCKER_CONFIG DOCKER_CONTEXT DOCKER_TLS_VERIFY DOCKER_CERT_PATH
image=$(docker image inspect --format '{{.Id}}' "$2")
[[ "$image" =~ ^sha256:[0-9a-f]{64}$ ]]
docker run --rm --init -i --pull=never --network none --read-only --cap-drop ALL --security-opt no-new-privileges --pids-limit 120 --cpus 2 --user "$(id -u):$(id -g)" --tmpfs "/tmp:exec,rw,nosuid,nodev,size=256m,mode=1777" \
  --mount type=bind,src="$(realpath "$1")",dst=/opt/rust/hack,readonly \
  --mount type=bind,src="$(realpath "$3")",dst=/opt/ref/hack,readonly \
  --mount type=bind,src="$(realpath "$compiler")",dst=/opt/ref/hack-config-compiler,readonly \
  --mount type=bind,src="$(command -v bun)",dst=/opt/bun,readonly \
  -w /tmp -e HOME=/tmp/user -e HACK_HOME=/tmp/user/.hack -e HACK_SYSTEMD_DISABLE=1 -e HACK_NO_INTERACTIVE=1 -e HACK_DAEMON_AUTOSTART_DISABLE=1 -e HACK_HOST_PROBES_DISABLE=1 -e HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK=1 -e NO_COLOR=1 "$image" timeout 75 /bin/sh -eu <<'PEER'
umask 077
mkdir -p "$HACK_HOME" "$HOME/work/.hack" /tmp/bin
cd "$HOME/work"
export PATH="/tmp/bin:/opt/rust:/usr/bin:/bin"
export HACK_RUNTIME_BACKEND=compose
printf '%s\n' 'name: sample' 'services: {web: {image: scratch}}' > .hack/docker-compose.yml
printf '%s\n' '{"name":"sample","runtime":{"engine":"compose"}}' > .hack/hack.config.json
cat >/tmp/bin/docker <<'DOCKER'
#!/bin/sh
case "$1" in
  version) echo '"aarch64"';;
  info) echo 'unavailable' >&2;exit 47;;
  compose) echo '[]';;
  ps) case "$*" in *label=com.docker.compose.project=sample*) printf '%s\n' sample-web-1 sample-web-1;; esac;;
  inspect) echo '{"State":{"Status":"running"}}';;
  logs) echo 'fixture log';;
  *) exit 0;;
esac
DOCKER
chmod 700 /tmp/bin/docker
for client in ref rust;do
  "/opt/$client/hack" crash-capture --path "$PWD" --since 3h >/tmp/"$client".out 2>/tmp/"$client".err
  set -- .tmp/crash-capture-*
  test "$#" = 1 && test -d "$1"
  mv "$1" "/tmp/$client"
done
/opt/bun - <<'COMPARE'
import {readFileSync as read,statSync} from "node:fs"
import assert from "node:assert/strict"
import {isDeepStrictEqual} from "node:util"
const inspect=client=>{
 const load=name=>JSON.parse(read("/tmp/"+client+"/"+name+".json","utf-8"))
 const {commandCount,failureCount,failedCommands,errors,recovery,nextSteps}=load("summary")
 const {projectName,projectRoot,composeProject,logWindow,arch,platform}=load("metadata")
 assert.equal(projectName,"sample")
 assert.equal(composeProject,"sample")
 assert.equal(logWindow,"3h")
 assert.equal(commandCount,17)
 assert.ok(failedCommands.includes("docker_info"))
 const containers=load("containers")
 assert.deepEqual(containers.containers,["sample-web-1"])
 const results=load("commands").results
 const records=results.map(({name,exitCode,file,bytes})=>{
    const nameOnly=file.split("/").pop()
    const stat=statSync("/tmp/"+client+"/"+nameOnly)
    assert.equal(stat.size,bytes)
    if(client==="rust")assert.equal(stat.mode&0o777,0o600)
    return {name,exitCode,nameOnly}
 })
 return {commandCount,failureCount,failedCommands,errors,recovery,nextSteps,projectName,projectRoot,composeProject,logWindow,arch,platform,containers,records}
}
const ref=inspect("ref")
const rust=inspect("rust")
for(const key of Object.keys(ref)) {
 if(!isDeepStrictEqual(ref[key],rust[key])){
   console.error("different",key)
   if(key==="recovery")for(const k of new Set([...Object.keys(ref[key]),...Object.keys(rust[key])]))if(!isDeepStrictEqual(ref[key][k],rust[key][k]))console.error("shape",k,ref[key][k]?.length,rust[key][k]?.length)
   process.exitCode=1
 }
}
if (!process.exitCode) console.log("Matched 17 diagnostic results, container selection, failure summary and recovery checklist")
COMPARE
PEER
