#!/usr/bin/env bash
# Exercise both writers against one store with a scripted Docker CLI.
# Only synthetic inputs are mounted. There is no access to a Docker socket.
set -euo pipefail
if [[ $# != 3 || ! -x $1 || ! -f $1 || ! -f $3 || ! -x $3 ]]; then
  echo "Usage: bash tests/e2e/rust-cli-native-start.sh RUST_CLI LOCAL_IMAGE REFERENCE_CLI" >&2
  exit 2
fi

test -x "$(dirname "$(realpath "$3")")/hack-config-compiler"
unset DOCKER_HOST DOCKER_CONFIG DOCKER_CONTEXT DOCKER_TLS_VERIFY DOCKER_CERT_PATH
image=$(docker image inspect --format '{{.Id}}' "$2")
[[ "$image" =~ ^sha256:[0-9a-f]{64}$ ]]
passwd_file=$(mktemp)
trap 'rm -f "$passwd_file"' EXIT
printf 'fixture:x:%s:%s:Fixture:/tmp/user:/bin/sh\n' "$(id -u)" "$(id -g)" > "$passwd_file"
trial() {
  local standard=$1
  shift
  docker run --rm -e STANDARD="$standard" --mount "type=bind,src=$passwd_file,dst=/etc/passwd,readonly" --init -i --pull=never --network none --read-only --cap-drop ALL --security-opt no-new-privileges --pids-limit 120 --cpus 2 --user "$(id -u):$(id -g)" --tmpfs "/tmp:exec,rw,nosuid,nodev,size=640m,mode=1777" \
    --mount type=bind,src="$(realpath "$1")",dst=/opt/rust/hack,readonly \
    --mount type=bind,src="$(realpath "$3")",dst=/opt/ref/hack,readonly \
    --mount type=bind,src="$(dirname "$(realpath "$3")")/hack-config-compiler",dst=/opt/ref/hack-config-compiler,readonly \
    --mount type=bind,src="$(dirname "$(realpath "$3")")/hack-config-compiler",dst=/opt/rust/hack-config-compiler,readonly \
    --mount type=bind,src="$(realpath "$(dirname "$0")/fixtures/rust-cli-native-hooks.mjs")",dst=/opt/hooks.mjs,readonly \
    --mount type=bind,src="$(realpath "$(dirname "$0")/fixtures/rust-cli-native-selection.mjs")",dst=/opt/selection.mjs,readonly \
    --mount type=bind,src="$(command -v bun)",dst=/opt/bun,readonly \
    -w /tmp -e HOME=/tmp/user -e HACK_HOME=/tmp/user/.hack -e HACK_DAEMON_DISABLE_DOCKER_EVENTS=1 -e HACK_NO_INTERACTIVE=1 -e HACK_HOST_PROBES_DISABLE=1 -e PATH=/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin:/tmp/user/.local/bin:/tmp/user/.bun/bin:/tmp/user/.hack/bin:/tmp/user/.docker/bin -e HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK=1 -e NO_COLOR=1 "$image" timeout 680 /bin/sh -eu <<'PEER'
umask 077
mkdir -p "$HOME" "$HOME/work"
cd "$HOME/work"

mkdir -p "$HOME/bin"
export PATH="$HOME/bin:$PATH" HACK_DAEMON_AUTOSTART_DISABLE=1


mkdir -p "$HACK_HOME" .hack
echo '{"schema_version":1,"name":"preview","profiles":["dev"],"services":{"web":{"image":"example/web:1","pull_policy":"never","command":{"exec":["/bin/sh","-c","echo saved-ready; exec /bin/sleep 10000"]},"init":true,"environment":{"LITERAL":{"literal":"vend-$DOLLAR"}},"profiles":["dev"]}}}' >.hack/hack.config.json
/opt/rust/hack env overlay add qa --json >/tmp/status || { echo overlay-failed;exit 13; }
printf '%s\n' 'example-variable'|/opt/rust/hack env set --service web --env qa --local --value-stdin FRONT >/tmp/status || { echo set-failed;exit 14; }
cat >"$HOME/bin/docker" <<'DOCKER'
#!/bin/sh
set -eu
if [ "$1" = image ] && [ "$2" = ls ];then
  echo "image ls" >>/tmp/actions
  if [ -f /tmp/owned ];then
    if [ "$(cat /tmp/mode)" = bchanged ] && [ "$(grep -c '^image ls' /tmp/actions)" = 2 ];then
      sed -i 's/aaaa/bbbb/' /tmp/owned /tmp/image-id
    fi
    cat /tmp/image-id
    if [ "$(cat /tmp/mode)" = bdup ];then cat /tmp/image-id;fi
  fi
  exit 0
fi
if [ "$1" = image ] && [ "$2" = inspect ];then
  echo "image inspect" >>/tmp/actions
  test -f /tmp/owned || exit 1
  cat /tmp/owned
  exit 0
fi
if [ "$1" = buildx ] && [ "$2" = build ];then
  echo "build" >>/tmp/actions
  exec /opt/bun /tmp/build.mjs "$@"
fi
if [ "$*" = "info --format {{.ID}}" ];then
  echo selection-info >>/tmp/actions
  case "$(cat /tmp/mode)" in
    absent) exit 1 ;;
    noisy) echo warn >&2 ;;
    invalid) echo null; exit 0 ;;
  esac
  echo fixture-engine
  exit 0
fi
if [ "$*" = "compose version --short" ]; then
  echo selection-version >>/tmp/actions
  case "$(cat /tmp/mode)" in
    legacy) echo v1.29.2 ;;
    noise) echo v2.8.1; echo noisy >&2 ;;
    *) echo v2.29.8-desktop.1 ;;
  esac
  exit 0
fi
if [ "$1" = info ];then
  echo info >> /tmp/actions
  if [ -f /tmp/different ];then echo '"other-engine"';else echo '"fixture-engine"';fi
  exit 0
fi
if [ "$1" = compose ];then
  for key in "$@";do case "$key" in
    run) echo "compose run" >>/tmp/actions
      rm -f /tmp/stopped
      if [ "$(cat /tmp/mode)" = wait ]; then exec sleep 45;fi
      /opt/bun /tmp/up.mjs "$@";exit 0;;
    logs)
      echo "compose logs" >>/tmp/actions
      case "$(cat /tmp/mode)" in
        tui) echo "web-1 | dashboard-online";exec sleep 40;;
        eof) echo "web-1 | hello"; exit 0;;
        error) exit 7;;
        intcode) exit 130;;
        signal) kill -INT $$;exit 131;;
        follow|double|pty|replace|edited) exec sleep 25;;
      esac
      exit 99;;
    up) echo "compose up" >>/tmp/actions
      mode=$(cat /tmp/mode)
      case "$mode" in
        fail) exit 17;;
        wait) exec sleep 45;;
        old) exit 0;;
        edit) printf '\n' >>.hack/hack.config.json;;
        switch) : >/tmp/different;;
      esac
      rm -f /tmp/stopped
      /opt/bun /tmp/up.mjs "$@";exit 0;;
    down) echo "compose down" >>/tmp/actions;if [ "$(cat /tmp/mode)" = double ]; then exec sleep 25;fi;: >/tmp/stopped;exit 0;;
  esac;done
  exit 92
fi
if [ "$1 $2" = "container rm" ];then
  echo "container rm" >>/tmp/actions
  [ "$#" = 3 ] && [ "$3" = "$(cat /tmp/one)" ] || exit 99
  case "$(cat /tmp/mode)" in
    rm-error) exit 1;;
    remains) exit 0;;
  esac
  : >/tmp/container-ls
  : >/tmp/container-inspect
  cp /tmp/empty-net /tmp/network-inspect
  exit 0
