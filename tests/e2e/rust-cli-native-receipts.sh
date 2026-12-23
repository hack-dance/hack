#!/usr/bin/env bash
# Verify responses for saved Compose receipts without running Docker.
# Only synthetic inputs are mounted. There is no access to a Docker socket.
set -euo pipefail
if [[ $# != 3 || ! -x $1 || ! -f $1 || ! -f $3 || ! -x $3 ]]; then
  echo "Usage: bash tests/e2e/rust-cli-native-receipts.sh RUST_CLI LOCAL_IMAGE REFERENCE_CLI" >&2
  exit 2
fi

test -x "$(dirname "$(realpath "$3")")/hack-config-compiler"
unset DOCKER_HOST DOCKER_CONFIG DOCKER_CONTEXT DOCKER_TLS_VERIFY DOCKER_CERT_PATH
image=$(docker image inspect --format '{{.Id}}' "$2")
[[ "$image" =~ ^sha256:[0-9a-f]{64}$ ]]
passwd_file=$(mktemp)
trap 'rm -f "$passwd_file"' EXIT
printf 'fixture:x:%s:%s:Fixture:/tmp/user:/bin/sh\n' "$(id -u)" "$(id -g)" > "$passwd_file"
docker run --rm --mount "type=bind,src=$passwd_file,dst=/etc/passwd,readonly" --init -i --pull=never --network none --read-only --cap-drop ALL --security-opt no-new-privileges --pids-limit 120 --cpus 2 --user "$(id -u):$(id -g)" --tmpfs "/tmp:exec,rw,nosuid,nodev,size=640m,mode=1777" \
  --mount type=bind,src="$(realpath "$1")",dst=/opt/rust/hack,readonly \
  --mount type=bind,src="$(realpath "$3")",dst=/opt/ref/hack,readonly \
  --mount type=bind,src="$(dirname "$(realpath "$3")")/hack-config-compiler",dst=/opt/ref/hack-config-compiler,readonly \
  --mount type=bind,src="$(command -v bun)",dst=/opt/bun,readonly \
  -w /tmp -e HOME=/tmp/user -e HACK_HOME=/tmp/user/.hack -e HACK_DAEMON_DISABLE_DOCKER_EVENTS=1 -e HACK_NO_INTERACTIVE=1 -e HACK_HOST_PROBES_DISABLE=1 -e PATH=/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin:/tmp/user/.local/bin:/tmp/user/.bun/bin:/tmp/user/.hack/bin:/tmp/user/.docker/bin -e HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK=1 -e NO_COLOR=1 "$image" timeout 500 /bin/sh -eu <<'PEER'
umask 077
mkdir -p "$HOME" "$HOME/work"
cd "$HOME/work"

mkdir -p "$HOME/bin"
export PATH="$HOME/bin:$PATH" HACK_DAEMON_AUTOSTART_DISABLE=1


mkdir -p "$HACK_HOME" .hack
echo '{"schema_version":1,"name":"preview","services":{"web":{"image":"example/web:1"}}}' >.hack/hack.config.json
cat >"$HOME/bin/docker" <<'DOCKER'
#!/bin/sh
echo invoked >>/tmp/actions
exit 91
DOCKER
chmod 700 "$HOME/bin/docker"
cat >/tmp/m.mjs <<'END'
import { mkdirSync, lstatSync, writeFileSync, readFileSync, existsSync, unlinkSync } from "node:fs";
import { createHash, randomBytes } from "node:crypto";
const hash = s => createHash("sha256").update(s).digest("hex");
const id = path => {const {dev,ino}=lstatSync(path); return {dev,ino}};
const root = process.cwd();
const store = root+"/.hack/.internal/native-compose";
const checkout = {...id(root), projectDirectory:id(".hack"), gitMarker:null};
const instanceId = hash(JSON.stringify([root,checkout.dev,checkout.ino,null]));
const instanceRoot = store+"/"+instanceId;
const receipt = instanceRoot+"/receipt.json";
for (const d of ["generations","leases"]) mkdirSync(instanceRoot+"/"+d,{recursive:true,mode:0o700});
writeFileSync(store+"/.gitignore","*\n",{mode:0o600});
const identity = {checkoutRoot:root,repositoryRoot:root,instance:null,instanceId,composeProject:"hack-nc-"+instanceId.slice(0,32),ownerToken:randomBytes(16).toString("hex")};
const blank = {version:1, identity,checkout,current:null,stopped:true,pending:null,beforeHooks:null};
let count = 0, mismatches = 0;
for (const mode of ["empty-start","engine","legacy","before","explicit","broken","empty","missing","replaced","bad-token","future"]) {
  const state = structuredClone(blank);
  if (mode==="engine") Object.assign(state,{version:4,stateVersion:2,storage:[],engine:{daemon:hash("d"),selection:hash("s")}});
  if (mode==="legacy") delete state.beforeHooks;
  if (mode==="before" || mode==="explicit") {
    state.beforeHooks={token:randomBytes(16).toString("hex")};
    if(mode==="explicit") state.beforeHooks.phase="before";
  }
  if(mode==="replaced") state.checkout.projectDirectory.ino++;
  if(mode==="future") state.version=8;
  if(mode==="bad-token") state.identity.ownerToken="invalid";
  if(mode==="missing") unlinkSync(receipt);
  else writeFileSync(receipt,mode==="broken"?"{":mode==="empty"?"":JSON.stringify(state),{mode:0o600});
  const initial=existsSync(receipt)?readFileSync(receipt,"utf8"):null;
  for (const line of ["ps","ps --wide","logs","logs --follow","exec web -- true","down","down --remove-data --yes","down --recover"]) {
    for (const json of [true,false]) {
      const [op,...tail]=line.split(" ");
      if(op==="exec" && json)continue;
      const replies=[];
      for (const cli of ["/opt/ref/hack","/opt/rust/hack"]) {
        const args=[op,...(json?["--json"]:[]),...tail];
        const child=Bun.spawn([cli,...args],{env:{...process.env,HACK_RUNTIME_BACKEND:"compose"},stdin:"ignore",stdout:"pipe",stderr:"pipe"});
        const [rc,out,err]=await Promise.all([child.exited,child.stdout.text(),child.stderr.text()]);
        if (existsSync("/tmp/actions")) throw new Error("Engine was invoked");
        if ((existsSync(receipt)?readFileSync(receipt,"utf8"):null)!==initial) throw new Error("Receipt changed");
        if ([identity.ownerToken,state.beforeHooks?.token].some(token=>token&&(out+err).includes(token))) throw new Error("Private field leaked");
        replies.push({rc,result:json&&out?JSON.parse(out):out,err});
      }
      const [a,b] = replies;
      if (![0,1].includes(a.rc) || !Bun.deepEquals(a,b)) {
        mismatches++;
        console.error("Mismatch",mode,line,json,a.rc,b.rc,a.result?.error?.code,b.result?.error?.code);
      }
      count++;
    }
  }
}
console.log(count+" saved receipt comparisons, "+mismatches+" mismatches.");
if(mismatches)process.exit(1);
END
/opt/bun --no-install /tmp/m.mjs
PEER
