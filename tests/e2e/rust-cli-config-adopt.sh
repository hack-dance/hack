#!/usr/bin/env bash
# Compare adoption previews, publication, recovery and retained services.
# The clients share the same pinned synthetic project in both directions.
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
import {unlinkSync,existsSync,readFileSync,writeFileSync,appendFileSync} from "node:fs";
const args=process.argv.slice(2);
if(!existsSync("/tmp/current"))process.exit(70);
const {root,mode}=JSON.parse(readFileSync("/tmp/current","utf8"));
const log="/tmp/queries";
const calls=readFileSync(log,"utf8").trim().split("\n").filter(Boolean);
const action=args[0]==="info"?"engine":args[0]==="compose"?"hash":args.slice(0,2).join(" ");
const n=calls.filter(c=>c===action).length;
appendFileSync(log,action+"\n");
const a="a".repeat(64), b="b".repeat(64), c="c".repeat(64), hash="d".repeat(64);
const project="demo", service="api", name="demo-api-1", createdAt="2026-01-01T00:00:00Z";
const network=mode==="custom"?"dbnet":"default";
const net=project+"_"+network;
const mountpoint="/var/lib/docker/volumes/demo_db/_data";
const running=mode==="active"?existsSync(root+"/running"):(mode==="running"||mode==="paused"||mode.startsWith("stop"))&&!existsSync(root+"/stopped");
const out=value=>console.log(JSON.stringify(value));
const reject=()=>{writeFileSync("/tmp/disallowed","refused");process.exit(80);};
if(["container stop","container start","container restart","container exec","container logs"].includes(action)&&mode==="active"){
 if(!args.includes(a)||process.cwd()!==root)reject();
 const state=root+"/.hack/.internal/legacy-compose-adoption-v1";
 if(!existsSync(state+"/mutation.lock/owner"))reject();
 const rec=JSON.parse(readFileSync(state+"/receipt.json","utf8"));
 if(rec.publication?.phase!=="active")reject();
 appendFileSync(root+"/actions",JSON.stringify(args.map(x=>x===a?"ID":x))+"\n");
 if(["exec","logs"].includes(args[1])){
   if(args[1]==="logs" && existsSync(root+"/follow")) {
     process.once("SIGTERM",async()=>{
       await Bun.sleep(480);
       if (!existsSync(state+"/mutation.lock/owner")) reject();
       appendFileSync(root+"/released","released\n");
       process.exit(143);
     });
     appendFileSync(root+"/attached","ok\n");
     console.log("message-out");
     await Bun.sleep(80000);
     reject();
   }
   console.log("message-out");
   console.error("message-err");
   process.exit(args.at(-1)==="nonzero"?7:0);
 }
 if(!rec.pendingOperation||rec.pendingOperation.generation.id!==rec.prepared.id||!(rec.pendingOperation.operation===args[1]||(args[1]==="stop"&&["start","restart"].includes(rec.pendingOperation.operation)))||rec.pendingOperation.services.join()!=="api"||args.length!==3)reject();
 if(existsSync(root+"/failed"))process.exit(37);
 if(args[1]==="stop"){
    if(running)unlinkSync(root+"/running");
 }else writeFileSync(root+"/running","yes");
}else if(action==="container stop"){
  if(args.length!==3||args[2]!==a||process.cwd()!==root)reject();
  const rec=JSON.parse(readFileSync(root+"/.hack/.internal/legacy-compose-adoption-v1/receipt.json","utf8"));
  if(rec.pendingOperation?.operation!=="stop"||rec.pendingOperation.generation?.id!==rec.prepared.id||rec.publication!==null||rec.pendingOperation.services.join()!=="api")reject();
  const log=root+"/requested";
  const seen=existsSync(log);
  appendFileSync(log,"stop\n");
  if(mode==="stop-denied"&&!seen)process.exit(37);
  if(mode==="stop-hang"&&!seen){writeFileSync("/tmp/waiting",String(process.pid));await Bun.sleep(25000);process.exit(98);}
  if(mode!=="stop-no-effect")writeFileSync(root+"/stopped","yes");
  if(mode==="stop-source")appendFileSync(root+"/.hack/docker-compose.yml","# changed\n");
}else if(action==="engine"&&mode==="hang"){
  writeFileSync("/tmp/waiting",String(process.pid));
  await Bun.sleep(25000);
  process.exit(99);
}else if(action==="engine"&&mode==="malformed"){
  out({id:"wrong",os:"linux",unexpected:"PRIVATE-VALUE"});
}else if (action==="engine"){
  if (args[1]!=="--format") reject();
  out({id:mode==="engine-change"&&n===5?"another":"docker-id",os:"linux"});
}else if (action==="container ls"){
  if (!args.includes("--no-trunc")||!args.includes("--all"))reject();
  out({id:a,name,project});
  if(mode==="foreign")out({id:c,name,project:"other"});
  if(mode==="duplicate")out({id:a,name,project});
}else if (action==="volume ls"){
  out({id:"demo_db",name:"demo_db",project});
}else if (action==="network ls"){
  out({id:b,name:net,project});
}else if (action==="volume inspect"){
  if(args.at(-1)!=="demo_db")reject();
  out({id:"demo_db",name:"demo_db",project,native:"",storage:"db",
    createdAt:mode==="replaced"&&n>=4?"2026-01-02T00:00:00Z":createdAt,
    driver:"local",scope:"local",mountpoint,options:mode==="driver"?{type:"bind"}:null});
}else if(action==="network inspect"){
  if(args.at(-1)!==b)reject();
  const containers=mode==="foreign-member"?[c]:mode==="transient"&&n===1?["ep-"+c]:running?[a]:[];
  out({id:b,name:net,project,native:null,logical:network,createdAt,driver:"bridge",scope:"local",internal:false,containers});
}else if(action==="container inspect"){
  if(args.at(-1)!==a||args[2]!=="--format")reject();
  const format=args[3];
  if (format.includes("com.docker.compose.config-hash")){
    out({id:a,hash:mode==="hash-change"?c:hash});
  } else if(format.includes(".State.Paused")){
    if(mode==="source-change")appendFileSync(root+"/.hack/docker-compose.yml","\n# changed\n");
    out({id:a,running,paused:mode==="paused",status:running?"running":"exited",...(format.includes("ExitCode")?{exitCode:running?0:7}:{})});
  } else {
    if(format.includes(".Config.Env")||!format.includes("project.config_files"))reject();
    const late=mode==="active"&&existsSync(root+"/replace")&&JSON.parse(readFileSync(root+"/.hack/.internal/legacy-compose-adoption-v1/receipt.json","utf8")).pendingOperation;
    out({id:mode==="wrong-id"||late?c:a,name:"/"+name,project,native:"",service,number:"1",oneoff:"False",running,
      workingDir:root+"/.hack",configFiles:root+"/.hack/docker-compose.yml",
      mounts:[{type:"volume",name:"demo_db",source:mountpoint,target:"/db",rw:mode!=="read-only"}],
      networks:[{id:b,name:net,...(mode==="custom"?{aliases:["api","demo-api-1","alias"]}:{})}]});
  }
}else if(action==="hash"){
  if(!args.includes("--hash")||!args.includes("--no-env-resolution")||!args.some(x=>x.endsWith("/legacy-compose.yml")||x===root+"/.hack/docker-compose.yml"))reject();
  console.log("api "+hash);
}else reject();
MOCK
chmod 700 "$HOME/bin/docker"

