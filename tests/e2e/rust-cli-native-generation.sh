#!/usr/bin/env bash
# Compare private generation selection, ownership, status, logs and exec.
# Set HACK_TEST_STANDARD_RELEASE=1 with two standard builds to test automatic
# engine selection on retained, replaced and interrupted storage generations.
# Docker is only the sandbox. The two CLIs use a synthetic client and socket.
set -euo pipefail
if [[ $# != 3 || ! -x $1 || ! -f $1 || ! -f $3 || ! -x $3 ]]; then
  echo "Usage: bash tests/e2e/rust-cli-native-generation.sh RUST_CLI LOCAL_IMAGE REFERENCE_CLI" >&2
  exit 2
fi

test -x "$(dirname "$(realpath "$3")")/hack-config-compiler"
unset DOCKER_HOST DOCKER_CONFIG DOCKER_CONTEXT DOCKER_TLS_VERIFY DOCKER_CERT_PATH
image=$(docker image inspect --format '{{.Id}}' "$2")
[[ "$image" =~ ^sha256:[0-9a-f]{64}$ ]]
passwd_file=$(mktemp)
trap 'rm -f "$passwd_file"' EXIT
printf 'fixture:x:%s:%s:Fixture:/tmp/user:/bin/sh\n' "$(id -u)" "$(id -g)" > "$passwd_file"
docker run --rm --mount "type=bind,src=$passwd_file,dst=/etc/passwd,readonly" --init -i --pull=never --network none --read-only --cap-drop ALL --security-opt no-new-privileges --pids-limit 120 --cpus 2 --user "$(id -u):$(id -g)" --tmpfs "/tmp:exec,rw,nosuid,nodev,size=640m,mode=1777" \
  --mount type=bind,src="$(realpath "$1")",dst=/opt/rust/hack,readonly \
  --mount type=bind,src="$(realpath "$3")",dst=/opt/ref/hack,readonly \
  --mount type=bind,src="$(dirname "$(realpath "$3")")/hack-config-compiler",dst=/opt/ref/hack-config-compiler,readonly \
  --mount type=bind,src="$(command -v bun)",dst=/opt/bun,readonly \
  -w /tmp -e HACK_TEST_STANDARD_RELEASE="${HACK_TEST_STANDARD_RELEASE:-0}" -e HOME=/tmp/user -e HACK_HOME=/tmp/user/.hack -e HACK_DAEMON_DISABLE_DOCKER_EVENTS=1 -e HACK_NO_INTERACTIVE=1 -e HACK_HOST_PROBES_DISABLE=1 -e PATH=/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin:/tmp/user/.local/bin:/tmp/user/.bun/bin:/tmp/user/.hack/bin:/tmp/user/.docker/bin -e HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK=1 -e NO_COLOR=1 "$image" timeout 500 /bin/sh -eu <<'PEER'
umask 077
mkdir -p "$HOME" "$HOME/work"
cd "$HOME/work"

mkdir -p "$HOME/bin"
export PATH="$HOME/bin:$PATH" HACK_DAEMON_AUTOSTART_DISABLE=1

mkdir -p "$HACK_HOME" .hack
echo '{"schema_version":1,"name":"preview","services":{"web":{"image":"example/web:1"}}}' >.hack/hack.config.json
cat >"$HOME/bin/docker" <<'DOCKER'
#!/bin/sh
set -eu
if [ "$1" = info ];then
  test "$2" = --format && test "$3" = '{{json .ID}}' || exit 94
  if [ -f /tmp/late-daemon ] && grep -q info /tmp/actions;then
    echo info >> /tmp/actions
    echo '"other-engine"'
    exit 0
  fi
  echo info >> /tmp/actions
  if [ -f /tmp/offline ];then exit 69;fi
  if [ -f /tmp/different ];then echo '"other-engine"';else echo '"fixture-engine"';fi
  exit 0
fi
if [ "$1" = events ];then echo events >>/tmp/actions;exit 0;fi
if [ "$1" = compose ] && [ "$6" = down ];then
  slot=$(dirname "$(dirname "$(dirname "$5")")")
  test -d "$slot/mutation.lock" && test -f "$slot/mutation.lock/owner" || exit 97
  cp "$slot/receipt.json" /tmp/intent
  printf '%s\n' "$@" >/tmp/compose-args
  echo "compose down" >>/tmp/actions
  if [ -f /tmp/race ];then
    case "$(cat /tmp/race)" in
      during) cp "$slot/receipt.json" "$slot/replacement";mv "$slot/replacement" "$slot/receipt.json";;
      cancel) trap 'exit 143' TERM; touch /tmp/armed;while :;do sleep 1;done;;
    esac
  fi
  if [ -f /tmp/fail ];then echo refused >&2;exit 7;fi
  if [ -f /tmp/remained ];then exit 0;fi
  echo stopping
  touch /tmp/stopped
  exit 0
fi
if [ "$1" = compose ];then
  for key in "$@";do case "$key" in
    exec|logs)
       echo "compose $key" >> /tmp/actions
       test "$2" = -p && test "$4" = -f || exit 83
       if [ -n "${HACK_AMBIENT-}" ];then echo inherited > /tmp/ambient;fi
       lease="$(dirname "$(dirname "$(dirname "$5")")")/leases"
       test -d "$lease" && test "$(ls -1 "$lease"|wc -l)" -eq 1 || exit 84
       test -f "$5" && test "$COMPOSE_DISABLE_ENV_FILE" = "1" && test -z "$COMPOSE_ENV_FILES" && test "$COMPOSE_REMOVE_ORPHANS" = 0 && test -z "$COMPOSE_PROFILES" || exit 82
       printf "%s\n" "$@" >/tmp/compose-args
       if [ "$key" = exec ];then cat;exit 7;fi
       printf 'web-1  | 2026-10-20T12:00:00.000Z hello\n'
       exit 0;;
  esac;done
  exit 92
