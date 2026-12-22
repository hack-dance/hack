#!/usr/bin/env bash
# Compare argument and lookup errors outside a project, with an isolated home
# for every invocation and no runtime socket, network or sibling companion.
set -euo pipefail
if [[ $# != 3 || ! -x $1 || ! -f $1 || ! -f $3 || ! -x $3 ]]; then
  echo "Usage: bash tests/e2e/rust-cli-selection.sh RUST_CLI LOCAL_IMAGE REFERENCE_CLI" >&2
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
  --mount type=bind,src="$(dirname "$(realpath "$3")")/hack-config-compiler",dst=/opt/rust/hack-config-compiler,readonly \
  --mount type=bind,src="$(realpath packages/hack-cli/commands.jsonl)",dst=/opt/commands.jsonl,readonly \
  --mount type=bind,src="$(command -v bun)",dst=/opt/bun,readonly \
  -w /tmp -e HOME=/tmp/user -e HACK_HOME=/tmp/user/.hack -e HACK_DAEMON_DISABLE_DOCKER_EVENTS=1 -e HACK_NO_INTERACTIVE=1 -e HACK_HOST_PROBES_DISABLE=1 -e PATH=/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin:/tmp/user/.local/bin:/tmp/user/.bun/bin:/tmp/user/.hack/bin:/tmp/user/.docker/bin -e HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK=1 -e NO_COLOR=1 "$image" timeout 500 /bin/sh -eu <<'PEER'
umask 077
mkdir -p "$HOME" "$HOME/work"
cd "$HOME/work"
export HACK_DAEMON_AUTOSTART_DISABLE=1
cat >/tmp/selection.mjs <<'END'
import { mkdirSync, readFileSync } from "node:fs";
import { isDeepStrictEqual } from "node:util";
import { strict as check } from "node:assert";
const directory = "/tmp/empty";
mkdirSync(directory, { recursive: true });
let count = 0;
let mismatches = 0;
async function run(who, line, backend) {
  const args = line.split(" ");
  const root = "/tmp/sandbox/" + who + "/" + count;
  mkdirSync(root, { recursive: true });
  const child = Bun.spawn(["/opt/" + who + "/hack", ...args], {
    cwd: directory,
    env: {
      ...process.env,
      HOME: root,
      HACK_HOME: root + "/.hack",
      HACK_RUNTIME_BACKEND: backend,
    },
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
  });
  const [rc, out, err] = await Promise.all([
    child.exited,
    child.stdout.text(),
    child.stderr.text(),
  ]);
  check(
    !child.signalCode && rc !== 127,
    "unexpected failure " + who + " " + line,
  );
  let stdout = out;
  if (line.startsWith("host ps ") && line.endsWith("--json") && rc === 0) {
    const doc = JSON.parse(out);
    check(
      new Date(doc.generatedAt).toISOString() === doc.generatedAt,
      "invalid timestamp",
    );
    stdout = out.replace(doc.generatedAt, "TIMESTAMP");
  }
  if (line === "config set --global name demo") {
    const file = root + "/.hack/hack.config.json";
    check(
      JSON.parse(readFileSync(file, "utf8")).name === "demo",
      "config should persist",
    );
    stdout = out.replace(file, "CONFIG");
  }
  return { rc, stdout, err };
}
async function compare(line, backend) {
  const a = await run("ref", line, backend);
  const b = await run("rust", line, backend);
  if (!isDeepStrictEqual(a, b)) {
    console.log(
      JSON.stringify({
        count,
        line,
        backend,
        ref: [a.rc, a.stdout.length, a.err.length],
        rust: [b.rc, b.stdout.length, b.err.length],
      }),
    );
    mismatches++;
  }
  count++;
}

// Keep selectors before the command's service and child positionals.
const [, ...specs] = readFileSync("/opt/commands.jsonl", "utf8")
  .trim()
  .split("\n")
  .map((line) => JSON.parse(line));
const commands = [
  "up",
  "down",
  "restart",
  "ps",
  "use xyz",
  "pull",
  "run web true",
  "exec web true",
  "commands show x",
  "commands cancel x",
  "logs",
  "open",
  "branch add zz",
  "branch list",
  "branch remove zz",
  "branch open zz",
  "env list",
  "env protect",
  "env fix-perms",
  "env get KEY",
  "env explain KEY",
  "env add",
  "env set",
  "env set KEY value",
  "env hydrate",
  "env materialize",
  "env exec -- true",
  "env shell",
  "env unset KEY",
  "env overlay list",
  "env overlay add qa",
  "host exec web true",
  "host shell",
  "config get name",
  "config set name demo",
  "config adopt",
  "data export",
];
const variants = [
  "up --wait",
  "up --offline --refresh-images",
  "up --progress --json",
  "up --target fake",
  "up --host-ca-bundle auto",
  "up --always",
  "down --service abc --remove-data",
  "down --timeout 6000",
  "restart --recover-frontend",
  "restart --expect-frontend-pid demo",
  "restart --wait",
  "exec --timeout-ms demo web true",
  "run --stall-after-ms demo web true",
  "exec web true --json",
  "logs --timestamps --follow --json",
  "logs --follow --no-follow",
  "env set --value-stdin K",
  "env set --ref K invalid",
  "host exec --lifetime other command",
  "config adopt --branch main",
  "config adopt --recover",
  "config set --global name demo",
  "host ps --project absent --json",
];
for (const line of commands) {
  const cmd = specs
    .filter(({ parent, name, handler }) => {
      const prefix = [parent, name].filter(Boolean).join(" ");
      return handler && (line === prefix || line.startsWith(prefix + " "));
    })
    .at(-1);
  check(cmd, line);
  const name = [cmd.parent, cmd.name].filter(Boolean).join(" ");
  const args = line.slice(name.length);
  const has = (flag) => cmd.options.some((o) => o.long === flag);
  const selectors = [""];
  if (has("path")) selectors.push(" --path .", " --path missing");
  if (has("project"))
    selectors.push(" --project absent", " --project absent --path .");
  for (const opts of selectors) {
    await compare(name + opts + args, "compose");
    if (has("json")) await compare(name + opts + " --json" + args, "compose");
  }
  await compare(line, "native");
  await compare(line, "");
}
for (const line of variants) {
  for (const engine of ["compose", "native", ""]) await compare(line, engine);
}
check(!mismatches, mismatches + " argument or location differences");
console.log(count + " selection and validation comparisons passed.");
END
/opt/bun /tmp/selection.mjs
PEER