cat >/tmp/check.mjs <<'CHECK'
import {mkdirSync,writeFileSync,readFileSync,chmodSync,existsSync,symlinkSync,statSync} from "node:fs";
import {spawnSync} from "node:child_process";
import {isDeepStrictEqual as equal} from "node:util";
const cases=[
  ["missing","none",{},[]],
  ["nogit","nogit",{},[]],
  ["empty","empty",{},[]],
  ["unsupported","empty",{remotes:{other:"blocked"}},[]],
  ["volume","volume",{},[]],
  ["storage","volume",{dev_host:"demo.hack.local"},[]],
  ["runtime","volume",{runtime:{engine:"native"}},[]],
  ["native","empty",{},[],"native"],
  ["explicit","empty",{runtime:{engine:"native"}},[],"compose"],
  ["unprivileged","open",{},[]],
  ["gitmode","gitmode",{},[]],
  ["dir","private",{},[]],
  ["literal","literal",{},[]],
  ["secret","secret",{},[]],
  ["ref","ref",{},[]],
  ["dotenv","dotenv",{},[]],
  ["invalid","invalid",{},[]],
  ["branch","empty",{},["--branch=topic"]],
  ["flags","empty",{},["--stop","--rollback"]],
  ["mixed","empty",{},["--recover"]],
  ["locked","empty",{},["--stop"]],
  ["pref","empty",{},["--stop","--rollback"],"native"],
];
function fixture(key,kind,cfg){
 const root=process.cwd()+"/"+key;
 const dir=root+"/.hack";
 mkdirSync(root);
 if(kind==="none")return root;
 mkdirSync(dir);
 if(kind!=="nogit")mkdirSync(root+"/.git");
 writeFileSync(dir+"/hack.config.json",kind==="invalid"?"{":JSON.stringify({name:"demo",...cfg}));
 writeFileSync(dir+"/docker-compose.yml","name: demo\nservices:\n  api:\n    image: busybox:1.37\n"+(kind==="volume"?"    volumes: [db:/db]\nvolumes:\n  db: {}\n":""));
 if(kind==="open")chmodSync(dir,0o777);
 if(kind==="gitmode")chmodSync(root+"/.git",0o777);
 if(kind==="dotenv") writeFileSync(root+"/.env","FIXTURE=hidden");
 if(["literal","secret","ref","private"].includes(kind)){
   const internal=dir+"/.internal";
   mkdirSync(internal);
   if(kind==="private"){
     const state=internal+"/legacy-compose-adoption-v1";
     mkdirSync(state);chmodSync(state,0o755);
   }else{
     const entry=kind==="secret"?"PRIVATE-VALUE":kind==="ref"?"${HACK_ENV_API_X}":"testvalue";
     writeFileSync(internal+"/compose.env.override.yml","services:\n  api:\n    environment:\n      TEST: "+entry+"\n",{mode:0o600});
   }
 }
 return root;
}
function run(id,root,flags,backend,json,apply=false){
  const args=["config","adopt",...(apply?[]:["--dry-run"]),"--path",root,...flags,...(json?["--json"]:[])];
  const env={...process.env,...(backend?{HACK_RUNTIME_BACKEND:backend}:{})};
  const proc=spawnSync("/opt/"+id+"/hack",args,{env,encoding:"utf8",timeout:40000});
  if(proc.signal||proc.error||proc.stdout.includes("PRIVATE-VALUE")||proc.stderr.includes("PRIVATE-VALUE"))throw Error("unsafe result");
  return {status:proc.status,out:proc.stdout,err:proc.stderr};
}