fi
case "$1" in
  container|network|volume)
   case "$2" in ls|inspect)
     echo "$1 $2" >>/tmp/actions
     if [ "$1" = volume ]; then
       if [ ! -f /tmp/volume-ls ];then exit 0;fi
       if [ "$2" = inspect ] && [ -f /tmp/stopped ] && [ -f /tmp/post-stop ];then cat /tmp/post-stop;exit 0;fi
       if [ "$2" = ls ] && [ -f /tmp/late-volume-list ] && [ "$(grep -c '^volume ls' /tmp/actions)" = 2 ];then exit 0;fi
       if [ "$2" = inspect ] && [ -f /tmp/late-volume ] && [ "$(grep -c '^volume inspect' /tmp/actions)" = 2 ];then cat /tmp/late-volume;exit 0;fi
       if [ "$2" = inspect ] && [ -f /tmp/new-birth ] && [ "$(grep -c '^volume inspect' /tmp/actions)" -ge 3 ];then cat /tmp/new-birth;exit 0;fi
     elif [ -f /tmp/stopped ];then exit 0;fi
     if [ "$1 $2" = "container inspect" ] && [ -f /tmp/race ] && [ "$(cat /tmp/race)" = before ] && [ "$(grep -c '^container inspect' /tmp/actions)" = 3 ];then
        file=$(cat /tmp/receipt-name)
        cp "$file" "$file.tmp"; mv "$file.tmp" "$file"
     fi
     if [ "$1 $2" = "container inspect" ] && [ "$(grep -c '^container inspect' /tmp/actions)" = 2 ];then
        if [ -f /tmp/late-id ];then cat /tmp/late-id;exit 0;fi
        if [ -f /tmp/late-file ];then
          document=$(cat /tmp/late-file)
          cp "$document" "$document.tmp"
          mv "$document.tmp" "$document"
        fi
     fi
     if [ "$1 $2" = "container ls" ] && [ -f /tmp/late-list ] && [ "$(grep -c '^container ls' /tmp/actions)" = 2 ];then
        exit 0
     fi
     cat "/tmp/$1-$2"
     exit 0;;
   esac;;
esac
echo unexpected >>/tmp/actions
exit 91
DOCKER
cat >"$HOME/bin/xdg-open" <<'BROWSER'
#!/bin/sh
printf 'opener %s\n' "$*" >>/tmp/actions
BROWSER
chmod 700 "$HOME/bin/docker" "$HOME/bin/xdg-open"
cat >/tmp/m.mjs <<'END'
import { isDeepStrictEqual } from "node:util";
import {
  readdirSync,
  mkdirSync,
  lstatSync,
  writeFileSync,
  readFileSync,
  existsSync,
  unlinkSync,
} from "node:fs";
import { createHash, createHmac, randomBytes } from "node:crypto";
const hash = (s) => createHash("sha256").update(s).digest("hex");
const id = (path) => {
  const { dev, ino } = lstatSync(path);
  return { dev, ino };
};
const root = process.cwd();
const store = root + "/.hack/.internal/native-compose";
const checkout = {
  ...id(root),
  projectDirectory: id(".hack"),
  gitMarker: null,
};
const instanceId = hash(
  JSON.stringify([root, checkout.dev, checkout.ino, null])
);
const instanceRoot = store + "/" + instanceId;
const receipt = instanceRoot + "/receipt.json";
for (const d of ["generations", "leases"])
  mkdirSync(instanceRoot + "/" + d, { recursive: true, mode: 0o700 });
writeFileSync(store + "/.gitignore", "*\n", { mode: 0o600 });
const identity = {
  checkoutRoot: root,
  repositoryRoot: root,
  instance: null,
  instanceId,
  composeProject: "hack-nc-" + instanceId.slice(0, 32),
  ownerToken: randomBytes(16).toString("hex"),
};
const blank = {
  version: 1,
  identity,
  checkout,
  current: null,
  stopped: true,
  pending: null,
  beforeHooks: null,
};
const token = () => randomBytes(16).toString("hex");
const generationId = token();
const project = identity.composeProject,
  owner = identity.ownerToken;
const path = instanceRoot + "/generations/" + generationId;
mkdirSync(path, { mode: 0o700 });
const labels = {
  "io.hack.native-config.version": "1",
  "io.hack.native-config.instance": project,
  "io.hack.native-config.owner": owner,
};
const workload = {
  ...labels,
  "io.hack.native-config.generation": generationId,
  "io.hack.native-config.workload": "service",
};
const network = project + "_default";
const document = {
  name: project,
  services: { web: { image: "example/web:1", labels: workload } },
  volumes: {},
  networks: { default: { labels, name: network } },
};
const put = (file, v) =>
  writeFileSync(file, JSON.stringify(v), { mode: 0o600 });
const save = (f) => hash(readFileSync(f));
const file = path + "/compose.json";
const manifest = path + "/manifest.json";
put(file, document);
put(manifest, {
  version: 1,
  identity,
  generationId,
  profiles: [],
  documentHash: save(file),
  inputRevision: hash("plan"),
  document: id(file),
});
const anchor = {
  generationId,
  manifestHash: save(manifest),
  manifest: id(manifest),
};
const mac = (key, text) =>
  createHmac("sha256", owner)
    .update("hack.docker-" + key + ".v1\0")
    .update(text)
    .digest("hex");
const selection = mac(
  "engine-selection",
  JSON.stringify([
    Array(10).fill(null),
    process.env.HOME + "/.docker",
    "default",
    "unix:///var/run/docker.sock",
  ])
);
const daemon = mac("daemon-id", "fixture-engine");
const engine = { daemon, selection };
const cm = { id: "c".repeat(64), name: project + "-web-1", project };
const nm = { id: "d".repeat(64), name: network, project };
const base = { version: "1", instance: project, owner };
put("/tmp/container-ls", cm);
put("/tmp/network-ls", nm);
put("/tmp/network-inspect", {
  ...nm,
  ...base,
  driver: "bridge",
  internal: false,
  containers: { [cm.id]: {} },
});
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
  networks: { [network]: { NetworkID: nm.id, Aliases: [cm.name, "web"] } },
};
const set = (path, flag) => {
  if (flag) put(path, 1);
  else if (existsSync(path)) unlinkSync(path);
};