fi
case "$1" in
  container|network|volume)
   case "$2" in ls|inspect)
     mode=$(cat /tmp/mode)
     if [ "$1 $2" = "container ls" ];then
       case "$mode" in
         late-[1-6])
           # Each ownership check compares two listings. Inject a
           # malformed response at one edge after the only removal.
           sample=$(awk '/^container rm$/{after=1} after && /^container ls$/{n++} END{if(after)print n+1}' /tmp/actions)
           if [ "late-$sample" = "$(cat /tmp/mode)" ];then
             echo changed >>/tmp/actions
             echo malformed
             exit 0
           fi;;
       esac
     fi
     echo "$1 $2" >>/tmp/actions
     # Faults apply only to observations after the single Compose mutation.
     case "$mode" in
       read-*)
         if grep -qx "compose up" /tmp/actions;then
           stalls=$(grep -cx stall /tmp/actions || :)
           case "$mode:$1 $2:$stalls" in
             "read-once:network ls:0"|"read-twice:container inspect:"[01]|\
             "read-always:container inspect:"*|"read-drift:container inspect:0"|\
             "read-cancel:container inspect:0")
               echo stall >>/tmp/actions
               exec sleep 45;;
             "read-drift:container inspect:1")
               sed 's/"owner":"[^"]*"/"owner":"foreign"/' /tmp/container-inspect
               exit 0;;
             "read-fail:container inspect:0") exit 1;;
           esac
         fi;;
     esac
     if [ "$1" = volume ] || [ -f /tmp/stopped ];then exit 0;fi
     if [ -f "/tmp/$1-$2" ]; then cat "/tmp/$1-$2";fi
     exit 0;;
   esac;;
esac
echo unexpected >>/tmp/actions
exit 91
DOCKER
chmod 700 "$HOME/bin/docker"
cat >/tmp/build.mjs <<'END'
import { writeFileSync, readFileSync } from "node:fs";
const args = process.argv.slice(2);
const labels = Object.fromEntries(
  args.flatMap((entry, i) =>
    entry === "--label" ? [args[i + 1].split("=")] : [],
  ),
);
const metadata = (key) => labels["io.hack.native-config." + key];
const id = "sha256:" + "a".repeat(64),
  instance = metadata("instance"),
  kind = metadata("workload"),
  owner = metadata("owner"),
  service = labels["com.docker.compose.service"],
  version = metadata("version");
const expected = [
  "buildx",
  "build",
  "--load",
  "--tag",
  instance + "-web:latest",
  "--file",
  process.cwd() + "/src/Dockerfile",
  "--target",
  "dev",
  "--label",
  "io.hack.native-config.version=1",
  "--label",
  "io.hack.native-config.instance=" + instance,
  "--label",
  "io.hack.native-config.owner=" + owner,
  "--label",
  "io.hack.native-config.workload=service",
  "--label",
  "com.docker.compose.project=" + instance,
  "--label",
  "com.docker.compose.service=web",
  process.cwd() + "/src",
];
if (
  JSON.stringify(args) !== JSON.stringify(expected) ||
  !/^[a-f0-9]{32}$/.test(owner)
)
  process.exit(99);
const mode = readFileSync("/tmp/mode", "utf8");
if (mode === "bfail") process.exit(23);
if (mode === "bwait") await Bun.sleep(30000);
if (mode === "bedit")
  writeFileSync(".hack/hack.config.json", "\n", { flag: "a" });
if (mode === "bswitch") writeFileSync("/tmp/different", "");
if (mode !== "bmissing") {
  writeFileSync(
    "/tmp/owned",
    JSON.stringify({
      id,
      instance,
      kind,
      owner,
      service,
      version: mode === "bwrong" ? "2" : version,
    }),
  );
  writeFileSync("/tmp/image-id", id + "\n");
}
END
cat >/tmp/up.mjs <<'END'
import { writeFileSync, readFileSync } from "node:fs";
const file = process.argv[process.argv.indexOf("-f") + 1];
const doc = JSON.parse(readFileSync(file));
const project = doc.name;
const row = doc.services.web;
const owner = row.labels["io.hack.native-config.owner"];
const generationId = row.labels["io.hack.native-config.generation"];
const put = (file, v) =>
  writeFileSync(file, JSON.stringify(v), { mode: 0o600 });

if (
  process.argv.includes("up") &&
  !!doc["x-hack-native-build"] !== process.argv.includes("--no-build")
)
  process.exit(96);
const base = { version: "1", instance: project, owner };
function inspect(cm, active, oneoff) {
  const rows = Object.entries(doc.networks).map(([key, net], i) => ({
    key,
    net,
    entry: { id: (i + 1).toString(16).repeat(64), name: net.name, project },
  }));
  const save = (path, select) =>
    writeFileSync(
      path,
      rows.map((r) => JSON.stringify(select(r))).join("\n") + "\n",
      { mode: 0o600 },
    );
  put("/tmp/container-ls", cm);
  save("/tmp/network-ls", (r) => r.entry);
  const member = ({ entry, net }, attached) => ({
    ...entry,
    ...base,
    driver: "bridge",
    internal: net.internal ?? false,
    containers: attached ? { [cm.id]: {} } : {},
  });
  save("/tmp/network-inspect", (r) => member(r, active));
  save("/tmp/empty-net", (r) => member(r, false));
  return Object.fromEntries(
    rows.map(({ key, entry }) => [
      entry.name,
      {
        NetworkID: entry.id,
        Aliases: oneoff
          ? [cm.name]
          : [cm.name, "web", ...(row.networks?.[key].aliases ?? [])],
      },
    ]),
  );
}
if (process.argv.includes("run")) {
  const mode = readFileSync("/tmp/mode", "utf8");
  const code = mode === "nonzero" ? 7 : 0;
  const cliArgs = process.argv.slice(process.argv.indexOf("--name") + 2);
  if (!isExpected(cliArgs)) {
    process.exit(19);
  }
  let name = process.argv[process.argv.indexOf("--name") + 1];
  if (mode === "wrong-name") name = project + "-run-" + "b".repeat(32);
  const cm = { id: "f".repeat(64), name, project };
  const networks = inspect(cm, mode === "live", true);
  put("/tmp/container-inspect", {
    ...cm,
    ...base,
    name: "/" + cm.name,
    generation: generationId,
    service: "web",
    oneoff: "True",
    state: mode === "live" ? "running" : "exited",
    exitCode: mode === "wrong-status" ? 1 : code,
    health: null,
    networks,
  });
  writeFileSync("/tmp/one", cm.id);
  if (mode === "absent") writeFileSync("/tmp/container-ls", "");

  console.log("synthetic");
  process.exit(code);
}
function isExpected(args) {
  return (
    JSON.stringify(args) ===
    JSON.stringify(["-w", "/tmp", "web", "/bin/echo", "one arg", "-it"])
  );
}

const cm = { id: "c".repeat(64), name: project + "-web-1", project };
const networks = inspect(cm, true, false);
const web = {
  ...cm,
  ...base,
  name: "/" + cm.name,
  generation: generationId,
  service: "web",
  oneoff: "False",
  state: "running",
  exitCode: 0,
  health: null,
  networks,
};
put("/tmp/container-inspect", web);
END
if [ -n "$STANDARD" ]; then
cat >/tmp/standard.mjs <<'END'
import { spawnSync } from "node:child_process";
import {
  mkdirSync,
  readFileSync,
  writeFileSync,
  unlinkSync,
  rmdirSync,
} from "node:fs";
const check = (ok, what) => {
  if (!ok) throw new Error(what);
};

