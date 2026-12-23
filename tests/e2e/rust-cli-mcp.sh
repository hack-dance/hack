#!/usr/bin/env bash
# Exercise MCP over real pipes inside an offline guest. No host SDK or daemon.
# Never capture host process state or contact a host daemon.
set -euo pipefail
if [[ $# != 3 || ! -x $1 || ! -f $1 || ! -f $3 || ! -x $3 ]]; then
  echo "Usage: bash tests/e2e/rust-cli-mcp.sh RUST_CLI LOCAL_IMAGE REFERENCE_CLI" >&2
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

export HACK_DAEMON_AUTOSTART_DISABLE=1 HACK_DISABLE_KEYCHAIN=1
export HACK_GLOBAL_CONFIG_PATH=/tmp/registry/config.json
mkdir -p "$HACK_HOME" /tmp/registry /tmp/app/.hack /tmp/app/service /tmp/app/worktree/.hack /tmp/outside
printf 'services:\n  api:\n    image: scratch\n' >/tmp/app/.hack/docker-compose.yml
echo '{"name":"demo"}' >/tmp/app/.hack/hack.config.json
touch /tmp/app/worktree/.hack/docker-compose.yml
cat >/tmp/backend <<'MOCK'
#!/opt/bun
import { appendFileSync, writeFileSync } from "node:fs";
const argv=process.argv.slice(2);
if(process.env.HACK_ORIGIN!=="agent" || process.env.HACK_NO_INTERACTIVE!=="1")process.exit(79);
const det=argv.includes("--detach") && argv[0]!=="up";
if(det && !/^mcp:[0-9a-f-]{36}$/.test(process.env.HACK_COMMAND_CALLER??""))process.exit(80);
appendFileSync("/tmp/invocations",JSON.stringify(argv)+"\n");
function emit(x){console.log(JSON.stringify(x));}
if(argv.includes("slow")){
   process.on("SIGTERM",()=>process.exit(0));
   const child=Bun.spawn(["/bin/sh","-c","trap '' TERM; echo $$ >/tmp/grandchild; while :; do sleep 1; done"],{stdout:"inherit",stderr:"inherit"});
   writeFileSync("/tmp/leader",String(process.pid));
   await child.exited;
}else if(argv[0]==="env"){
  console.error("NEVER_RELAY");
  if(argv.includes("FAIL"))process.exit(31);
  emit({format:"compose",environment:"dev",key:"FOO",value:"NEVER_RELAY",secret:true,available:true,
    delivered_to:["api",42],precedence:["overlay"],vars:[{key:"FOO",value:"NEVER_RELAY",source:"keychain",required:true,services:["api"]},{key:"!ignored",value:"NEVER_RELAY"}],
    missing_required:["FOO","bad-key"],scopes:["api"],env_selection:{effective:"stage"}});
}else if(argv[0]==="logs"){
    if(argv.includes("--query=watch"))process.on("SIGTERM",()=>process.exit(0));
    emit({type:"meta"});
    if(argv.includes("--query=error"))emit({type:"error",message:"failure"});
    for(const n of [1,2,3])emit({type:"log",message:"entry "+n});
    emit({type:"end",reason:"closed"});
    if(argv.includes("--query=watch"))await Bun.sleep(8000);
}else if(argv[0]==="project"){
    emit({ok:false,error:{code:"E_USAGE",message:"selector",extra:"NEVER_RELAY"}});
}else if(argv[0]==="projects"){
    emit({runtime_ok:true,projects:[{name:"Demo",runtime:{services:[{service:"web",containers:[{state:"running"},{}]}]},branch_runtime:[{branch:"feature",runtime:{project:"demo-1"}}]}]});
}else if(det){emit({ok:true,data:{reused:false}});}
else if(argv[0]==="commands"&&argv[1]==="read"){emit({type:"output",n:1});emit({type:"read.end",offset:22});}
else if(argv[0]==="commands"&&argv[1]==="cancel"){emit({ok:false,error:{code:"E_USAGE",message:"command gone"}});process.exit(1);}
else if(argv[0]==="commands"){emit({ok:true,data:{state:"running"}});}
else if(argv.includes("big")){process.stdout.write("🌐".repeat(2097153));}
else{emit({argv});}
MOCK
chmod 700 /tmp/backend
cat > /tmp/check.mjs <<'CHECK'
import {existsSync,readFileSync,statSync,writeFileSync,unlinkSync} from "node:fs";
import {createHash} from "node:crypto";
import assert from "node:assert/strict";
const read=p=>readFileSync(p,"utf8");
const inv="/tmp/invocations", audit=process.env.HACK_HOME+"/mcp-audit.log";
const count=f=>existsSync(f)?read(f).trim().split("\n").length:0;
const registry="/tmp/registry/projects.json";
function registration(name,root,id=name){return {id,name,repoRoot:root,projectDir:root+"/.hack",projectDirName:".hack",createdAt:"2026-01-01T00:00:00.000Z"}}
const demo=registration("Demo","/tmp/app");
const nested=registration("Child","/tmp/app/worktree");
function register(...projects){writeFileSync(registry,JSON.stringify({version:1,projects}));}
register(demo,nested);
const pause=ms=>new Promise(r=>setTimeout(r,ms));
async function until(predicate){
  for(let i=0;i<400;i++){if(predicate())return;await pause(10);}
  throw Error("deadline");
}
const running=new Set();
function client(cli,override=true){
 const proc=Bun.spawn([cli,"--no-interactive","mcp","serve"],{
   stdin:"pipe",stdout:"pipe",stderr:"inherit",
   env:{...process.env,...(override?{HACK_MCP_COMMAND:"/tmp/backend"}:{})}
 });
 const pending=new Map();
 let last=0,buffer="";
 const reader=(async()=>{
   const decoder=new TextDecoder();
   for await(const bytes of proc.stdout){
      buffer+=decoder.decode(bytes,{stream:true});
      for(;;){
          const newline=buffer.indexOf("\n");if(newline<0)break;
          const frame=JSON.parse(buffer.slice(0,newline));buffer=buffer.slice(newline+1);
          assert.equal(frame.jsonrpc,"2.0");
          if(frame.id===undefined)continue;
          const cb=pending.get(frame.id);
          if(!cb)throw Error("unknown or duplicate response");
          pending.delete(frame.id);cb(frame);
      }
   }
 })();
 running.add(proc);
 function send(msg){proc.stdin.write(JSON.stringify({jsonrpc:"2.0",...msg})+"\n");proc.stdin.flush();}
 function start(method,params){
   const id=++last;
   const reply=new Promise(resolve=>pending.set(id,resolve));
   send({method,params,id});return {id,reply};
 }
 return {
   send,start,ask:(method,params)=>start(method,params).reply,
   async close(){
     proc.stdin.end();
     await until(()=>proc.exitCode!==null);
     await reader;running.delete(proc);assert.equal(await proc.exited,0);assert.equal(buffer,"");
   },
 };
}
const params={protocolVersion:"2025-11-25",capabilities:{},clientInfo:{name:"cli-fixture",version:"1"}};
const pair=[client("/opt/ref/hack"),client("/opt/rust/hack")];
function normalize(frame){
   if(frame.error)return {error:frame.error};
   const body=frame.result;
   if(body.structuredContent){
     assert.deepEqual(JSON.parse(body.content[0].text),body.structuredContent);
     if(body.structuredContent.data?.duration_ms!==undefined)delete body.structuredContent.data.duration_ms;
     delete body.content;
   }
   return body;
}
let checks=0;
async function compare(method,params,label=method){
   const a=normalize(await pair[0].ask(method,params));
   const b=normalize(await pair[1].ask(method,params));
   if(!Bun.deepEquals(a,b)){
     const x=JSON.stringify(a),y=JSON.stringify(b);
     console.error("difference",label,x.length,y.length);
     if(Math.max(x.length,y.length)<1500)console.error(x,y);
     else for(const key of Object.keys(a))if(!Bun.deepEquals(a[key],b[key]))console.error("different",key);
     throw Error(label);
   }
   checks++;
   return b;
}
const project="hack.project.";
const id="cmd_"+"a".repeat(26);
const byName={projectName:"Demo"};
const scope={...byName,branch:"feature/topic",profiles:["dev","tools"]};
const cmd=["echo","two words","--version","--branch","other"];
const exec={service:"api",workdir:"/app root",cmd,timeoutMs:1000};
const bg={...byName,...exec,operation:"exec",requestKey:"run:1",cmd:["echo","mockarg-0234"],stallAfterMs:0,capture:"metadata"};
const control={...byName,commandId:id};
async function call(tool,args={},reason=null){
 const name=tool.startsWith("hack.")?tool:project+tool;
 const before=count(inv),audited=count(audit);
 const body=await compare("tools/call",{name,arguments:args},tool+" "+(reason||""));
 const p=body.structuredContent;
 if(reason){
   assert.equal(p.spawned,false);assert.equal(p.error.reason,reason);assert.equal(count(inv),before);assert.equal(count(audit),audited);
 }else{
   assert.equal(count(inv),before+2,tool);
   assert.equal(count(audit),audited+(["command.inspect","command.read"].includes(tool)?0:2));
   if(tool!=="command.cancel"&&args.key!=="FAIL"&&args.query!=="error")assert.equal(p.ok,true,tool);
 }
 if(tool.startsWith("env.")||tool==="target"||tool.startsWith("task."))assert(!JSON.stringify(p).includes("NEVER_RELAY"));
 return p;
}
try{
  const init=await compare("initialize",params);
  assert.equal(init.protocolVersion,params.protocolVersion);
  for(const c of pair)c.send({method:"notifications/initialized"});
  await compare("ping",{});
  const tools=(await compare("tools/list",{})).tools;
  assert.equal(tools.length,22);
  await compare("prompts/list",{});
  for(const args of [{},{projectName:"demo"},{mode:"new-project"},{mode:"new-project",projectName:"demo",devHost:"demo.example"},{repoRoot:"/tmp/app"},{repoRoot:"/tmp/missing"}]){
    await compare("prompts/get",{name:"hack-init",arguments:args},"prompt "+Object.keys(args));
  }
  const unknown=await compare("tools/call",{name:"missing-never-echo",arguments:{}});
  assert(unknown.isError&&!JSON.stringify(unknown).includes("missing-never-echo"));
  console.log("catalog, negotiation and prompts",checks);
  await call("exec",{...scope,service:"--bad",cmd:[],timeoutMs:0,unknown:"NEVER_RELAY"},"invalid_arguments");
  await call("exec",{...exec},"no_project_context");
  await call("status",{projectName:"Demo",path:"/tmp/app"},"conflicting_project_selection");
  await call("down",{projectName:"!!!"},"invalid_project_name");
  await call("up",{projectName:"invalid"},"project_not_found");
  await call("restart",{path:"/tmp/absent"},"path_not_found");
  await call("run",{path:"/tmp/outside",service:"api"},"path_not_registered");
  await call("init",byName,"init_path_required");
  register(demo,nested,registration("Demo","/tmp/outside","second"));
  await call("status",byName,"ambiguous_project");
  register(demo,nested);
  await call("hack.projects.list",{filter:"demo",includeGlobal:true,includeUnregistered:true});
  await call("status",scope);
  await call("up",{repoRoot:"/tmp/app/service"});
  await call("down",scope);
  await call("restart",scope);
  await call("run",{...scope,...exec});
  await call("logs.snapshot",{...scope,service:"api",tail:2,services:["api","worker"],since:"now-1h",until:"now",compose:true});
  await call("logs.snapshot",{...byName,query:"error",loki:true});
  await call("logs.tail",{...scope,maxEvents:10,maxMs:1500});
  await call("open",{...byName,target:"api"});
  await call("init",{path:"/tmp/outside",name:"fresh",devHost:"app.example",oauth:true,oauthTld:"example",manual:true,noDiscovery:true});
  await call("exec",{...exec,...scope});
  await call("doctor",{...byName,branch:"topic",fix:true});
  await call("env.explain",{...byName,key:"FOO",env:"dev",service:"api",target:"compose"});
  await call("env.explain",{...byName,key:"FAIL"});
  await call("env.keys",{...byName,showSecrets:true});
  await call("instances",{path:"/tmp/app/service"});
  await call("instances",{path:"/tmp/app/worktree"});
  await call("target",{...byName,path:"/tmp/app",service:"api",expectGeneration:"cfg-v0:"+"6".repeat(32)});
  await call("task.list",{path:"/tmp/app",env:"dev",branch:"topic"});
  await call("task.inspect",{...byName,task:"lint"});
  await call("command.start",bg);
  await call("command.read",{...control,after:"22",waitMs:0,maxBytes:16384});
  await call("command.inspect",control);
  await call("command.cancel",control);
  const records=read(audit).trim().split("\n").map(line=>JSON.parse(line));
  const digest=createHash("sha256").update(JSON.stringify(bg.cmd)).digest("hex");
  assert.equal(records.filter(x=>x.tool.endsWith("command.start")&&x.command.endsWith(digest)).length,2);
  assert(!read(audit).includes("mockarg-0234"));assert.equal(statSync(audit).mode&511,384);
  assert(!existsSync("/tmp/disallowed"));
  console.log("all 22 tools, refusals, selectors and audit",checks);
  const cut=await call("logs.tail",{...scope,query:"watch",maxEvents:1,maxMs:3000});
  assert.equal(cut.data.stop_reason,"max_events");assert.equal(cut.data.count,2);
  assert.deepEqual(cut.data.cutoff,{bound:"events",limit:1});
  // The slow child starts a TERM-resistant descendant holding the pipes.
  // Cancellation must never block an unrelated ping, replay work, or leave
  // either process running on a timeout or on disconnect.
  const slow={name:project+"exec",arguments:{...byName,service:"api",cmd:["slow"],timeoutMs:8000}};
  async function stop(c,mode){
    for(const path of ["/tmp/leader","/tmp/grandchild"])if(existsSync(path))unlinkSync(path);
    const prior=count(inv);
    const started=c.start("tools/call",{...slow,arguments:{...slow.arguments,timeoutMs:mode==="timeout"?600:8000}});
    await until(()=>existsSync("/tmp/grandchild")&&existsSync("/tmp/leader"));
    const child=Number(read("/tmp/grandchild").trim()),leader=Number(read("/tmp/leader").trim());
    assert(child>1&&leader>1);
    if(mode==="cancel"){
      assert.deepEqual((await c.ask("ping",{})).result,{});
      c.send({method:"notifications/cancelled",params:{requestId:started.id}});
    }else if(mode==="timeout"){
      const answer=normalize(await started.reply).structuredContent;
      assert(!answer.ok&&answer.timedOut);
      assert.equal(answer.exitCode,124);assert(answer.stderr.includes("600 ms"));
    }else await c.close();
    await until(()=>!existsSync("/proc/"+leader)&&!existsSync("/proc/"+child));
    assert.equal(count(inv),prior+1);
  }
  for(const c of pair){
    await stop(c,"cancel");
    await stop(c,"timeout");
    await stop(c,"close");
  }
  console.log("log cutoff, cancellation, timeout and EOF swept children once");
  const local=client("/opt/rust/hack");
  await local.ask("initialize",params);
  local.send({method:"notifications/initialized"});
  const big=await local.ask("tools/call",{name:project+"exec",arguments:{...byName,service:"api",cmd:["big"],timeoutMs:30000}});
  assert(Buffer.byteLength(JSON.stringify(big.result))<=9.5*1024*1024);
  assert(!big.result.structuredContent.ok&&big.result.structuredContent.outputTruncated);
  assert(!big.result.structuredContent.stdout.includes("�"));
  assert(big.result.structuredContent.stdout.startsWith("🌐"));
  assert(JSON.parse(big.result.content[0].text).outputTruncated);
  await local.close();
  console.log("UTF-8 capture and encoded reply bounded");
  const installed=client("/opt/rust/hack",false);
  await installed.ask("initialize",params);
  installed.send({method:"notifications/initialized"});
  for(const name of ["target","task.list","env.keys"]){
    const answer=normalize(await installed.ask("tools/call",{name:project+name,arguments:{path:"/tmp/app"}}));
    const result=answer.structuredContent;
    assert(result.ok&&result.data,name+" standalone");
    assert.equal(result.stdout,"");
    if(name==="target")assert.equal(result.data.data.schema,"hack.target.v0");
    if(name==="task.list")assert.equal(result.data.data.schema,"hack.task.list.v0");
    if(name==="env.keys")assert(Array.isArray(result.data.keys));
  }
  const dir="/tmp/app/.hack";
  const config=dir+"/hack.config.json";
  const contract=dir+"/hack.env.json";
  function envCheck(...args){
    const run=cli=>{
      const p=Bun.spawnSync([cli,"env",args[0],"--path=/tmp/app",...args.slice(1)],{env:{...process.env,MOCK_AMBIENT:"ambient-placeholder",MOCK_WIN:"ambient-shadow"}});
      const stdout=p.stdout.toString();
      if(p.exitCode===127||!stdout.trim())throw Error("failed "+cli+" "+args[0]+" "+p.exitCode);
      const body=args.includes("--json")?JSON.parse(stdout):stdout;
      if(!args.includes("--plaintext-values"))assert(!/base-placeholder|overlay-placeholder|ambient-placeholder|ambient-shadow/.test(stdout));
      return {body,exit:p.exitCode,stderr:p.stderr.toString()};
    };
    const ts=run("/opt/ref/hack"),rs=run("/opt/rust/hack");
    if(!Bun.deepEquals(ts,rs)){
       function diff(a,b,path=""){
         if(Bun.deepEquals(a,b))return;
         if(!a||!b||typeof a!=="object"||typeof b!=="object"){
           console.error("different field",path,String(a).length,String(b).length);
           if(typeof a==="string"&&typeof b==="string"&&path===".body"){
             for(let i=0;i<a.length;i++)if(a[i]!==b[i]){console.error("offset",i);break;}
           }
           return;
         }
         for(const k of new Set([...Object.keys(a),...Object.keys(b)]))diff(a[k],b[k],path+"."+k);
       }
       diff(ts,rs);
       throw Error("legacy comparison "+args.join(" "));
    }
    checks++;
    return rs;
  }
  envCheck("list");
  envCheck("list","--json");
  envCheck("explain","MOCK_WIN","--json");
  const plain=[{key:"MOCK_WIN",required:true},{key:"MOCK_AMBIENT"},{key:"MOCK_EMPTY",services:[]},{key:"MOCK_DB",required:true,services:["api"]}];
  function put(vars){writeFileSync(contract,JSON.stringify({version:1,vars}));}
  put(plain);
  writeFileSync(dir+"/.env","MOCK_WIN=base-placeholder\nMOCK_EMPTY=\n");
  writeFileSync(dir+"/.env.dev","MOCK_WIN=overlay-placeholder\n");
  assert.equal(envCheck("list","--env=dev","--json").exit,1);
  assert.equal(envCheck("list","--env=dev","--service=global","--json").exit,0);
  const list=envCheck("list","--env=dev","--plaintext-values","--json").body;
  assert.equal(list.vars[0].value,"overlay-placeholder");
  assert.equal(list.vars[1].resolved_from,"process");
  assert(!("value" in list.vars[1]));
  envCheck("list","--env=dev");
  envCheck("explain","MOCK_WIN","--env=dev");
  envCheck("explain","MOCK_EMPTY","--json");
  envCheck("explain","MOCK_DB","--service=api","--target=compose","--json");
  envCheck("explain","MOCK_DB","--json");
  const names=await installed.ask("tools/call",{name:project+"env.keys",arguments:{path:"/tmp/app",env:"dev",service:"global"}});
  assert(names.result.structuredContent.ok);
  assert(!JSON.stringify(names).includes("placeholder"));
  put([...plain,{key:"MOCK_PRIVATE",source:"keychain"}]);
  writeFileSync(config,JSON.stringify({name:"demo",controlPlane:{secrets:{backend:"encrypted_file"}}}));
  writeFileSync(dir+"/.env.dev","MOCK_WIN=overlay-placeholder\nMOCK_PRIVATE=ignored-synthetic\n");
  const missing=envCheck("list","--env=dev","--plaintext-values","--json").body;
  assert.equal(missing.warnings.length,1);assert(!JSON.stringify(missing).includes("ignored-synthetic"));
  envCheck("list","--env=dev");
  envCheck("explain","MOCK_PRIVATE","--env=dev","--json");
  writeFileSync(config,JSON.stringify({name:"demo",controlPlane:{secrets:{backend:"encrypted_file",storePlaintextInBackend:true}}}));
  envCheck("list","--env=dev","--json");
  envCheck("list","--env=dev");
  console.log("legacy environment reports and metadata projection",checks);
  await installed.close();
  console.log("standalone Rust self-invocation without PATH hack or companion");

}finally{
 for(const proc of running)proc.stdin.end();
}
CHECK
/opt/bun --no-install /tmp/check.mjs
PEER
