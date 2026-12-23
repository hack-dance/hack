#!/usr/bin/env bash
# Compare installed update and repairs with GitHub unreachable and no companion.
# Only synthetic inputs are mounted. There is no access to a Docker socket.
set -euo pipefail
if [[ $# != 3 || ! -x $1 || ! -f $1 || ! -f $3 || ! -x $3 ]]; then
  echo "Usage: bash tests/e2e/rust-cli-update.sh RUST_CLI LOCAL_IMAGE REFERENCE_CLI" >&2
  exit 2
fi

unset DOCKER_HOST DOCKER_CONFIG DOCKER_CONTEXT DOCKER_TLS_VERIFY DOCKER_CERT_PATH
image=$(docker image inspect --format '{{.Id}}' "$2")
[[ "$image" =~ ^sha256:[0-9a-f]{64}$ ]]
passwd_file=$(mktemp)
trap 'rm -f "$passwd_file"' EXIT
printf 'fixture:x:%s:%s:Fixture:/tmp/user:/bin/sh\n' "$(id -u)" "$(id -g)" > "$passwd_file"
docker run --rm --mount "type=bind,src=$passwd_file,dst=/etc/passwd,readonly" --init -i --pull=never --network none --read-only --cap-drop ALL --security-opt no-new-privileges --pids-limit 120 --cpus 2 --user "$(id -u):$(id -g)" --tmpfs "/tmp:exec,rw,nosuid,nodev,size=768m,mode=1777" \
  --mount type=bind,src="$(realpath "$1")",dst=/opt/rust/hack,readonly \
  --mount type=bind,src="$(realpath "$3")",dst=/opt/ref/hack,readonly \
  --mount type=bind,src="$(command -v bun)",dst=/opt/bun,readonly \
  -w /tmp -e HOME=/tmp/user -e HACK_HOME=/tmp/user/.hack -e HACK_DAEMON_DISABLE_DOCKER_EVENTS=1 -e HACK_NO_INTERACTIVE=1 -e HACK_HOST_PROBES_DISABLE=1 -e PATH=/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin:/tmp/user/.local/bin:/tmp/user/.bun/bin:/tmp/user/.hack/bin:/tmp/user/.docker/bin -e HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK=1 -e NO_COLOR=1 "$image" timeout 500 /bin/sh -eu <<'PEER'
umask 077
mkdir -p "$HOME" "$HOME/work"
cd "$HOME/work"

mkdir -p "$HOME/bin"
export PATH="$HOME/bin:$PATH" HACK_DAEMON_AUTOSTART_DISABLE=1


cat >/tmp/check.mjs <<'CHECK'

import {existsSync,writeFileSync,mkdirSync,chmodSync,copyFileSync,unlinkSync,statSync,symlinkSync,readlinkSync} from "node:fs";
import {strict as assert} from "node:assert";
import {spawnSync} from "node:child_process";
const root=process.cwd()+"/installation path";
mkdirSync(root,{mode:0o700});
const decoy=root+"/hack-cli-compat",trace=root+"/attempts";
const exec=(tool,args,extra={})=>{
 const result=spawnSync(tool,["update",...args],{env:{...process.env,HACK_CLI_UPDATE_ENTRY:"../../wrong",...extra},encoding:"utf8",timeout:15000});
 assert(!result.error&&!result.signal);
 let stdout=result.stdout.replaceAll(root,"__root");
 if(args.includes("--json")&&stdout.trim())stdout=JSON.parse(stdout);
 return {code:result.status,err:result.stderr.replaceAll(root,"__root"),stdout};
};
let count=0;
const run=(src,name,mode,env,args)=>{
 const dir=root+(name==="brew"?"/opt/homebrew/Cellar/hack/current/bin":"");
 mkdirSync(dir,{recursive:true});
 const target=dir+"/"+(name==="brew"?"hack":name);
 copyFileSync(src,target);
 chmodSync(target,mode);
 const before=statSync(target);
 try{
  const results=args.map(words=>exec(target,words,env));
  assert.equal(statSync(target).ino,before.ino);
  assert.equal(statSync(target).mtimeMs,before.mtimeMs);
  return results
 }finally{unlinkSync(target)}
};
const compare=(name,mode,env,args)=>{
 const before=run("/opt/ref/hack",name,mode,env,args);
 writeFileSync(decoy,"#!/bin/sh\necho hit > '"+trace+"'\nexit 79\n",{mode:0o700});
 const after=run("/opt/rust/hack",name,mode,env,args);
 assert(!existsSync(trace),"compatibility transfer");
 unlinkSync(decoy);
 for(let i=0;i<args.length;i++){
    try{assert.deepEqual(after[i],before[i]);count++}
    catch{console.log("difference",name,args[i])}
    if(args[i].length===3&&args[i].includes("--observe")){
       assert.equal(after[i].code,0);
       let d=after[i].stdout.data;
       assert.equal(d.reason,"network-unavailable");assert.equal(d.available,null);assert.equal(d.latest,null);assert.equal(d.upgrade_command,null);
    }else{assert.equal(after[i].code,1)}
 }
};
const check=["--check","--json"],observe=[...check,"--observe"];
const regular=[check,observe,["--observe"],["--observe","--json"],[...observe,"--repair"],[...observe,"--yes"],[...observe,"--tag","5.0.0"],[...check,"--repair"],[...check,"--tag","v4.3.1"],["--check"],["--json"],["--json","--yes","--repair"],["--json","--tag","v4.3.1","--yes"],["--repair"]];
for(const name of ["hack","hack-real"])compare(name,0o700,{},regular);
for(const name of ["hack-cli","renamed","brew"])compare(name,0o700,{},[check,observe,[...check,"--repair"]]);
compare("hack",0o700,{HACK_CANDIDATE_ENTRYPOINT:"hack-next"},[check,observe]);
compare("hack",0o500,{},[check,observe]);
console.log("offline checks",count);assert.equal(count,41);

// Local-bin points into the archive. Only the Rust entry can publish this pair.
const archive=root+"/archive",rust=archive+"/hack-rust",peer=archive+"/hack";
const link=root+"/hack";
mkdirSync(archive);
copyFileSync("/opt/rust/hack",rust);
chmodSync(rust,0o700);
symlinkSync(rust,link);
assert.match(exec(link,check).stdout.error,/renamed executable/);
const sums=["hack-rust","hack","hack-lifecycle-supervisor","hack-config-compiler"]
  .map(name=>"0".repeat(64)+"  "+name+"\n").join("");
writeFileSync(archive+"/SHA256SUMS",sums);
copyFileSync("/opt/ref/hack",peer);
chmodSync(peer,0o700);
for(const args of [check,[...check,"--repair"]]){
  assert.match(exec(link,args).stdout.error,/Network unavailable/);
  assert.match(exec(peer,args).stdout.error,/hack-rust entry point/);
}
unlinkSync(rust);
assert.match(exec(peer,["--json","--repair","--yes"]).stdout.error,/hack-rust entry point/);
assert(!existsSync(rust));
copyFileSync("/opt/rust/hack",rust);
chmodSync(rust,0o700);
unlinkSync(peer);
const invalid=exec(link,[...check,"--repair"],{HACK_ASSETS_DIR:"bad\npath"});
assert.equal(invalid.code,1);
assert.match(invalid.stdout.error,/HACK_ASSETS_DIR/);
assert.match(exec(link,[...check,"--repair"]).stdout.error,/Network unavailable/);
assert.equal(readlinkSync(link),rust);
assert(!existsSync(archive+"/hack-cli-compat"));
console.log("archive checks and repair reached release lookup offline");

CHECK
/opt/bun --no-install /tmp/check.mjs
PEER