const scenario = process.env.STANDARD;
const json = (s) => {
  try {
    return JSON.parse(s);
  } catch {
    return {};
  }
};
function run(step, mode = "ok", overrides = {}) {
  const args = step.split(" ");
  writeFileSync("/tmp/actions", "");
  writeFileSync("/tmp/mode", mode);
  const env = { ...process.env, ...overrides };
  delete env.STANDARD;
  const r = spawnSync("/opt/" + scenario + "/hack", args, {
    encoding: "utf8",
    env,
    timeout: 26000,
  });
  check(!r.signal && !r.error, "bounded invocation");
  const events = readFileSync("/tmp/actions", "utf8")
    .trim()
    .split("\n")
    .filter(Boolean);
  const v = json(r.stdout);
  const evidence = {
    step,
    mode,
    rc: r.status,
    code: v?.error?.code,
    reason: v?.data?.engine_reason,
    engine: v.data?.engine,
    notice: r.stderr.trim().slice(0, 92),
    probes: events.filter((e) => e.startsWith("selection-")),
    actions: events.filter((e) => e.startsWith("compose ")),
    observed: events.length,
    plain:
      !v?.ok && !v?.error
        ? r.stdout
            .trim()
            .replace(/(up|restarted) in [0-9.]+s/, "$1 in <elapsed>")
        : "",
  };
  check(!(r.stdout + r.stderr).includes("example-variable"), "private values");
  console.log(JSON.stringify(evidence));
  return evidence;
}
const get = "config get runtime.engine --json";
const ps = "ps --json";
const up = "up -d --profile dev --env qa";
const launch = up + " --json";
const internal = ".hack/.internal";
mkdirSync(internal, { recursive: true, mode: 0o700 });
run(get);
run(ps);
run("restart --json");
run("down --json");
run("up invalid --json");
run("up --offline -d --json");
run("run web true --json", "absent");
run("restart web --json", "absent");
for (const mode of ["absent", "legacy", "noisy", "noise", "invalid"])
  run(launch, mode);
mkdirSync(process.env.HACK_HOME + "/native-runtime", { mode: 0o700 });
run(get);
run(ps);
run(launch);
writeFileSync(internal + "/native-previous", "");
run(get);
run(launch);
run(ps);
unlinkSync(internal + "/native-previous");
rmdirSync(process.env.HACK_HOME + "/native-runtime");
const fresh = run(up);
check(
  fresh.rc === 0 &&
    fresh.probes.length === 2 &&
    fresh.actions.length === 1 &&
    fresh.notice.includes("native bundle"),
  "fresh Compose start"
);
run(get);
run(ps);
run("ps");
run("up -d --profile dev --env qa --branch demo --json");
run(get);
const restart = run("restart --profile dev --env qa");
check(
  restart.rc === 0 &&
    restart.probes.length === 2 &&
    restart.actions.length === 1 &&
    restart.notice.includes("Compose state"),
  "retained Compose restart"
);
run("down --json");
run(get);
const explicit = run(launch, "absent", { HACK_RUNTIME_BACKEND: "compose" });
check(
  explicit.rc === 0 && !explicit.probes.length && explicit.actions.length === 1,
  "explicit override"
);
run(ps);
run("down --json");
END
exec /opt/bun /tmp/standard.mjs
fi
unset STANDARD
/opt/bun /opt/selection.mjs
cat >/tmp/m.mjs <<'END'
import { createHash } from "node:crypto";
import { isDeepStrictEqual } from "node:util";
import {
  mkdirSync,
  renameSync,
  writeFileSync,
  readFileSync,
  existsSync,
  readdirSync,
  unlinkSync,
  statSync,
} from "node:fs";

const read = (p) => JSON.parse(readFileSync(p));
const hash = (p) => createHash("sha256").update(readFileSync(p)).digest("hex");
const store = process.cwd() + "/.hack/.internal/native-compose";
const slot = () =>
  store + "/" + readdirSync(store).find((v) => v.length === 64);
const state = () => read(slot() + "/receipt.json");
const check = (condition, name) => {
  if (!condition) throw new Error(name);
};

function verify(receipt) {
  const dir = slot();
  const id = receipt.current.generationId;
  const folder = dir + "/generations/" + id;
  const manifest = folder + "/manifest.json";
  const file = folder + "/compose.json";
  for (const p of [file, manifest, dir + "/receipt.json"]) {
    check((statSync(p).mode & 0o777) === 0o600, "private file");
  }
  check((statSync(folder).mode & 0o777) === 0o700, "private folder");
  check(hash(manifest) === receipt.current.manifestHash, "manifest hash");
  const saved = read(manifest);
  check(saved.documentHash === hash(file), "document hash");
  check(
    saved.inputRevision.length === 64 && saved.profiles.join() === "dev",
    "selection",
  );
  check(
    !readFileSync(manifest, "utf8").includes("example-variable"),
    "private manifest",
  );
  const service = read(file).services.web;
  check(
    service.labels["io.hack.native-config.generation"] === id,
    "generation label",
  );
  check(service.environment.FRONT === "example-variable", "overlay");
  check(service.environment.HACK_BRANCH === "demo", "branch");
  check(service.environment.LITERAL === "vend-$$DOLLAR", "escaping");
}

// A stale generation can outlive the deadline between polls or during
// a read. Check the exact refusal at that boundary and the same saved state.
function checkStaleRestart(who, prior, receipt, rc, error, events) {
  const observed = events.slice(events.indexOf("compose up") + 1);
  const inspect = observed.indexOf("container inspect");
  const second = observed.indexOf("container inspect", inspect + 1);
  const network = observed.indexOf("network inspect", second + 1);
  const recheck = observed.indexOf("container ls", network + 1);
  check(
    rc === 1 && !receipt.stopped && receipt.pending?.operation === "restart" &&
    receipt.pending.generationId && receipt.pending.generationId !== prior &&
    receipt.current?.generationId === prior &&
    read("/tmp/container-inspect").generation === prior &&
    inspect > 0 && observed.slice(0, inspect).includes("container ls") &&
    second > inspect && observed.slice(inspect + 1, second).includes("network inspect") &&
    network > second && recheck > network &&
    observed.slice(recheck, recheck + 3).join() === "container ls,volume ls,network ls",
    who + " stale inventory or generation changed",
  );
  if (error?.code === "E_STARTUP_INCOMPLETE") {
    check(
      error.detail === undefined &&
      error.message === "Native Compose execution is incomplete; inspect saved state and use explicit owned stop recovery before retrying.",
      who + " incomplete restart",
    );
    return;
  }
  const refusal = error?.detail?.native_compose_effect_refusal;
  check(
    error?.code === "E_RECOVERY_REQUIRED" &&
    refusal?.stage === "compose-readiness" && refusal.reason === "probe-timeout" &&
    (refusal.read === undefined || ["container ls", "container inspect",
      "volume ls", "network ls", "network inspect"].includes(refusal.read)),
    who + " stale restart timeout",
  );
}