async function previews(){
let count=0,failures=0;
for(const [key,kind,cfg,flags,backend] of cases){
 const root=fixture(key,kind,cfg);
 for(const json of [true,false]){
   const a=run("ref",root,flags,backend,json), b=run("rust",root,flags,backend,json);
   count++;
   if (!equal(a,b)){
      failures++;
      const which=["status","out","err"].filter(k=>a[k]!==b[k]);
      const compact=v=>String(v).replace(/\s+/g," ").slice(0,72);
      console.error(key,json,which.join(","),compact(a[which[0]]),compact(b[which[0]]));
   }
 }
}


const matrix=["valid","running","running-stop","transient","paused","custom","hash-change","foreign","duplicate","replaced","read-only","wrong-id","foreign-member","engine-change","source-change","driver","malformed"];
const passed=new Set(["valid","running-stop","transient","custom"]);
for(const scenario of matrix){
   const mode=scenario==="running-stop"?"running":scenario;
   const root=fixture(scenario,"volume",{});
   const input=root+"/.hack/docker-compose.yml";
   if(mode==="custom") writeFileSync(input,readFileSync(input,"utf8").replace("    image:", "    networks: {dbnet: {aliases: [alias]}}\n    image:")+"networks:\n  dbnet:\n    internal: false\n");
   const original=readFileSync(input,"utf8");
   writeFileSync("/tmp/current",JSON.stringify({root,mode}));
   const options=scenario==="running-stop"||scenario==="paused"?["--stop"]:[];
   const results=["ref","rust"].map(id=>{
     writeFileSync("/tmp/queries","");
     if(mode==="source-change")writeFileSync(input,original);
     const r=run(id,root,options,"compose",true);
     const calls=readFileSync("/tmp/queries","utf8").trim().split("\n");
     if(existsSync("/tmp/disallowed")||existsSync(root+"/.hack/.internal")||r.err||!r.out)throw Error(id+" "+scenario+" unexpected side effects or output, status "+r.status);
     const data=JSON.parse(r.out);
     if(mode!=="source-change"&&readFileSync(input,"utf8")!==original)throw Error("unexpected write");
     return {status:r.status,data,calls};
   });
   const [a,b]=results;
   if(a.data.complete!==passed.has(scenario)||a.data.adoption!=="not_performed"||a.status!==Number(!a.data.complete)||!equal(a,b)){
     failures++;
     console.error(scenario,"outcomes",...results.map(r=>[r.status,r.data.complete,r.data.fields.at(-1)?.code,r.calls.length].join("/")));
     const j=a.data.fields.findIndex((f,i)=>!equal(f,b.data.fields[i]));
     if(j>=0)console.error("mismatched field",a.data.fields[j].pointer,a.data.fields[j].target,b.data.fields[j]?.target);
     const k=a.calls.findIndex((s,i)=>s!==b.calls[i]);
     if(k>=0)console.error("mismatched probe",k,a.calls[k],b.calls[k]);
   }
   count++;
}

const root=fixture("cancel","volume",{});
writeFileSync("/tmp/current",JSON.stringify({root,mode:"hang"}));
writeFileSync("/tmp/queries","");
const child=Bun.spawn(["/opt/rust/hack","config","adopt","--dry-run","--path",root,"--json"],{stdout:"pipe",stderr:"pipe"});
for(let i=0;i<500&&!existsSync("/tmp/waiting");i++)await Bun.sleep(10);
const pid=Number(readFileSync("/tmp/waiting","utf8"));
if(!Number.isInteger(pid)||pid<=1)throw Error("probe pid");
child.kill(2);
const code=await child.exited;
if(code!==130||await new Response(child.stdout).text()||await new Response(child.stderr).text()||
   existsSync(root+"/.hack/.internal")||readFileSync("/tmp/queries","utf8")!=="engine\n")throw Error("cancel "+code);
for(let i=0;i<100&&existsSync("/proc/"+pid);i++)await Bun.sleep(10);
if(existsSync("/proc/"+pid))throw Error("orphaned probe");
console.log("cancel passed");

console.log({count,failures});if(failures)process.exit(1);
}

