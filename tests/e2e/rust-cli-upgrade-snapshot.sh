#!/usr/bin/env bash
# Compare upgrade snapshots, interrupted restore and recovery in both clients.
# Only synthetic inputs are mounted. There is no access to a Docker socket.
set -euo pipefail
if [[ $# != 3 || ! -x $1 || ! -f $1 || ! -f $3 || ! -x $3 ]]; then
  echo "Usage: bash tests/e2e/rust-cli-upgrade-snapshot.sh RUST_CLI LOCAL_IMAGE REFERENCE_CLI" >&2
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
function normalized(c,result){
 let normalized=JSON.stringify(result).replaceAll(c.root,"<root>").replaceAll(/\d{8}T\d{6}Z-[0-9a-f]{8}/g,"<id>").replaceAll(/\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d+Z/g,"<now>").replaceAll(/(displaced\/)(?:[a-f0-9]{16}-)?\d{8}T\d{6}\.\d{3}Z-[0-9a-f]{8}-/g,"$1<kept>-");
 return JSON.parse(normalized);
}
function snapshot(exec,c){
 const result=invoke(exec,c,["snapshot","--json"]);
 assert.equal(result.code,0);
 assert.equal(result.body?.data?.status,"created");
 const path=result.body.data.manifest_path;
 assert(!read(path).includes(raw),"value reached manifest");
 const doc=JSON.parse(read(path)),base=c.snaps+"/"+doc.id;
 assert.equal(mode(path),0o600);
 assert.equal(mode(base),0o700);
 assert.equal(mode(base+"/blobs"),0o700);
 for(const e of doc.entries){
  assert.deepEqual(e.before,state(e.path));
  assert.equal(e.after,null);
  if(e.before.kind==="file"){
   const blob=base+"/blobs/"+e.before.sha256;
   assert.equal(mode(blob),0o600);
   assert.equal(hash(readFileSync(blob)),e.before.sha256);
  }
 }
 return {result,doc,base,path};
}
function pair(name,op){
 const index=++count;
 const one=(exe,key)=>{
   const c=init(index+key);
   return normalized(c,op(exe,c));
 };
 const a=one(ref,"a"),b=one(rust,"b");
 try {assert.deepEqual(b,a)}
 catch(e){console.log("difference",name);throw e}
}
for(const args of [["rollback"],["rollback","--json"],["rollback","--json","--rollback-manifest"," "],["rollback","--rollback-manifest","missing"],["rollback","--rollback-manifest","x","--json"],["snapshot"],["snapshot","--json"]]){
 pair(args.join(" "),(e,c)=>invoke(e,c,args));
}
for(const scenario of ["baseline","other","empty","bad","partial","missing","link","control","unreadable","legacy","store","git","inside","gitlink","loader","unsafe","broken","symlink","large","large-text","override","shared","configlink","dotted","candidate"]){
 pair("snapshot "+scenario,(e,c)=>{
  const {reg,config,record,home,root,snaps,project,p,w,env}=c;
  c.populate();
  switch(scenario){
   case "other":record.repoRoot+="-gone";json(reg,{version:1,projects:[record]});break;
   case "empty":write(reg,"");break;
   case "bad":write(reg,"{");break;
   case "partial":record.worktrees.push({path:"omit"});json(reg,{version:1,projects:[record,{}]});break;
   case "missing":unlinkSync(p+"/hack.config.json");break;
   case "link":symlinkSync(p+"/.env",p+"/.env.redirect");dir(p+"/hack.env.local.yaml");break;
   case "control":record.name="demo\ncontrol\u001b[0m";json(reg,{version:1,projects:[record,{}]});break;
   case "unreadable":write(p+"/hack.config.json","{");break;
   case "legacy":unlinkSync(p+"/hack.config.json");write(p+"/hack.toml",'name = "demo"\n');break;
   case "store":json(config,{controlPlane:{secrets:{backend:"encrypted_file",encryptedFile:{path:"cfg/store.dat",keyPath:"cfg/key.txt"}}}});break;
   case "git":env.GIT_DIR="";break;
   case "inside":dir(home+"/.git");break;
   case "gitlink":dir(project+"/.git");symlinkSync(project,home+"/upgrade");break;
   case "loader":env.GIT_WORK_TREE=project;break;
   case "unsafe":dir(snaps);chmodSync(snaps,0o755);break;
   case "broken":dir(home+"/upgrade");write(snaps,"unavailable");break;
   case "symlink":dir(root+"/outside");dir(home+"/upgrade");symlinkSync(root+"/outside",snaps);break;
   case "large":case "large-text":truncateSync(p+"/.env",64*1024*1024+1);break;
   case "override":env.HACK_GLOBAL_CONFIG_PATH=root+"/custom.json";json(root+"/projects.json",{version:1,projects:[record]});break;
   case "shared":assert.equal(spawnSync("git",["init","-q",project]).status,0);break;
   case "configlink":symlinkSync(w+"/.env",w+"/hack.config.json");break;
   case "dotted":write(p+"/.env.qa.canary","qa");write(p+"/.env.zz_test","z");break;
   case "candidate":env.HACK_RUNTIME_BACKEND="compose";env.HACK_CANDIDATE_ENTRYPOINT="hack-next";break;
  }
  const result=invoke(e,c,["snapshot",...["control","large-text"].includes(scenario)?[]:["--json"]]);
  if(["git","inside","gitlink","loader","unsafe","broken","symlink","large","large-text"].includes(scenario))assert.equal(result.code,1,scenario);
  if(["baseline","other","empty","bad","partial","missing","link","control","unreadable","legacy","store","shared","dotted"].includes(scenario))assert.equal(result.code,0,scenario);
  return result;
 });
}
console.log("snapshot comparisons",count);
for(const kind of ["file","env","other","plain","keychain","disabled","different","forged","legacy","no-compose","no-compose-root","state","qa","dotenv","yaml","wt","default","with-all","reserved","symlink","outside"]){
 pair("store "+kind,(exec,c)=>{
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
  const {result,doc}=snapshot(exec,c);
  assert(!JSON.stringify([result,doc]).includes(key));
  assert(!doc.entries.some(e=>e.path.endsWith("/hack.env.unused.yaml")));
  assert.equal(doc.entries.some(e=>e.path.endsWith("/hack.env.hidden.yaml")),!["no-compose","symlink","outside","reserved","other","keychain","disabled","different","forged"].includes(kind),kind);
  return result;
 });
}
for (const variant of ["list","choose","plain","json","changed","overwrite","modified","missing","recorded","recorded-missing","was-absent","recorded-mode","mode-edit","busy","git","late-link","blocked","subdir","lost-blobs","damaged","repair","overkey","afterless","dup","bad-version","bad-size","bad-mode","bad-hash","bad-private","bad-path","id","unsafe","symlink","control","repeat","abandoned","interrupted","committed","late-delete","multiple","link-back"]){
 pair("rollback "+variant,(exec,c)=>{
  const {config,home}=c;
  write(config,fixture,0o640);
  const {base,path,doc}=snapshot(exec,c);
  const first=doc.entries[0],blob=base+"/blobs/"+first.before.sha256;
  const opts=variant==="plain"||variant==="control"?[]:["--json"];
  const args=["rollback","--rollback-manifest",path,...opts];
  const overwrite=()=>args.push("--overwrite");
  const change=()=>write(config,"next\n",0o644);
  const record=()=>{first.after=state(config);json(path,doc)};
  const aside=()=>{
   dir(base+"/displaced");
   const dest=base+"/displaced/"+hash(config).slice(0,16)+"-20261201T123456.789Z-abcd1245-hack.config.json";
   renameSync(config,dest);
   return dest;
  };
  switch(variant){
   case "list":case "choose":return invoke(exec,c,["rollback",...variant==="list"?["--json"]:[]]);
   case "modified":change();record();write(config,"newer");break;
   case "missing":unlinkSync(config);break;
   case "changed":change();break;
   case "overwrite":change();overwrite();break;
   case "recorded":change();record();break;
   case "recorded-missing":unlinkSync(config);record();break;
   case "was-absent":write(c.reg,"new");doc.entries[1].after=state(c.reg);json(path,doc);break;
   case "recorded-mode":chmodSync(config,0o600);record();break;
   case "mode-edit":change();record();chmodSync(config,0o600);break;
   case "busy":change();record();write(base+"/apply.lock",process.pid+"\n");break;
   case "git":change();record();c.env.GIT_DIR="marker";break;
   case "late-link":unlinkSync(config);symlinkSync(c.reg,config);overwrite();break;
   case "blocked":change();record();write(base+"/staging","occupied");break;
   case "subdir":change();record();dir(base+"/displaced");chmodSync(base+"/displaced",0o755);break;
   case "lost-blobs":renameSync(base+"/blobs",base+"/old");break;
   case "damaged":write(blob,"damaged");change();record();break;
   case "repair":change();record();unlinkSync(blob);break;
   case "overkey":change();aside();overwrite();break;
   case "afterless":delete first.after;json(path,doc);break;
   case "dup":doc.entries.push(first);json(path,doc);break;
   case "bad-version":doc.version=2;json(path,doc);break;
   case "bad-size":first.before.size=-1;json(path,doc);break;
   case "bad-mode":first.before.mode=4096;json(path,doc);break;
   case "bad-hash":first.before.sha256="0";json(path,doc);break;
   case "bad-private":chmodSync(blob,0o644);change();record();break;
   case "bad-path":first.path=home+"/./hack.config.json";json(path,doc);break;
   case "id":doc.id="different";json(path,doc);break;
   case "unsafe":chmodSync(path,0o644);break;
   case "symlink":renameSync(path,path+".old");symlinkSync(path+".old",path);break;
   case "control":first.label="line\n\u001b[31mdemo";change();record();break;
   case "repeat":change();record();assert.equal(invoke(exec,c,args).code,0);break;
   case "abandoned":change();aside();break;
   case "interrupted":change();record();aside();break;
   case "committed":change();record();aside();write(config,fixture,0o640);break;
   case "late-delete":change();record();assert.equal(invoke(exec,c,args).code,0);unlinkSync(config);break;
   case "multiple":change();record();write(aside().replace("123456","123455"),"older");break;
   case "link-back":unlinkSync(config);dir(config);overwrite();break;
  }
  const result=invoke(exec,c,args);
  if(["recorded","recorded-mode","recorded-missing","overwrite","overkey","interrupted","committed","multiple","was-absent","repeat"].includes(variant)){
   assert.equal(result.code,0,variant);
   assert.deepEqual(readFileSync(config),fixture);
   assert.equal(mode(config),0o640);
   assert(!existsSync(c.reg));
  }
  if(["late-delete","abandoned"].includes(variant)){
   assert.equal(result.code,1);
   assert(!existsSync(config));
  }
  if(variant==="busy")assert.equal(result.body.data.status,"busy");
  if(variant==="modified")assert.equal(read(config),"newer");
  return result;
 });
}
console.log("snapshot and rollback comparisons",count);
for(const [n,source,dest] of [["forward",ref,rust],["reverse",rust,ref]]){
 const c=init(n);c.populate();
 const {path,doc}=snapshot(source,c);
 const file=c.p+"/.env.qa",created=c.p+"/hack.env.local.yaml",missing=c.w+"/.env";
 const before=lstatSync(file);
 write(file,"changed",0o600);write(created,raw);unlinkSync(missing);
 const current=lstatSync(file);
 const open=openSync(file,"a");
 for(const e of doc.entries)e.after=state(e.path);
 json(path,doc);
 const args=["rollback","--rollback-manifest",path,"--json"];
 const result=invoke(dest,c,args);
 assert.equal(result.code,0,n);
 const row=f=>result.body.data.results.find(e=>e.path===f);
 assert.equal(row(file).status,"restored");
 assert.equal(row(created).status,"moved-aside");
 assert.equal(row(missing).status,"restored");
 assert.deepEqual(readFileSync(file),fixture);
 assert.equal(mode(file),before.mode&0o777);
 assert.equal(read(missing),"other\n");
 assert(!existsSync(created));
 assert.equal(read(row(created).kept_as),raw);
 const kept=row(file).kept_as;
 assert.equal(lstatSync(kept).ino,current.ino);
 writeSync(open,"-late");closeSync(open);
 assert.equal(read(kept),"changed-late");
 assert.deepEqual(readFileSync(file),fixture);
 assert(invoke(source,c,args).body.data.results.every(r=>r.status==="already-restored"));
 assert.deepEqual(readdirSync(c.p).sort(),[".env",".env.prod-local",".env.qa",".env.state","hack.config.json","hack.env.custom.yaml"].sort());
 console.log(n,"cross-restore and open-writer preservation passed");
}

CHECK
/opt/bun --no-install /tmp/check.mjs
PEER