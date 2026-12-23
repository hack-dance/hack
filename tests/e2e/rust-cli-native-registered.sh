#!/usr/bin/env bash
# Compare registry selection and autostart decisions from outside the project in a disposable home.
# Only synthetic inputs are mounted. There is no access to a Docker socket.
set -euo pipefail
if [[ $# != 3 || ! -x $1 || ! -f $1 || ! -f $3 || ! -x $3 ]]; then
  echo "Usage: bash tests/e2e/rust-cli-native-registered.sh RUST_CLI LOCAL_IMAGE REFERENCE_CLI" >&2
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
const root = process.cwd();
const path = process.env.HACK_HOME + "/projects.json";
const seed = {
  id:"demo", name:"preview", repoRoot:root, projectDir:root+"/.hack",
  projectDirName:".hack", createdAt:"2026-01-01T00:00:00Z", lastSeenAt:"2026-01-01T00:00:00Z"
};
const cases = [
  "up","up --branch qa","up web","up --always","restart","restart web",
  "down","down --branch qa","down --service web","down --recover","ps","ps --branch qa",
  "logs","logs --pretty","logs --follow","exec web -- true","run web -- true","pull"
];
let count = 0, bad = 0;
for (const engine of ["compose","native"]) {
  for (const line of cases) {
    // The successful Compose paths need an actual engine. Its data is absent here.
    if (engine === "compose" && ["up","up --branch qa","restart","run web -- true"].includes(line)) continue;
    const [op,...rest] = line.split(" ");
    for (const mode of ["registered","alias","missing","missing-alias","conflict","duplicate","same-id","incomplete"]) {
      if ((mode === "duplicate" || mode === "same-id") && line !== "ps") continue;
      if (mode === "incomplete" && op!=="ps") continue;
      if (mode === "conflict" && !["down","logs","ps","exec","run","restart","pull"].includes(op)) continue;
      const selector = mode === "missing-alias" ? "NOT_HERE" : mode === "missing" ? "absent" : mode === "alias" ? "PreVIEW" : "preview";
      const autostart = {branch:line.includes("--branch")?"qa":null,paused:op==="up",lastAttemptBootId:"saved",lastResult:null};
      const projects = [{...seed,autostart}];
      if (mode === "incomplete") delete projects[0].projectDir;
      if (mode === "duplicate") projects.push({...seed,id:"other"});
      if (mode === "same-id") projects.push({...seed,name:"other"});
      for (const json of [true,false]) {
        const replies = [];
        for (const cli of ["/opt/ref/hack","/opt/rust/hack"]) {
          await Bun.write(path, JSON.stringify({version:1,projects}));
          const argv = [cli,op,"--project",selector,...(mode==="conflict"?["--path",root]:[]),...(json?["--json"]:[]),...rest];
          const child = Bun.spawn(argv,{
            cwd:"/tmp", env:{...process.env,HACK_RUNTIME_BACKEND:engine},
            stdin:"ignore", stdout:"pipe", stderr:"pipe"
          });
          const [rc,out,err] = await Promise.all([child.exited,child.stdout.text(),child.stderr.text()]);
          const saved = await Bun.file(path).json();
          replies.push({rc,result:json&&out?JSON.parse(out):out,err,saved});
        }
        count++;
        const [a,b] = replies;
        // The TS error also prints the Bun bundle stack. Check the first line
        // and require Rust to emit only that line for the same ambiguity.
        if (!json && (mode==="duplicate" || mode==="same-id")) {
          if (!a.err.includes("\nERROR: Error: Ambiguous project")) throw new Error("Reference stack changed");
          a.err = a.err.split("\n")[0]+"\n";
        }
        // Native down in the reference writes a pause even after rejecting
        // both selectors. Rust must preserve the untouched registry instead.
        if (engine==="native" && mode==="conflict" && op==="down" && !line.includes("--service")) {
          const current = a.saved.projects[0].autostart;
          if (!current.paused || b.saved.projects[0].autostart.paused) throw new Error("Unexpected marker change");
          current.paused = false;
        }
        if (a.rc!==1 || !Bun.deepEquals(a,b)) {
          bad++;
          console.error("Mismatch",engine,line,mode,json,a.rc,b.rc,a.result?.error?.code,b.result?.error?.code);
        }
      }
    }
  }
}
console.log(count+" registered-project comparisons, "+bad+" mismatches.");
if(bad)process.exit(1);
END
/opt/bun --no-install /tmp/m.mjs
PEER