import {strict as assert} from "node:assert";
import {createHash} from "node:crypto";
import {appendFileSync,renameSync,unlinkSync,linkSync,copyFileSync,lstatSync} from "node:fs";
const state="/.hack/.internal/legacy-compose-adoption-v1";
const native="/.hack/hack.project.json";
const originals=["/.hack/hack.config.json","/.hack/docker-compose.yml"];
const bytes=file=>readFileSync(file,"utf8");
const json=file=>JSON.parse(bytes(file));
const receipt=root=>json(root+state+"/receipt.json");
const generation=root=>root+state+"/generations/"+receipt(root).prepared.id;
const execute=(id,root,mode,flags=[],machine=true)=>{
  writeFileSync("/tmp/current",JSON.stringify({root,mode}));
  writeFileSync("/tmp/queries","");
  const response=run(id,root,flags,"compose",machine,true);
  assert(!existsSync("/tmp/disallowed"));
  assert(!existsSync(root+state+"/mutation.lock"),"lock retained "+id+" "+mode);
  return {...response,calls:bytes("/tmp/queries").trim().split("\n").filter(Boolean)};
};
const snapshot=root=>originals.map(f=>[statSync(root+f).ino,bytes(root+f)]);
const current=(root,before,phase)=>{
  const {publication:p,pendingOperation:op}=receipt(root);
  assert.equal(p.phase,phase);assert.equal(op,null);
  const dir=generation(root);
  const m=json(dir+"/manifest.json");
  const files=["legacy-config.json","legacy-compose.yml","candidate.json","manifest.json"];
  for(const [i,f] of files.entries()){
    const file=dir+"/"+f;
    const parsed=statSync(file);
    const pin=i===3?p.generation.manifest:m.files[["config","compose","candidate"][i]];
    assert.equal(parsed.mode&511,384);
    assert.equal(parsed.ino,pin.ino);
    assert.equal(parsed.nlink,1);
    assert.equal(createHash("sha256").update(bytes(file)).digest("hex"),pin.hash);
  }
  assert.equal(bytes(root+state+"/.gitignore"),"*\n");
  assert.equal(statSync(dir).mode&511,448);
  if(phase==="active"){
    assert.deepEqual(["legacy-config.original","legacy-compose.original"].map(f=>{
      const path=dir+"/originals/"+f;return [statSync(path).ino,bytes(path)];
    }),before);
    assert(originals.every(f=>!existsSync(root+f)));
    assert.equal(statSync(root+native).ino,p.native.ino);
    assert.equal(bytes(root+native),bytes(dir+"/candidate.json"));
    assert(!existsSync(dir+"/originals/native.publish"));
  }else{
    assert(!existsSync(root+native));assert.deepEqual(snapshot(root),before);
  }
};
const create=(key,mode)=>{
  const root=fixture(key,"volume",{});
  const input=root+originals[1];
  const replace=(x,y)=>writeFileSync(input,bytes(input).replace(x,y));
  if(mode==="custom"){
    replace("    image:", "    networks: {dbnet: {aliases: [alias]}}\n    image:");
    appendFileSync(input,"networks:\n  dbnet:\n    internal: false\n");
  }
  if(mode==="extra")replace("    image:", "    command: [ls, /]\n    working_dir: /db\n    image:");
  if(mode==="guest")replace("    volumes:", '    command: ["/bin/sh","-c","echo project-ready; exec /bin/sleep 1200"]\n    volumes:');
  return root;
};

