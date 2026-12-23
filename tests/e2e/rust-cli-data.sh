#!/usr/bin/env bash
# Exercise the data commands in an isolated synthetic engine.
# Compare output, calls and durable cleanup evidence in both clients.
# Only synthetic inputs are mounted. There is no access to a Docker socket.
set -euo pipefail
if [[ $# != 3 || ! -x $1 || ! -f $1 || ! -f $3 || ! -x $3 ]]; then
  echo "Usage: bash tests/e2e/rust-cli-config-adopt.sh RUST_CLI LOCAL_IMAGE REFERENCE_CLI" >&2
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
  -w /tmp -e HOME=/tmp/user -e HACK_HOME=/tmp/user/.hack -e HACK_DAEMON_DISABLE_DOCKER_EVENTS=1 -e HACK_NO_INTERACTIVE=1 -e HACK_HOST_PROBES_DISABLE=1 -e PATH=/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin:/tmp/user/.local/bin:/tmp/user/.bun/bin:/tmp/user/.hack/bin:/tmp/user/.docker/bin -e HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK=1 -e NO_COLOR=1 "$image" timeout 500 /bin/sh -eu <<'PEER'
umask 077
mkdir -p "$HOME" "$HOME/work"
cd "$HOME/work"

mkdir -p "$HOME/bin"
export PATH="$HOME/bin:$PATH" HACK_DAEMON_AUTOSTART_DISABLE=1


cat > "$HOME/bin/docker" <<'MOCK'
#!/opt/bun
import {appendFileSync,readFileSync,writeFileSync,existsSync} from "node:fs";
const {mode,dir,nonce}=JSON.parse(readFileSync("/tmp/fixture","utf8"));
const args=process.argv.slice(2);
const out=(value,status=0)=>{console.log(value);process.exit(status);};
const err=(value,status=1)=>{console.error(value);process.exit(status);};
const reject=()=>{writeFileSync("/tmp/disallowed","rejected");process.exit(80);};
const action=args.join(" ");
if(process.cwd()!==dir)reject();
if(["managed","staging"].includes(mode)&&process.env.DOCKER_HOST!=="unix:///tmp/managed")reject();
if(mode==="managed-context"&&process.env.DOCKER_CONTEXT!=="default")reject();
appendFileSync("/tmp/log",action+"\n");
const a="a".repeat(64),b="b".repeat(64),c="c".repeat(64);
if(action==="context show")out("default");
if(action==="context inspect --format {{json .Endpoints}} default")out("endpoints");
if(action==="info --format {{.ID}}"){
 if(mode==="unreachable")err("Cannot connect to the Docker daemon at unix:///tmp/never-display");
 if(mode==="denied")err("unsupported never-display");
 if(mode==="empty-id")out("");
 if(mode==="swap-record")appendFileSync(process.env.HOME+"/.hack/data-cleanup/"+nonce+".json"," ");
 out(mode==="engine"?"other":"example");
}
if(action==="ps --all --quiet --no-trunc --filter label=io.hack.data-backup.nonce="+nonce){
 if(mode==="ps-refused")err("unexpected never-display",82);
 if(mode==="ps-hung")err("bad never-display",124);
 if(mode==="ps-down")err("dial unix /tmp/never-display");
 if(["empty","lost"].includes(mode))out("");
 out([a,b,a,c,"malformed"].join("\n"));
}
const id=args.at(-1);
if(![a,b,c].includes(id))reject();
if(args.slice(0,-1).join(" ")==='container inspect --format {{index .Config.Labels "io.hack.data-backup.nonce"}} {{.Name}}'){
 if(id===a&&mode==="late-host")writeFileSync(dir+"/hack.env.default.yaml",'version: 1\nenvironment: default\nsecretsprovider: project_key\nvalues:\n  global:\n    DOCKER_HOST: "unix:///tmp/changed"\n');
 if(id===a&&mode==="late-overlay")writeFileSync(dir+"/hack.env.staging.yaml",'version: 1\nenvironment: staging\nsecretsprovider: project_key\nvalues: {}\n');
 if(id===b&&mode==="inspect-denied")err("failed never-display");
 if(id===b&&mode!=="both")out("unrelated /foreign");
 if(id===c)out("<no value> /other");
 out(nonce+" /"+(id===a?"helper-first":"helper-second"));
}
if(id!==a&&(id!==b||mode!=="both"))reject();
if(action==="rm --force "+id){
 if(mode==="rm-failure")err("unknown never-display");
 writeFileSync("/tmp/gone-"+id,"removed");
 out(id);
}
if(action==="container inspect --format {{.Id}} "+id){
 if(existsSync("/tmp/gone-"+id))err("Error: No such object: "+id);
 out(id);
}
reject();
MOCK
chmod 700 "$HOME/bin/docker"
cat >/tmp/check.mjs <<'CHECK'
import {strict as assert} from "node:assert";
import {createHash} from "node:crypto";
import {existsSync,readFileSync,writeFileSync,mkdirSync,unlinkSync} from "node:fs";
import {spawnSync} from "node:child_process";
const cwd=process.cwd();
const dir=cwd+"/.hack";
const home=process.env.HACK_HOME;
const nonce="e".repeat(32);
const file=home+"/data-cleanup/"+nonce+".json";
const read=f=>readFileSync(f,"utf8");
const remove=f=>{if(existsSync(f))unlinkSync(f);};
const hash=s=>createHash("sha256").update(s).digest("hex");
const base={version:1,nonce,command:"export",project:"demo",branch:null,envName:null,envDefault:true,engine:{kind:"caller"},endpointSha256:hash("host\nunix:///tmp/fixture"),daemonId:"example",createdAt:"2026-01-01T00:00:00Z"};
mkdirSync(home+"/data-cleanup",{recursive:true,mode:0o700});
mkdirSync(dir);
writeFileSync(dir+"/hack.config.json",JSON.stringify({name:"Demo"}));
writeFileSync(dir+"/docker-compose.yml","name: demoapp\nservices:\n  app:\n    image: busybox:1.37\n    volumes: [db:/db]\nvolumes:\n  db: {}\n");
function request(client,mode="normal",machine=true){
  const env={...process.env,DOCKER_HOST:"unix:///tmp/fixture",HACK_RUNTIME_BACKEND:"compose"};
  const args=["data","cleanup","--nonce",nonce];
  writeFileSync("/tmp/fixture",JSON.stringify({mode,dir,nonce}));
  writeFileSync("/tmp/log","");
  remove(file);
  writeFileSync(dir+"/hack.config.json",JSON.stringify({name:"Demo",...(mode==="named-branch"?{dev_host:"demo.local"}:{})}));
  for(const letter of ["a","b"])remove("/tmp/gone-"+letter.repeat(64));
  const record={...base};
  remove(dir+"/hack.env.default.yaml");remove(dir+"/hack.env.staging.yaml");
  const overlay=(name,key,value)=>writeFileSync(dir+"/hack.env."+name+".yaml","version: 1\nenvironment: "+name+"\nsecretsprovider: project_key\nvalues:\n  global:\n    "+key+": "+JSON.stringify(value)+"\n");
  switch(mode){
    case "managed":case "staging":case "overlay":case "managed-context": {
       const name=mode==="staging"?"staging":"default";
       if(mode==="managed-context"){
          delete env.DOCKER_HOST;
          overlay(name,"DOCKER_CONTEXT","default");
          record.engine={kind:"managed-context",context:"default"};
          record.endpointSha256=hash("context\ndefault\n0\nendpoints");
       }else{
          overlay("default","DOCKER_HOST","unix:///tmp/default");
          overlay(name,"DOCKER_HOST","unix:///tmp/managed");
          if(mode==="overlay")overlay("staging","DOCKER_HOST","unix:///tmp/staging");
          if(name==="staging"){record.envName=name;record.envDefault=false;}
          record.engine={kind:"managed-host",overlay:record.envName};
          record.endpointSha256=hash("host\nunix:///tmp/managed");
       }
       break;
    }
    case "native":env.HACK_RUNTIME_BACKEND="native";break;
    case "native-import":env.HACK_RUNTIME_BACKEND="native";args.splice(1,3,"import","backup");break;
    case "native-export":env.HACK_RUNTIME_BACKEND="native";args.splice(1,3,"export");break;
    case "nonce":args[3]="UPPER";break;
    case "absent":args.splice(2,2);break;
    case "old":delete record.daemonId;break;
    case "project":record.project="different";break;
    case "branch":args.push("--branch","tester");break;
    case "named-branch":case "selected":args.push("--branch","tester");record.branch="tester";break;
    case "wrong":record.version=2;break;
    case "digest":record.endpointSha256="b".repeat(64);break;
    case "source":record.engine={kind:"managed-host",overlay:null};break;
    case "context":delete env.DOCKER_HOST;record.endpointSha256=hash("context\ndefault\n0\nendpoints");break;
    case "deadline":env.HACK_DATA_COMMAND_TIMEOUT_MS="1";break;
    case "step":env.HACK_DATA_STEP_TIMEOUT_MS="wrong";break;
    case "lost":case "partial":case "both":record.unresolvedCreates=["helper-first","helper-second"];break;
  }
  if(mode!=="missing")writeFileSync(file,mode==="bad"?"{":JSON.stringify(record),{mode:0o600});
  if(machine)args.push("--json");
  const r=spawnSync("/opt/"+client+"/hack",args,{env,encoding:"utf8",timeout:25000});
  assert(!r.signal&&!r.error&&!existsSync("/tmp/disallowed"),client+" "+mode);
  assert(!(r.stderr+r.stdout).includes("never-display"));
  return {status:r.status,out:r.stdout,err:r.stderr,log:read("/tmp/log").trim().split("\n").filter(Boolean),record:existsSync(file)?read(file):null};
}
const modes="normal managed staging managed-context overlay native native-import native-export nonce absent old project branch selected named-branch wrong digest source context deadline step lost partial both missing bad empty unreachable denied empty-id engine ps-refused ps-hung ps-down inspect-denied rm-failure".split(" ");
const results=[];
for(const mode of modes){
  for(const machine of [true,false]){
    const before=request("ref",mode,machine);
    const current=request("rust",mode,machine);
    if(mode==="selected"&&!machine){
      // Bun prints an internal stack after the diagnostic. Rust has no Bun stack.
      assert.match(before.err,/^ERROR: Missing dev_host /);
      before.err=before.err.split("\n")[0]+"\n";
    }
    const diff=Object.keys(before).filter(key=>JSON.stringify(before[key])!==JSON.stringify(current[key]));
    if(diff.length){
       console.error(mode,machine,diff.join(","),before.status,current.status,before.log.length,current.log.length);
       if(results.length<4)for(const r of [before,current])console.error(JSON.stringify((r.out||r.err).slice(0,290)));
       results.push(mode);
    }
  }
}
console.log({pairs:modes.length*2,failures:results.length});if(results.length)process.exit(1);
for(const mode of ["swap-record","late-host","late-overlay"]){
   const result=request("rust",mode,true);
   assert.equal(result.status,1);
   assert.equal(JSON.parse(result.out).error.code,"E_UNEXPECTED");
   assert(result.log.some(line=>line.startsWith("info ")));
   assert(!result.log.some(line=>line.startsWith("rm ")));
   assert(result.record);
}
console.log("late changes preserved");

CHECK
/opt/bun --no-install /tmp/check.mjs
PEER