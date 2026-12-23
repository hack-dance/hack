#!/usr/bin/env bash
# Compare install checks and selected repairs in a disposable home.
# Only synthetic inputs are mounted. There is no access to a Docker socket.
set -euo pipefail
if [[ $# != 3 || ! -x $1 || ! -f $1 || ! -f $3 || ! -x $3 ]]; then
  echo "Usage: bash tests/e2e/rust-cli-doctor-install.sh RUST_CLI LOCAL_IMAGE REFERENCE_CLI" >&2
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


cat >/tmp/peer.mjs <<'PEERJS'
import {createServer} from "node:http";
const [socket,version,wrong]=process.argv.slice(-3);
const server=createServer((req,res)=>{
 const body=JSON.stringify({pid:process.pid+(wrong==="true"?1:0),version});
 res.writeHead(req.url==="/v1/status"?200:404,{"content-type":"application/json","content-length":Buffer.byteLength(body),"connection":"close"});
 res.end(body);
});
server.listen(socket);
process.stdin.resume().on("end",()=>server.close(()=>process.exit(0)));
PEERJS
cat >/tmp/compare.mjs <<'CHECK'
import {
  chmodSync,
  copyFileSync,
  existsSync,
  lstatSync,
  mkdirSync,
  readFileSync,
  symlinkSync,
  unlinkSync,
  writeFileSync,
} from "node:fs";
import { strict as assert } from "node:assert";
import { spawnSync } from "node:child_process";

const root = process.env.HOME;
const hack = root + "/.hack";
const bin = root + "/bin";
const cli = root + "/selected dir/hack";
const marker = hack + "/.global-install-version";
const proxy = hack + "/caddy/docker-compose.yml";
const daemon = hack + "/daemon";
const pid = daemon + "/hackd.pid";
const socket = daemon + "/hackd.sock";
const dir = (p) => mkdirSync(p, { recursive: true, mode: 0o700 });
const write = (p, b) => writeFileSync(p, b, { mode: 0o600 });
const remove = (p) => {
  if (existsSync(p)) unlinkSync(p);
};
const equal = (x, y, msg) => assert.deepEqual(x, y, msg);

for (const path of [
  root + "/selected dir",
  daemon,
  bin,
  hack + "/caddy",
  hack + "/bin",
  root + "/opt/homebrew/Cellar/hack/4.3.1/bin",
])
  dir(path);
let count = 0;
const outcomes = [];
const env = { ...process.env };
const check = (args, extra = {}) => {
  const run = spawnSync(cli, ["doctor", ...args], {
    env: { ...env, ...extra },
    timeout: 10000,
    encoding: "utf8",
  });
  assert(
    !run.error && !run.signal && [0, 1, 2].includes(run.status),
    "unexpected exit: " +
      args +
      " " +
      run.status +
      " " +
      run.stderr.slice(0, 125),
  );
  if (args.includes("--json")) {
    const body = JSON.parse(run.stdout);
    assert(
      body.data?.checks?.length || body.error?.code === "E_USAGE",
      "schema: " + args,
    );
  }
  return [args.join(" "), run.status, run.stdout, run.stderr];
};
const verify = (args, extra = {}) => {
  for (const json of [true, false]) {
    const opts = [...args, ...(json ? ["--json"] : [])];
    const result = check(opts, extra);
    if (impl === "ref") outcomes.push(result);
    else {
      const [arg, expected, stdout, stderr] = outcomes[count];
      equal(result[0], arg, "case order");
      equal(result[1], expected, "exit " + count + ": " + arg);
      if (json)
        equal(
          JSON.parse(result[2]),
          JSON.parse(stdout),
          "payload " + count + ": " + arg,
        );
      else equal(result[2], stdout, "stdout " + count + ": " + arg);
      equal(result[3], stderr, "stderr " + count + ": " + arg);
      count++;
    }
  }
};
const report = ["--install-checks"];
const fix = (id) => ["--fix", "--only", id];
let impl;
for (impl of ["ref", "rust"]) {
  remove(cli);
  copyFileSync("/opt/" + impl + "/hack", cli);
  chmodSync(cli, 0o700);
  verify(report);
  for (const backend of ["compose", "native", "invalid"])
    verify(report, { HACK_RUNTIME_BACKEND: backend });
  verify(report, { HACK_HOST_PROBES_DISABLE: "" });
  verify(report, { HACK_CANDIDATE_ENTRYPOINT: "hack-next" });
  for (const opts of [
    ["--install-checks", "--yes"],
    ["--install-checks", "--no-interactive"],
    ["--install-checks", "--path", "."],
    ["--install-checks", "--fix"],
    ["--only", "install-path"],
  ])
    verify(opts);
  const ids = [
    "install-path",
    "install-home-version",
    "install-capabilities",
    "install-global-stack",
    "install-daemon-version",
    "install-leftovers",
    "install-shared-home",
  ];
  for (const id of ids) {
    verify(fix(id));
    verify([...fix(id), "--yes"]);
  }
  const trap = root + "/opt/homebrew/Cellar/hack/4.3.1/bin/hack";
  write(trap, "#!/bin/sh\necho unsafe > /tmp/executed\nexit 91\n");
  chmodSync(trap, 0o700);
  symlinkSync(trap, bin + "/hack");
  symlinkSync(cli, hack + "/bin/hack");
  verify(report);
  verify(fix("install-path"));
  verify([...fix("install-path"), "--yes"]);
  verify(report, { PATH: root + "/selected dir:" + env.PATH });
  verify(report, { PATH: "relative:./bin:/bin" });
  assert(!existsSync("/tmp/executed"), "ran a binary from PATH");
  const legacy =
    "name: hack-dev-proxy\n    image: lucaslorentz/caddy-docker-proxy:2.10\n      caddy: schemas.hack\n";
  write(proxy, legacy);
  verify(report);
  for (const value of [
    "5.0.0-next.0",
    "4.0.0",
    "04.93.0+stable",
    "Bad",
    "9".repeat(140),
    "",
  ]) {
    write(marker, value);
    verify(report);
    verify(fix("install-home-version"));
  }
  remove(marker);
  symlinkSync(trap, marker);
  remove(proxy);
  symlinkSync(trap, proxy);
  verify(report);
  remove(marker);
  remove(proxy);
  write(proxy, "name: services\n");
  verify(report);
  remove(proxy);
  remove(bin + "/hack");
  remove(hack + "/bin/hack");
  remove(trap);
  const stale = fix("install-leftovers");
  write(pid, process.pid + "\n");
  verify(report);
  verify(stale);
  verify([...stale, "--yes"]);
  assert(existsSync(pid));
  remove(pid);
  for (const files of [[pid], [socket], [pid, socket]]) {
    for (const p of files) write(p, p === pid ? "2147483647\n" : "");
    verify(report);
    verify(stale);
    for (const p of files) assert(existsSync(p), "preview removed " + p);
    for (const json of [true, false]) {
      for (const p of files) write(p, p === pid ? "2147483647\n" : "");
      const result = check([...stale, "--yes", ...(json ? ["--json"] : [])]);
      if (impl === "ref") outcomes.push(result);
      else {
        const expected = outcomes[count++];
        equal(result[1], expected[1], "repair exit");
        equal(result[3], expected[3], "repair stderr");
        if (json)
          equal(
            JSON.parse(result[2]),
            JSON.parse(expected[2]),
            "repair payload",
          );
        else equal(result[2], expected[2], "repair stdout");
      }
      for (const p of files) assert(!existsSync(p), "stale entry left " + p);
    }
  }
  verify(report);

  // A private Unix peer can answer status without being the running CLI.
  // It must survive every selected repair, including --yes.
  const version = spawnSync(cli, ["--version"], { env, encoding: "utf8" })
    .stdout.trim()
    .split(" ")
    .pop()
    .replace(/^v/, "");
  for (const [v, wrong] of [
    [version, false],
    ["1.5.0", false],
    ["0.0.0", true],
  ]) {
    const child = Bun.spawn(
      ["/opt/bun", "--no-install", "/tmp/peer.mjs", socket, v, String(wrong)],
      { env, stdin: "pipe", stdout: "pipe", stderr: "inherit" },
    );
    try {
      for (let i = 0; i < 120 && !existsSync(socket); i++) await Bun.sleep(15);
      assert(existsSync(socket), "socket startup");
      write(pid, String(child.pid) + "\n");
      verify(report);
      verify([...stale, "--yes"]);
      verify([...fix("install-daemon-version"), "--yes"]);
      assert.equal(child.exitCode, null, "unrelated listener signaled");
      assert.equal(readFileSync(pid, "utf8").trim(), String(child.pid));
      assert(lstatSync(socket).isSocket());
    } finally {
      child.stdin.end();
      await child.exited;
      remove(pid);
      remove(socket);
    }
  }
}
assert.equal(count, outcomes.length);
console.log(count + " paired install reports, selections and repairs");

CHECK
/opt/bun --no-install /tmp/compare.mjs
PEER