async function writes(){

const matrix=["valid","custom","guest","extra","running","paused","hash-change","foreign","replaced","stop","stop-denied","stop-no-effect","stop-source"];
let count=0;
for(const mode of matrix){
   const reports=[];
   for(const id of ["rust","ref"]){
     const root=create(id+"-"+mode,mode);
     const before=snapshot(root);
     const stop=mode.startsWith("stop");
     const result=execute(id,root,mode,stop?["--stop"]:[],mode!=="extra");
     const ok=["valid","custom","guest","extra","stop"].includes(mode);
     assert.equal(result.status,ok?0:mode==="stop-denied"?37:1,id+" "+mode+" "+result.out.slice(0,190));
     assert.equal(result.calls.filter(x=>x==="container stop").length,Number(stop));
     const rec=receipt(root);
     reports.push({result,prepared:!!rec.prepared,phase:rec.publication?.phase,pending:rec.pendingOperation?.operation});
     if(mode==="stop-denied"){
       assert.equal(rec.pendingOperation.operation,"stop");
       assert.equal(bytes(root+"/requested"),"stop\n");
       const refused=execute(id,root,mode,["--stop"]);
       assert.equal(refused.status,1);
       assert.equal(bytes(root+"/requested"),"stop\n");
       const recovery=execute(id,root,mode,["--recover","--stop"]);
       assert.equal(recovery.status,0,id+" recovery "+recovery.out.slice(0,150));
       assert.equal(bytes(root+"/requested"),"stop\nstop\n");
     }else if(!ok){
       assert.equal(rec.publication,null);
       assert(!existsSync(root+native));
       if(mode!=="stop-source")assert.deepEqual(snapshot(root),before);
       continue;
     }
     current(root,before,"active");
     const other=id==="rust"?"ref":"rust";
     const restore=execute(other,root,mode,["--rollback"]);
     assert.equal(restore.status,0,mode+" "+other+" restore "+restore.out.slice(0,150));
     assert.equal(restore.calls.filter(x=>x==="container stop").length,0);
     current(root,before,"rolled-back");
   }
   assert.deepEqual(reports[0],reports[1],mode+" output or sequence");
   count++;
}
console.log({count});


const prepare=(name)=>{
 const root=create(name,"valid");
 const before=snapshot(root);
 const result=execute("rust",root,"valid");
 assert.equal(result.status,0,name+" prepare "+result.out.slice(0,174));
 current(root,before,"active");
 return {root,before,dir:generation(root)+"/originals",file:root+state+"/receipt.json"};
};
for(const mode of ["edit","drift","installed","published-pair","interrupt-archive","late-held","late-candidate","bad-manifest","source-collision","source-symlink","new-owner"]){
  const {root,before,dir,file}=prepare(mode);
  const rec=receipt(root);
  const candidate=root+native;
  const edit="PRIVATE-VALUE\n";
  const publish=phase=>{
     rec.publication.phase=phase;
     writeFileSync(file,JSON.stringify(rec));
  };
  const restore=(...flags)=>execute("rust",root,"valid",flags);
  if(mode==="edit"){
     writeFileSync(candidate,edit);
     const original=statSync(candidate).ino;
     const r=restore("--rollback");
     assert.equal(r.status,0);
     const target=dir+"/native.edited";
     assert.equal(JSON.parse(r.out).edited_candidate_archive,target);
     assert.equal(bytes(target),edit);
     assert.equal(statSync(target).ino,original);
  }else if(mode==="drift"){
     renameSync(candidate,root+"/kept");
     copyFileSync(root+"/kept",candidate);
     chmodSync(candidate,384);
     assert.equal(restore("--rollback").status,0);
     assert.equal(bytes(dir+"/native.rollback"),bytes(root+"/kept"));
  }else if(mode==="installed"||mode==="published-pair"){
     if(mode==="published-pair"){
       linkSync(candidate,dir+"/native.publish");
       rec.publication.native=null;
     }
     publish("switching");
     assert.equal(restore("--recover").status,0);
     current(root,before,"active");
     assert.equal(restore("--rollback").status,0);
  }else if(mode==="interrupt-archive"){
     publish("rolling-back");
     renameSync(candidate,dir+"/native.rollback");
     linkSync(dir+"/legacy-config.original",root+originals[0]);
     assert.equal(restore("--recover","--rollback").status,0);
  }else{
     if(mode==="late-held")writeFileSync(dir+"/legacy-compose.original","changed");
     if(mode==="late-candidate")writeFileSync(dir+"/native.rollback",edit);
     if(mode==="bad-manifest")appendFileSync(generation(root)+"/manifest.json"," ");
     if(mode==="source-collision")writeFileSync(root+originals[0],edit);
     if(mode==="source-symlink")symlinkSync(dir+"/legacy-compose.original",root+originals[1]);
     if(mode==="new-owner")writeFileSync(generation(root)+"/legacy-config.json",edit);
     const original=bytes(candidate);
     const r=restore("--rollback");
     assert.equal(r.status,1);
     assert.equal(JSON.parse(r.out).error.code,"E_CONFIG_INVALID");
     assert.equal(bytes(candidate),original);
     if(mode==="source-collision")assert.equal(bytes(root+originals[0]),edit);
     if(mode==="source-symlink")assert(lstatSync(root+originals[1]).isSymbolicLink());
     if(mode==="late-candidate")assert.equal(bytes(dir+"/native.rollback"),edit);
     assert.equal(receipt(root).publication.phase==="rolled-back",false);
     continue;
  }
  current(root,before,"rolled-back");
}
console.log("recovery passed");

unlinkSync("/tmp/waiting");

const root=create("cancel-stop","stop-hang");
const before=snapshot(root);
writeFileSync("/tmp/current",JSON.stringify({root,mode:"stop-hang"}));
writeFileSync("/tmp/queries","");
const proc=Bun.spawn(["/opt/rust/hack","config","adopt","--stop","--path",root,"--json"],{stdout:"pipe",stderr:"pipe",env:{...process.env,HACK_RUNTIME_BACKEND:"compose"}});
for(let i=0;i<2500&&!existsSync("/tmp/waiting");i++)await Bun.sleep(10);
const pid=Number(bytes("/tmp/waiting"));
assert(Number.isInteger(pid)&&pid>1);
assert.equal(receipt(root).pendingOperation.operation,"stop");
proc.kill(2);
assert.equal(await proc.exited,130);
assert.equal(await new Response(proc.stdout).text(),"");
assert.equal(await new Response(proc.stderr).text(),"");
for(let i=0;i<100&&existsSync("/proc/"+pid);i++)await Bun.sleep(10);
assert(!existsSync("/proc/"+pid));
assert.deepEqual(snapshot(root),before);
assert.equal(receipt(root).pendingOperation.operation,"stop");
assert(!existsSync(root+state+"/mutation.lock"));
assert.equal(bytes(root+"/requested"),"stop\n");
const denied=execute("rust",root,"stop-hang",["--stop"]);
assert.equal(denied.status,1);
assert.equal(JSON.parse(denied.out).error.code,"E_CONFIG_INVALID");
assert.equal(bytes(root+"/requested"),"stop\n");
assert.equal(execute("rust",root,"stop-hang",["--recover","--stop"]).status,0);
assert.equal(bytes(root+"/requested"),"stop\nstop\n");
current(root,before,"active");
console.log("stop cancellation passed");

}
await previews();
await writes();