let autoStorage = false;
const call = async (binary, line) => {
  writeFileSync("/tmp/actions", "");
  if (existsSync("/tmp/ambient")) unlinkSync("/tmp/ambient");
  if (existsSync("/tmp/compose-args")) unlinkSync("/tmp/compose-args");
  const child = Bun.spawn(["/opt/" + binary + "/hack", ...line.split(" ")], {
    env: {
      ...process.env,
      ...(autoStorage ? {} : { HACK_RUNTIME_BACKEND: "compose" }),
      HACK_AMBIENT: "private-example",
      COMPOSE_REMOVE_ORPHANS: "1",
      COMPOSE_PROFILES: "outside",
    },
    stdin: new Blob(["stdin-example\n"]),
    stdout: "pipe",
    stderr: "pipe",
  });
  const [rc, out, err] = await Promise.all([
    child.exited,
    child.stdout.text(),
    child.stderr.text(),
  ]);
  if (
    [owner, generationId, "private-example"].some((s) =>
      (err + out).includes(s)
    )
  )
    throw new Error("private field in output");
  if (binary === "rust" && existsSync("/tmp/ambient"))
    throw new Error("unexpected user environment passed to Docker");
  if (readdirSync(instanceRoot + "/leases").length)
    throw new Error("leaked lease");
  if (readFileSync("/tmp/actions", "utf8").includes("unexpected"))
    throw new Error("unexpected command");
  const calls = readFileSync("/tmp/actions", "utf8")
    .trim()
    .split("\n")
    .filter(Boolean);
  const invoked = calls.filter((v) => v.startsWith("compose"));
  if (invoked.length > 1) throw new Error("replayed operation");
  const args = existsSync("/tmp/compose-args")
    ? readFileSync("/tmp/compose-args", "utf8").trim().split("\n")
    : null;
  const normalize = (data) => {
    try {
      return JSON.parse(data);
    } catch {}
    try {
      return data
        .trim()
        .split("\n")
        .map((s) => {
          const record = JSON.parse(s);
          delete record.ts;
          return record;
        });
    } catch {}
    return data;
  };
  return {
    rc,
    out: line.includes("--json") ? normalize(out) : out,
    err,
    invoked,
    args,
    calls,
  };
};
let pairs = 0,
  mismatches = 0;
