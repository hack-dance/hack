#!/usr/bin/env bash
# Compare native command selection and preflight in a disposable home.
# Only synthetic inputs are mounted. There is no access to a Docker socket.
set -euo pipefail
if [[ $# != 3 || ! -x $1 || ! -f $1 || ! -f $3 || ! -x $3 ]]; then
  echo "Usage: bash tests/e2e/rust-cli-native-dispatch.sh RUST_CLI LOCAL_IMAGE REFERENCE_CLI" >&2
  exit 2
fi

unset DOCKER_HOST DOCKER_CONFIG DOCKER_CONTEXT DOCKER_TLS_VERIFY DOCKER_CERT_PATH
image=$(docker image inspect --format '{{.Id}}' "$2")
[[ "$image" =~ ^sha256:[0-9a-f]{64}$ ]]
passwd_file=$(mktemp)
trap 'rm -f "$passwd_file"' EXIT
printf 'fixture:x:%s:%s:Fixture:/tmp/user:/bin/sh\n' "$(id -u)" "$(id -g)" > "$passwd_file"
docker run --rm -e HACK_TEST_STANDARD_RELEASE="${HACK_TEST_STANDARD_RELEASE:-}" --mount "type=bind,src=$passwd_file,dst=/etc/passwd,readonly" --init -i --pull=never --network none --read-only --cap-drop ALL --security-opt no-new-privileges --pids-limit 120 --cpus 2 --user "$(id -u):$(id -g)" --tmpfs "/tmp:exec,rw,nosuid,nodev,size=640m,mode=1777" \
  --mount type=bind,src="$(realpath "$1")",dst=/opt/rust/hack,readonly \
  --mount type=bind,src="$(realpath "$3")",dst=/opt/ref/hack,readonly \
  --mount type=bind,src="$(command -v bun)",dst=/opt/bun,readonly \
  -w /tmp -e HOME=/tmp/user -e HACK_HOME=/tmp/user/.hack -e HACK_DAEMON_DISABLE_DOCKER_EVENTS=1 -e HACK_NO_INTERACTIVE=1 -e HACK_HOST_PROBES_DISABLE=1 -e PATH=/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin:/tmp/user/.local/bin:/tmp/user/.bun/bin:/tmp/user/.hack/bin:/tmp/user/.docker/bin -e HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK=1 -e NO_COLOR=1 "$image" timeout 500 /bin/sh -eu <<'PEER'
umask 077
mkdir -p "$HOME" "$HOME/work"
cd "$HOME/work"

mkdir -p "$HOME/bin"
export PATH="$HOME/bin:$PATH" HACK_DAEMON_AUTOSTART_DISABLE=1


# Explicit selections and ordinary builds refuse before reaching an engine.
# A standard install with no selection may first check the daemon identity.
cat > "$HOME/bin/docker" <<'DOCKER'
#!/bin/sh
if test "$#" = 3 && test "$1" = info && test "$2" = --format && test "$3" = '{{.ID}}';then
  echo identity >> /tmp/engine-call
else
  touch /tmp/unexpected
fi
exit 75
DOCKER
chmod 700 "$HOME/bin/docker"

cat >/tmp/cases.mjs <<'END'
import {mkdir,writeFile,rm} from "node:fs/promises";
const cwd=process.cwd(), dir=cwd+"/.hack";
const common=[
 "restart web","restart --env first web","up --always","pull",
 "up --offline --refresh-images","up --target other","down --service web",
 "ps","logs","logs web","logs --profile dev web","ps --profile dev","logs --since 1h web",
 "logs --query clean --since 1h --until 1m web","logs --services web","logs --timestamps web",
 "logs --loki --query sel --services web --since 1h --until 2m --max-line-bytes 500 web",
 "logs --no-follow web","ps --wide","ps --branch feature/work","pull --env dev","pull --profile local",
 "down --env dev --profile web","down --timeout 10","down --recover --service web",
 "down --target local --timeout 20 --prune-caches --yes","down --target other","up --target local web",
 "restart --target local","restart --target wrong web","exec --profile dev --env myenv web -- true",
 "exec --workdir /tmp web -- true","logs --no-follow --tail 10 web",
 "down","down --recover","down --recover --branch foo","exec web -- true",
];
const chosen={
 native:["up","up --offline","up --use dev","up --target local","up --target remote",
   "up web","up --detach","restart","restart --branch feature",
   "run web -- true","run --env dev --profile foo web -- true","logs --pretty web"],
 compose:["up web","up --target local","up --target remote","up --refresh-images"],
};
const doc={schema_version:1,name:"preview",services:{web:{image:"example/web:1"}}};
await mkdir(dir,{recursive:true});
await mkdir(process.env.HACK_HOME,{recursive:true});
const invoke=async(cli,args,engine)=>{
 const child=Bun.spawn([cli,...args],{cwd,env:{...process.env,HACK_RUNTIME_BACKEND:engine},
   stdin:"ignore",stdout:"pipe",stderr:"pipe",timeout:6000});
 const [rc,out,err]=await Promise.all([child.exited,child.stdout.text(),child.stderr.text()]);
 const log=Bun.file("/tmp/engine-call");
 const calls=(await log.exists()) ? await log.text() : "";
 if(calls) await rm("/tmp/engine-call");
 return {rc,out:args.includes("--json")&&out?JSON.parse(out):out,err,calls};
};
let count=0,failed=0,probes=0;
const standard=process.env.HACK_TEST_STANDARD_RELEASE==="1";
for(const file of ["hack.config.json","hack.project.json"]){
 await writeFile(dir+"/"+file,JSON.stringify(doc));
 for(const engine of ["native","compose",""]){
   for(const line of [...common,...chosen[engine||"compose"]]){
     const base=line.split(" ");
     for(const json of ["exec","run"].includes(base[0])?[false]:[true,false]){
       const args=json?[...base,"--json"]:base;
       const want=await invoke("/opt/ref/hack",args,engine);
       const got=await invoke("/opt/rust/hack",args,engine);
       if(got.calls) probes++;
       const expected=standard && !engine && got.calls==="identity\n";
       if(want.rc!==1 || (got.calls && !expected) || !Bun.deepEquals(want,got)){
         failed++;
         if(failed<40) console.log("mismatch",file,engine,...args,"|",got.rc,
              JSON.stringify(got).slice(0,183),JSON.stringify(want).slice(0,183));
       }
       count++;
     }
   }
 }
 await rm(dir+"/"+file);
}
console.log(count+" paired native project refusals, "+failed+" mismatches.");
if(failed || (standard && !probes)) process.exit(1);
console.log(probes+" verified identity refusals.");
END
/opt/bun --no-install /tmp/cases.mjs
test ! -e /tmp/engine-call
test ! -e /tmp/unexpected
PEER