const commands=[
  "ps --json",
  "ps",
  "ps --wide",
  "up -d",
  "restart",
  "restart api",
  "exec api echo hello",
  "exec api nonzero",
  "logs api",
  "logs --tail 12 api",
  "logs --follow api",
  "up",
  "run api hello",
  "down",
  "down --recover",
  "exec missing echo",
  "up --json",
  "down --json",
  "restart --json",
  "open --json",
  "open api",
  "open --prefer invalid --json",
  "open --branch topic --json",
  "ps --branch topic",
  "ps --profile demo",
  "ps --json --wide",
  "up -d --json",
  "up -d api",
  "up -d missing",
  "restart missing",
  "logs",
  "logs api --no-follow",
  "logs --json api",
  "logs --pretty api",
  "logs api --tail 0",
  "logs bad",
  "exec --workdir /etc api echo ok",
  "exec --env test api echo",
  "exec api",
  "exec api -- echo hello",
  "exec --no-interactive api echo",
  "exec api echo --interactive",
  "exec api echo --tail",
  "run api true",
  "ps --no-interactive",
  "down --service api",
  "down --service missing",
  "down api",
  "up -d api --target local",
  "restart api --target local",
  "down --target local --service api",
  "up -d api --target local --expect-compose-project orchard",
  "restart api --target local --expect-compose-project orchard",
  "down --target local --expect-compose-project orchard --service api",
  "down --no-interactive --service api",
  "up --no-interactive --detach api",
  "restart --no-interactive api",
  "down --service api --json",
  "down --service api --yes",
  "down --service api --recover",
  "down --service api --remove-data",
  "down --service api --prune-caches",
  "down --service api --target bad",
  "down --service api --target auto",
  "down --service api --branch demo",
  "down --service api --timeout 5",
  "down --service api --target remote",
  "down --service api --expect-compose-project orchard",
  "down --service api --profile test",
  "down --service api --target local --yes --json",
  "down --service api --timeout 0",
  "down --service --json",
  "up --always -d",
  "up -d --offline",
  "up -d --refresh-images",
  "up -d --offline --refresh-images",
  "up -d --target nope",
  "up -d --target remote",
  "logs --follow --no-follow api",
  "down --timeout 0",
  "down --remove-data",
  "down --yes",
  "down --profile test",
  "up -d --wait 0",
  "restart --target bad api",
  "restart --offline api",
  "up -d api api",
  "up -d --progress",
  "up -d --progress --json",
  "up -d --wait",
  "up -d --timings",
  "up -d --host-ca-bundle off",
  "up -d --use bad",
  "up -d --target auto",
  "up -d --target local --expect-compose-project !_",
  "up -d --expect-compose-project hello",
  "up --always --offline -d",
  "up --always --offline --refresh-images -d",
  "up -d --branch demo --target bad",
  "up -d --branch foo --offline",
  "down --service api --progress",
  "down --service api --progress --json",
  "down --service api --yes --target bad",
  "down --target local --service api --expect-compose-project !!!",
  "down --progress --json",
  "down --progress",
  "down --remove-data --recover",
  "down --branch foo --service api --yes",
  "down --recover --target bad",
  "down --branch foo --target bad",
  "restart api --progress --json",
  "restart api --timings",
  "restart api --wait",
  "restart --recover-frontend api",
  "restart --expect-compose-project demo api",
  "ps --branch foo",
  "ps --target local",
  "logs api --timestamps",
  "logs api --since now",
  "exec --expect-compose-project test api true",
  "up -d --json --use foo",
  "up --branch foo --always",
  "up -d --env demo",
  "restart api --env demo",
  "up -d --profile nope",
  "down --branch foo --recover",
  "up --no-interactive --detach --path . api",
  "restart --no-interactive --path . api",
  "up -d api --wait",
  "restart --wait",
  "up --wait",
  "up -d --host-ca-bundle ./test",
  "down --service api --env qa",
  "down --branch foo --progress",
  "up --progress --target XXX",
  "up -d --json --host-ca-bundle auto --wait",
  "down --yes --remove-data",
  "restart --json --wait api",
  "ps --json --no-interactive",
  "up --always -d --json",
  "up -d --host-ca-bundle off api"
];
const resultsByClient=[];
for(const id of ["ref","rust"]){
  const root=create("selection-"+id,"valid");
  const pre=execute(id,root,"valid");
  assert.equal(pre.status,0);
  writeFileSync("/tmp/current",JSON.stringify({root,mode:"active"}));
  const results=[];
  for(const command of commands){
    const args=command.split(" ");
    writeFileSync("/tmp/queries","");
    writeFileSync(root+"/actions","");
    const proc=spawnSync("/opt/"+id+"/hack",args,{cwd:root,env:{...process.env,HACK_RUNTIME_BACKEND:"compose"},encoding:"utf8",timeout:35000});
    const queries=bytes("/tmp/queries").trim().split("\n").filter(Boolean);
    const actions=bytes(root+"/actions");
    assert(!proc.signal&&!proc.error&&!existsSync("/tmp/disallowed"),id+" "+command);
    results.push({status:proc.status,actions,out:proc.stdout,err:proc.stderr,queries});
  }
  resultsByClient.push(results);
}
const [a,b]=resultsByClient;
let failures=0;
for(const [i,cmd] of commands.entries()){
 if(equal(a[i],b[i]))continue;
 if(++failures<=12){
   const fields=Object.keys(a[i]).filter(k=>!equal(a[i][k],b[i][k]));
   console.error(cmd,fields.join(","),...resultsByClient.map(r=>[r[i].status,r[i].queries.length,JSON.stringify(r[i][fields[0]]).slice(0,96)].join("/")));
 }
}
console.log({count:commands.length,failures});if(failures)process.exit(1);