const keys = ["rc", "out", "err", "invoked", "args", "calls"];
// Exercise an earlier generation without an engine binding. Opening a saved
// site uses only the authenticated document, even for a stopped generation.
{
  const original = JSON.parse(readFileSync(manifest));
  const routed = structuredClone(document);
  const site = "https://web.preview.test";
  const alias = "https://web.signin.test";
  const hostnames = ["web.preview.test", "web.signin.test"];
  const origins = [site, alias];
  const proof = { dev: 1, ino: 2, hash: hash("owned") };
  const route = { service: "web", port: 8080, protocol: "http" };
  routed.networks.ingress = { external: true, name: "hack-dev" };
  routed.services.web.networks = ["default", "ingress"];
  Object.assign(routed.services.web.labels, {
    caddy_0: origins.join(", "),
    "caddy_0.reverse_proxy": "{{upstreams http 8080}}",
    "caddy_0.tls": "internal",
    caddy_ingress_network: "hack-dev",
  });
  routed["x-hack-native-routing"] = {
    version: 1, hostnames, routes: [{ ...route, hostnames, origins }],
    binding: { engineId: "fixture", proxyId: hash("proxy"), networkId: hash("network"), proxyIp: "172.31.0.2" },
    reference: { generationIdentity: generationId, attemptId: token(), intent: proof, reservation: proof },
    resolution: {
      domain: "preview.test", domain_origin: "project", project_origin: site,
      aliases: { oauth: alias }, oauth_alias: "oauth", open_origin: site,
      open_preference: "dev", open_preference_origin: "project",
      routes: { app: { ...route, origin: site, aliases: { oauth: alias } } },
    },
  };
  const publish = (doc) => {
    put(file, doc);
    put(manifest, { ...original, documentHash: save(file) });
    put(receipt, { ...blank, current: { ...anchor, manifestHash: save(manifest) } });
  };
  publish(routed);
  for (const [line, expected] of [
    ["open --json", site],
    ["open app --prefer auto --json", alias],
    ["open --prefer alias", alias],
    ["open www --prefer dev --json", site],
    ["open web --json", null],
    ["open https://external.test --json", null],
    ["open --branch other --json", null],
    ["open --prefer unknown", null],
  ]) {
    const ref = await call("ref", line);
    const rust = await call("rust", line);
    const calls = expected && !line.includes("--json") ? ["opener " + expected] : [];
    if (
      !isDeepStrictEqual(ref, rust) || rust.rc !== (expected ? 0 : 1) ||
      !isDeepStrictEqual(rust.calls, calls) ||
      (expected && line.includes("--json") && !isDeepStrictEqual(rust.out, { url: expected }))
    ) throw new Error("saved route mismatch " + line);
    pairs++;
  }
  // A generation can own a project bridge and use shared ingress. Only
  // membership of the former appears in the project network inventory.
  const routing = routed["x-hack-native-routing"];
  for (const mode of [
    "active", "changed", "missing", "aliases", "created", "stopped",
    "engine", "labels", "stale", "oneoff", "no-membership", "stopped-other",
  ]) {
    const graph = structuredClone(routed);
    const metadata = graph["x-hack-native-routing"];
    if (mode !== "engine") metadata.binding.engineId = "fixture-engine";
    if (mode === "labels") graph.services.web.labels.caddy_0 = alias;
    publish(graph);
    put(receipt, {
      ...JSON.parse(readFileSync(receipt)),
      version: 4, stateVersion: 2, storage: [], engine, stopped: mode.startsWith("stopped"),
    });
    const row = structuredClone(web);
    const endpoint = {
      NetworkID: mode === "changed" ? hash("another") : routing.binding.networkId,
      Aliases: mode === "aliases" ? [cm.name] : [cm.name, "web"],
    };
    if (mode !== "missing") row.networks["hack-dev"] = endpoint;
    if (mode === "oneoff") {
      row.oneoff = "True";
      for (const v of Object.values(row.networks)) v.Aliases = [cm.name];
    }
    if (mode === "created") {
      row.state = "created";
      endpoint.NetworkID = "";
      endpoint.Aliases = null;
    }
    put("/tmp/container-inspect", row);
    put("/tmp/network-inspect", {
      ...nm, ...base, driver: "bridge", internal: false,
      containers: mode === "no-membership" ? {} : { [cm.id]: {} },
    });
    set("/tmp/stopped", mode.startsWith("stopped"));
    set("/tmp/different", mode === "stopped-other");
    set("/tmp/late-id", mode === "stale");
    if (mode === "stale") put("/tmp/late-id", { ...row, networks: web.networks });
    for (const line of [
      "ps", "ps --wide", "ps --json", "exec web true", "logs web --no-follow",
    ]) {
      const ref = await call("ref", line);
      const rust = await call("rust", line);
      const exec = line.startsWith("exec");
      const live = ["active", "engine", "oneoff"].includes(mode);
      const allowed = live || (mode === "stopped" && !exec);
      const expected = allowed ? (exec ? 7 : 0) : 1;
      if (
        !isDeepStrictEqual(ref, rust) || rust.rc !== expected ||
        rust.invoked.length !== Number(allowed && (exec || line.startsWith("logs"))) ||
        (mode === "labels" && rust.calls.length) ||
        (live && line === "ps" && !rust.out.includes(site + " +1")) ||
        (live && line === "ps --wide" && !rust.out.includes(origins.join(", ")))
      ) throw new Error("routed inventory mismatch " + mode + " " + line);
      pairs++;
    }
  }
  set("/tmp/late-id", false);
  set("/tmp/different", false);
  set("/tmp/stopped", false);
  routed.services.web.labels.caddy_0 = "https://other.test";
  publish(routed);
  const ref = await call("ref", "open --json");
  const rust = await call("rust", "open --json");
  if (!isDeepStrictEqual(ref, rust) || rust.rc !== 1 || rust.calls.length || rust.out.error.code !== "E_CONFIG_INVALID")
    throw new Error("disagreeing saved routing labels");
  pairs++;
  put(file, document);
  put(manifest, original);
  if (save(manifest) !== anchor.manifestHash) throw new Error("fixture reset");
}
autoStorage = process.env.HACK_TEST_STANDARD_RELEASE === "1";
// A saved read must also observe storage omitted by a later generation.
// Neither the receipt nor the volume name alone proves a live volume's identity.
{
  const original = JSON.parse(readFileSync(manifest));
  // A preceding route test ends with no container on the project bridge.
  put("/tmp/network-inspect", {
    ...nm, ...base, driver: "bridge", internal: false, containers: { [cm.id]: {} },
  });
  const storage = "cache";
  const name = "hack-" + project.length + "-" + project + "-5-cache";
  const createdAt = "2026-10-15T00:00:00.000000123Z";
  const changed = "2026-10-15T00:00:00.000000124Z";
  const row = { name, storage, createdAt };
  const listed = { name, id: name, project };
  const valid = { ...base, ...listed, storage, createdAt };
  const root = instanceRoot + "/storage-witnesses";
  const directory = root + "/" + hash(name);
  const journal = directory + "/carrier.json";
  mkdirSync(directory, { recursive: true, mode: 0o700 });
  function witness(mode) {
    const reference = {
      version: 1, volume: row, root: id(root), directory: id(directory),
      expectation: { dev: 1, ino: 2, hash: hash("expected") },
      completion: { dev: 1, ino: 3, hash: hash("complete") },
    };
    const w = {
      name, storage, admission: "initial-create", originalVolume: null,
      engineId: mode === "other-engine" ? "wrong" : "fixture-engine", generationId, pendingToken: token(),
      state: "enrolled", reference,
    };
    if (mode === "enrolled") return w;
    if (mode === "adopted") {
      w.admission = "explicit-adoption";
      w.originalVolume = row;
    }
    w.carrier = reference.kind = "directory-xattr";
    w.artifact = reference.artifact = {
      version: 1, imageId: "sha256:" + hash("helper"), platform: "linux/arm64",
      bunVersion: mode === "old-helper" ? "1.4.2" : "1.4.4", kernelAbi: 1,
      bunHash: hash("binary"), libcHash: hash("libc"), helperHash: hash("source"),
    };
    reference.version = 3;
    w.carrierJournalToken = reference.carrierJournalToken = token();
    if (mode === "different-birth") reference.volume = { ...row, createdAt: changed };
    if (mode === "different-pin") reference.artifact = { ...w.artifact, bunHash: hash("changed") };
    if (mode === "different-directory") reference.directory.ino++;
    if (mode === "no-journal") set(journal, false);
    else put(journal, {
      version: 1, revision: 9, intent: null,
      token: mode === "different-token" ? token() : w.carrierJournalToken,
    });
    return w;
  }
  const enrolled = ["enrolled", "adopted", "xattr", "old-helper", "other-engine"];
  const uncertain = ["different-directory", "no-journal", "different-token"];
  const invalid = ["different-birth", "different-pin"];
  const cases = [
    ...enrolled, ...uncertain, ...invalid, "declared-late-birth",
    "retained", "removed-mount", "stopped", "stopped-daemon", "stopped-selection", "stopped-declared", "legacy", "declared",
    "missing", "legacy-missing", "declared-missing", "changed", "late-birth", "late-list",
    "owner", "storage", "project", "extra", "bad-time", "duplicate",
  ];
  for (const mode of cases) {
    const doc = structuredClone(document);
    if (mode !== "removed-mount") {
      doc.volumes[storage] = {
        name, labels: { ...labels, "io.hack.native-config.storage": storage },
      };
      doc.services.web.volumes = [
        { type: "volume", source: storage, target: "/data", read_only: false },
      ];
    }
    put(file, doc);
    put(manifest, { ...original, documentHash: save(file) });
    const state = {
      ...blank, version: 4, stateVersion: 2, storage: [row], engine,
      current: { ...anchor, manifestHash: save(manifest) },
      stopped: mode.startsWith("stopped"),
    };
    if (mode === "stopped-selection") state.engine = { ...engine, selection: hash("different") };
    set("/tmp/different", mode === "stopped-daemon" || mode === "stopped-declared");
    if (mode.startsWith("legacy")) {
      state.stateVersion = 1;
      delete state.storage;
    } else if (mode.startsWith("declared") || mode === "stopped-declared") state.storage = [];
    else if ([...enrolled, ...uncertain, ...invalid].includes(mode)) {
      state.stateVersion = 3;
      state.storageWitnesses = [witness(mode)];
    }
    const priorJournal = () => existsSync(journal) ? save(journal) : null;
    const before = priorJournal();
    put(receipt, state);
    const saved = save(receipt);
    put("/tmp/container-inspect", web);
    set("/tmp/stopped", state.stopped);
    const listing = { ...listed };
    const observation = { ...valid };
    if (mode === "storage") observation.storage = "another";
    if (mode === "owner") observation.owner = token();
    if (mode === "project") listing.project = observation.project = "elsewhere";
    if (mode === "changed") observation.createdAt = changed;
    if (mode === "bad-time") observation.createdAt = "not-a-time";
    if (mode === "extra") {
      listing.id = listing.name = observation.id = observation.name = name + "-extra";
    }
    put("/tmp/volume-ls", listing);
    if (mode.endsWith("missing")) set("/tmp/volume-ls", false);
    if (mode === "duplicate")
      writeFileSync("/tmp/volume-ls", [listing, listing].map(v => JSON.stringify(v)).join("\n"));
    put("/tmp/volume-inspect", observation);
    set("/tmp/late-volume", mode.endsWith("late-birth"));
    if (mode.endsWith("late-birth")) put("/tmp/late-volume", { ...valid, createdAt: changed });
    set("/tmp/late-volume-list", mode === "late-list");
    // No storage deletion or workload starts can use this stop path.
    // This sandbox has no compatibility executable.
    if (["xattr","retained","legacy","declared","no-journal"].includes(mode)) {
      const blockedCommands = ["exec web true","run web true","down --remove-data --yes --json","up -d --json","restart --json"];
      for (const line of blockedCommands) {
        const blocked = await call("rust", line);
        if (blocked.rc !== 127 || blocked.calls.length || save(receipt) !== saved ||
            priorJournal() !== before || existsSync(instanceRoot + "/mutation.lock"))
          throw new Error("storage reader authorized an effect " + mode + " " + line);
      }
    }
    const commands = ["ps --json", "logs web --no-follow"];
    if (uncertain.includes(mode)) commands.push("ps");
    for (const line of commands) {
      const ref = await call("ref", line);
      const rust = await call("rust", line);
      const ok = [...enrolled, ...uncertain, "retained","removed-mount","stopped","legacy","declared","declared-missing"].includes(mode);
      if (line === "ps --json" && ok && ref.out?.data?.pending !== uncertain.includes(mode))
        throw new Error("unexpected pending observation " + mode);
      if (ref.rc !== Number(!ok) || ref.invoked.length !== Number(ok && line.startsWith("logs")))
        throw new Error("unexpected storage reference " + mode + " " + line + " exit " + ref.rc);
      if (invalid.includes(mode) && (ref.calls.length || rust.calls.length))
        throw new Error("invalid witness reached Docker");
      if (priorJournal() !== before || save(receipt) !== saved || save(file) !== hash(JSON.stringify(doc)) ||
          existsSync(instanceRoot + "/mutation.lock"))
        throw new Error("storage read mutated saved state " + mode);
      const diff = keys.filter(key => !isDeepStrictEqual(rust[key], ref[key]));
      if (diff.length) {
        console.error("saved storage mismatch", mode, line, diff.join(","));
        mismatches++;
      }
      pairs++;
    }
    // Capture an observed birth before the pending stop. A legacy volume
    // must exist. A declaration alone may still have no volume.
    const capture = mode === "legacy" || mode === "declared";
    const stops = ["stop"];
    if (capture || ["retained","xattr"].includes(mode)) stops.push("interrupted","during","failed","replaced");
    if (capture) stops.push("before", "recover-drift");
    for (const stop of stops) {
      const drift = stop === "before" || stop === "recover-drift";
      const recovering = stop === "interrupted" || stop === "recover-drift";
      const line = recovering ? "down --recover --json" : "down --json";
      const initial = structuredClone(state);
      const expected = capture ? { ...initial, stateVersion: 2, storage: [row] } : initial;
      if (recovering) initial.pending = { ...initial.current, token: token(), operation: "down" };
      const read = async (binary) => {
        put(receipt, initial);
        set("/tmp/intent", false);
        set("/tmp/stopped", initial.stopped);
        set("/tmp/fail", stop === "failed");
        set("/tmp/race", stop === "during");
        if (stop === "during") writeFileSync("/tmp/race", "during");
        set("/tmp/new-birth", drift);
        if (drift) put("/tmp/new-birth", { ...valid, createdAt: changed });
        set("/tmp/post-stop", stop === "replaced");
        if (stop === "replaced") put("/tmp/post-stop", { ...valid, createdAt: changed });
        const result = await call(binary,line);
        const intent = existsSync("/tmp/intent") ? JSON.parse(readFileSync("/tmp/intent")) : null;
        const after = JSON.parse(readFileSync(receipt));
        if (priorJournal() !== before || existsSync(instanceRoot + "/mutation.lock") ||
            save(file) !== hash(JSON.stringify(doc)) || save(manifest) !== initial.current.manifestHash)
          throw new Error("retained stop changed a protected file " + mode);
        for (const savedState of [intent, after].filter(Boolean)) {
          for (const key of ["identity","checkout","current","version","stateVersion","engine","storage","storageWitnesses","beforeHooks"]) {
            if (!isDeepStrictEqual(savedState[key], expected[key]))
              throw new Error("lost stop evidence " + mode + " " + key);
          }
          if (binary === "rust" && ["storage","storageWitnesses"].some(key =>
            JSON.stringify(savedState[key]) !== JSON.stringify(expected[key])))
            throw new Error("Rust reordered the saved witness " + mode);
          const pending = savedState.pending;
          if (pending && (pending.operation !== "down" ||
              pending.generationId !== initial.current.generationId ||
              pending.manifestHash !== initial.current.manifestHash ||
              !isDeepStrictEqual(pending.manifest, initial.current.manifest) ||
              !/^[a-f0-9]{32}$/.test(pending.token) ||
              (recovering && pending.token !== initial.pending.token)))
            throw new Error("changed stop identity " + mode);
        }
        if (result.invoked.length && (!intent?.pending ||
            result.args.slice(5).join(" ") !== "down --remove-orphans" ||
            !!intent.pending.recoveryToken !== recovering))
          throw new Error("invalid retained stop " + mode);
        return { ...result, stopped: after.stopped, pending: !!after.pending };
      };
      const ref = await read("ref");
      const rust = await read("rust");
      const canStop = !drift && (capture || mode !== "other-engine" &&
        [...enrolled,"retained","removed-mount","stopped","declared-missing"].includes(mode));
      const completed = canStop && (stop === "stop" || recovering);
      if (ref.rc !== Number(!completed) || ref.invoked.length !== Number(canStop) ||
          (completed && (!ref.stopped || ref.pending || !ref.out?.data?.dataRetained)) ||
          (!completed && (canStop || drift) && !ref.pending))
        throw new Error("unexpected retained reference " + mode + " " + stop);
      // Rust refuses immediately on receipt or volume replacement.
      // TypeScript completes more read-only checks after the same stop.
      const proof = ["container ls","volume ls","volume inspect","network ls",
        "volume inspect","container ls","volume ls","network ls"];
      const later = ref.calls.slice(rust.calls.length);
      const early = isDeepStrictEqual(rust.calls,ref.calls.slice(0,rust.calls.length)) && (
        (stop === "during" && rust.calls.at(-1) === "compose down" &&
          later.every(v => proof.includes(v) || v === "info")) ||
        (stop === "replaced" && capture &&
          isDeepStrictEqual(rust.calls.slice(-9), ["compose down", ...proof]) &&
          isDeepStrictEqual(later, ["info", ...proof]))
      );
      const diff = [...keys,"stopped","pending"].filter(k =>
        !(k === "calls" && early) && !isDeepStrictEqual(ref[k], rust[k]));
      if (!diff.length && ["failed", "during"].includes(stop)) {
        set("/tmp/fail", false);
        set("/tmp/race", false);
        const retry = await call("ref","down --recover --json");
        const stopped = JSON.parse(readFileSync(receipt));
        if (retry.rc || retry.invoked.length !== 1 || !stopped.stopped || stopped.pending ||
            !isDeepStrictEqual(stopped.storageWitnesses,initial.storageWitnesses) ||
            !isDeepStrictEqual(stopped.storage,expected.storage) || priorJournal() !== before)
          throw new Error("TypeScript could not recover a Rust stop " + mode);
      }
      if (diff.length) {
        console.error("retained stop mismatch", mode, stop, diff.join(","));
        mismatches++;
      }
      pairs++;
      for (const key of ["post-stop","race","fail","intent","new-birth"]) set("/tmp/" + key, false);
    }
  }
  for (const key of ["volume-ls", "volume-inspect", "late-volume", "late-volume-list", "stopped", "different"])
    set("/tmp/" + key, false);
  put(file, document);
  put(manifest, original);
  if (save(manifest) !== anchor.manifestHash) throw new Error("storage fixture restore");
}
autoStorage = false;
for (const mode of [
  "online",
  "late-daemon",
  "late-id",
  "late-list",
  "stopped",
  "changed",
  "empty",
  "tampered",
  "transient",
  "conflict",
  "damaged",
  "pending",
  "alias",
  "unavailable",
  "unknown",
  "unhealthy",
  "dup",
  "notOwned",
  "extra",
  "stoppedLive",
  "released",
  "exited",
  "oneoff",
  "missingMember",
  "wrongBridge",
  "falseEmpty",
  "endpoint",
  "otherMember",
  "endpointExtra",
  "mix",
  "created",
]) {
  const current = {
    ...blank,
    version: 4,
    stateVersion: 2,
    storage: [],
    engine,
    current: anchor,
    stopped: ["stopped","stoppedLive","released"].includes(mode),
  };
  if (mode === "pending") {
    current.pending = { ...anchor, token: token(), operation: "up" };
    current.current = null;
  }
  set("/tmp/different", mode === "changed" || mode === "released");
  set("/tmp/late-daemon", mode === "late-daemon");
  set("/tmp/late-list", mode === "late-list");
  set("/tmp/late-id", mode === "late-id");
  if (mode === "late-id") put("/tmp/late-id", { ...web, owner: token() });
  set("/tmp/stopped", ["stopped","empty","released"].includes(mode));
  set("/tmp/offline", mode === "unavailable");
  const c = structuredClone(web);
  const bridge = {
    ...nm,
    ...base,
    driver: "bridge",
    internal: false,
    containers: { [cm.id]: {} },
  };
  switch (mode) {
    case "conflict":
      c.owner = token();
      break;
    case "transient":
      c.state = "restarting";
      break;
    case "unhealthy":
      c.health = "unhealthy";
      break;
    case "unknown":
      c.state = "unsupported";
      break;
    case "alias":
      c.networks[network].Aliases = [cm.name];
      break;
    case "exited":
      c.state = "exited";
      c.exitCode = 19;
      bridge.containers = {};
      break;
    case "oneoff":
      c.oneoff = "True";
      c.networks[network].Aliases = [cm.name];
      break;
    case "missingMember":
      bridge.containers = {};
      break;
    case "wrongBridge":
      bridge.driver = "other";
      break;
    case "falseEmpty":
      c.networks = {};
      break;
    case "endpoint":
      c.networks[network].NetworkID = "b".repeat(64);
      break;
    case "otherMember":
      bridge.containers["a".repeat(64)] = {};
      break;
    case "endpointExtra":
      c.networks.outside = {};
      break;
    case "mix":
      c.project = "other";
      break;
    case "created":
      c.state = "created";
      c.networks[network] = { NetworkID: "", Aliases: null };
      bridge.containers = {};
      break;
  }
  put("/tmp/container-inspect", c);
  put("/tmp/network-inspect", bridge);
  const row = mode === "notOwned" ? { ...cm, project: "other" } : cm;
  writeFileSync(
    "/tmp/container-ls",
    JSON.stringify(row) +
      (mode === "dup"
        ? "\n" + JSON.stringify(row)
        : mode === "extra"
          ? "\n" +
            JSON.stringify({
              ...cm,
              id: "a".repeat(64),
              name: project + "-job-1",
            })
          : "")
  );
  if (mode === "tampered")
    current.engine = { ...engine, selection: hash("tampered") };
  if (mode === "damaged")
    current.current = { ...anchor, manifestHash: hash("tampered") };
  put(receipt, current);
  let cases = ["ps --json", "ps", "logs --no-follow", "exec web -- true"];
  if (["online", "stopped", "damaged", "changed", "pending"].includes(mode))
    cases.push("open", "open web --json", "open --branch qa --json");
  if (["online", "stopped", "changed", "pending", "unavailable"].includes(mode))
    cases.push(
      "ps --wide",
      "logs --no-follow web --json",
      "logs --no-follow --tail 12 web",
      "logs --no-follow nope",
      "exec nope -- true",
      "exec web --workdir /srv -- sh -c true",
      "exec web --json -- true",
      "logs --no-follow --json",
      "logs web --follow --json"
    );
  for (const line of cases) {
    const reference = await call("ref", line);
    const rust = await call("rust", line);
    if (mode === "released" && line === "ps --json" && reference.rc !== 0)
      throw new Error("empty stopped generation did not release the engine");
    if (line.startsWith("open") && (rust.rc !== 1 || rust.invoked.length))
      throw new Error("saved route lookup ran a process or succeeded without a route");
    if (
      mode === "online" &&
      line === "exec web -- true" &&
      (reference.rc !== 7 ||
        reference.out !== "stdin-example\n" ||
        reference.invoked.length !== 1)
    )
      throw new Error("reference exec did not run");
    if (
      mode === "online" &&
      line === "logs --no-follow" &&
      (reference.rc !== 0 || !reference.out.includes("hello"))
    )
      throw new Error("reference logs did not run");
    if (
      mode.startsWith("late-") &&
      (reference.invoked.length ||
        rust.invoked.length ||
        reference.rc === 0 ||
        rust.rc === 0)
    )
      throw new Error("late mutation ran a process");
    const different = keys.filter(
      (k) => !isDeepStrictEqual(reference[k], rust[k])
    );
    if (different.length) {
      mismatches++;
      console.log(
        "mismatch",
        mode,
        line,
        different.join(","),
        reference.rc,
        rust.rc
      );
    }
    pairs++;
  }
}

