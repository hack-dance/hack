#!/usr/bin/env bash
# Exercise route status and opener decisions with a synthetic Compose project,
# scripted Docker output, no daemon socket and no network access.
set -euo pipefail
if [[ $# != 3 || ! -x $1 || ! -f $1 || ! -f $3 || ! -x $3 ]]; then
  echo "Usage: bash tests/e2e/rust-cli-open.sh RUST_CLI LOCAL_IMAGE REFERENCE_CLI" >&2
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
  --mount type=bind,src="$(realpath tests/helpers/ca-certificates.ts)",dst=/opt/ca.ts,readonly \
  --mount type=bind,src="$(command -v bun)",dst=/opt/bun,readonly \
  -w /tmp -e HOME=/tmp/user -e HACK_HOME=/tmp/user/.hack -e HACK_DAEMON_DISABLE_DOCKER_EVENTS=1 -e HACK_NO_INTERACTIVE=1 -e HACK_HOST_PROBES_DISABLE=1 -e PATH=/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin:/tmp/user/.local/bin:/tmp/user/.bun/bin:/tmp/user/.hack/bin:/tmp/user/.docker/bin -e HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK=1 -e NO_COLOR=1 "$image" timeout 500 /bin/sh -eu <<'PEER'
umask 077
mkdir -p "$HOME" "$HOME/work"
cd "$HOME/work"
export HACK_DAEMON_AUTOSTART_DISABLE=1
export HACK_RUNTIME_BACKEND=compose PATH="$HOME/bin:$PATH"
mkdir -p .hack "$HACK_HOME" "$HOME/bin"
echo '{"name":"demo","dev_host":"demo.test"}' >.hack/hack.config.json
cat >.hack/docker-compose.yml <<'YAML'
services:
  api:
    image: example/api
    labels:
      caddy: api.demo.test
      caddy.reverse_proxy: "{{upstreams 8080}}"
YAML
cat >"$HOME/bin/docker" <<'CLI'
#!/bin/sh
echo "$*" >>/tmp/docker-calls
case "$1 $2" in
  "ps --quiet") test -f /tmp/metadata && test "$MOCK" != nocaddy || exit 1;printf '%064d\n' 1;;
  "inspect --type") cat /tmp/metadata;;
  cp*) test "$MOCK" != badca || exit 1;tar -cf - -C /tmp root.crt;;
"ps -a"|"ps --all")
case "$MOCK" in
off) exit 1;;
empty) exit 0;;
esac
echo '{"ID":"acdc12345678","State":"running","Ports":"127.0.0.1:9300->3000/tcp","Labels":"com.docker.compose.service=grafana,com.docker.compose.project=hack-logging,com.docker.compose.project.working_dir=/tmp/user/.hack/logging"}'
;;
"inspect --format") echo '{"Id":"acdc12345678","Config":{"Labels":{"com.docker.compose.project":"hack-logging","com.docker.compose.service":"grafana","com.docker.compose.project.working_dir":"/tmp/user/.hack/logging"}}}';;
"ps -q") exit 0;;
*) exit 4;;
esac
CLI
echo '#!/bin/sh
exit 2' >"$HOME/bin/getent"
echo '#!/bin/sh
echo "$1" >> /tmp/opened
exit 0' >"$HOME/bin/xdg-open"
chmod 700 "$HOME/bin/"*
/opt/bun --no-install -e 'import {CURRENT_CA_PEM} from "/opt/ca.ts"; await Bun.write("/tmp/root.crt", CURRENT_CA_PEM.trim()+"\n");'
cat >"$HOME/bin/ss" <<'SS'
#!/bin/sh
test "$MOCK" = listener || exit 1
echo 'LISTEN 0 10 0.0.0.0:443 0.0.0.0:* users:(("dev#server",pid=45,fd=3))'
echo 'LISTEN 0 10 [::1]:443 [::]:* users:(("worker",pid=14,fd=4))'
SS
chmod 700 "$HOME/bin/ss"
cat >/tmp/selection.mjs <<'END'
import {
  mkdirSync,
  readFileSync,
  writeFileSync,
  existsSync,
  unlinkSync,
} from "node:fs";
import { isDeepStrictEqual } from "node:util";
import { strict as check } from "node:assert";