async function retainedFailures() {
  for (const client of ["rust","ref"]) {
    const root=create("stop-recovery-"+client,"valid");
    assert.equal(execute(client,root,"valid").status,0);
    const request=(...args)=>{
      writeFileSync("/tmp/queries","");
      writeFileSync("/tmp/current",JSON.stringify({root,mode:"active"}));
      const result=spawnSync("/opt/"+client+"/hack",args,{
        cwd:root,env:{...process.env,HACK_RUNTIME_BACKEND:"compose"},encoding:"utf8",timeout:35000
      });
      assert(!result.signal&&!result.error);
      assert(!existsSync("/tmp/disallowed"));
      assert(!existsSync(root+state+"/mutation.lock"));
      return result.status;
    };
    const file=root+native;
    const exact=bytes(file);
    const initial=statSync(file);
    const actions=()=>bytes(root+"/actions").trim().split("\n").filter(Boolean).map(line=>JSON.parse(line)[1]);
    writeFileSync(root+"/actions","");
    appendFileSync(file," ");
    assert.equal(request("up","-d"),1);
    assert.deepEqual(actions(),[]);
    writeFileSync(file+"-same",exact,{mode:0o600});
    renameSync(file+"-same",file);
    assert.notEqual(statSync(file).ino,initial.ino);
    assert.equal(request("ps","--json"),0);
    assert.equal(String(receipt(root).publication.native.ino),String(statSync(file).ino));
    writeFileSync(root+"/failed","");
    assert.equal(request("up","-d"),37);
    assert.equal(receipt(root).pendingOperation.operation,"start");
    unlinkSync(root+"/failed");
    assert.equal(request("up","-d"),1);
    assert.equal(request("down"),1);
    assert.deepEqual(actions(),["start"]);
    assert.equal(request("down","--recover"),0);
    assert.equal(receipt(root).pendingOperation,null);
    assert.deepEqual(actions(),["start","stop"]);
    writeFileSync(root+"/replace","");
    assert.equal(request("restart","api"),1);
    assert.equal(receipt(root).pendingOperation.operation,"restart");
    assert.deepEqual(actions(),["start","stop"]);
    unlinkSync(root+"/replace");
    assert.equal(request("down","--recover"),0);
    assert.deepEqual(actions(),["start","stop","stop"]);
    assert.equal(receipt(root).pendingOperation,null);
    const before=receipt(root);
    const invalid=structuredClone(before);
    invalid.publication.native.hash="a".repeat(64);
    writeFileSync(root+state+"/receipt.json",JSON.stringify(invalid));
    assert.equal(request("up","-d"),1);
    assert.deepEqual(receipt(root),invalid);
    assert.equal(execute(client,root,"active",["--rollback"]).status,1);
    assert.deepEqual(receipt(root),invalid);
    assert.deepEqual(actions(),["start","stop","stop"]);
    assert.equal(bytes(file),exact);
  }
  console.log("retained service recovery and no replay passed");
}
await retainedFailures();

