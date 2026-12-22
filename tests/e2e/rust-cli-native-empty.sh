#!/usr/bin/env bash
# Compare saved-start diagnostics in a disposable home with no engine or saved state.
# Only synthetic inputs are mounted. There is no access to a Docker socket.
set -euo pipefail
if [[ $# != 3 || ! -x $1 || ! -f $1 || ! -f $3 || ! -x $3 ]]; then
  echo "Usage: bash tests/e2e/rust-cli-native-empty.sh RUST_CLI LOCAL_IMAGE REFERENCE_CLI" >&2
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
cat >/tmp/m.mjs <<'END'
import { existsSync, renameSync, mkdirSync, writeFileSync, statSync, readFileSync, readdirSync } from "node:fs";
import { createHash } from "node:crypto";
const root=process.cwd(), registry=process.env.HACK_HOME+"/projects.json";
const record={id:"demo",name:"preview",repoRoot:root,projectDir:root+"/.hack",projectDirName:".hack",
  createdAt:"2026-01-01T00:00:00Z",lastSeenAt:"2026-01-01T00:00:00Z",
  autostart:{branch:null,paused:false,lastAttemptBootId:"old",lastResult:null}};
const cases=["down --remove-data","down --remove-data --yes","down --remove-data --prune-caches --yes",
  "down --remove-data --timeout 6","down --remove-data --service web","down --remove-data --recover",
  "down --remove-data --env qa","down --remove-data --target local","down --remove-data --branch blue --yes",
  "exec --detach web -- true","run --detach web -- true",
  "exec --detach --request-key preview-1 web -- true","run --detach --request-key preview-2 web -- true",
  "logs --pretty","logs --compose","logs --tail 0","ps --branch HELLO","exec web -- true",
  "logs --pretty --env qa","logs --pretty --loki","logs --pretty --follow"];
let count=0,bad=0;
async function compare(source,kind,engine,line,json){
  const replies=[];
  for(const cli of ["/opt/ref/hack","/opt/rust/hack"]){
    await Bun.write(registry,JSON.stringify({version:1,projects:[record]}));
    let args=line.split(" ");
    if(json)args.splice(args.indexOf("--")<0?args.length:args.indexOf("--"),0,"--json");
    const child=Bun.spawn([cli,...args],{env:{...process.env,HACK_RUNTIME_BACKEND:engine},stdin:"ignore",stdout:"pipe",stderr:"pipe"});
    const [rc,out,err]=await Promise.all([child.exited,child.stdout.text(),child.stderr.text()]);
    if(line.includes("--detach")){
      if(rc===0||existsSync(process.env.HACK_HOME+"/commands"))throw Error("Detached command accepted or recorded");
      if(json&&JSON.parse(out)?.error?.code!=="E_USAGE")throw Error("Expected a foreground-only usage error");
    }
    const saved=await Bun.file(registry).json();
    if(kind!=="another-branch"&&existsSync(".hack/.internal/native-compose"))throw Error("The read constructed a generation store");
    if((out+err).includes("private-fixture-value"))throw Error("Value leaked into a diagnostic");
    replies.push({rc,out:json&&out?JSON.parse(out):out,err,marker:saved.projects[0].autostart});
  }
  count++;
  if(!Bun.deepEquals(...replies)){
    if(bad++<7)console.log("mismatch",source,kind,engine,line,json,replies.map(r=>[r.rc,r.out?.error?.code,r.err.slice(0,111),r.marker.paused]));
  }
}
const base={schema_version:1,name:"preview",services:{web:{image:"example/web:1"}}};
const docs=[base,{...base,services:{web:{image:9}}},
  {...base,...Object.fromEntries(Array.from({length:13},(_,i)=>["extra"+i,"private-fixture-value"]))}];
for(const source of ["hack.config.json","hack.project.json"]){
  if(source==="hack.project.json")renameSync(".hack/hack.config.json",".hack/hack.project.json");
  for(const [kind,doc] of docs.entries()){
    await Bun.write(".hack/"+source,JSON.stringify(doc));
    for(const engine of kind===0?["compose","native"]:["compose"]){
      for(const line of kind===0?cases:["ps","down","logs","exec web -- true","ps --branch qa"]){
        for(const json of [true,false])await compare(source,kind,engine,line,json);
      }
    }
  }
}
const store=".hack/.internal/native-compose";
mkdirSync(store,{recursive:true,mode:0o700});
writeFileSync(store+"/.gitignore","*\n",{mode:0o600});
const {dev,ino}=statSync(root);
const key=createHash("sha256").update(JSON.stringify([root,dev,ino,"occupied"])).digest("hex");
mkdirSync(store+"/"+key,{mode:0o700});
writeFileSync(store+"/"+key+"/retain","unchanged",{mode:0o600});
await Bun.write(".hack/hack.project.json",JSON.stringify(base));
for(const line of ["ps","ps --branch occupied2","logs --branch qa","exec web -- true",
                   "down --remove-data","down --remove-data --yes","down --remove-data --yes --branch OCCUPIED"]){
  for(const json of [true,false])await compare("hack.project.json","another-branch","compose",line,json);
}
if(readdirSync(store).length!==2||readFileSync(store+"/"+key+"/retain","utf8")!=="unchanged")throw Error("Changed a different instance");
console.log(count+" paired saved-start decisions, "+bad+" mismatches.");
if(bad||count!==222)process.exit(1);
END
/opt/bun --no-install /tmp/m.mjs
PEER