let i = 0;
const logging = process.env.HACK_HOME + "/logging";
const config = process.env.HACK_HOME + "/hack.config.json";
const file = logging + "/docker-compose.yml";
const status = async (line, mock = "empty") => {
  let expected;
  for (const who of ["ref", "rust"]) {
    if (existsSync("/tmp/opened")) unlinkSync("/tmp/opened");
    const child = Bun.spawn(
      ["/opt/" + who + "/hack", "open", ...line.split(" ")],
      {
        env: { ...process.env, MOCK: mock },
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
    const opened = existsSync("/tmp/opened")
      ? readFileSync("/tmp/opened", "utf8")
      : "";
    check(!child.signalCode && rc !== 127, "unhandled request " + line);
    if (line.includes("--json"))
      check(!opened, "unexpected opener for " + line);
    const result = { rc, out, err, opened };
    if (who === "ref") expected = result;
    else
      check(
        isDeepStrictEqual(expected, result),
        "different opener, status or output: " + line + " (" + mock + ")",
      );
  }
  i++;
  return expected;
};
// The client and public CA are fixtures. Loopback success, refusal and
// TLS negotiation are real sockets inside this private network namespace.
const modes = [
  "refused", "nocaddy", "badca", "foreign", "badport", "offport", "other",
  "wild", "mapped", "both", "listener", "mixed", "requested", "v6", "absent",
  "live", "tls", "partial",
];
for (const mode of modes) {
  const addresses = {
    mapped: ["::ffff:127.0.0.1"], wild: ["127.0.0.2"], v6: ["::1"],
    mixed: ["127.0.0.1", "192.0.2.4"],
  }[mode] ?? (["both", "listener", "partial"].includes(mode)
    ? ["127.0.0.1", "::1"] : ["127.0.0.1"]);
  writeFileSync(process.env.HOME + "/bin/getent",
    "#!/bin/sh\n" + addresses.map(ip => "echo '" + ip + " STREAM'").join("\n") + "\n");
  const ports = {};
  for (const port of ["80", "443"]) {
    ports[port + "/tcp"] = [{
      HostIp: {other: "192.0.2.4", badport: "???", wild: "0.0.0.0"}[mode] ?? "",
      HostPort: mode === "offport" ? "8080" : port,
    }];
  }
  writeFileSync("/tmp/metadata", JSON.stringify({
    id: "1".padStart(64, "0"), running: true,
    project: mode === "foreign" ? "other" : "hack-dev-proxy", service: "caddy",
    ports: ["absent", "requested"].includes(mode) ? null : ports,
    requestedPorts: mode === "requested" ? ports : null,
  }));
  const server = ["live", "tls", "partial"].includes(mode) ? Bun.listen({
    hostname: "127.0.0.1", port: mode === "tls" ? 443 : 80,
    socket: { open(socket) { socket.end(); }, data() {} },
  }) : null;
  try {
    const api = await status("api --json", mode);
    const block = ["refused", "wild", "mapped", "both", "listener", "requested", "v6", "live", "tls", "partial"].includes(mode);
    if (block) check.equal(JSON.parse(api.out).error.code, "E_GLOBAL_INFRA_DOWN");
    else check.equal(api.rc, 0);
    for (const line of [
      "https://loop.test/path --json", "https://loop.test/path",
      "http://loop.test/ --json", "http://loop.test/",
      "https://loop.test:8443/path --json",
    ]) {
      const result = await status(line, mode);
      const http = line.startsWith("http:");
      const blocked = block && !line.includes(":8443") && !(http && ["live", "partial"].includes(mode));
      check.equal(result.rc, blocked ? 1 : 0);
      if (blocked) check.equal(result.opened, "");
    }
  } finally {
    server?.stop(true);
  }
}
unlinkSync("/tmp/metadata");
writeFileSync(process.env.HOME + "/bin/getent", "#!/bin/sh\nexit 2\n");
for (const a of [
  "--json",
  "api --json",
  "https://api.demo.test/ui --json",
  "api.demo.test --json",
  "https://elsewhere.invalid:8111/path --json",
  "https://elsewhere.invalid/path --json",
  "elsewhere.invalid --json",
  "https://outside.invalid:7123/path",
  "logs --json",
  "logs",
])
  await status(a);
mkdirSync(logging);
await status("logs --json");
for (const labels of [
  '{caddy: "logs.hack.local, logs.hack"}',
  '["caddy=logs.hack"]',
  "{caddy: other.local}",
  '["caddy=logs.hack","caddy=logs.hack.local"]',
]) {
  writeFileSync(
    file,
    "services:\n  grafana:\n    image: fixture\n    labels: " + labels + "\n",
  );
  for (const m of ["empty", "off", "running"]) await status("logs --json", m);
  await status("logs", "running");
}
writeFileSync(
  file,
  "services:\n  grafana:\n    labels:\n      caddy: logs.hack.local\n",
);
writeFileSync(config, '{"logging":{"enabled":false}}');
await status("logs --json");
await status("logs");
writeFileSync(config, '{"logging":{"enabled":true}}');
await status("logs --json", "running");

for (const flag of [
  "--branch feature",
  "--prefer alias",
  "--prefer bad",
  "--prefer auto",
  "--prefer dev",
])
  await status("logs " + flag + " --json", "running");
const caddy = process.env.HACK_HOME + "/caddy";
mkdirSync(caddy);
for (const ports of [
  '["443:443"]',
  '["127.0.0.2:443:443"]',
  '["[::1]:80:80"]',
  '[{host_ip: "127.0.0.3", published: 80}, "443:443"]',
  '["$BIND:443:443"]',
]) {
  writeFileSync(
    caddy + "/docker-compose.yml",
    "services:\n  caddy:\n    ports: " + ports + "\n",
  );
  for (const url of [
    "http://other.invalid/a?b=c",
    "https://other.invalid/",
    "https://other.invalid:9000/path",
    "https://other.invalid/a'b",
  ])
    await status(url + " --json");
}
for (const source of ["exit 1", "echo '192.0.2.17 STREAM example.test'"]) {
  writeFileSync(
    process.env.HOME + "/bin/getent",
    "#!/bin/sh\n" + source + "\n",
  );
  for (const target of [
    "elsewhere.invalid",
    "https://other.invalid:123/",
    "logs",
    "api",
  ])
    await status(target + " --json", "running");
}
for (const a of [
  "logs --json",
  "logs --prefer alias --json",
  "logs --branch feature --json",
]) {
  process.env.HACK_RUNTIME_BACKEND = "native";
  await status(a, "running");
}
process.env.HACK_RUNTIME_BACKEND = "compose";
unlinkSync(process.env.HOME + "/bin/xdg-open");
for (const target of ["logs", "https://other.invalid:7777", "api"])
  await status(target, "running");

console.log(i + " route and opener comparisons passed.");
END
/opt/bun /tmp/selection.mjs
PEER
