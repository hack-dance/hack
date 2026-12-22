#!/usr/bin/env bash
# Compare read-only upgrade previews, recovery and rollback in both clients.
# Only synthetic inputs are mounted. There is no access to a Docker socket.
set -euo pipefail
if [[ $# != 3 || ! -x $1 || ! -f $1 || ! -f $3 || ! -x $3 ]]; then
  echo "Usage: bash tests/e2e/rust-cli-upgrade-apply.sh RUST_CLI LOCAL_IMAGE REFERENCE_CLI" >&2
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
  --mount type=bind,src="$(realpath .codex/skills/hack-cli/SKILL.md)",dst=/opt/skill,readonly \
  -w /tmp -e HOME=/tmp/user -e HACK_HOME=/tmp/user/.hack -e HACK_DAEMON_DISABLE_DOCKER_EVENTS=1 -e HACK_NO_INTERACTIVE=1 -e HACK_HOST_PROBES_DISABLE=1 -e PATH=/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin:/tmp/user/.local/bin:/tmp/user/.bun/bin:/tmp/user/.hack/bin:/tmp/user/.docker/bin -e HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK=1 -e NO_COLOR=1 "$image" timeout 500 /bin/sh -eu <<'PEER'
umask 077
mkdir -p "$HOME" "$HOME/work"
cd "$HOME/work"

mkdir -p "$HOME/bin"
export PATH="$HOME/bin:$PATH" HACK_DAEMON_AUTOSTART_DISABLE=1


cat >/tmp/check.mjs <<'CHECK'
import {existsSync,readFileSync,writeFileSync,mkdirSync,readdirSync,chmodSync,unlinkSync,renameSync,symlinkSync,truncateSync,lstatSync,openSync,writeSync,closeSync} from "node:fs";
import {spawnSync} from "node:child_process";
import {strict as assert} from "node:assert";
import {createHash,createCipheriv,randomBytes} from "node:crypto";
const read=f=>readFileSync(f,"utf8");
const hash=v=>createHash("sha256").update(v).digest("hex");
const write=(path,bytes,mode=0o600)=>{writeFileSync(path,bytes);chmodSync(path,mode)};
const json=(p,x)=>write(p,JSON.stringify(x));
const dir=p=>mkdirSync(p,{recursive:true,mode:0o700});
const ref="/opt/ref/hack", rust="/opt/rust/hack";
const raw="upgrade-private-fixture-value";
const fixture=Buffer.from([255,0,189,101,10,38]);
const mode=f=>lstatSync(f).mode&0o7777;
const state=f=>existsSync(f)?{kind:"file",size:lstatSync(f).size,sha256:hash(readFileSync(f)),mode:mode(f)}:{kind:"absent"};
let count=0;
function init(id){
 const root="/tmp/test-"+id,home=root+"/.hack",project=root+"/project",p=project+"/.hack",wt=root+"/other",w=wt+"/.hack";
 dir(home);dir(p);dir(w);
 const config=home+"/hack.config.json",reg=home+"/projects.json",snaps=home+"/upgrade/snapshots";
 const record={name:"demo",id:"a",repoRoot:project,projectDir:p,projectDirName:".hack",createdAt:"2026-01-01T00:00:00Z",worktrees:[{path:wt,lastSeenAt:"now"}]};
 const env={...process.env,HOME:root,HACK_HOME:home};
 const populate=()=>{
   json(config,{});json(reg,{version:1,projects:[record]});json(p+"/hack.config.json",{name:"demo",env:{defaultOverlay:"preview"}});
   write(p+"/.env","NAME="+raw+"\n",0o640);write(p+"/.env.qa",fixture,0o644);write(p+"/.env.prod-local","v\n");
   write(p+"/.env.state","");write(p+"/hack.env.custom.yaml","x: {}");
   write(w+"/docker-compose.yml","services: {}\n");write(w+"/.env","other\n");write(wt+"/.hack.secret.key",raw);
 };
 return {root,home,project,p,wt,w,config,reg,snaps,record,env,populate};
}
const invoke=(exec,c,args,extra={})=>{
 const r=spawnSync(exec,["upgrade",...args],{env:{...c.env,...extra},cwd:c.project,encoding:"utf8",timeout:12000});
 assert(!r.error&&!r.signal,"command interrupted");
 assert(!r.stdout.includes(raw)&&!r.stderr.includes(raw),"value escaped");
 const body=args.includes("--json")&&r.stdout.trim()?JSON.parse(r.stdout):r.stdout;
 return {code:r.status,err:r.stderr,body};
};

function prepare(c,mode){
 const {reg,config,record,home,root,snaps,project,p,w,env}=c;
 json(reg,{version:1,projects:[{...record,worktrees:[]}]});
 json(p+"/hack.config.json",{name:"demo"});write(p+"/docker-compose.yml","services: {}\n");
 const key=project+"/.hack.secret.key";
 const layer=p+"/hack.env.default.yaml";
 const git=(...args)=>assert.equal(spawnSync("git",["-C",project,...args]).status,0);
 const good=Buffer.alloc(32,55).toString("base64url");
 switch(mode){
  case "git":git("init","-q");break;
  case "weak":write(key,good+"\n",0o640);break;
  case "correct":write(key,good+"\n");break;
  case "small":write(key,"test",0o644);break;
  case "empty":write(key,"");break;
  case "folder":dir(key);break;
  case "symlink":symlinkSync(reg,key);break;
  case "unignored":git("init","-q");write(key,good);break;
  case "tracked":git("init","-q");write(key,good,0o644);git("add",key);break;
  case "shared":git("init","-q");write(project+"/.git/.hack.secret.key",good);break;
  case "multi":git("init","-q");write(key,good);write(project+"/.git/.hack.secret.key","xx");env.HACK_ENV_SECRET_KEY="unused";break;
  case "dotenv":write(p+"/.env","A=b\n");break;
  case "contract":write(p+"/hack.env.json","{}");break;
  case "linked":symlinkSync(reg,layer);break;
  case "subdir":dir(layer);break;
  case "yaml":write(layer,"version: 1\nvalues:\n  global:\n    A: b\n");break;
  case "sealed":write(layer,"version: 1\nvalues:\n  global:\n    A:\n      secret: sealed\n");break;
  case "bad":write(layer,"x: []");break;
  case "alias":write(p+"/HACK.ENV.QA.YAML","x: {}");break;
  case "ignore":git("init","-q");write(p+"/.gitignore","custom\n");break;
  case "broken":dir(project+"/.git");break;
  case "agents":dir(project+"/.codex/skills/hack-cli");write(project+"/.codex/skills/hack-cli/SKILL.md","old\n");break;
  case "gitfiles":git("init","-q");write(p+"/.env.qa","A=1");write(p+"/.env","X=1");git("add",p+"/.env");break;
 }
}

let mismatches=[];
function compare(c,args,extra={}){
 const a=invoke(ref,c,args,extra),b=invoke(rust,c,args,extra);
 for (const x of [a,b]) if(x.body?.data){delete x.body.data.generated_at;delete x.body.data.duration_ms}
 try {assert.deepEqual(b,a);count++}
 catch{let id=c.root.slice(10)+" "+args.join(" ");mismatches.push(id);console.log("difference",id)}
}
function finish(){
 console.log("passed",count,"failed",mismatches.length,mismatches.join(","));
 assert.equal(mismatches.length,0)
}

function setup(c,id){
 const {p,reg,project,root,record,w}=c;
 if(id==="empty")return;
 prepare(c,["bad","tracked","symlink","weak","agents","ignore","dotenv"].includes(id)?id:"normal");
 const git=(...args)=>assert.equal(spawnSync("git",["-C",project,...args]).status,0);
 switch(id){
  case "mixed":case "readonly":case "git":case "prior":case "invalid":case "blocked":case "link":case "linked":case "bad-env":case "multi":
   git("init","-q");
   if(id==="mixed"||id==="prior"){write(project+"/.gitignore",".hack.secret.key\n");write(project+"/.hack.secret.key",Buffer.alloc(32,23).toString("base64url"),0o640)}
   if(id==="prior")write(p+"/.gitignore","# personal\n",0o600);
   if(id==="readonly")write(p+"/.gitignore","custom",0o444);
   if(id==="link")symlinkSync(reg,p+"/.gitignore");
   if(id==="invalid")write(p+"/hack.config.json","nope");
   if(id==="blocked")write(p+"/hack.env.default.yaml","not yaml");
   if(id==="linked"){json(reg,{version:1,projects:[record]});json(w+"/hack.config.json",{name:"demo"});write(w+"/docker-compose.yml","services: {}\n");assert.equal(spawnSync("git",["-C",c.wt,"init","-q"]).status,0)}
   if(id==="multi")json(reg,{version:1,projects:[{...record,worktrees:[]},{...record,id:"b",repoRoot:c.wt,projectDir:w,worktrees:[]}]});
   if(id==="bad-env")write(project+"/.hack.secret.key","short");
   break;
  case "skill":case "plugin":case "custom":case "both":
   write(project+"/AGENTS.md","<!-- hack:agent-docs:start -->\nstale\n<!-- hack:agent-docs:end -->\n");
   for(const dirName of id==="both"?[project,root]:[project]){
    dir(dirName+"/.codex/skills/hack-cli");write(dirName+"/.codex/skills/hack-cli/SKILL.md",read("/opt/skill")+(id==="custom"?"updated\n":""));
   }
   if(id==="plugin"||id==="both"){dir(root+"/.codex");write(root+"/.codex/config.toml",'[plugins."hack@hack-dance"]\nenabled = true\n')}
   break;
 }
}
for(const id of ["empty","normal","git","weak","symlink","mixed","invalid","blocked","link","linked","multi","prior","readonly","tracked","bad-env","bad","dotenv","ignore","agents","skill","plugin","custom","both"]){const c=init("preview-"+id);setup(c,id);
 for(const args of [["--json"],["--verbose"],["--only","env-key-permissions","--json"],["--project","demo","--json"],["--only","ignore-rules,agent-integrations"],["--project","missing"],["--only","invalid","--json"],["--snapshot-root","/dev/shm/unit","--json"]]) compare(c,["apply","--dry-run",...args]);
 assert(!existsSync(c.snaps));
}

function capture(c){
 const keys=[c.project+"/.hack.secret.key",c.p+"/.gitignore",c.w+"/.gitignore",c.project+"/.codex/skills/hack-cli/SKILL.md",c.root+"/.codex/skills/hack-cli/SKILL.md"];
 return keys.map(f=>!existsSync(f)?null:lstatSync(f).isSymbolicLink()?{kind:"link"}:state(f));
}
const document=p=>JSON.parse(read(p));
const clean=(c,id,doc)=>JSON.parse(JSON.stringify(doc,(key,value)=>{
 if(["createdAt","updatedAt","started_at","updated_at"].includes(key))return "__time";
 if(typeof value==="string"){
    let text=value.replaceAll(c.root,"__root");
    if(id)text=text.replaceAll(id,"__id");
    return text;
 }
 return value;
}));
function round(c,exec,args,id){
 const other=exec===rust?ref:rust;
 setup(c,id);
 const prior=capture(c);
 const outcome=invoke(exec,c,["apply","--json",...args]);
 const r=outcome.body?.data;
 const after=capture(c);
 const list=[outcome,after];
 if(!r?.coverage){
   assert.deepEqual(prior,after);
   return clean(c,null,list)
 }
 const {manifest_path:path,snapshot_id:sid}=r.coverage;
 const file=r.journal_path;
 const journal=document(file);
 const manifest=document(path);
 assert.equal(mode(file),0o600);assert.equal(mode(path),0o600);
 const registry=manifest.entries.find(e=>e.path===c.reg);assert(registry&&registry.before.sha256===hash(readFileSync(c.reg)));
 registry.before.sha256="checked";registry.before.size=read(c.reg).replaceAll(c.root,"__root").length;
 assert(!read(file).includes(raw));assert(!read(path).includes(raw));
 list.push(journal,manifest);
 const resume=invoke(other,c,["apply","--resume",path,"--json"]);
 list.push(resume);
 assert.deepEqual(capture(c),after,"changed during resume "+id);
 const rollback=invoke(other,c,["rollback","--rollback-manifest",path,"--json"]);
 assert.deepEqual(capture(c),prior,"did not restore "+id);
 list.push(rollback.code);
 return clean(c,sid,list);
}
let sequence=0;
function pair(id,args=[]){
 const c=init("reference-"+(sequence++)),d=init("native-"+(sequence++));
 const a=round(c,ref,args,id),b=round(d,rust,args,id);
 try {assert.deepEqual(b,a);count++}
 catch{mismatches.push(id+" "+args.join(" "));console.log("difference",id,args.join(" "))}
}
for(const id of ["empty","normal","git","weak","symlink","mixed","invalid","blocked","link","linked","multi","prior","readonly","tracked","bad-env","bad","dotenv","ignore","agents","skill","plugin","custom","both"])pair(id);
for(const id of ["weak","prior","both","blocked","mixed","link","linked"])for(const args of [["--project","demo"],["--only","ignore-rules"],["--only","env-key-permissions"],["--only","agent-integrations"]])pair(id,args);

let extraCount=0;
function begin(id,exec=rust,args=[]){
 const c=init("journal-"+(sequence++));setup(c,id);
 const before=capture(c);
 const applied=invoke(exec,c,["apply","--json",...args]);
 const r=applied.body.data;
 assert.equal(r.status,"applied",id);
 const file=r.journal_path,path=r.coverage.manifest_path,dir=path.slice(0,path.lastIndexOf("/"));
 const j=document(file),m=document(path);
 const after=capture(c);
 const resume=(...args)=>invoke(rust,c,["apply","--resume",path,"--json",...args]);
 const rollback=()=>invoke(rust,c,["rollback","--rollback-manifest",path,"--json"]);
 return {c,before,after,file,path,dir,j,m,resume,rollback};
}
for(const producer of [rust,ref])for(const id of ["prior","mixed","weak","both","plugin","linked"]){
 const {c,before,after,file,path,j,m,resume,rollback}=begin(id,producer);
 const written=m.entries.filter(e=>e.after!==null);
 assert(written.length>0);
 for(const e of written)e.after=null;
 for(const t of j.targets){t.status="started";t.message=null}
 j.state="applying";json(path,m);json(file,j);
 const r=resume();
 assert.equal(r.body.data.status,"applied",id+" resume");
 assert.deepEqual(capture(c),after);
 for(const e of written)assert.deepEqual(document(path).entries.find(k=>k.path===e.path).after,state(e.path),id);
 assert.equal(rollback().code,0);assert.deepEqual(capture(c),before);extraCount++;
}
for(const mode of ["version","duplicate","manifest","project","missing","nonprivate","changed","inject","tracked","corrupt","registry","busy","options","symlink"]){
 const {c,before,after,file,path,dir,j,m,resume}=begin("prior");
 assert.equal(before[0].mode,0o640);assert.equal(after[0].mode,0o600);
 assert.equal(before[0].sha256,after[0].sha256);
 assert.equal(after[1].mode,0o600);assert(read(c.p+"/.gitignore").includes("# personal\n"));
 const target=j.targets.find(t=>t.fix==="env-key-permissions");
 const key=target.files[0],entry=m.entries.find(e=>e.path===key);
 const victim=c.p+"/.env";
 const setInProgress=()=>{
   j.state="applying";target.status="started";target.message=null;entry.after=null;
   chmodSync(key,0o640);json(file,j);json(path,m)
 };
 const start=state(victim);
 switch(mode){
 case "version":j.version=2;json(file,j);break;
 case "duplicate":j.targets.push(target);json(file,j);break;
 case "manifest":j.snapshot.manifest_path=file;json(file,j);break;
 case "project":j.filters.project="other";json(file,j);break;
 case "missing":delete j.filters.project;json(file,j);break;
 case "nonprivate":chmodSync(file,0o644);break;
 case "changed":write(key,"replaced",0o644);break;
 case "inject":setInProgress();target.files=[victim];json(file,j);break;
 case "tracked":setInProgress();assert.equal(spawnSync("git",["-C",c.project,"add","-f",key]).status,0);break;
 case "corrupt":setInProgress();write(dir+"/blobs/"+entry.before.sha256,"bad");break;
 case "registry":setInProgress();json(c.reg,{version:1,projects:[]});break;
 case "busy":setInProgress();write(dir+"/apply.lock",String(process.pid));break;
 case "options":setInProgress();break;
 case "symlink":setInProgress();unlinkSync(key);symlinkSync(victim,key);break;
 }
 const initial=capture(c),journal=state(file),saved=state(path);
 const r=mode==="options"?resume("--project","demo"):resume();
 assert.notEqual(r.code,0,mode+" not refused");
 assert.deepEqual(capture(c),initial,mode);assert.deepEqual(state(victim),start,mode);
 assert.deepEqual(state(path),saved,mode);
 if(["duplicate","version","manifest","project","missing","nonprivate","busy","options"].includes(mode))assert.deepEqual(state(file),journal,mode);
 extraCount++;
}
{
 const c=init("writer");setup(c,"prior");
 const p=c.p+"/.gitignore",fd=openSync(p,"a");
 try{
   const result=invoke(rust,c,["apply","--json","--only","ignore-rules"]);
   assert.equal(result.body.data.status,"applied");
   const journal=result.body.data.journal_path,folder=journal.slice(0,journal.lastIndexOf("/"));
   writeSync(fd,"late edit\n");
   const saved=readdirSync(folder).find(f=>f.startsWith("ignore-"));
   assert(saved);assert.equal(read(folder+"/"+saved),"# personal\nlate edit\n");
   assert(!read(p).includes("late edit"));
   assert.equal(invoke(rust,c,["rollback","--rollback-manifest",result.body.data.coverage.manifest_path,"--json"]).code,0);
   assert.equal(read(p),"# personal\n");assert.equal(read(folder+"/"+saved),"# personal\nlate edit\n");
 }finally{closeSync(fd)}
 extraCount++;
}
{
 const c=init("snapshot");setup(c,"prior");
 const initial=capture(c);
 const failed=invoke(rust,c,["apply","--json","--snapshot-root",c.project+"/run"]);
 assert.notEqual(failed.code,0);assert.deepEqual(capture(c),initial);assert(!existsSync(c.project+"/run"));
 const applied=invoke(rust,c,["apply","--json","--snapshot-root",c.root+"/outside"]);
 assert.equal(applied.body.data.status,"applied");assert(applied.body.data.journal_path.startsWith(c.root+"/outside/"));extraCount++;
}
console.log("recovery and safety checks",extraCount);

finish();

CHECK
/opt/bun --no-install /tmp/check.mjs
PEER