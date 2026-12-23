#!/usr/bin/env bash
# Exercise the data commands in an isolated synthetic engine.
# Compare output, calls and durable cleanup evidence in both clients.
# Only synthetic inputs are mounted. There is no access to a Docker socket.
set -euo pipefail
if [[ $# != 3 || ! -x $1 || ! -f $1 || ! -f $3 || ! -x $3 ]]; then
  echo "Usage: bash tests/e2e/rust-cli-data-transfer.sh RUST_CLI LOCAL_IMAGE REFERENCE_CLI" >&2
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
import {appendFileSync,existsSync,readFileSync,writeFileSync} from "node:fs";
const a=process.argv.slice(2),cmd=a.join(" "),last=a.at(-1);
const read=p=>readFileSync(p,"utf8"),write=writeFileSync;
const s=JSON.parse(read(a[0]==="events"?"/tmp/initial":"/tmp/state")),mode=s.mode;
const out=(v,rc=0)=>{write("/tmp/state",JSON.stringify(s));if(v!==undefined)console.log(typeof v==="string"?v:JSON.stringify(v));process.exit(rc);};
const fail=(msg,code=1)=>{console.error(msg);out(undefined,code);};
const reject=()=>{write("/tmp/unexpected",a.slice(0,3).join(" "));process.exit(99);};
const event=(Type,Action,ID,Attributes={})=>appendFileSync("/tmp/events",JSON.stringify({Type,Action,Actor:{ID,Attributes}})+"\n");
const digest="e".repeat(64),wrong="f".repeat(64),other="a".repeat(64);
const tree=(bad=false)=>({algorithm:"hack.tree-digest.v1",entries:2,excludedSockets:0,digest:bad?wrong:digest});
const nonce="io.hack.data-backup.nonce",proj="com.docker.compose.project",label="com.docker.compose.volume",source="io.hack.data-backup.source";
const target="/storage/demo_db/_data";
const mount={Type:"bind",Source:target,Destination:"/v"};
const idOf=n=>n.toString(16).padStart(64,"0");
if(process.cwd()!==s.dir)reject();
if(a[0]==="events"){
 let n=0;
 for(;;){
   const data=read("/tmp/events");
   if(n<data.length){process.stdout.write(data.slice(n));n=data.length;}
   await Bun.sleep(4);
 }
}
if(a[0]==="create"){
  const name=a[2],token=a[4].split("=")[1];
  const receipt=JSON.parse(read(s.home+"/data-cleanup/"+token+".json"));
  if(receipt.nonce!==token||receipt.unresolvedCreates?.length!==1||receipt.unresolvedCreates[0]!==name)reject();
  if(!a.includes("--read-only")||!a.includes("no-new-privileges")||!a.includes("none"))reject();
}
appendFileSync("/tmp/requests",JSON.stringify(a.map(x=>x.startsWith("hack-data-")?x.replace(/[a-f0-9]{24}/,"id"):x.startsWith(nonce+"=")?nonce:x.length>680?"helper:"+Bun.hash(x).toString():x))+"\n");
if(a[0]==="compose"){
 if(cmd==="compose version --short")out("v5.8.1");
 if(!cmd.endsWith("--profile * config --format json"))reject();
 if(mode==="bad-config")out("broken");
 if(mode==="offline")fail("Cannot connect to the Docker daemon at unix:///tmp/private-endpoint");
 if(mode==="bad-key")out({name:"demo",volumes:{"../db":{}}});
 const volumes=mode==="none"?{}:mode==="skipped"?{net:{external:true},db:{},z:{name:"foreign"}}:{db:mode==="driver"?{driver:"net"}:{}};
 out({name:mode==="renamed"?"renamed":"demo",volumes});
}
if(cmd==="context show")out("default");
if(cmd==="context inspect --format {{json .Endpoints}} default")out("endpoints");
if(cmd==="info --format {{.ID}}")out(mode==="no-id"?"":"engine");
if(a[0]==="create"){
 if(mode==="lost-id")fail("unanswered",124);
 const id=idOf(++s.created),kind=a[2].split("-").at(-1);
 s.live[id]={kind,readonly:a.some(x=>x.endsWith("dst=/v,readonly"))};
 if(mode==="late-compose"&&kind==="end")appendFileSync(s.dir+"/docker-compose.yml","\n  added_late: {}\n");
 if(mode==="missing-id"&&kind==="start")out("");
 out(id);
}
if(a[0]==="start"){
 const h=s.live[last];
 if(!h)reject();
 if(h.kind==="verify"){
   if(mode==="replace-source")write("/tmp/user/work/backup/db.tar","changed");
   if(mode==="lost-lock")write(s.home+"/data-imports/project/.lock","another owner");
   const data=await Bun.stdin.text();
   if(data!=="archive")reject();
   if(mode==="invalid")out("",3);
   out(tree(mode==="bad-tree"));
 }
 if(h.kind==="proof")out({results:{"0":mode==="alias"?["0"]:[]},roots:{"0":new Bun.CryptoHasher("sha256").update("/alias").digest("hex")}});
 if(h.kind==="end"){
   if(mode==="mount")event("volume","mount","demo_db",{container:other});
   if(mode==="replaced")event("volume","destroy","demo_db");
   if(mode==="unknown")event("container","start",other);
   if(mode==="unreadable")appendFileSync("/tmp/events","!!\n");
 }
 event("container","start",last);
 out(last);
}
if(a[0]==="container"){
 if(a[3]==="{{.Id}}"){
   if(!s.live[last])fail("No such container");
   out(last);
 }
 if(a[3].startsWith("{{.Id}} {{index")){
   if(mode==="missing-id")out(idOf(s.created)+" "+JSON.parse(read(s.home+"/data-cleanup/"+(await import("node:fs")).readdirSync(s.home+"/data-cleanup")[0])).nonce);
   fail("No such container");
 }
 if(a[3]==="{{json .Mounts}}"&&s.live[last])out([{...mount,RW:!s.live[last].readonly,...(mode==="wrong-bind"?{Source:"/elsewhere"}:{})}]);
 if(a[3]==="{{.Id}} {{json .Mounts}}"&&last===other){
    if(mode==="unknown")fail("No such container");
    const path=mode==="ancestor"?"/storage":mode==="child"?target+"/data":"/alias";
    out(other+" "+JSON.stringify([{...mount,Source:path}]));
 }
}
if(a[0]==="rm"&&a[1]==="--force"&&s.live[last]){
 delete s.live[last];out(last);
}
if(a[0]==="ps"){
 if(mode==="lost-id"&&a[1]==="--all")out("");
 if(cmd==="ps --quiet --no-trunc")out(["alias","separate","ancestor","child"].includes(mode)?other:"");
 if(a[1]==="--filter")out(mode==="running"?other.slice(0,12):"");
}
if(a[0]==="volume"){
 if(a[1]==="create"){
   if(s.present||last!=="demo_db")reject();
   s.present=true;s.empty=true;s.labels={};
   for(let i=2;i<a.length-1;i+=2){if(a[i]!=="--label")reject();const [k,v]=a[i+1].split("=");s.labels[k]=v;}
   if(s.labels[proj]!=="demo"||s.labels[label]!=="db"||!s.labels[source])reject();
   event("volume","create","demo_db");
   out(last);
 }
 if(a[1]!=="inspect")reject();
 if((!s.present||mode==="skipped")&&last==="demo_db")fail("No such volume");
 const labels=s.labels??{[proj]:mode==="foreign"||last==="foreign"?"elsewhere":"demo",[label]:"db"};
 if(mode==="lost-source"&&s.inspected++>=4)delete labels[source];
 if(mode==="moved"&&s.inspected++>0)labels[proj]="another";
 out({name:last,createdAt:"original",driver:mode==="unsupported"?"net":"local",options:null,labels,mountpoint:target});
}
if(a[0]==="exec"){
 const input=a[1]==="--interactive",n=input?3:2;
 if(!s.live[a[n-1]])reject();
 if(input){
   const data=await Bun.stdin.text();if(data!=="archive")reject();
   if(a[n]==="bun")out(tree(mode==="mismatch"));
   if(a[n]==="tar"){
     if(!s.empty||s.live[a[n-1]].readonly)reject();
     s.empty=false;s.writes++;
     if(mode==="extract-fail")fail("failed");
     out("");
   }
 }
 if(a[n]==="bun")out(tree(mode==="modified"||mode==="changed"&&s.reads++>0));
 if(a[n]==="tar"){
   if(mode==="interrupt"){write("/tmp/tar-open","yes");await Bun.sleep(20000);reject();}
   if(mode==="tar-fail")fail("bad disk");
   process.stdout.write("archive");process.exit(0);
 }
 if(a[n]==="find"&&last==="-quit")out(s.empty?"":"/v/file");
 if(a[n]==="find"&&last==="-delete"){
   if(s.live[a[n-1]].readonly||!s.labels?.[source])reject();s.clears++;s.empty=true;out("");
 }
 if(a[n]==="sync")out("");
}
reject();
MOCK
chmod 700 "$HOME/bin/docker"
cat >/tmp/check.mjs <<'CHECK'
import {existsSync,readFileSync,writeFileSync,mkdirSync,unlinkSync,readdirSync,rmSync,statSync,symlinkSync} from "node:fs";
import {spawn,spawnSync} from "node:child_process";
import {strict as assert} from "node:assert";
import {createHash} from "node:crypto";
const cwd=process.cwd();
const dir=cwd+"/.hack",home=process.env.HACK_HOME;
const read=f=>readFileSync(f,"utf8");
const remove=f=>{if(existsSync(f))unlinkSync(f);};
const hash=v=>createHash("sha256").update(v).digest("hex");
mkdirSync(dir);mkdirSync(home);
writeFileSync(dir+"/hack.config.json",JSON.stringify({name:"project",dev_host:"sample.local"}));
writeFileSync(dir+"/docker-compose.yml","name: demo\nservices:\n  app:\n    image: busybox:1.37\n    volumes: [db:/db]\nvolumes:\n  db: {}\n");
const layer=(n,k,v)=>writeFileSync(dir+"/hack.env."+n+".yaml","version: 1\nenvironment: "+n+"\nsecretsprovider: project_key\nvalues:\n  global:\n    "+k+": "+JSON.stringify(v)+"\n");
layer("default","EXAMPLE","sample");
function call(id,args,env={}){
  writeFileSync("/tmp/requests","");
  const proc=spawnSync("/opt/"+id+"/hack",args,{cwd,env:{...process.env,HACK_RUNTIME_BACKEND:"compose",...env},encoding:"utf8",timeout:70000});
  assert(!proc.error&&!proc.signal, String(proc.error??proc.signal));assert(!existsSync("/tmp/unexpected"),existsSync("/tmp/unexpected")?read("/tmp/unexpected"):"");
  const requests=read("/tmp/requests").split("\n").filter(Boolean).map(r=>JSON.parse(r));
  return {code:proc.status,out:proc.stdout,err:proc.stderr,requests};
}

const output=process.env.HOME+"/out";
const receipts=home+"/data-cleanup",journals=home+"/data-imports/project";
let backup,compared=0;
const normalize=s=>s.replace(/20[0-9]{6}T[0-9]{6}Z/g,"timestamp").replace(/20\d\d-\d\d-\d\dT\d\d:\d\d:\d\d\.\d\d\dZ/g,"now");
function run(client,mode,args,initial={}){
  writeFileSync("/tmp/initial",JSON.stringify({dir}));
  writeFileSync("/tmp/events","");
  writeFileSync("/tmp/state",JSON.stringify({dir,home,mode,live:{},created:0,writes:0,clears:0,reads:0,inspected:0,present:true,empty:false,...initial}));
  const r=call(client,["data",...args]);
  const state=JSON.parse(read("/tmp/state"));
  assert.equal(Object.keys(state.live).length,0,mode);
  if(existsSync(receipts))assert.deepEqual(readdirSync(receipts),[],mode);
  assert(!existsSync(dir+"/.internal/compose.env.override.yml"));
  assert(!r.out.includes("private-endpoint")&&!r.err.includes("private-endpoint"));
  const machine=args.includes("--json");
  const json=machine?JSON.parse(r.out):undefined;
  return {state,status:r.code,text:normalize(r.err),out:machine?JSON.parse(normalize(JSON.stringify(json))):normalize(r.out),json,requests:r.requests.filter(a=>a[0]!=="events")};
}
function compare(mode,args,ok,initial={},prepare=()=>{},check=()=>{}){
  const execute=client=>{
    rmSync(output,{force:true,recursive:true});
    rmSync(journals,{force:true,recursive:true});
    prepare();
    const r=run(client,mode,args,initial);
    if(r.status!==+!ok)console.log(client,mode,args[0],r.status,r.json?.error?.code,r.text.slice(0,120));
    assert.equal(r.status,+!ok,client+" "+mode);
    check(r,client);
    const {state,status,text,out,requests}=r;
    return {state,status,text,out,requests};
  };
  const ref=execute("ref"),rust=execute("rust");
  // Rust repeats Docker's volume identity check immediately before
  // clearing a proven interrupted restore. Require that precise extra
  // read. All other request arguments and all effects must match.
  if(rust.state.clears===1){
    const at=rust.requests.findIndex(a=>a.at(-1)==="-delete");
    assert(at>0);
    assert.deepEqual(rust.requests[at-1],ref.requests.find(a=>a[0]==="volume"&&a[1]==="inspect"));
    rust.requests.splice(at-1,1);
  }
  assert.deepEqual(rust,ref,mode);
  compared++;console.log("ok",mode,args[0],rust.requests.length);
}
const exp=["export","--out",output,"--json"];
const exists=path=>existsSync(path)?readdirSync(path):[];
function published(r){
  const path=r.json.data.backup;
  const manifest=path+"/manifest.json";
  assert.equal(statSync(path).mode&511,448);
  assert.equal(statSync(manifest).mode&511,384);
  assert.deepEqual(JSON.parse(read(manifest)),r.json.data.manifest);
  assert(!path.endsWith(".partial"));
}
function incomplete(){
 const names=exists(output);
 assert.equal(names.length,1);
 assert(names[0].endsWith(".partial"));
 assert(!existsSync(output+"/"+names[0]+"/manifest.json"));
}
for(const m of ["bad-config","offline","bad-key","no-id","running","unsupported","ancestor","child"]){
 compare(m,exp,false,{},()=>{},()=>assert.deepEqual(exists(output),[]));
}
for(const m of ["none","skipped","foreign","normal","separate"])compare(m,exp,true,{},()=>{},published);
compare("normal",exp.slice(0,-1),true);
for(const m of ["moved","wrong-bind","tar-fail","mismatch","changed","mount","replaced","unknown","unreadable"]){
 compare(m,exp,false,{},()=>{},incomplete);
}
console.log("export cases",compared);

backup=cwd+"/backup";mkdirSync(backup);
const path=backup+"/manifest.json",tar=backup+"/db.tar",jj=journals+"/db.json";
const vol={key:"db",nameSha256:hash("demo_db"),driver:"local",labelsSha256:{"com.docker.compose.project":hash("demo"),"com.docker.compose.volume":hash("db")},file:"db.tar",tarBytes:7,tarSha256:hash("archive"),entries:2,excludedSockets:0,contentDigest:"e".repeat(64)};
const manifest={schema:"hack.data-backup.v1",project:"project",branch:null,composeProjectSha256:hash("demo"),createdAt:"now",hackVersion:"fixture",helperImage:"ignored",digestAlgorithm:"hack.tree-digest.v1",volumes:[vol],skipped:[]};
const manifestText=JSON.stringify(manifest),backupId=hash(manifestText);
const restored={"io.hack.data-backup.source":backupId,"com.docker.compose.project":"demo","com.docker.compose.volume":"db"};
function journal(state){
 mkdirSync(journals,{recursive:true});
 writeFileSync(jj,JSON.stringify({schema:"hack.data-import-journal.v1",backupId,backup,key:"db",targetSha256:hash("demo_db"),state,updatedAt:"then"}));
}
function saved(r){
 const j=JSON.parse(read(jj));
 assert.equal(j.backupId,backupId);assert.equal(j.state,"complete");
 assert.equal(j.targetSha256,hash("demo_db"));
 assert.equal(statSync(jj).mode&511,384);
 assert(!existsSync(journals+"/.lock"));
 assert.equal(r.state.writes,1);
}
const imp=["import",backup,"--json"];
const absent={present:false},empty={empty:true},owned={labels:restored};
compare("missing",imp,false);
compare("partial",["import",backup+".partial","--json"],false);
writeFileSync(path,"not JSON");
compare("malformed",imp,false);
writeFileSync(path,JSON.stringify({...manifest,volumes:[vol,vol]}));
compare("duplicate",imp,false);
writeFileSync(path,manifestText);
compare("missing-tar",imp,false);
symlinkSync(path,tar);
compare("symlink",imp,false);unlinkSync(tar);
writeFileSync(tar,"tiny");
compare("size",imp,false);
writeFileSync(tar,"archive".toUpperCase());
compare("hash",imp,false);
writeFileSync(tar,"archive");
compare("renamed",imp,false);
compare("not-source",[...imp,"--from-project","other"],false);
compare("locked",imp,false,absent,()=>{
 mkdirSync(journals,{recursive:true});
 writeFileSync(journals+"/.lock",JSON.stringify({pid:process.pid}));
});
for(const mode of ["unsupported","foreign","running","driver","notempty","wrong-bind","moved"]){
 compare(mode,imp,false,{},()=>{},r=>assert.equal(r.state.writes,0));
}
for(const mode of ["invalid","bad-tree"])compare(mode,imp,false,absent,()=>{},r=>assert(!r.state.present));
compare("normal",imp,true,absent,()=>{},saved);
compare("normal",imp,true,empty,()=>{},saved);
compare("normal",["import",backup],true,empty,()=>{},saved);
compare("normal",[...imp,"--from-project","project"],true,absent,()=>{},saved);
compare("normal",imp,true,owned,()=>journal("failed"),r=>{saved(r);assert.equal(r.state.clears,1);});
compare("normal",imp,false,{},()=>journal("failed"),r=>assert.equal(r.state.clears,0));
compare("normal",imp,true,owned,()=>journal("complete"),r=>assert.equal(r.state.writes,0));
compare("modified",imp,false,owned,()=>journal("complete"),r=>assert.equal(r.state.writes,0));
compare("normal",imp,true,{},()=>journal("complete"),r=>assert.equal(r.state.writes,0));
compare("extract-fail",imp,false,absent,()=>{},()=>assert.equal(JSON.parse(read(jj)).state,"failed"));
compare("mount",imp,false,absent,()=>{},()=>assert.equal(JSON.parse(read(jj)).state,"started"));
compare("none",imp,true);
console.log("total cases",compared);

// Late changes affect only the Rust process. These are observable
// outcomes in a synthetic engine, not claims about a live Docker daemon.
let initialCompose=read(dir+"/docker-compose.yml");
rmSync(output,{force:true,recursive:true});
const late=run("rust","late-compose",exp);
assert.equal(late.status,1);incomplete();
assert.equal(late.requests.filter(a=>a.at(-1)==="."&&a.includes("-cpf")).length,1);
writeFileSync(dir+"/docker-compose.yml",initialCompose);
const missing=run("rust","missing-id",exp);
assert.equal(missing.status,1);
assert.equal(missing.requests.filter(a=>a[0]==="create").length,1);
assert.equal(missing.requests.filter(a=>a[0]==="rm").length,1);
rmSync(journals,{force:true,recursive:true});
journal("started");
const sourceChanged=run("rust","lost-source",imp,owned);
assert.equal(sourceChanged.status,1);
assert.equal(sourceChanged.state.clears,0);assert.equal(sourceChanged.state.writes,0);
rmSync(journals,{force:true,recursive:true});
const swapped=run("rust","replace-source",imp,absent);
assert.equal(swapped.status,0);
assert.equal(read(tar),"changed");
assert.equal(swapped.state.writes,1);
writeFileSync(tar,"archive");
rmSync(journals,{force:true,recursive:true});
const lockLost=run("rust","lost-lock",imp,absent);
assert.equal(lockLost.status,1);
assert.equal(lockLost.state.writes,0);
assert(!lockLost.state.present);
assert.equal(read(journals+"/.lock"),"another owner");
console.log("late changes, uncertain create and private staging passed");

function reset(mode){
 rmSync(output,{force:true,recursive:true});
 for(const p of ["events","requests"])writeFileSync("/tmp/"+p,"");
 writeFileSync("/tmp/initial",JSON.stringify({dir}));
 writeFileSync("/tmp/state",JSON.stringify({dir,home,mode,live:{},created:0,writes:0,clears:0,reads:0,inspected:0,present:true,empty:false}));
}
reset("interrupt");
const child=spawn("/opt/rust/hack",["data",...exp],{cwd,env:{...process.env,HACK_RUNTIME_BACKEND:"compose"},stdio:["ignore","pipe","pipe"]});
const exit=new Promise(resolve=>child.once("exit",(code,signal)=>resolve({code,signal})));
const started=Date.now();
while(!existsSync("/tmp/tar-open")&&Date.now()-started<12000&&child.exitCode===null)await Bun.sleep(10);
assert(existsSync("/tmp/tar-open"));
child.kill("SIGINT");
assert.deepEqual(await exit,{code:130,signal:null});
incomplete();
assert.equal(Object.keys(JSON.parse(read("/tmp/state")).live).length,0);
assert.deepEqual(exists(receipts),[]);
assert.equal(read("/tmp/requests").split('"-cpf"').length,2);
console.log("cancelled stream released all full IDs with no replay");

reset("lost-id");
const lost=call("rust",["data",...exp]);
assert.equal(lost.code,1);
const recovery=JSON.parse(lost.out).error.detail.cleanup;
assert.equal(recovery.outcome,"unknown");
const names=exists(receipts);
assert.equal(names.length,1);
const record=JSON.parse(read(receipts+"/"+names[0]));
assert.equal(record.unresolvedCreates.length,1);
assert.equal(recovery.label,"io.hack.data-backup.nonce="+record.nonce);
assert.equal(lost.requests.filter(a=>a[0]==="create").length,1);
assert.equal(lost.requests.filter(a=>a[0]==="rm").length,0);
console.log("an unconfirmed create retains its nonce without replay");

CHECK
/opt/bun --no-install /tmp/check.mjs
PEER