#!/usr/bin/env bash
# Compare help and usage diagnostics with the matching compiled reference. No companion
# is installed beside Rust. The test does not mount any project or engine.
set -euo pipefail
if [[ $# != 3 || ! -x $1 || ! -f $1 || ! -f $3 || ! -x $3 ]]; then
  echo "Usage: bash tests/e2e/rust-cli-arguments.sh RUST_CLI LOCAL_IMAGE REFERENCE_CLI" >&2
  exit 2
fi

catalog=packages/hack-cli/commands.jsonl
test -f "$catalog"
unset DOCKER_HOST DOCKER_CONFIG DOCKER_CONTEXT DOCKER_TLS_VERIFY DOCKER_CERT_PATH
image=$(docker image inspect --format '{{.Id}}' "$2")
[[ "$image" =~ ^sha256:[0-9a-f]{64}$ ]]
passwd_file=$(mktemp)
trap 'rm -f "$passwd_file"' EXIT
printf 'fixture:x:%s:%s:Fixture:/tmp/user:/bin/sh\n' "$(id -u)" "$(id -g)" > "$passwd_file"
docker run --rm --mount "type=bind,src=$passwd_file,dst=/etc/passwd,readonly" --init -i --pull=never --network none --read-only --cap-drop ALL --security-opt no-new-privileges --pids-limit 120 --cpus 2 --user "$(id -u):$(id -g)" --tmpfs "/tmp:exec,rw,nosuid,nodev,size=640m,mode=1777" \
  --mount type=bind,src="$(realpath "$1")",dst=/opt/rust/hack,readonly \
  --mount type=bind,src="$(realpath "$3")",dst=/opt/ref/hack,readonly \
  --mount type=bind,src="$(realpath "$catalog")",dst=/opt/commands.jsonl,readonly \
  --mount type=bind,src="$(command -v bun)",dst=/opt/bun,readonly \
  -w /tmp -e HOME=/tmp/user -e HACK_HOME=/tmp/user/.hack -e HACK_DAEMON_DISABLE_DOCKER_EVENTS=1 -e HACK_NO_INTERACTIVE=1 -e HACK_HOST_PROBES_DISABLE=1 -e PATH=/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin:/tmp/user/.local/bin:/tmp/user/.bun/bin:/tmp/user/.hack/bin:/tmp/user/.docker/bin -e HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK=1 -e NO_COLOR=1 "$image" timeout 500 /bin/sh -eu <<'PEER'
umask 077
mkdir -p "$HOME" "$HOME/work"
cd "$HOME/work"
export HACK_DAEMON_AUTOSTART_DISABLE=1 HACK_RUNTIME_BACKEND=compose
cat >/tmp/arguments.mjs <<'END'
import assert from "node:assert/strict";
import { isDeepStrictEqual } from "node:util";

const [, ...commands] = (await Bun.file("/opt/commands.jsonl").text())
  .trim()
  .split("\n")
  .map((line) => JSON.parse(line));
const excluded = new Set([
  "desktop",
  "dispatch",
  "gateway",
  "node",
  "remote",
  "ssh",
  "x",
]);
let count = 0;
async function invoke(bin, args) {
  const child = Bun.spawn(["/opt/" + bin + "/hack", ...args], {
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
  });
  const [rc, out, err] = await Promise.all([
    child.exited,
    child.stdout.text(),
    child.stderr.text(),
  ]);
  assert(
    !child.signalCode && rc !== 127,
    bin + " failed to handle " + args.join(" "),
  );
  return { rc, out, err };
}
async function compare(args, expectedStatus) {
  const reference = await invoke("ref", args);
  const rust = await invoke("rust", args);
  assert(
    isDeepStrictEqual(rust, reference),
    "Different status, stdout or stderr for " + args.join(" "),
  );
  if (expectedStatus !== undefined)
    assert.equal(reference.rc, expectedStatus, args.join(" "));
  count++;
}

// The empty invocation prints usage and fails. Explicit help must succeed.
await compare([], 1);
for (const args of [
  ["--help"],
  ["help"],
  ["help", "--all"],
  ["--help", "--all"],
  ["--all", "-h"],
  ["--help", "--all", "unknown-command"],
  ["--help", "--", "--all"],
  ["--help", "--all", "--", "exec"],
  ["--path=--all", "--help"],
  ["--version", "--help", "--all"],
  ["--version"],
])
  await compare(args, 0);

for (const { parent, name, options, positionals } of commands) {
  const path = parent ? [...parent.split(" "), name] : [name];
  if (excluded.has(path[0])) continue;
  await compare([...path, "--help"], 0);
  await compare(["help", ...path], 0);
  const missing = options.find((opt) => !opt.flag && opt.default == null);
  const errors = [["--not-a-hack-option"]];
  if (positionals.some((arg) => arg.required && !arg.multiple)) errors.push([]);
  if (missing) errors.push(["--" + missing.long]);
  for (const suffix of errors) {
    await compare([...path, ...suffix]);
    await compare([...path, ...suffix, "--json"]);
  }
}
for (const words of [
  "help --help",
  "-dp up down --help",
  "-dp up down --json",
  "-fp logs down",
  "-hp up down",
  "--path down up --help",
  "up -d=1 --json",
  "up --profile --json",
  "up --bad -- --json",
  "logs --env=hidden --json",
  "exec web --bad=hidden tool --json",
  "env exec --bad=hidden -- tool --json",
  "env set --bad -- --json",
])
  await compare(words.split(" "));
const malformed = await invoke("rust", ["up", "--=redacted-value", "--json"]);
assert.equal(malformed.rc, 1);
assert.equal(JSON.parse(malformed.out).error.code, "E_USAGE");
assert(!(malformed.out + malformed.err).includes("redacted-value"));
console.log(
  count + " argument comparisons and malformed value redaction passed.",
);
END
/opt/bun /tmp/arguments.mjs
PEER
