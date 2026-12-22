#!/usr/bin/env bash
# Compare existing autostart decisions for authored commands in a disposable home.
# Only synthetic inputs are mounted. There is no access to a Docker socket.
set -euo pipefail
if [[ $# != 3 || ! -x $1 || ! -f $1 || ! -f $3 || ! -x $3 ]]; then
  echo "Usage: bash tests/e2e/rust-cli-native-intent.sh RUST_CLI LOCAL_IMAGE REFERENCE_CLI" >&2
  exit 2
fi

unset DOCKER_HOST DOCKER_CONFIG DOCKER_CONTEXT DOCKER_TLS_VERIFY DOCKER_CERT_PATH
image=$(docker image inspect --format '{{.Id}}' "$2")
[[ "$image" =~ ^sha256:[0-9a-f]{64}$ ]]
passwd_file=$(mktemp)
trap 'rm -f "$passwd_file"' EXIT
printf 'fixture:x:%s:%s:Fixture:/tmp/user:/bin/sh\n' "$(id -u)" "$(id -g)" > "$passwd_file"
docker run --rm --mount "type=bind,src=$passwd_file,dst=/etc/passwd,readonly" --init -i --pull=never --network none --read-only --cap-drop ALL --security-opt no-new-privileges --pids-limit 120 --cpus 2 --user "$(id -u):$(id -g)" --tmpfs "/tmp:exec,rw,nosuid,nodev,size=640m,mode=1777" \
  --mount type=bind,src="$(realpath "$1")",dst=/opt/rust/hack,readonly \
  --mount type=bind,src="$(realpath "$3")",dst=/opt/ref/hack,readonly \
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
import { renameSync } from "node:fs";
const root=process.cwd();
const path=process.env.HACK_HOME+"/projects.json";
const seed={id:"demo",name:"preview",repoRoot:root,projectDir:root+"/.hack",projectDirName:".hack",createdAt:"2026-01-01T00:00:00Z",lastSeenAt:"2026-01-01T00:00:00Z"};
const samples=[
 "up","up --always","up --offline --refresh-images","up --target bad","up --branch side","up --branch QA",
 "down","down --service web","down --recover","down --timeout 25","down --branch side","down --branch QA","restart","restart web"
];
let count=0,bad=0;
const loginCases=["up -d --no-interactive","up -d --no-interactive --path /tmp/user/work","up -d --no-interactive --path /tmp/user/work --branch qa"];
for(const source of ["hack.config.json","hack.project.json"]){
 if(source==="hack.project.json")renameSync(".hack/hack.config.json",".hack/hack.project.json");
 for(const engine of ["native","compose",undefined]){
 const manual=source==="hack.config.json" && engine!==undefined ? samples : [];
 const env={...process.env};
 if(engine!==undefined)env.HACK_RUNTIME_BACKEND=engine;
 for(const line of [...manual,...loginCases]){
  const login=loginCases.includes(line);
  if (engine==="compose" && (/^up($| --branch)/.test(line) || line==="restart")) continue;
  for(const paused of [false,true]){
    let branch=line.includes("--branch")?"qa":null;
    const autostart={branch,paused,lastAttemptBootId:"saved",lastResult:null};
    const responses=[];
    for(const cli of ["/opt/ref/hack","/opt/rust/hack"]){
    await Bun.write(path,JSON.stringify({version:1,projects:[{...seed,autostart}]}));
    const child=Bun.spawn([cli,...line.split(" "),"--json"],{env:login?{...env,HACK_AUTOSTART_LOGIN:"1",HACK_AUTOSTART_PROJECT_ID:"demo"}:env,stdin:"ignore",stdout:"pipe",stderr:"pipe"});
    const [rc,out,err]=await Promise.all([child.exited,child.stdout.text(),child.stderr.text()]);
    const reg=await Bun.file(path).json();
    const next=reg.projects[0].autostart;
    const result=out?JSON.parse(out):{};
    responses.push({rc,result,err,selection:next});
    }
    count++;
    const [ref,rust]=responses;
    if(ref.rc!==1 || !Bun.deepEquals(ref,rust)){
      if(bad<6)console.log("mismatch",engine,line,paused,JSON.stringify([ref,rust]).slice(0,825));
      bad++;
    }
  }
 }
}
}
console.log(count+" paired autostart decisions, "+bad+" mismatches.");
if(bad || count!==84)process.exit(1);
END
/opt/bun --no-install /tmp/m.mjs
PEER