put("/tmp/container-ls", cm);
put("/tmp/network-inspect", {
  ...nm,
  ...base,
  driver: "bridge",
  internal: false,
  containers: { [cm.id]: {} },
});
const stopCase = async (binary, line, mode) => {
  const saved = {
    ...blank,
    version: 4,
    stateVersion: 2,
    storage: [],
    engine,
    current: anchor,
    stopped: mode === "stopped",
  };
  if (mode === "pending" || mode === "interrupted" || mode === "recovered") {
    saved.pending = {
      ...anchor,
      token: token(),
      operation: mode === "pending" ? "up" : "down",
    };
    if (mode === "pending") saved.current = null;
    if (mode === "recovered") saved.pending.recoveryToken = token();
  }
  if (mode === "tampered")
    saved.engine = { ...engine, selection: hash("tampered") };
  if (mode === "unknown")
    saved.current = { ...anchor, manifestHash: hash("bad") };
  set("/tmp/different", mode === "changed");
  set("/tmp/stopped", mode === "stopped" || mode === "empty");
  set("/tmp/fail", mode === "fail");
  set("/tmp/remained", mode === "remained");
  set("/tmp/late-daemon", mode === "late-daemon");
  put("/tmp/container-inspect", {
    ...web,
    ...(mode === "mismatch" ? { owner: token() } : {}),
  });
  put(receipt, saved);
  if (existsSync("/tmp/intent")) unlinkSync("/tmp/intent");
  const result = await call(binary, line);
  if (existsSync(instanceRoot + "/mutation.lock"))
    throw new Error("lock left by settled writer");
  const after = JSON.parse(readFileSync(receipt));
  const intent = existsSync("/tmp/intent")
    ? JSON.parse(readFileSync("/tmp/intent"))
    : null;
  const describe = (row) => {
    if (!row) return null;
    if (
      !isDeepStrictEqual(row.identity, identity) ||
      !isDeepStrictEqual(row.checkout, checkout)
    )
      throw new Error("identity changed");
    if (row.current && !isDeepStrictEqual(row.current, saved.current ?? anchor))
      throw new Error("changed anchor " + mode);
    const p = row.pending;
    if (
      p &&
      (!/^[a-f0-9]{32}$/.test(p.token) ||
        p.generationId !== anchor.generationId ||
        p.manifestHash !== anchor.manifestHash ||
        !isDeepStrictEqual(p.manifest, anchor.manifest))
    )
      throw new Error("invalid intent");
    if (p && saved.pending && p.token !== saved.pending.token)
      throw new Error("lost original intent");
    if (p?.recoveryToken && !/^[a-f0-9]{32}$/.test(p.recoveryToken))
      throw new Error("invalid recovery token");
    return {
      fields: Object.keys(row).sort(),
      version: row.version,
      stateVersion: row.stateVersion,
      engine: row.engine,
      storage: row.storage,
      current: !!row.current,
      stopped: row.stopped,
      operation: p?.operation,
      recovery: !!p?.recoveryToken,
    };
  };
  if (result.invoked.length) {
    if (
      !intent?.pending ||
      result.args.slice(5).join(" ") !== "down --remove-orphans"
    )
      throw new Error("stop without intent");
    if (mode === "fail" || mode === "remained") {
      if (!after.pending || after.stopped || result.rc !== 1)
        throw new Error("uncertain stop completed");
    } else if (result.rc !== 0 || !after.stopped || after.pending)
      throw new Error("stop did not settle");
  }
  if (typeof result.out === "string")
    result.out = result.out.replace(
      /(\d+(\.\d+)?s|\d+ms)(?=\n|$)/g,
      "DURATION"
    );
  return { ...result, after: describe(after), intent: describe(intent) };
};
for (const mode of [
  "online",
  "stopped",
  "pending",
  "interrupted",
  "recovered",
  "changed",
  "mismatch",
  "fail",
  "remained",
  "empty",
  "tampered",
  "unknown",
  "late-daemon",
]) {
  const cases = ["down --json", "down --recover --json"];
  if (mode === "online" || mode === "stopped")
    cases.push(
      "down",
      "down --remove-data --yes --json",
      "down --remove-data --yes"
    );
  for (const line of cases) {
    const reference = await stopCase("ref", line, mode);
    const rust = await stopCase("rust", line, mode);
    if (mode === "online" && reference.invoked.length !== 1)
      throw new Error("fixture did not stop");
    const different = [...keys, "after", "intent"].filter(
      (k) => !isDeepStrictEqual(reference[k], rust[k])
    );
    if (different.length) {
      console.log(
        "stop mismatch",
        mode,
        line,
        different.join(","),
        reference.rc,
        rust.rc
      );
      mismatches++;
    }
    pairs++;
  }
}
set("/tmp/late-daemon", false);
set("/tmp/stopped", false);