async function dashboardBindings() {
  // Each private status key identifies the checkout AND its prepared generation.
  // A stale action never starts a replacement container or delegates to another backend.
  function stage(name) {
    const root=create("dashboard-"+name,"valid");
    assert.equal(execute("rust",root,"valid").status,0);
    writeFileSync(root+"/actions","");
    return root;
  }
  const root=stage("original"), other=stage("peer");
  function run(dir, key, operation, ...args) {
    writeFileSync("/tmp/current",JSON.stringify({root:dir,mode:"active"}));
    writeFileSync("/tmp/queries","");
    const request = ["--no-interactive",operation,"--path",dir,...args];
    if (key === true) request.unshift("--hack-dashboard-status");
    if (typeof key === "string") request.unshift("--hack-dashboard-retained",key);
    const result=spawnSync("/opt/rust/hack",request,{
      cwd:dir,env:{...process.env,HACK_RUNTIME_BACKEND:"compose"},encoding:"utf8",timeout:35000
    });
    assert(!result.signal&&!result.error&&!existsSync("/tmp/disallowed"));
    assert(!existsSync(dir+state+"/mutation.lock"));
    return result;
  }
  function keyFor(dir) {
    const normal=run(dir,false,"ps","--json");
    assert.equal(normal.status,0);
    const status=run(dir,true,"ps","--json");
    assert.equal(status.status,0);
    const {adoption,...fields}=JSON.parse(status.stdout);
    assert.match(adoption,/^[0-9a-f]{64}$/);
    assert.deepEqual(fields,JSON.parse(normal.stdout));
    return adoption;
  }
  const key=keyFor(root);
  assert.notEqual(key,keyFor(other));
  const act=(dir,pin,...args)=>run(dir,pin,...args).status;
  const attempted=dir=>bytes(dir+"/actions").trim().split("\n").filter(Boolean).map(line=>JSON.parse(line)[1]);
  assert.equal(act(other,key,"up","--detach","api"),1);
  assert.equal(bytes("/tmp/queries"),"");
  assert.deepEqual(attempted(other),[]);
  assert.equal(act(root,key.slice(1),"restart","api"),1);
  assert.equal(act(root,key,"exec","api","echo"),1);
  assert.equal(act(root,key,"down","--service","api"),1);
  assert.deepEqual(attempted(root),[]);
  assert.equal(act(root,key,"up","--detach","api"),0);
  assert.equal(keyFor(root),key);
  assert.equal(act(root,key,"logs","--follow","--tail","20","--","api"),0);
  assert.equal(act(root,key,"restart","api"),0);
  assert.equal(act(root,key,"down"),0);
  assert.deepEqual(attempted(root),["start","logs","restart","stop"]);
  assert.equal(execute("rust",root,"active",["--rollback"]).status,0);
  assert.equal(act(root,key,"restart","api"),1);
  assert.equal(bytes("/tmp/queries"),"");
  assert.equal(execute("rust",root,"valid").status,0);
  assert.notEqual(keyFor(root),key);
  assert.equal(act(root,key,"up","--detach","api"),1);
  assert.equal(bytes("/tmp/queries"),"");
  assert.deepEqual(attempted(root),["start","logs","restart","stop"]);
  console.log("retained dashboard generation binding, rollback and replacement passed");
}
await dashboardBindings();

async function terminalAdoption() {
  const root=create("dashboard-terminal","valid");
  assert.equal(execute("rust",root,"valid").status,0);
  writeFileSync(root+"/actions","");
  writeFileSync(root+"/follow","");
  writeFileSync("/tmp/current",JSON.stringify({root,mode:"active"}));
  writeFileSync("/tmp/queries","");
  const actions=()=>bytes(root+"/actions").trim().split("\n").filter(Boolean).map(line=>JSON.parse(line)[1]);
  const count=op=>actions().filter(s=>s===op).length;
  const attached=()=>existsSync(root+"/attached")?bytes(root+"/attached").trim().split("\n").length:0;
  const released=()=>!existsSync(root+state+"/mutation.lock");
  const cooled=()=>existsSync(root+"/released")?bytes(root+"/released").trim().split("\n").length:0;
  const child = Bun.spawn(
  [
    "script",
    "-qefc",
    'stty rows 34 cols 134; s=$(stty -g); /opt/rust/hack tui; rc=$?; test "$(stty -g)" = "$s" || exit 92; exit $rc',
    "/dev/null",
  ],
  { stdin: "pipe", stdout: "pipe", stderr: "pipe", cwd:root,env:{...process.env,HACK_NO_INTERACTIVE:"",HACK_RUNTIME_BACKEND:"compose",SHELL:"/bin/sh",TERM:"xterm-256color"} },
);
const alarm = setTimeout(() => child.kill(), 85000);
let visible = "";
const reader = (async () => {
  const d = new TextDecoder();
  for await (const b of child.stdout) {
    visible += d.decode(b, { stream: true });
  }
})();
async function until(ok, stage) {
  for (let i = 0; i < 520; i++) {
    if (ok()) return;
    await Bun.sleep(25);
  }
  console.log(stage,actions(),child.exitCode,cooled(),released());
  throw Error(stage);
}
async function send(key) {
  visible = "";
  child.stdin.write(key);
  await child.stdin.flush();
}
try {

  await until(()=>count("logs")===1 && visible.includes("message-out"),"first retained stream");
  await Bun.sleep(2500);
  assert.equal(count("logs"),1);
  assert(!released());
  await send("D");
  await until(()=>visible.includes("whole"),"refuse scoped stop");
  assert.equal(count("stop"),0);
  await send("U");
  await until(()=>count("start")===1 && count("logs")===2 && attached()===2,"selected start");
  assert.equal(cooled(),1);
  await send("g");
  await until(()=>count("logs")===3 && attached()===3,"reconnect");
  await send("R");
  await until(()=>count("restart")===1 && count("logs")===4 && attached()===4,"selected restart");
  assert.equal(cooled(),3);
  await send("d");
  await until(()=>count("stop")===1 && released() && visible.includes("finished"),"stop project");
  await send("q");
  const code=await child.exited;
  await reader;
  assert.equal(code,0);
  assert(!existsSync("/tmp/disallowed"));
  assert.equal(cooled(),4);
  assert(released());
  assert.deepEqual(actions(),["logs","start","logs","logs","restart","logs","stop"]);
  console.log("retained dashboard PTY, delayed log shutdown, single dispatch and terminal restoration passed");
} finally {
  clearTimeout(alarm);
  if (child.exitCode===null) child.kill();
}
}
await terminalAdoption();

CHECK
/opt/bun --no-install /tmp/check.mjs
PEER
