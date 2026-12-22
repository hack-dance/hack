#!/usr/bin/env bash
# Compare a single restart under env apply. A decoy executable must never run.
# Only synthetic inputs are mounted. There is no access to a Docker socket.
set -euo pipefail
if [[ $# != 3 || ! -x $1 || ! -f $1 || ! -f $3 || ! -x $3 ]]; then
  echo "Usage: bash tests/e2e/rust-cli-env-apply.sh RUST_CLI LOCAL_IMAGE REFERENCE_CLI" >&2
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
  --mount type=bind,src="$(dirname "$(realpath "$3")")/hack-config-compiler",dst=/opt/ref/hack-config-compiler,readonly \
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
import { createHash } from "node:crypto";
import { mkdirSync, unlinkSync, writeFileSync } from "node:fs";
const root = process.cwd();
mkdirSync("/tmp/empty");
const path = process.env.HACK_HOME + "/projects.json";
const seed = {
  id: "demo",
  name: "preview",
  repoRoot: root,
  projectDir: root + "/.hack",
  projectDirName: ".hack",
  createdAt: "2026-01-01T00:00:00Z",
  lastSeenAt: "2026-01-01T00:00:00Z",
};
await Bun.write(path, JSON.stringify({ version: 1, projects: [seed] }));
writeFileSync(
  "/tmp/user/bin/hack",
  "#!/bin/sh\ntouch /tmp/wrong-cli\nexit 83\n",
  { mode: 0o700 },
);
const lines = [
  "",
  "--service web",
  "--service db --branch qa",
  "--branch=-Grüße",
  "--env development",
  "--env default --service web",
  "--env Bad!",
  "--project preview --service web",
  "--project nope",
  "--project preview --path .",
  "--path /tmp/empty",
  "--path /tmp/missing",
  "--path /tmp/user/work --branch=-",
  "--service global",
  "--service invalid!",
  "--project AbCd",
  "--project My_Project",
  "--project bad!",
  "--project=--",
  "--project bad! --path .",
];
const docs = [
  {
    schema_version: 1,
    name: "preview",
    services: { web: { image: "example/web:1" } },
  },
  { schema_version: 1, name: "café", services: { web: { image: 9 } } },
];
let bad = 0,
  count = 0;
const dir =
  process.env.HACK_HOME +
  "/env-migrations/" +
  createHash("sha256").update(root).digest("hex");
mkdirSync(dir, { recursive: true, mode: 0o700 });
const login = { HACK_AUTOSTART_LOGIN: "1", HACK_AUTOSTART_PROJECT_ID: "demo" };
const candidate = {
  HACK_CANDIDATE_DEFAULT: "native",
  HACK_CANDIDATE_ENTRYPOINT: "hack-next",
  HACK_CANDIDATE_CLI_HOME: "/tmp/candidate",
  HACK_CANDIDATE_NATIVE_HOME: "/tmp/native",
  HACK_NATIVE_BINARY: "/tmp/user/bin/hack",
};
const bare = {
  HACK_CANDIDATE_DEFAULT: "native",
  HACK_CANDIDATE_ENTRYPOINT: "hack-next",
  HACK_NATIVE_BINARY: "/tmp/user/bin/hack",
};
const extraCases = [
  login,
  candidate,
  { ...login, ...candidate },
  bare,
  { ...candidate, HACK_NATIVE_HOME: "/tmp/unrelated" },
  { ...candidate, HACK_NATIVE_BINARY: "relative" },
  { ...candidate, HACK_CANDIDATE_NATIVE_HOME: "" },
  { ...login, HACK_AUTOSTART_LOGIN: "0", HACK_DAEMON_LOGIN_SERVICE: "1" },
];
const ordinaryCases = [
  0,
  1,
  "applying",
  "rolling_back",
  "cleaning",
  "cleaned",
  "complete",
  "rolled_back",
  "invalid",
  "wrong-root",
];
const launches = [
  { extra: {}, states: ordinaryCases },
  ...extraCases.map((extra) => ({ extra, states: [0] })),
];
for (const [idx, { extra, states }] of launches.entries()) {
  // Finish the journal exercise before testing launch settings.
  if (idx === 1) unlinkSync(dir + "/journal.json");
  for (const n of states) {
    if (typeof n === "number")
      await Bun.write(".hack/hack.config.json", JSON.stringify(docs[n]));
    else
      writeFileSync(
        dir + "/journal.json",
        JSON.stringify({
          version: 1,
          kind: "hack-env-migration",
          state: n === "wrong-root" ? "complete" : n,
          project: { projectRoot: n === "wrong-root" ? "/tmp/other" : root },
        }),
        { mode: 0o600 },
      );
    for (const args of idx
      ? [
          "",
          "--service web",
          "--branch qa --env test",
          "--project preview",
          "--project absent",
          "--service global",
          "--project preview --path .",
          "--path /tmp/empty",
        ]
      : typeof n === "number"
        ? lines
        : [
            "--project preview",
            "--path . --service web",
            "--branch qa --env test",
          ]) {
      for (const json of [true, false]) {
        const line = "env apply" + (args ? " " + args : "");
        const replies = [];
        for (const cli of ["/opt/ref/hack", "/opt/rust/hack"]) {
          const child = Bun.spawn(
            [cli, ...line.split(" "), ...(json ? ["--json"] : [])],
            {
              env: {
                ...process.env,
                HACK_RUNTIME_BACKEND: "native",
                ...extra,
                HACK_MCP_COMMAND: "/tmp/user/bin/hack",
              },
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
          replies.push({ rc, out: json && out ? JSON.parse(out) : out, err });
        }
        count++;
        const [a, b] = replies;
        if (a.rc !== 1 || !Bun.deepEquals(a, b)) {
          bad++;
          if (bad < 10)
            console.log(
              idx,
              n,
              JSON.stringify(args),
              json,
              a.rc,
              a.out?.error?.code,
              a.err.slice(0, 95),
              b.rc,
              b.out?.error?.code,
              b.err.slice(0, 95),
            );
        }
      }
    }
  }
}
console.log(count + " restart pairs, " + bad + " differences.");
if (bad || count !== 256) process.exit(1);
END
/opt/bun --no-install /tmp/m.mjs
test ! -f /tmp/wrong-cli
PEER
