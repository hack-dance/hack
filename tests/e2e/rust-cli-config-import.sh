#!/usr/bin/env bash
# Check import decisions, locations and exit codes against the pinned legacy CLI.
# Only synthetic inputs are mounted. There is no access to a Docker socket.
set -euo pipefail
if [[ $# != 3 || ! -x $1 || ! -f $1 || ! -f $3 || ! -x $3 ]]; then
  echo "Usage: bash tests/e2e/rust-cli-config-import.sh RUST_CLI LOCAL_IMAGE REFERENCE_CLI" >&2
  exit 2
fi
compiler="$(dirname "$3")/hack-config-compiler"
test -x "$compiler"

unset DOCKER_HOST DOCKER_CONFIG DOCKER_CONTEXT DOCKER_TLS_VERIFY DOCKER_CERT_PATH
image=$(docker image inspect --format '{{.Id}}' "$2")
[[ "$image" =~ ^sha256:[0-9a-f]{64}$ ]]
passwd_file=$(mktemp)
trap 'rm -f "$passwd_file"' EXIT
printf 'fixture:x:%s:%s:Fixture:/tmp/user:/bin/sh\n' "$(id -u)" "$(id -g)" > "$passwd_file"
docker run --rm --mount "type=bind,src=$passwd_file,dst=/etc/passwd,readonly" --init -i --pull=never --network none --read-only --cap-drop ALL --security-opt no-new-privileges --pids-limit 120 --cpus 2 --user "$(id -u):$(id -g)" --tmpfs "/tmp:exec,rw,nosuid,nodev,size=512m,mode=1777" \
  --mount type=bind,src="$(realpath "$1")",dst=/opt/rust/hack,readonly \
  --mount type=bind,src="$(realpath "$3")",dst=/opt/ref/hack,readonly \
  --mount type=bind,src="$(realpath "$compiler")",dst=/opt/ref/hack-config-compiler,readonly \
  --mount type=bind,src="$(command -v bun)",dst=/opt/bun,readonly \
  -w /tmp -e HOME=/tmp/user -e HACK_HOME=/tmp/user/.hack -e HACK_DAEMON_DISABLE_DOCKER_EVENTS=1 -e HACK_NO_INTERACTIVE=1 -e HACK_HOST_PROBES_DISABLE=1 -e PATH=/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin:/tmp/user/.local/bin:/tmp/user/.bun/bin:/tmp/user/.hack/bin:/tmp/user/.docker/bin -e HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK=1 -e NO_COLOR=1 "$image" timeout 150 /bin/sh -eu <<'PEER'
umask 077
mkdir -p "$HOME" "$HOME/work"
cd "$HOME/work"

mkdir -p "$HOME/bin"
export PATH="$HOME/bin:$PATH" HACK_DAEMON_AUTOSTART_DISABLE=1
cat > "$HOME/bin/docker" <<'SH'
#!/bin/sh
echo docker >/tmp/disallowed
exit 70
SH
chmod 700 "$HOME/bin/docker"

cat > /tmp/check.mjs <<'CHECK'
import { mkdirSync, writeFileSync, readFileSync, readdirSync, existsSync, symlinkSync, linkSync, statSync } from "node:fs";
import { isDeepStrictEqual as equal } from "node:util";
import { spawnSync } from "node:child_process";
const config = {name:"demo"};
const image = "busybox:1.37";
const compose = (fields = {},extra = {}) => ({name:"demo", services:{app:{image,...fields}},...extra});
const fixtures = [
  ["simple", compose()],
  ["inherit",compose(),{...config,defaultEnvConfig:"Dev Config",env:{default_overlay:"dev-config"},worktree:{inherit_local:true,autoBranch:true}}],
  ["aliases",compose(),{...config,defaultEnvConfig:"stage",env:{defaultOverlay:"qa"},worktree:{auto_branch:true,autoBranch:false}}],
  ["engine",compose(),{...config,runtime:{engine:"compose"}}],
  ["settings",compose(),{...config,logs:{retention_period:"5d"},internal:{tls:true},tools:[],compose:{maxBytes:1},sessions:{mux:"tmux"},remotes:{}}],
  ["arguments", compose({command:"echo 'two words' $$HOME",entrypoint:["sh","-c"],environment:["MODE=fixture","NAME=PRIVATE-VALUE"],init:true,restart:"on-failure:2",working_dir:"/app",profiles:["a","b"]})],
  ["interpolation",compose({command:["test","$HOME"],environment:["FOO", "KEY=$UNRESOLVED"]})],
  ["unsafe-arg",compose({command:"ls && false",entrypoint:["/app/run","$$FOO"],environment:{SECRET:"PRIVATE-VALUE"}})],
  ["job", {services:{prepare:{image,labels:["hack.service.one-shot=true"],restart:"no",command:["echo","ready"]},app:{image,depends_on:{prepare:{condition:"service_completed_successfully"}}}}}],
  ["health",compose({healthcheck:{test:["CMD","echo","ok"],interval:"5s",timeout:"1s",retries:3}})],
  ["invalid-deps",compose({depends_on:{missing:{condition:"service_completed_successfully"}}})],
  ["build", {services:{app:{build:{context:"..",dockerfile:"./Dockerfile",target:"web"},pull_policy:"build"}}}],
  ["build-escape",{services:{app:{build:"../.."}}}],
  ["bridges",compose({networks:{front:{aliases:["public"]},back:{}}},{networks:{front:{driver:"bridge",internal:false},back:{internal:true}}})],
  ["collision",compose({networks:{front:{aliases:["app"]}}},{networks:{front:{internal:false}}})],
  ["external",compose({networks:["net"]},{networks:{net:{external:true}}})],
  ["files",compose({configs:["site"],secrets:[{source:"login",target:"app",mode:292}]},{configs:{site:{file:"../app.conf"}},secrets:{login:{file:"./private"}}})],
  ["file-refusal",compose({secrets:[{source:"login",mode:"0600"}]},{secrets:{login:{file:"../../outside"}}})],
  ["bind",compose({volumes:[{type:"bind",source:"../src",target:"/app",read_only:true,bind:{create_host_path:false}}]})],
  ["storage",compose({volumes:["db:/data"]},{volumes:{db:{}}}),{...config,dev_host:"demo.hack.local"}],
  ["bad-name",compose({image:"PRIVATE-VALUE"},{name:"other"}),{name:"BAD"}],
  ["utf8","services:\n  app:\n    image: 'sample'\n    command: [echo, '😀', 'á']\n    # private note\n    environment:\n      A: PRIVATE-VALUE\n"],
  ["flow","services: {app: { image: busybox, command: [echo, ok] }}\n"],
  ["block","services:\n  app:\n    image: busybox\n    volumes:\n      - type: bind\n        source: ../src\n        target: /app\n        bind:\n          create_host_path: false\n"],
  ["duplicate","services:\n  app:\n    image: first\n    image: second\n"],
  ["yaml-ref","services:\n  base: &def\n    image: busybox\n  app: *def\n"],
  ["directive","%YAML 1.2\n---\nservices: {}\n"],
  ["multi","---\nservices: {}\n---\nservices: {}\n"],
  ["invalid","services: [\n"],
  ["malformed-config",compose(),"{BAD"],
  ["local",compose(),config,"local"],
  ["link",compose(),config,"link"],
  ["hardlink",compose(),config,"hardlink"],
  ["mixed",compose(),config,"mixed"],
  ["git",compose(),config,"git"],
];
const checkout = {working_dir:"/app",volumes:["..:/app"],networks:["default","hack-dev"],labels:{caddy:"demo.hack.local","caddy.tls":"internal","caddy.reverse_proxy":"{{upstreams http 8080}}"}};
for(const mode of ["route","probe","isolated"]){
  const svc = {...checkout};
  const ingress = {external:true};
  if(mode==="isolated") ingress["x-hack-isolated"]=true;
  if(mode==="probe") svc.healthcheck={"x-hack-http":{port:8080,path:"/",interval_ms:1000,timeout_ms:500,retries:3,start_period_ms:0}};
  fixtures.push([mode,compose(svc,{networks:{"hack-dev":ingress}}),{...config,dev_host:"demo.hack.local"}]);
}
fixtures.push(["tagged-ambiguity","k: !!map {x: y}"],["ambiguous-hex","services: {app: {image: sample, environment: {FIELD: 0xA_B}}}"],["timestamp-text","services: {app: {image: sample, environment: {FIELD: 2026-01-03Tother}}}"],["nested-keys","services: {app: {!!str image: sample}}"],["unknown-alias","services: {app: *missing}"]);
let count = 0, failures = 0;
const encode = v => typeof v === "string" ? v : JSON.stringify(v,null,2)+"\n";
for (const [key,doc,settings=config,kind] of fixtures) {
  const root = process.cwd()+"/example-"+key;
  const dir=root+"/.hack";
  const source=dir+"/docker-compose.yml";
  mkdirSync(dir,{recursive:true});
  writeFileSync(dir+"/hack.config.json", encode(settings));
  writeFileSync(source,encode(doc));
  if (kind==="local") writeFileSync(root+"/.env","PRIVATE-VALUE");
  if (kind==="mixed") writeFileSync(dir+"/hack.toml","name='demo'");
  if (kind==="git") writeFileSync(root+"/.git","gitdir: /tmp/absent");
  if (kind==="link" || kind==="hardlink") {
    const other=root+"/copy";
    writeFileSync(other,encode(doc));
    const {unlinkSync}=await import("node:fs");
    unlinkSync(source);
    if (kind==="link") symlinkSync(other,source);
    else linkSync(other,source);
  }
  function snapshot() {
    return readdirSync(root,{recursive:true}).sort().map(f=>{
      const file=root+"/"+f;
      const m=statSync(file);
      return [f,m.ino,m.ctimeMs,m.mode,m.isFile()?readFileSync(file,"utf8"):""];
    });
  }
  const before=snapshot();
  for (const json of [true,false]) {
    const results=["ref","rust"].map(id=>{
      const args=["config","import","--dry-run","--path",root,...(json?["--json"]:[])];
      const proc=spawnSync("/opt/"+id+"/hack", args, {encoding:"utf8",timeout:10000});
      if (proc.error || proc.signal || ![0,1].includes(proc.status)||proc.stderr ||
          proc.stdout.includes("PRIVATE-VALUE")||!equal(snapshot(),before)||existsSync("/tmp/disallowed")) {
        throw Error(key+" "+id+" unsafe or unexpected result "+proc.status+" "+proc.signal+" "+proc.stderr.length);
      }
      if (key==="simple"&&proc.status!==0) throw Error("simple candidate must compile");
      if (["mixed","hardlink","git","local","link","duplicate","file-refusal","storage","isolated","unknown-alias","ambiguous-hex"].includes(key)&&proc.status!==1) throw Error(key+" must refuse");
      const value=json?JSON.parse(proc.stdout):proc.stdout;
      if(json&&(value.adoption!=="not_performed"||value.complete!==(proc.status===0)||!value.fields?.length)) throw Error(key+" invalid preview");
      return [proc.status,value];
    });
    const [a,b]=results;
    count++;
    if (!equal(a,b)) {
      failures++;
      if(json) {
        const first=a[1].fields.findIndex((x,i)=>!equal(x,b[1].fields[i]));
        const index=first>=0?first:a[1].fields.length;
        const compact=v=>v? [v.pointer,v.line,v.column,v.code,v.target].join("|"):"-";
        console.error(key,a[0],b[0],a[1].fields.length,b[1].fields.length,compact(a[1].fields[index]),compact(b[1].fields[index]));
      } else if (a[0]===b[0]) console.error(key,"text differs");
    }
  }
}
console.log({count,failures});
if(failures) process.exit(1);

CHECK
/opt/bun --no-install /tmp/check.mjs
PEER
