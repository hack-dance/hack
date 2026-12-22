#!/usr/bin/env bash
# Check interactive initialization in a private PTY with synthetic projects.
set -euo pipefail
if [[ $# != 3 || ! -x $1 || ! -f $1 || ! -f $3 || ! -x $3 ]]; then
  echo "Usage: bash tests/e2e/rust-cli-init.sh RUST_CLI LOCAL_IMAGE REFERENCE_CLI" >&2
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
  --mount type=bind,src="$(command -v bun)",dst=/opt/bun,readonly \
  -w /tmp -e HOME=/tmp/user -e HACK_HOME=/tmp/user/.hack -e HACK_DAEMON_DISABLE_DOCKER_EVENTS=1 -e HACK_HOST_PROBES_DISABLE=1 -e PATH=/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin:/tmp/user/.local/bin:/tmp/user/.bun/bin:/tmp/user/.hack/bin:/tmp/user/.docker/bin -e HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK=1 -e NO_COLOR=1 "$image" timeout 500 /bin/sh -eu <<'PEER'
unset CI HACK_NO_INTERACTIVE
export HACK_DAEMON_AUTOSTART_DISABLE=1 TERM=xterm-256color
umask 077
mkdir -p "$HOME"
cat >/tmp/t.mjs <<'END'
import { mkdirSync, readFileSync, writeFileSync, existsSync } from "node:fs";
import { isDeepStrictEqual } from "node:util";
function check(ok, msg) {
  if (!ok) throw new Error(msg);
}
const read = (p) => readFileSync(p, "utf8");
async function wizard(who, answer) {
  const home = "/tmp/" + who + "-" + answer;
  const cwd = home + "/app";
  const dir = cwd + "/.hack/";
  mkdirSync(dir + ".internal", { recursive: true, mode: 0o700 });
  const files = {
    "hack.config.json": '{"name":"before"}\n',
    "docker-compose.yml": "services: {}\n",
    "README.md": "preserved old\n",
    "hack.env.default.yaml": "{}\n",
    ".gitignore": "local-rule\n",
    ".internal/keep": "unchanged\n",
    "local.txt": "unchanged\n",
  };
  for (const [n, s] of Object.entries(files))
    writeFileSync(dir + n, s, { mode: 0o644 });
  const picks = [
    ["Project name (slug)", "\r"],
    ["DEV_HOST", "\r"],
    ["Enable OAuth-safe", "n"],
    [
      "Overwrite scaffold files",
      answer === "yes" ? "y" : answer === "cancel" ? "\x1b" : "\r",
    ],
  ];
  if (answer === "yes")
    picks.push(
      ...[
        "Service role",
        "service name",
        "Image for",
        "Working dir",
        "Internal HTTP port",
        "Container command",
        "Add another service",
        "Which service",
      ].map((s) => [s, "\r"]),
    );
  const proc = Bun.spawn(
    [
      "script",
      "-qefc",
      "stty rows 48 cols 135; original=$(stty -g); /opt/" +
        who +
        '/hack init --compose --manual; result=$?; test "$(stty -g)" = "$original" || exit 43; exit $result',
      "/dev/null",
    ],
    {
      cwd,
      env: {
        ...process.env,
        HOME: home,
        HACK_HOME: home + "/state",
        HACK_RUNTIME_BACKEND: "compose",
      },
      stdin: "pipe",
      stdout: "pipe",
      stderr: "pipe",
    },
  );
  const alarm = setTimeout(() => proc.kill(), 15000);
  let buf = "";
  const decoder = new TextDecoder();
  for await (const bytes of proc.stdout) {
    buf += decoder.decode(bytes, { stream: true });
    if (picks.length && buf.includes(picks[0][0])) {
      const [, key] = picks.shift();
      buf = "";
      await Bun.sleep(38);
      proc.stdin.write(key);
      await proc.stdin.flush();
    }
  }
  const rc = await proc.exited;
  clearTimeout(alarm);
  if (picks.length || rc !== (answer === "cancel" ? 1 : 0))
    console.log([who, answer, rc, picks[0]?.[0]]);
  check(
    !picks.length && rc === (answer === "cancel" ? 1 : 0),
    "init status and terminal",
  );
  for (const [n, s] of Object.entries(files))
    if (answer !== "yes" || n === ".internal/keep" || n === "local.txt")
      check(read(dir + n) === s, "changed " + n);
  check(
    existsSync(home + "/state/projects.json") === (answer === "yes"),
    "registration",
  );
  return Object.fromEntries(Object.keys(files).map((n) => [n, read(dir + n)]));
}
for (const answer of ["no", "yes", "cancel"]) {
  const a = await wizard("ref", answer),
    b = await wizard("rust", answer);
  check(isDeepStrictEqual(a, b), answer + " resulting project files");
  console.log(answer, "ok");
}
END
/opt/bun /tmp/t.mjs
PEER