async function run(who, step, mode = "ok") {
  const prior = mode === "old" ? state().current.generationId : null;
  if (existsSync("/tmp/different")) unlinkSync("/tmp/different");
  writeFileSync("/tmp/actions", "");
  writeFileSync("/tmp/mode", mode);
  const readFault = mode.startsWith("read-");
  const start = step.startsWith("up") || step.startsWith("restart");
  const flags = start ? ["--profile", "dev", "--env", "qa"] : [];
  const child = Bun.spawn(
    [
      "/opt/" + who + "/hack",
      ...step.split(" "),
      ...flags,
      "--branch",
      "demo",
      "--json",
    ],
    {
      env: {
        ...process.env,
        HACK_RUNTIME_BACKEND: "compose",
        HACK_COMPOSE_STARTUP_TIMEOUT_MS: readFault ? "6000" : mode === "old" ? "2500" : "16000",
      },
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
    },
  );
  if (mode === "wait" || mode === "bwait" || mode === "read-cancel") {
    for (
      let n = 0;
      n < 400 &&
      !readFileSync("/tmp/actions", "utf8").includes(
        mode === "read-cancel" ? "stall" : mode === "bwait" ? "build" : "compose up",
      );
      ++n
    ) {
      await Bun.sleep(10);
    }
    child.kill("SIGTERM");
  }
  const [rc, out, err] = await Promise.all([
    child.exited,
    child.stdout.text(),
    child.stderr.text(),
  ]);
  const events = readFileSync("/tmp/actions", "utf8")
    .trim()
    .split("\n")
    .filter(Boolean);
  const calls = events.filter((line) => line.startsWith("compose "));
  check(calls.length <= 1, "duplicate action");
  if (step === "restart --wait") {
    check(
      !events.length && rc === 1 && JSON.parse(out).error.code === "E_USAGE",
      "wait usage",
    );
    return;
  }
  const receipt = state();
  check(!existsSync(slot() + "/mutation.lock"), "writer was not released");
  for (const value of [
    receipt.identity.ownerToken,
    receipt.pending?.generationId,
    receipt.current?.generationId,
    "example-variable",
  ].filter(Boolean)) {
    check(!(out + err).includes(value), "private input in diagnostics");
  }
  if (readFault) {
    const prefix = "Native Compose readiness retry: ";
    const retries = err.split("\n").filter((line) => line.startsWith(prefix))
      .map((line) => JSON.parse(line.slice(prefix.length)));
    const stalls = events.flatMap((name, i) => name === "stall" ? [i] : []);
    const expected = {
      "read-once": 1, "read-twice": 2, "read-always": 3,
      "read-drift": 1, "read-cancel": 1, "read-fail": 0,
    }[mode];
    check(calls.join() === "compose up" && stalls.length === expected, who + " " + mode + " stalled reads");
    check(retries.length === (mode === "read-cancel" ? 0 : Math.min(expected, 2)), who + " " + mode + " retries");
    let remaining = 6000;
    for (const [i, retry] of retries.entries()) {
      const list = mode === "read-once";
      check(retry.attempt === i && retry.duration_ms > 0 &&
        retry.remaining_ms > 0 && retry.remaining_ms < remaining &&
        retry.read === (list ? "network ls" : "container inspect"),
        who + " " + mode + " read facts");
      check(list ? !retry.targets && !retry.target_count :
        retry.target_count === 1 && retry.targets.join() === "c".repeat(12), "bounded targets");
      check(events[stalls[i] + 1] === "container ls", who + " did not reacquire inventory");
      remaining = retry.remaining_ms;
    }
    if (mode === "read-cancel") {
      // The reference reports an uncertain mutation as a JSON error. The Rust
      // CLI returns the signal status. Neither may claim success or start again.
      if (who === "ref") {
        const error = JSON.parse(out).error;
        check(rc === 1 && error.code === "E_CONFIG_INVALID" &&
          error.message.startsWith("Native Compose operation has an uncertain outcome;"),
          "reference cancellation did not report an uncertain start");
      } else {
        check(rc === 143 && out === "", "Rust cancellation lost the signal status");
      }
      check(receipt.pending?.operation === "up" && stalls[0] === events.length - 1,
        who + " cancelled read replayed");
      return;
    }
    if (mode === "read-always") {
      const error = JSON.parse(out).error;
      const info = error?.detail?.native_compose_effect_refusal;
      check(rc === 1 && receipt.pending?.operation === "up" &&
        error.code === "E_RECOVERY_REQUIRED" && info?.stage === "compose-readiness" &&
        info.reason === "probe-timeout" && info.attempt === 2 &&
        info.read === "container inspect" && info.target_count === 1 &&
        info.targets.join() === "c".repeat(12) && info.duration_ms > 0 &&
        info.remaining_ms >= 0 && info.remaining_ms < remaining,
        who + " readiness recovery details");
    } else if (mode === "read-drift" || mode === "read-fail") {
      check(rc === 1 && receipt.pending?.operation === "up" &&
        JSON.parse(out).error.code === "E_CONFIG_INVALID", "read failed closed");
    } else {
      check(rc === 0, who + " did not recover a stalled read");
    }
  }
  if (mode === "wait") {
    check(
      rc === 143 &&
        calls.join() === "compose up" &&
        receipt.pending?.operation === "restart",
      "cancellation",
    );
    return;
  }
  if (mode === "bwait") {
    check(
      rc === 143 &&
        !calls.length &&
        receipt.pending?.operation === "up" &&
        buildCount() === 1,
      "build interrupt",
    );
    return;
  }
  const result = JSON.parse(out);
  check(result.ok === (rc === 0), "exit status");
  if (start && rc === 0) {
    check(
      result.data.status === "ready" && !receipt.stopped && !receipt.pending,
      "start",
    );
    check(calls.join() === "compose up", "missing action");
    verify(receipt);
  }
  if (mode === "old") {
    check(calls.join() === "compose up", "stale restart dispatched more than once");
    checkStaleRestart(who, prior, receipt, rc, result.error, events);
  }
  return {
    rc,
    calls,
    error: mode === "old" ? "stale generation" : result.error,
    pending: receipt.pending?.operation,
    stopped: receipt.stopped,
    current: !!receipt.current,
  };
}