// Adversarial Rust-only cases. Replace an otherwise identical private file
// between scans. No command may execute or resume in the companion.
const clean = {
  ...blank,
  version: 4,
  stateVersion: 2,
  storage: [],
  engine,
  current: anchor,
  stopped: false,
};
put("/tmp/container-inspect", web);
put("/tmp/network-inspect", {
  ...nm,
  ...base,
  driver: "bridge",
  internal: false,
  containers: { [cm.id]: {} },
});
put(receipt, clean);

// Race the saved action at both sides of the only child. None of these
// cases is permitted to publish success, remove data or replay down.
for (const fault of ["before", "during", "cancel"]) {
  put(receipt, clean);
  put("/tmp/container-inspect", web);
  set("/tmp/stopped", false);
  writeFileSync("/tmp/race", fault);
  writeFileSync("/tmp/receipt-name", receipt);
  writeFileSync("/tmp/actions", "");
  const child = Bun.spawn(["/opt/rust/hack", "down", "--json"], {
    env: { ...process.env, HACK_RUNTIME_BACKEND: "compose" },
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
  });
  if (fault === "cancel") {
    const limit = Date.now() + 10000;
    while (
      !existsSync("/tmp/armed") &&
      Date.now() < limit &&
      child.exitCode === null
    )
      await Bun.sleep(10);
    if (!existsSync("/tmp/armed")) throw new Error("child did not start");
    child.kill("SIGTERM");
  }
  const [rc, out, err] = await Promise.all([
    child.exited,
    child.stdout.text(),
    child.stderr.text(),
  ]);
  if ([owner, generationId].some((v) => (err + out).includes(v)))
    throw new Error("private state in diagnostics");
  if (rc !== (fault === "cancel" ? 143 : 1))
    throw new Error("bad exit on " + fault + ": " + rc);
  const state = JSON.parse(readFileSync(receipt));
  if (state.stopped || state.pending?.operation !== "down")
    throw new Error("lost recovery state on " + fault);
  const calls = readFileSync("/tmp/actions", "utf8")
    .split("\n")
    .filter((l) => l === "compose down");
  if (
    calls.length !== (fault === "before" ? 0 : 1) ||
    existsSync(instanceRoot + "/mutation.lock")
  )
    throw new Error("unsafe retry on " + fault);
  unlinkSync("/tmp/race");
}
put(receipt, clean);
set("/tmp/stopped", false);

