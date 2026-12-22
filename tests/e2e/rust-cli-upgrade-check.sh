#!/usr/bin/env bash
# Compare read-only upgrade checks and review in both clients.
# Only synthetic inputs are mounted. There is no access to a Docker socket.
set -euo pipefail
if [[ $# != 3 || ! -x $1 || ! -f $1 || ! -f $3 || ! -x $3 ]]; then
  echo "Usage: bash tests/e2e/rust-cli-upgrade-check.sh RUST_CLI LOCAL_IMAGE REFERENCE_CLI" >&2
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
  --mount type=bind,src="$(realpath "$compiler")",dst=/opt/rust/hack-config-compiler,readonly \
  --mount type=bind,src="$(command -v bun)",dst=/opt/bun,readonly \
  -w /tmp -e HOME=/tmp/user -e HACK_HOME=/tmp/user/.hack -e HACK_DAEMON_DISABLE_DOCKER_EVENTS=1 -e HACK_NO_INTERACTIVE=1 -e HACK_HOST_PROBES_DISABLE=1 -e PATH=/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin:/tmp/user/.local/bin:/tmp/user/.bun/bin:/tmp/user/.hack/bin:/tmp/user/.docker/bin -e HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK=1 -e NO_COLOR=1 "$image" timeout 500 /bin/sh -eu <<'PEER'
umask 077
mkdir -p "$HOME" "$HOME/work"
cd "$HOME/work"

mkdir -p "$HOME/bin"
export PATH="$HOME/bin:$PATH" HACK_DAEMON_AUTOSTART_DISABLE=1


cat >/tmp/check.mjs <<'CHECK'
import {existsSync,readFileSync,writeFileSync,mkdirSync,readdirSync,chmodSync,unlinkSync,symlinkSync,lstatSync} from "node:fs";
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
 for(const value of [c.env.HACK_ENV_SECRET_KEY,c.env.HACK_SECRETS_FILE_KEY])if(value?.length>24)assert(!r.stdout.includes(value)&&!r.stderr.includes(value),"fixture key escaped");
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
 assert.equal(mismatches.length,0);
 assert.equal(count,228)
}
for(const mode of ["normal","git","weak","correct","small","empty","folder","symlink","unignored","tracked","shared","multi","dotenv","contract","linked","subdir","yaml","sealed","bad","alias","ignore","broken","agents","gitfiles"]){const c=init(mode);prepare(c,mode); compare(c,["check","--json"]);compare(c,["review"]); if(mode==="git"||mode==="normal")compare(c,["check"])}

for(const kind of ["file","env","other","plain","keychain","disabled","different","forged","legacy","no-compose","no-compose-root","state","qa","dotenv","yaml","wt","default","with-all","reserved","symlink","outside"]){
 const c=init("store-"+kind);
  json(c.reg,{version:1,projects:[{...c.record,worktrees:[]}]});json(c.p+"/hack.config.json",{name:"demo"});
  write(c.p+"/docker-compose.yml","services: {}\n");
  if(kind.startsWith("no-compose"))unlinkSync(c.p+"/docker-compose.yml");
  if(kind==="state")write(c.p+"/.env.state","");
  if(kind==="qa")write(c.p+"/.env.qa",fixture);
  if(kind==="dotenv")write(c.p+"/.env","NAME=ok\n");
  if(kind==="yaml")write(c.p+"/hack.env.custom.yaml","x: {}\n");
  if(kind==="default")json(c.p+"/hack.config.json",{name:"demo",env:{defaultOverlay:"preview"}});
  if(kind==="wt")json(c.reg,{version:1,projects:[c.record]});
  if(kind==="with-all")c.populate();
  if(kind==="symlink")symlinkSync(c.config,c.p+"/.env");
  const home=c.home;
  const key=randomBytes(32).toString("hex");
  const name=kind==="legacy"?"legacy":kind==="no-compose-root"?"project":"demo";
  if(kind==="legacy"){
   unlinkSync(c.p+"/hack.config.json");write(c.p+"/hack.toml",'name = "legacy"\n');
  }
  json(c.config,{controlPlane:{secrets:{backend:"encrypted_file",storePlaintextInBackend:kind==="plain"}}});
  const iv=randomBytes(12),algorithm="aes-256-gcm";
  const enc=createCipheriv(algorithm,createHash("sha256").update(key).digest(),iv);
  const entries={[(kind==="other"?"another":name)+"::env.hidden.NAME"]:raw,[name+"::env.unused.IGNORE"]:raw};
  if(kind==="reserved")entries["demo::env.local.NAME"]=raw;
  if(kind==="outside")entries["demo::env.Upper.NAME"]=raw;
  const ciphertext=Buffer.concat([enc.update(JSON.stringify({version:1,entries})),enc.final()]).toString("base64");
  const file=home+"/secrets.enc.json";
  json(file,{version:1,algorithm,iv:iv.toString("base64"),tag:enc.getAuthTag().toString("base64"),ciphertext});
  if(kind==="env")c.env.HACK_SECRETS_FILE_KEY=key;
  else if(kind==="keychain")delete c.env.HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK;
  else if(kind!=="disabled")write(home+"/secrets-file.key",(kind==="different"?"new":key)+"\n");
  if(kind==="forged")write(file,"bad");
  json(c.p+"/hack.env.json",{version:1,vars:[{key:"NAME",source:kind==="plain"?"plain_env":"keychain",required:true}]});
  compare(c,["check","--json"]);compare(c,["review","--json"]);
}

for(const id of ["unregistered","invalid","unreadable","both","secret","absent","nodir","empty","populated","badname","dup","legacy","worktree","other","malformed","global"]){
 const c=init("reg-"+id);const {project,p,wt,w,home,reg,config,record}=c;
 if(id!=="unregistered")prepare(c,"normal");
 switch(id){
  case "invalid":write(reg,"{");break;
  case "unreadable":write(reg,"",0);break;
  case "nodir":json(reg,{version:1,projects:[{...record,repoRoot:project+"/gone",projectDir:project+"/gone/.hack"}]});break;
  case "both":json(reg,{version:1,projects:[record,{...record,id:"b",name:"xyz",repoRoot:c.root+"/lost",projectDir:c.root+"/lost/.hack"}]});break;
  case "empty":json(reg,{version:1,projects:[]});break;
  case "populated":c.populate();break;
  case "badname":json(reg,{version:1,projects:[{...record,name:" \n "},null,{}]});break;
  case "dup":json(reg,{version:1,projects:[record,record]});break;
  case "absent":unlinkSync(p+"/hack.config.json");break;
  case "legacy":unlinkSync(p+"/hack.config.json");write(p+"/hack.toml",'name = "legacy"\n');break;
  case "secret":write(p+"/hack.env.default.yaml","version: 1\nsecretsprovider: project_key\nvalues:\n  global:\n    A: abc\n");break;
  case "worktree":json(reg,{version:1,projects:[record]});json(w+"/hack.config.json",{name:"demo"});write(w+"/docker-compose.yml","services: {}\n");break;
  case "other":write(p+"/hack.config.json","abc");break;
  case "malformed":json(p+"/hack.config.json",[]);break;
  case "global":write(config,"broken");break;
 }
 for(const args of [["check","--json"],["check","--verbose"],["review","--json","--project","demo"],["review","--only","docker,env-key"],["review","--only","missing","--project","notfound","--json"]])compare(c,args)
}

for(const mode of ["absent","working","stopped","offline","failed","installed","unreadable","symlink","wrapper","homebrew","no-version","candidate","bad-channel","empty-channel","channel","isolated"]){
 const c=init("enabled-"+mode);prepare(c,"normal");c.env.HACK_HOST_PROBES_DISABLE="0";
 const bin=c.root+"/bin";dir(bin);
 c.env.PATH=bin+":"+process.env.PATH;
 if(["installed","working","stopped","offline","failed"].includes(mode)){
   dir(c.home+"/caddy");write(c.home+"/caddy/docker-compose.yml","services: {}\n");
   write(bin+"/docker","#!/bin/sh\ncase \"$1\" in\n info) "+(mode==="offline"?"exit 1":"echo 27.0")+";;\n ps) test \"$2\" = --filter || exit 1\n "+(mode==="failed"?"exit 1":mode==="stopped"?"printf 'running\\nexited\\n'":mode==="installed"?":":"echo running")+";;\n *) exit 50;;esac\n",0o700);
 }
 if(["unreadable","symlink","wrapper","homebrew","no-version"].includes(mode)){
   const file=bin+"/hack",link=mode==="homebrew"?c.root+"/opt/homebrew/bin/hack":bin+"/link";
   const path=["symlink","homebrew"].includes(mode)?link:file;
   dir(path.slice(0,path.lastIndexOf("/")));
   write(path,"#!/bin/sh\n"+(mode==="wrapper"?"# hack-cli local-dev shim\n":"")+(mode==="no-version"?"exit 2\n":"echo 'hack 4.2.9'\n"),mode==="unreadable"?0o600:0o700);
   if(file!==path)symlinkSync(path,file)
 }
 if(mode==="isolated")c.env.HACK_HOME=c.root+"/another";
 if(mode==="candidate")c.env.HACK_CANDIDATE_ENTRYPOINT="hack-next";
 if(mode.includes("channel")){
   const root=c.root+"/.hack-next";dir(root);
   json(root+"/.selection.json", mode==="bad-channel"?{}:mode==="empty-channel"?{installed:{},selected:null}:{installed:{"5.0.0-next.11":{},"5.0.0-next.2":{}},selected:"5.0.0-next.2"});
 }
 compare(c,["check","--json"]);compare(c,["review"]);
}

for(const writer of [ref,rust]){
 const id=writer===ref?"ts":"rs";
 const c=init(id+"-layers");prepare(c,"normal");
 write(c.p+"/hack.env.default.yaml","version: 1\nenvironment: default\nsecretsprovider: project_key\nvalues:\n  global:\n    PLAIN: hello\n");
 json(c.config,{controlPlane:{secrets:{backend:"encrypted_file"}}});
 c.env.HACK_SECRETS_FILE_KEY=randomBytes(32).toString("hex");
 const name=c.project+"/.hack.secret.key";
 const secret="hack-env-key-v2:"+randomBytes(32).toString("base64url");
 c.env.HACK_ENV_SECRET_KEY=secret;
 const r=spawnSync(writer,["env","set","--local","--env","default","--secret","--key-env","HACK_ENV_SECRET_KEY","--value-stdin","MASKED"],{input:raw+"\n",env:c.env,cwd:c.project,timeout:12000});
 assert(r.status===0,id+" layer write failed");
 const f=c.p+"/hack.env.local.yaml";
 assert(existsSync(f)&&!read(f).includes(raw)&&!read(f).includes(secret));
 const before=state(f);
 for(const variant of ["env","unset","wrong","file","mode","both"]){
   if(variant==="unset")delete c.env.HACK_ENV_SECRET_KEY;
   if(variant==="wrong")c.env.HACK_ENV_SECRET_KEY="hack-env-key-v2:"+randomBytes(32).toString("base64url");
   if(variant==="file"){delete c.env.HACK_ENV_SECRET_KEY;write(name,secret+"\n")}
   if(variant==="mode")chmodSync(name,0o644);
   if(variant==="both")c.env.HACK_ENV_SECRET_KEY="different";
   compare(c,["check","--json"]);compare(c,["review","--only","env-secrets","--json"]);
   assert(!JSON.stringify(invoke(rust,c,["check","--json"])).includes(secret));
   assert.deepEqual(state(f),before);
   if(variant==="mode"||variant==="both")assert.equal(mode(name),0o644);
 }
 assert(!existsSync(c.snaps));
}
{
 const c=init("stall");prepare(c,"git");dir(c.root+"/bin");
 write(c.root+"/bin/git","#!/bin/sh\nprintf '%s\\n' \"$$\" >> \"$HOME/pids\"\nexec sleep 35\n",0o700);
 const start=Date.now();
 const r=invoke(rust,c,["check","--json"],{PATH:c.root+"/bin:"+c.env.PATH});
 assert.equal(r.code,1);
 assert(r.body.data.projects[0].findings.some(f=>f.id==="tracked-files"&&f.status==="incomplete"&&f.summary.includes("longer than")));
 assert(r.body.data.projects[0].findings.some(f=>f.id==="agent-integrations"&&f.status==="ok"));
 assert(Date.now()-start<11500);
 for(const line of read(c.root+"/pids").trim().split("\n"))assert(!existsSync("/proc/"+line));
 console.log("stalled Git readers timed out and exited");
}

finish();

CHECK
/opt/bun --no-install /tmp/check.mjs
PEER