// The native project format uses the same prerequisite declarations as
// legacy Compose. A failed prerequisite may not reach the engine.
const http = {
  kind: "http",
  port: 3000,
  path: "/test",
  interval: "1000ms",
  timeout: "2000ms",
  retries: 60,
};
const tcp = {
  kind: "tcp",
  port: 5432,
  interval: "1000ms",
  timeout: "2000ms",
  retries: 60,
};
const service = { image: "fixture/web:1" };
const readinessCases = [
  { services: { web: { ...service, readiness: http } } },
  { services: { web: { ...service, readiness: tcp } } },
  {
    services: { web: service },
    jobs: { seed: { ...service, command: { exec: ["true"] }, readiness: tcp } },
  },
  {
    services: {
      web: { ...service, readiness: http },
      api: { ...service, readiness: tcp },
    },
  },
];
let readinessPairs = 0;
for (const [i, doc] of readinessCases.entries()) {
  for (const args of [
    "up -d --json",
    "up -d",
    "restart --json",
    "restart",
    "run web -- true",
    "run missing -- true",
    "up --wait",
    "config validate --json",
    "up -d --branch dev --json",
    "up -d --env qa --json",
  ]) {
    let expected;
    for (const who of ["ref", "rust"]) {
      const cwd = "/tmp/ready-" + who + "-" + i;
      mkdirSync(cwd + "/.hack", { recursive: true });
      writeFileSync(
        cwd + "/.hack/hack.config.json",
        JSON.stringify({ schema_version: 1, name: "ready", ...doc }),
      );
      writeFileSync("/tmp/actions", "");
      const child = Bun.spawn(["/opt/" + who + "/hack", ...args.split(" ")], {
        cwd,
        env: { ...process.env, HACK_RUNTIME_BACKEND: "compose" },
        stdin: "ignore",
        stdout: "pipe",
        stderr: "pipe",
      });
      const [rc, out, err] = await Promise.all([
        child.exited,
        child.stdout.text(),
        child.stderr.text(),
      ]);
      const actions = readFileSync("/tmp/actions", "utf8").trim();
      const result = {
        rc,
        out: args.endsWith("--json") && out ? JSON.parse(out) : out,
        err,
      };
      check(
        rc !== 127 && !actions && !existsSync(cwd + "/.hack/.internal"),
        "dispatch before readiness refusal " + i + " " + args + " " + who,
      );
      const report =
        args === "config validate --json"
          ? result.out.compose_start?.unsupported[0]
          : result.out?.error?.detail?.native_compose_render_refusal;
      if (args.endsWith("--json"))
        check(
          report?.code === "E_COMPOSE_READINESS_UNSUPPORTED",
          "readiness detail " + i + " " + args + " " + who,
        );
      check(
        rc === (args === "config validate --json" ? 0 : 1),
        "readiness status " + i + " " + args + " " + who,
      );
      if (who === "ref") expected = result;
      else {
        check(
          isDeepStrictEqual(expected, result),
          "readiness output " + i + " " + args,
        );
        ++readinessPairs;
      }
    }
  }
}
check(readinessPairs === 40, "readiness coverage");
const prerequisites = [
  { min_cli_version: "99.0.0" },
  { min_cli_version: "not-semver" },
  { tools: { git: { bins: ["absent-test"] } } },
  { requires: {} },
  { min_cli_version: "1.0.0", tools: { git: { bins: ["absent-test"] } } },
  { min_cli_version: "1.0.0", tools: { git: {} } },
  { min_cli_version: "1.0.0", requires: { test: { unknown: true } } },
  { native: { startTimeoutSeconds: 300 } },
  { internal: { dns: true, tls: false } },
  { logs: { compose: true } },
  { startup: { localDirectories: ["data"] } },
  { min_cli_version: "99.0.0", tools: { git: {} } },
  { localDirectories: ["var"] },
  { localDirectories: ["../outside"] },
  {
    native: { startTimeoutSeconds: 600 },
    internal: { dns: true },
    localDirectories: ["tmp"],
  },
  { logs: {} },
  {
    min_cli_version: "1.2.3",
    requires: { one: { check: ["false"], login: ["false"] } },
  },
];
let prerequisitePairs = 0;
for (const [i, settings] of prerequisites.entries()) {
  let expected;
  for (const who of ["ref", "rust"]) {
    const cwd = "/tmp/" + who + "-" + i;
    mkdirSync(cwd + "/.hack", { recursive: true });
    writeFileSync("/tmp/actions", "");
    writeFileSync("/tmp/stopped", "");
    writeFileSync("/tmp/mode", "ok");
    const path = cwd + "/.hack/hack.config.json";
    writeFileSync(
      path,
      JSON.stringify({
        schema_version: 1,
        name: "example",
        services: { web: { image: "example/test:1" } },
        ...settings,
      }),
    );
    const child = Bun.spawn(["/opt/" + who + "/hack", "up", "-d", "--json"], {
      cwd,
      env: { ...process.env, HACK_RUNTIME_BACKEND: "compose" },
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
    });
    const [rc, out, err] = await Promise.all([
      child.exited,
      child.stdout.text(),
      child.stderr.text(),
    ]);
    const actions = readFileSync("/tmp/actions", "utf8");
    const { error, data } = JSON.parse(out);
    check(
      rc === 0 ? actions.includes("compose up") : !actions,
      "prerequisite side effects " + i,
    );
    const result = { rc, error, err, status: data?.status };
    if (who === "ref") expected = result;
    else {
      check(isDeepStrictEqual(expected, result), "prerequisite case " + i);
      ++prerequisitePairs;
    }
  }
}
writeFileSync("/tmp/stopped", "");

// No profile declaration. Both binaries must diagnose the same invalid
// project before contacting the engine, including during env selection.
const invalid = process.cwd() + "-invalid";
mkdirSync(invalid + "/.hack", { recursive: true });
const source = read(".hack/hack.config.json");
delete source.profiles;
writeFileSync(invalid + "/.hack/hack.config.json", JSON.stringify(source));
let invalidPairs = 0;
for (const args of [
  "up -d",
  "restart",
  "env overlay add qa",
  "env list",
  "env explain FRONT",
  "env get FRONT",
  "env set --local --value-stdin FRONT",
  "env unset FRONT",
  "env add MY_KEY --value-stdin",
  "env exec -- true",
  "host exec -- true",
  "run web -- true",
  "up --wait",
]) {
  const machine = /^(up -d|restart|env (list|overlay|explain))/.test(args);
  let expected;
  for (const who of ["ref", "rust"]) {
    writeFileSync("/tmp/actions", "");
    const child = Bun.spawn(
      [
        "/opt/" + who + "/hack",
        ...args.split(" "),
        ...(machine ? ["--json"] : []),
      ],
      {
        cwd: invalid,
        env: { ...process.env, HACK_RUNTIME_BACKEND: "compose" },
        stdin: "ignore",
        stdout: "pipe",
        stderr: "pipe",
      },
    );
    const [rc, out, err] = await Promise.all([
      child.exited,
      child.stdout.text(),
      child.stderr.text(),
    ]);
    check(
      rc !== 127 && !readFileSync("/tmp/actions", "utf8"),
      "unexpected handoff or engine call",
    );
    const result = { rc, out: machine ? JSON.parse(out) : out, err };
    if (who === "ref") expected = result;
    else {
      check(isDeepStrictEqual(expected, result), "invalid selection " + args);
      ++invalidPairs;
    }
  }
}