// The sandbox contains no host socket. Cross-check CLI and socket identities,
// and never retry the CLI if an admitted socket subsequently disappears.
const socket = "/tmp/engine.sock";
const host = "unix://" + socket;
const bound = mac(
  "engine-selection",
  JSON.stringify([
    Array(10).fill(null),
    process.env.HOME + "/.docker",
    "default",
    host,
  ])
);
process.env.DOCKER_HOST = host;
put(receipt, { ...clean, engine: { daemon, selection: bound } });
for (const mode of ["agree", "disagree", "lost", "replaced"]) {
  let reads = 0;
  const server = Bun.serve({
    unix: socket,
    fetch(request) {
      if (request.method !== "GET" || new URL(request.url).pathname !== "/info")
        return new Response(null, { status: 404 });
      reads++;
      if (mode === "lost" && reads > 1)
        return new Response(null, { status: 503 });
      const changed = mode === "disagree" || (mode === "replaced" && reads > 1);
      return Response.json({ ID: changed ? "unrelated" : "fixture-engine" });
    },
  });
  try {
    const check = await call("rust", "exec web -- true");
    const allowed = mode === "agree";
    if (
      reads !== (mode === "disagree" ? 1 : 2) ||
      check.rc !== (allowed ? 7 : 1) ||
      check.invoked.length !== Number(allowed) ||
      check.calls.filter((v) => v === "info").length !== 1
    )
      throw new Error(
        "socket binding " +
          mode +
          ": reads=" +
          reads +
          " status=" +
          check.rc +
          " actions=" +
          check.calls.join("/")
      );
  } finally {
    await server.stop(true);
    if (existsSync(socket)) unlinkSync(socket);
  }
}
delete process.env.DOCKER_HOST;
put(receipt, clean);
writeFileSync("/tmp/late-file", file);
const denied = await call("rust", "exec web -- true");
if (
  denied.rc !== 1 ||
  denied.invoked.length ||
  !denied.err.includes("E_CONFIG_INVALID")
)
  throw new Error("replaced document admitted");
console.log({ pairs, mismatches });
if (mismatches) process.exit(1);
END
/opt/bun --no-install /tmp/m.mjs
PEER