for (const who of ["ref", "rust"]) await run(who, "restart --wait");
check(!existsSync(store), "usage published an instance");
// A single command owns both the process result and cleanup. Alter one
// observed fact at a time and compare the residual state as well as rc.
async function oneoff(who, mode) {
  writeFileSync("/tmp/mode", mode);
  writeFileSync("/tmp/actions", "");
  const args = [
    "run",
    "web",
    "--profile",
    "dev",
    "--env",
    "qa",
    "--branch",
    "demo",
    "--workdir",
    "/tmp",
    "--",
    "/bin/echo",
    "one arg",
    "-it",
  ];
  const child = Bun.spawn(["/opt/" + who + "/hack", ...args], {
    env: { ...process.env, HACK_RUNTIME_BACKEND: "compose" },
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
  });
  if (mode === "wait") {
    for (
      let n = 0;
      n < 500 && !readFileSync("/tmp/actions", "utf8").includes("compose run");
      n++
    )
      await Bun.sleep(10);
    child.kill("SIGTERM");
  }
  const [rc, out, err] = await Promise.all([
    child.exited,
    child.stdout.text(),
    child.stderr.text(),
  ]);
  const receipt = state();
  check(!existsSync(slot() + "/mutation.lock"), "run lock");
  const actions = readFileSync("/tmp/actions", "utf8").split("\n");
  const calls = actions.filter((line) => line === "compose run").length;
  if (mode === "custom-network") {
    check(
      rc === 1 &&
        !actions.some(Boolean) &&
        !receipt.pending &&
        err.includes("E_NATIVE_PROJECT_UNSUPPORTED") &&
        err.includes(
          "Native Compose run with custom networks requires qualified one-off attachment behavior.",
        ),
      "custom one-off refusal before Docker",
    );
    return;
  }
  const removals = actions.filter((line) => line === "container rm").length;
  check(
    calls === (mode === "changed" ? 0 : 1) && removals <= 1,
    mode + " one-off dispatch",
  );
  if (
    [
      "wrong-name",
      "wrong-status",
      "absent",
      "live",
      "changed",
      "wait",
    ].includes(mode)
  )
    check(!removals, mode + " removal");
  check(
    !(out + err).includes(receipt.identity.ownerToken) &&
      !(out + err).includes("example-variable"),
    "run disclosure",
  );
  if (mode === "ok" || mode === "nonzero") {
    check(
      rc === (mode === "ok" ? 0 : 7) &&
        out === "synthetic\n" &&
        removals === 1 &&
        !receipt.pending,
      "complete one-off",
    );
    verify(receipt);
  } else if (mode === "changed") {
    check(
      rc === 1 && !receipt.pending && err.includes("E_CONFIG_INVALID"),
      "changed run",
    );
  } else {
    check(
      rc === (mode === "wait" ? 143 : 1) &&
        receipt.pending?.operation === "run",
      mode + " pending run",
    );
  }
  return {
    rc,
    out,
    calls,
    removals,
    pending: receipt.pending?.operation,
    stopped: receipt.stopped,
    code: err.match(/E_[A-Z_]+/)?.[0],
  };
}
let runPairs = 0;
for (const mode of [
  "ok",
  "nonzero",
  "wrong-name",
  "wrong-status",
  "absent",
  "live",
  "rm-error",
  "remains",
]) {
  let expected;
  for (const who of ["ref", "rust"]) {
    const observed = await oneoff(who, mode);
    if (who === "ref") expected = observed;
    else {
      check(isDeepStrictEqual(expected, observed), "oneoff " + mode);
      runPairs++;
    }
    check(!(await run(who, "down --recover")).rc, "run recovery " + mode);
  }
}
const location = ".hack/hack.config.json";
const before = readFileSync(location);
writeFileSync(
  location,
  before.toString().replace("example/web:1", "example/web:2"),
);
check(
  isDeepStrictEqual(
    await oneoff("ref", "changed"),
    await oneoff("rust", "changed"),
  ),
  "drift mismatch",
);
runPairs++;
writeFileSync(location, before);
await oneoff("rust", "wait");
check(!(await run("ref", "down --recover")).rc, "reference run recovery");

for (const who of ["ref", "rust"]) {
  for (const fault of ["read-once", "read-twice", "read-always", "read-drift", "read-fail", "read-cancel"]) {
    await run(who, "up -d", fault);
    if (state().pending) {
      const retry = await run(who, "up -d");
      check(retry.rc === 1 && !retry.calls.length, who + " pending start replayed");
    }
    const stop = await run(who, "down --recover");
    check(!stop.rc && stop.stopped && !stop.pending, who + " recovery " + fault);
  }
}
await run("rust", "up -d --wait");
const first = state().current.generationId;
await run("ref", "up -d");
check(
  state().current.generationId === first,
  "reference rejected the Rust generation",
);
await run("ref", "restart");
const second = state().current.generationId;
check(second !== first, "restart reused the old id");
await run("rust", "up -d");
check(
  state().current.generationId === second,
  "Rust rejected the reference generation",
);

let pairs = 0;
for (const mode of ["fail", "old", "edit", "switch"]) {
  const reference = [];
  for (const who of ["ref", "rust"]) {
    for (const step of [
      "up -d",
      "restart",
      "up -d",
      "ps",
      "down --recover",
      "down --remove-data --yes",
    ]) {
      const replay = step === "up -d" && state().pending?.operation === "restart";
      const result = await run(who, step, step === "restart" ? mode : "ok");
      if (replay) {
        check(result.rc === 1 && result.pending === "restart" &&
          !result.calls.length, who + " pending restart replayed");
      }
      if (step === "restart") {
        check(
          result.rc === 1 &&
            result.pending === "restart" &&
            result.calls.length === 1,
          "failed start",
        );
      }
      if (step === "down --recover") {
        check(!result.rc && result.stopped && !result.pending, "recovery");
      }
      if (who === "ref") reference.push(result);
      else {
        check(isDeepStrictEqual(reference.shift(), result), mode + " " + step);
        ++pairs;
      }
    }
  }
}
await run("rust", "up -d");
await run("rust", "restart", "wait");
check(
  !(await run("ref", "down --recover")).rc,
  "reference recovery after cancellation",
);
async function foreground(who, mode) {
  const binary = "/opt/" + who + "/hack";
  writeFileSync("/tmp/actions", "");
  writeFileSync("/tmp/mode", mode);
  const pty = mode === "pty";
  const actions = () =>
    readFileSync("/tmp/actions", "utf8")
      .split("\n")
      .filter((v) => v.startsWith("compose "));
  const args = [
    binary,
    "up",
    "--profile",
    "dev",
    "--env",
    "qa",
    "--branch",
    "demo",
  ];
  const child = Bun.spawn(
    pty ? ["script", "-qefc", "exec " + args.join(" "), "/dev/null"] : args,
    {
      env: {
        ...process.env,
        HACK_RUNTIME_BACKEND: "compose",
        HACK_COMPOSE_STARTUP_TIMEOUT_MS: "16000",
      },
      stdin: pty ? "pipe" : "ignore",
      stdout: "pipe",
      stderr: "pipe",
    },
  );
  const on = async (stage) => {
    for (let n = 0; n < 1100; n++) {
      if (actions().includes(stage)) return;
      if (child.exitCode !== null) break;
      await Bun.sleep(10);
    }
    throw new Error(
      who +
        " " +
        mode +
        " did not reach " +
        stage +
        " (" +
        actions().join() +
        ")",
    );
  };
  const result = Promise.all([
    child.exited,
    child.stdout.text(),
    child.stderr.text(),
  ]);
  if (["follow", "double", "replace", "pty", "edited"].includes(mode)) {
    await on("compose logs");
    check(readdirSync(slot() + "/leases").length === 1, "missing log lease");
    if (mode === "replace") {
      const path = slot() + "/receipt.json";
      writeFileSync(path + ".new", readFileSync(path), { mode: 0o600 });
      renameSync(path + ".new", path);
    }
    if (mode === "edited")
      writeFileSync(".hack/hack.config.json", "\n", { flag: "a" });
    if (pty) {
      await Bun.sleep(120);
      child.stdin.write("\x03");
      await child.stdin.flush();
    } else {
      child.kill("SIGTERM");
    }
    if (mode === "double") {
      await on("compose down");
      child.kill("SIGINT");
    }
  }
  const [rc, out, err] = await result;
  const st = state();
  const observed = {
    rc,
    uncertain:
      err.includes("E_CONFIG_INVALID") && err.includes("uncertain outcome"),
    pending: st.pending?.operation || null,
    stopped: st.stopped,
    actions: actions(),
    hello: out.includes("web-1 | hello"),
    hint: (pty ? out : err).includes(
      "Following logs. Ctrl-C stops the project; hack up --detach leaves it running.",
    ),
    stoppedLine: out.includes("services  stopped"),
  };
  check(readdirSync(slot() + "/leases").length === 0, "stale log lease");
  return observed;
}
let foregroundPairs = 0;
for (const [mode, code] of Object.entries({
  eof: 0,
  error: 7,
  intcode: 130,
  signal: 130,
  follow: 143,
  pty: 130,
  edited: 143,
  double: 1,
})) {
  let reference;
  for (const who of ["ref", "rust"]) {
    const result = await foreground(who, mode);
    const stop = ["follow", "pty", "edited"].includes(mode);
    const calls = ["compose up", "compose logs"];
    if (stop || mode === "double") calls.push("compose down");
    const expected = {
      rc: code,
      uncertain: mode === "double",
      pending: mode === "double" ? "down" : null,
      stopped: stop,
      actions: calls,
      hello: mode === "eof",
      hint: true,
      stoppedLine: stop,
    };
    if (!isDeepStrictEqual(result, expected))
      throw new Error(who + " " + mode + " " + JSON.stringify(result));
    if (who === "ref") reference = result;
    else {
      check(isDeepStrictEqual(reference, result), mode);
      ++foregroundPairs;
    }
    if (mode === "double")
      check(
        !(await run(who, "down --recover")).rc,
        "second interrupt recovery",
      );
  }
}
const stale = await foreground("rust", "replace");
check(
  stale.rc === 1 &&
    !stale.pending &&
    !stale.stopped &&
    !stale.actions.includes("compose down"),
  "replacement stopped",
);
check(!(await run("ref", "down")).rc, "stop after replacement");
// Existing inputs, including a missing source, must survive round trips.
// The simulated engine accepts the document without mounting the paths.
const bindProject = read(location);
const bindService = bindProject.services.web;
bindService.networks = { default: { aliases: ["stage", "app"] } };
bindService.mounts = [
  { source: ".", target: "/workspace", access: "read-write" },
  { source: "src/a$d", target: "/var/lib/data$cash", access: "read-only" },
];
writeFileSync(location, JSON.stringify(bindProject));
let bindPairs = 0;
for (const [writer, reader] of [
  ["rust", "ref"],
  ["ref", "rust"],
]) {
  for (const who of [writer, reader]) {
    check(!(await run(who, "up -d")).rc, "start with bind");
    const file =
      slot() + "/generations/" + state().current.generationId + "/compose.json";
    const service = read(file).services.web;
    check(
      isDeepStrictEqual(service.networks, {
        default: { aliases: ["app", "stage"] },
      }),
      "default bridge aliases",
    );
    const mounts = service.volumes;
    const expected = [
      {
        type: "bind",
        source: process.cwd(),
        target: "/workspace",
        read_only: false,
        bind: { create_host_path: false },
      },
      {
        type: "bind",
        source: process.cwd() + "/src/a$$d",
        target: "/var/lib/data$$cash",
        read_only: true,
        bind: { create_host_path: false },
      },
    ];
    check(
      isDeepStrictEqual(mounts, expected),
      "bind source, access and escaping",
    );
    check(!existsSync("src/a$d"), "created absent source");
    if (who === writer) writeFileSync("/tmp/started", hash(file));
    else
      check(readFileSync("/tmp/started", "utf8") === hash(file), "bind reuse");
  }
  check(!(await run(reader, "down")).rc, "stop with bind");
  ++bindPairs;
}
// Both writers must see the same execution document. Compose may use
// the verified tag, but must never run a second implicit build.
const networks = read(location);
networks.networks = {
  outer: {},
  inner: { internal: true },
  unused: { internal: false },
};
networks.services.web.networks = {
  outer: { aliases: ["a", "root"] },
  inner: { aliases: ["root"] },
};
const saveNetworks = () => writeFileSync(location, JSON.stringify(networks));
saveNetworks();
let networkPairs = 0;
for (const [writer, reader] of [
  ["rust", "ref"],
  ["ref", "rust"],
]) {
  let generation;
  for (const who of [writer, reader]) {
    check(!(await run(who, "up -d")).rc, who + " named network start");
    if (generation)
      check(
        generation === state().current.generationId,
        who + " network reuse",
      );
    generation = state().current.generationId;
    const doc = read(slot() + "/generations/" + generation + "/compose.json");
    const name = (key) =>
      "hack-net-" +
      doc.name.length +
      "-" +
      doc.name +
      "-" +
      key.length +
      "-" +
      key;
    check(
      Object.keys(doc.networks).join() === "inner,outer",
      "only selected networks",
    );
    for (const key of ["inner", "outer"]) {
      const network = doc.networks[key];
      check(
        network.name === name(key) &&
          network.driver === "bridge" &&
          network.internal === (key === "inner"),
        "network policy",
      );
    }
    check(
      isDeepStrictEqual(
        doc.services.web.networks,
        networks.services.web.networks,
      ),
      "named aliases",
    );
  }
  ++networkPairs;
  for (const change of [
    "policy",
    "removed",
    "alias",
    "identity",
    "extra",
    "missing",
    "foreign",
    "member",
    "driver",
  ]) {
    const docs = ["/tmp/network-inspect", "/tmp/container-inspect"];
    const saved = docs.map((f) => readFileSync(f, "utf8"));
    const rows = saved[0].trim().split("\n").map(JSON.parse);
    const web = JSON.parse(saved[1]);
    const edge = web.networks[rows[0].name];
    const alternate = structuredClone(networks);
    switch (change) {
      case "policy":
        alternate.networks.inner.internal = false;
        break;
      case "removed":
        delete alternate.services.web.networks.inner;
        break;
      case "alias":
        edge.Aliases.push("unexpected");
        break;
      case "identity":
        edge.NetworkID = rows[1].id;
        break;
      case "extra":
        web.networks.other = edge;
        break;
      case "missing":
        delete web.networks[rows[0].name];
        break;
      case "foreign":
        rows[0].containers["9".repeat(64)] = {};
        break;
      case "member":
        rows[0].containers = {};
        break;
      case "driver":
        rows[0].internal = false;
        break;
    }
    writeFileSync(location, JSON.stringify(alternate));
    writeFileSync(
      docs[0],
      rows.map((r) => JSON.stringify(r)).join("\n") + "\n",
    );
    writeFileSync(docs[1], JSON.stringify(web));
    const a = await run(writer, "restart");
    const b = await run(reader, "restart");
    check(
      a.rc === 1 &&
        !a.calls.length &&
        !a.pending &&
        generation === state().current.generationId &&
        isDeepStrictEqual(a, b),
      change + " refusal",
    );
    docs.forEach((f, i) => writeFileSync(f, saved[i]));
    saveNetworks();
    ++networkPairs;
  }
  await oneoff(writer, "custom-network");
  await oneoff(reader, "custom-network");
  check(!(await run(reader, "down")).rc, "stop named networks");
  ++networkPairs;
  networks.networks.inner.internal = !networks.networks.inner.internal;
  saveNetworks();
  check(
    !(await run(writer, "up -d")).rc && !(await run(reader, "down")).rc,
    "network policy change after down",
  );
  networks.networks.inner.internal = true;
  saveNetworks();
  ++networkPairs;
}

writeFileSync(location, JSON.stringify(bindProject));
mkdirSync("src");
writeFileSync("src/Dockerfile", "FROM scratch AS dev\n");
const sourceProject = read(location);
const webBuild = sourceProject.services.web;
delete webBuild.image;
delete webBuild.pull_policy;
webBuild.build = { context: "src", dockerfile: "Dockerfile", target: "dev" };
writeFileSync(location, JSON.stringify(sourceProject));
const buildCount = () =>
  readFileSync("/tmp/actions", "utf8")
    .split("\n")
    .filter((a) => a === "build").length;
const clearTag = () => {
  for (const p of ["/tmp/owned", "/tmp/image-id"])
    if (existsSync(p)) unlinkSync(p);
};
const readyBuild = async (who, step, count) => {
  const result = await run(who, step);
  check(
    !result.rc && buildCount() === count,
    who + " " + step + " build count",
  );
  const st = state(),
    id = st.current.generationId;
  const doc = read(slot() + "/generations/" + id + "/compose.json");
  const web = doc.services.web;
  check(
    !web.build &&
      web.image === doc.name + "-web:latest" &&
      web.pull_policy === "never",
    "execution image",
  );
  check(
    doc["x-hack-native-build"].workloads.web.build.context ===
      process.cwd() + "/src",
    "context",
  );
  return id;
};
clearTag();
const built = await readyBuild("rust", "up -d", 1);
check((await readyBuild("ref", "up -d", 0)) === built, "reference reuse");
check((await readyBuild("rust", "up -d", 0)) === built, "Rust reuse");
const rebuilt = await readyBuild("ref", "restart", 0);
check(
  rebuilt !== built && (await readyBuild("rust", "up -d", 0)) === rebuilt,
  "restart and reuse",
);
clearTag();
await oneoff("rust", "ok");
check(buildCount() === 1, "one-off did not prepare its missing image");
check(!(await run("ref", "down")).rc, "stop build");
webBuild.pull_policy = "build";
writeFileSync(location, JSON.stringify(sourceProject));
const forced = await readyBuild("rust", "up -d", 1);
check(
  (await readyBuild("ref", "up -d", 1)) === forced,
  "explicit rebuild changed generation",
);
check(
  (await readyBuild("rust", "up -d", 1)) === forced,
  "Rust explicit rebuild changed generation",
);
check(!(await run("rust", "down")).rc, "stop rebuild");
let buildPairs = 0;
for (const mode of [
  "bfail",
  "bwrong",
  "bmissing",
  "bswitch",
  "bedit",
  "bforeign",
  "bdup",
  "bchanged",
]) {
  let reference;
  for (const who of ["ref", "rust"]) {
    clearTag();
    if (["bforeign", "bdup", "bchanged"].includes(mode)) {
      await readyBuild(who, "up -d", 1);
      check(!(await run(who, "down")).rc, "reset after successful build");
      if (mode === "bforeign") {
        const file = "/tmp/owned";
        const row = read(file);
        row.owner = "0".repeat(32);
        writeFileSync(file, JSON.stringify(row));
      }
    }
    const result = await run(who, "up -d", mode);
    const code = mode === "bfail" ? "E_STARTUP_INCOMPLETE" : "E_CONFIG_INVALID";
    const expectedCount = ["bforeign", "bdup", "bchanged"].includes(mode)
      ? 0
      : 1;
    check(
      result.rc === 1 &&
        result.error?.code === code &&
        result.pending === "up" &&
        result.calls.length === 0 &&
        buildCount() === expectedCount,
      who +
        " " +
        mode +
        " " +
        result.rc +
        " " +
        result.error?.code +
        " " +
        result.pending +
        " builds " +
        buildCount(),
    );
    if (who === "ref") reference = result;
    else {
      check(isDeepStrictEqual(reference, result), mode + " refusal");
      ++buildPairs;
    }
    check(!(await run(who, "down --recover")).rc, "build recovery");
  }
}
clearTag();
await run("rust", "up -d", "bwait");
check(!(await run("ref", "down --recover")).rc, "build cancellation recovery");
console.log({
  networkPairs,
  bindPairs,
  buildPairs,
  foregroundPairs,
  pairs,
  readinessPairs,
  prerequisitePairs,
  runPairs,
  invalidPairs,
  interchange: true,
  cancellation: true,
});
END
/opt/bun /tmp/m.mjs
mkdir -p "$HOME/display/.hack"
cd "$HOME/display"
echo '{"schema_version":1,"name":"preview","services":{"web":{"image":"example/web:1","pull_policy":"never","command":{"exec":["/bin/sh","-c","echo saved-ready; exec /bin/sleep 10000"]},"init":true,"environment":{"LITERAL":{"literal":"vend-$DOLLAR"}}}}}' >.hack/hack.config.json
export HACK_RUNTIME_BACKEND=compose TERM=xterm-256color
unset HACK_NO_INTERACTIVE CI
: >/tmp/stopped
: >/tmp/actions
printf tui >/tmp/mode
cat >/tmp/tui.mjs <<'END'
import { readFileSync, readdirSync, existsSync } from "node:fs";
const assert = (value, label) => {
  if (!value) throw Error(label);
};
const store = ".hack/.internal/native-compose";
const slot = () =>
  store + "/" + readdirSync(store).find((s) => s.length === 64);
const state = () => JSON.parse(readFileSync(slot() + "/receipt.json", "utf8"));
const actions = () =>
  readFileSync("/tmp/actions", "utf8")
    .trim()
    .split("\n")
    .filter((a) => a.startsWith("compose "));
const count = (s) => actions().filter((a) => a === "compose " + s).length;
const child = Bun.spawn(
  [
    "script",
    "-qefc",
    'stty rows 34 cols 134; s=$(stty -g); /opt/rust/hack tui; rc=$?; test "$(stty -g)" = "$s" || exit 92; exit $rc',
    "/dev/null",
  ],
  { stdin: "pipe", stdout: "pipe", stderr: "pipe", env: process.env },
);
const alarm = setTimeout(() => child.kill(), 41000);
let visible = "";
const reader = (async () => {
  const d = new TextDecoder();
  for await (const b of child.stdout) {
    visible += d.decode(b, { stream: true });
  }
})();
async function until(ok, stage) {
  for (let i = 0; i < 290; i++) {
    if (ok()) return;
    await Bun.sleep(25);
  }
  console.log(stage, actions());
  throw Error(stage);
}
async function send(key) {
  visible = "";
  child.stdin.write(key);
  await child.stdin.flush();
}
try {
  await until(() => visible.includes("not started"), "start choice");
  await send("u");
  await until(
    () =>
      count("up") === 1 &&
      count("logs") >= 1 &&
      visible.includes("dashboard-online"),
    "fresh logs",
  );
  const id = state().current.generationId;
  await send("jR");
  await until(
    () => visible.includes("whole") && visible.includes("project"),
    "no scoped restart",
  );
  assert(count("up") === 1, "no scope expansion");
  await send("r");
  await until(
    () =>
      count("up") === 2 &&
      count("logs") >= 2 &&
      state().current.generationId !== id,
    "recreated",
  );
  await send("d");
  await until(
    () => count("down") === 1 && state().stopped && !state().pending,
    "stop",
  );
  await send("q");
  const code = await child.exited;
  await reader;
  assert(code === 0, "restored terminal");
  assert(
    readdirSync(slot() + "/leases").length === 0 &&
      !existsSync(slot() + "/mutation.lock"),
    "writer and readers released",
  );
  assert(count("up") === 2 && count("down") === 1, "single dispatch");
  console.log(
    "Fresh authored dashboard start, logs, scope refusal, restart, stop and terminal restoration passed.",
  );
} finally {
  clearTimeout(alarm);
  if (child.exitCode === null) child.kill();
}
END
/opt/bun /tmp/tui.mjs
export HACK_NO_INTERACTIVE=1
mkdir -p "$HOME/hooks/.hack"
cd "$HOME/hooks"
/opt/bun /opt/hooks.mjs
PEER
}
if [[ "${HACK_TEST_STANDARD_RELEASE:-}" == 1 ]];then
  reference=$(trial ref "$@")
  actual=$(trial rust "$@")
  [[ -n "$actual" && "$actual" == "$reference" ]] || {
    echo "Standard release engine selection or dispatch differs" >&2
    exit 1
  }
  echo "Standard release engine selection passed ($(grep -c '^{' <<<"$actual") comparisons)."
else
  trial "" "$@"
fi
