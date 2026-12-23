#!/usr/bin/env bash
# Compare Native file checks on both supported development hosts without
# selecting an engine, creating a guest, or opening a machine provider.
set -euo pipefail
umask 077
cd "$(dirname "$0")/../.."
tmp=$(mktemp -d)
tmp=$(cd "$tmp" && pwd -P)
trap 'rm -r "$tmp"' EXIT
bun=$(command -v bun)
tester=$(cargo test --locked --manifest-path packages/hack-cli/Cargo.toml \
  --bin hack --no-run --message-format=json | "$bun" --no-install -e '
const entries = (await Bun.stdin.text()).trim().split("\n").map(line => JSON.parse(line));
const bins = entries.filter(e => e.reason === "compiler-artifact" &&
  e.profile.test && e.target.name === "hack" && e.executable);
if (bins.length !== 1) throw new Error("expected the hack test binary");
console.log(bins[0].executable);
')
for mode in ordinary shared-source; do
  home="$tmp/$mode"
  mkdir -m 700 "$home"
  iso=(/usr/bin/env -i HOME="$home" TMPDIR="$home" HACK_HOME="$home/.hack"
    XDG_CONFIG_HOME="$home/.config" NO_COLOR=1 PATH=/usr/bin:/bin
    HACK_HOST_PROBES_DISABLE=1 HACK_NO_INTERACTIVE=1
    HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK=1 HACK_DAEMON_AUTOSTART_DISABLE=1)
  if [[ "$mode" == shared-source ]]; then
    iso+=(HACK_NATIVE_SHARED_SOURCE=1 COMPOSE_PROFILES=dev HACK_NATIVE_BUILDS=0)
  fi
  "${iso[@]}" "$bun" --no-install - <<'CHECK'
import { collectProjectNativePreflight as collect } from "./src/commands/doctor-native-preflight.ts";
import { mkdirSync, writeFileSync } from "node:fs";
const tests = [];
const add = (name, svc, doc = {}, opts = {}) =>
  tests.push({ name, doc: { services: { app: svc }, ...doc }, ...opts });
const valid = { image: "alpine" };
const web = {
  ...valid,
  labels: { caddy: "app.hack", "caddy.reverse_proxy": "{{upstreams 3000}}" },
};
add("image", valid);
add("none", {});
add("route", web);
add("null", null);
add("bad", true);
add("empty", valid, { services: {} });
add("invalid-name", valid, { services: { "bad name": {} } });
for (const [key, value] of Object.entries({
  platform: "linux/amd64",
  labels: { traefik: true },
  restart: null,
  extra_hosts: [],
  healthcheck: { "x-hack-http": {} },
  environment: { PORT: "123" },
  env_file: ["absent.env"],
  logging: { driver: "syslog" },
  volumes: [".:/app"],
  profiles: ["dev"],
  ports: ["123:80"],
})) {
  add(key, { ...web, [key]: value });
}
for (const value of [
  ".",
  "..",
  "../..",
  { args: ["A=1"] },
  { args: ["ONE"] },
  { context: "..", cache_from: [] },
  null,
  { target: "invalid target" },
])
  add("build-" + tests.length, { build: value });
add("both", { ...valid, build: "." });
for (const n of ["hack-dev", "hack-logging", "other"])
  add(n, valid, { networks: { [n]: { external: true } } });
add("volume", valid, { volumes: { abc: { external: true } } });
add("duplicate", valid, {
  networks: {
    aaa: { external: true, name: "hack-dev" },
    bbb: { external: true, name: "hack-dev" },
  },
});
add("no-yaml", valid, {}, { raw: null });
add("invalid-yaml", valid, {}, { raw: "invalid: [" });
add("config-error", valid, {}, { cfg: "[" });
add("dotenv", valid, {}, { files: { ".env": "TEST=ok\n" } });
add(
  "adapt",
  valid,
  {},
  { files: { ".hack/native/adaptation.json": '{"version":1}' } },
);
add(
  "authored",
  valid,
  {},
  { files: { ".hack/hack.project.json": "{}" }, raw: null },
);
add(
  "disabled",
  valid,
  {},
  { files: { ".hack/hack.env.json": '{"version":1}' } },
);
add(
  "host",
  valid,
  {},
  {
    cfg: '{"name":"service","internal":{"extra_hosts":{"web.test":"host-gateway"}}}',
  },
);
add("uses-key", { ...valid, environment: ["PRESENT"] });
add("env-notice", { ...valid, environment: { TEST: "${NO_ITEM}" } });
add("two", valid, {
  services: {
    app: { platform: "android", build: "../..", image: "a", restart: true },
    db: {
      extra_hosts: ["x:y"],
      labels: { "hack.service.invalid": "" },
      platform: "linux/amd64",
    },
  },
});
add(
  "secret-like",
  valid,
  {},
  { files: { ".hack/.env": "SYNTHETIC_KEY=test\n" } },
);
add(
  "managed",
  valid,
  {},
  { files: { ".hack/hack.env.json": '{"version":1,"variables":{}}' } },
);

const generated = (prefix, spec, extra = {}, files = {}) =>
  add(prefix + "-" + tests.length, { ...valid, ...spec }, extra, { files });
for (const arg of [
  true,
  false,
  null,
  {},
  [],
  ["A", "A"],
  ["A=literal", "B=42"],
  { A: null },
  { A: "$NONE" },
  { A: "${NO_ITEM:-default}" },
  ["X=1", "X=2"],
  { A: 1, B: false },
  { BAD: { nested: true } },
  { A: "${UNSET}" },
  { A: "${UNSET} and ${ANOTHER}" },
  { A: "$NO_ITEM", B: "$OTHER_KEY" },
  { A: "no substitution $" },
])
  generated("env", { environment: arg });
for (const arg of [
  null,
  ["x"],
  { "traefik.rule": "x" },
  { "caddy.route": "x" },
  { "hack.dependencies.cache-volume": "cache" },
  { "hack.dependencies.other": "" },
  { "hack.service.one-shot": "true" },
  { "hack.service.one-shot": true },
  { "hack.foo": "ok" },
  ["caddy=x", "hack.service.one-shot=true"],
  ["hack.service.one-shot=TRUE"],
  { "com.docker.compose.project": "ignored" },
])
  generated("labels", { labels: arg });
for (const arg of [
  null,
  "linux/arm64",
  "linux/arm64/v8",
  "linux/arm/v8",
  "amd64",
  32,
])
  generated("platform", { platform: arg });
for (const arg of [
  { driver: "json-file" },
  { driver: "local" },
  { driver: "none" },
  { driver: null },
  {},
  true,
  null,
])
  generated("logging", { logging: arg });
for (const arg of [
  {},
  null,
  "",
  true,
  "../context",
  "../..",
  "../other",
  { target: "stage" },
  { context: "..", dockerfile: "../file" },
  { target: "BAD" },
  { context: "..", args: [] },
  { context: "..", args: { LITERAL: 1 } },
  { args: { LITERAL: true } },
  { args: ["K=hi", "K=hi"] },
  { context: ".", target: "--" },
  { target: 123 },
  { context: "${NO_ITEM}" },
  { context: "https://invalid.invalid/repo" },
])
  add("buildcase-" + tests.length, { build: arg });
for (const arg of [1, 10, 32, 33])
  generated("ports", {
    ports: Array.from({ length: arg }, (_, i) => String(i + 1)),
  });
for (const arg of [true, null, {}, ["one:host-gateway"]])
  generated("hosts", { extra_hosts: arg });
for (const arg of [null, ["MISSING=hi"], { KEY: "value" }])
  generated("dot", { environment: arg }, {}, { ".env": "VALUE=test\n" });
const withAdapt = (a, spec = valid, extra = {}) =>
  add("adapt-" + tests.length, spec, extra, {
    files: {
      ".hack/native/adaptation.json": JSON.stringify({ version: 1, ...a }),
    },
  });
withAdapt({ isolatedNetworks: ["outside"] }, valid, {
  networks: { outside: { external: true } },
});
withAdapt({ isolatedNetworks: ["absent"] });
withAdapt({ isolatedNetworks: ["one", "one"] }, valid, {
  networks: { one: { external: true } },
});
withAdapt({ ignored: true });
for (const arg of ["amd64", "prefer-native", "native", "wrong"]) {
  withAdapt(
    { amd64Emulation: { default: arg } },
    { ...valid, platform: "linux/amd64" },
  );
  withAdapt({ amd64Emulation: { services: { app: arg } } }, { build: "." });
}
for (const arg of [
  { port: 80, path: "/" },
  { path: "/health", port: 0 },
  { path: "/foo?", port: 80 },
  { path: "/", port: 80, timeout_ms: 1 },
]) {
  withAdapt({ httpProbes: { app: arg } });
  withAdapt(
    { httpProbes: { app: arg } },
    { ...valid, healthcheck: { test: ["CMD", "true"] } },
  );
}
for (const file of ["absent", ".env", "./absent"]) {
  generated("source", { env_file: [file] });
  generated("source", { env_file: [{ path: file, required: false }] });
  generated("source", { env_file: [file], profiles: ["dev"] });
}

const layer = (values) =>
  JSON.stringify({ version: 1, secretsprovider: "project_key", values });
for (const values of [
  { global: { PORT: 3210 } },
  { app: { PORT: 3500 } },
  { global: { PORT: null } },
  { app: { PORT: "yes" }, global: { PORT: "ok" } },
  { web: { PORT: 1 } },
  { host: { PORT: 1 } },
  { global: { FOO: 42 } },
]) {
  for (const v of [
    ["PORT"],
    ["ALIAS=${PORT}"],
    ["FOO=${PORT}"],
    { PORT: "${OTHER}" },
  ]) {
    generated(
      "layer",
      { environment: v },
      {},
      { ".hack/hack.env.default.yaml": layer(values) },
    );
  }
}
for (const alias of [
  { "web.test": "host-gateway" },
  { unrecognized: "127.0.0.1" },
  {},
])
  add(
    "alias-" + tests.length,
    valid,
    {},
    { cfg: JSON.stringify({ name: "app", internal: { extra_hosts: alias } }) },
  );
for (const text of [
  "$$",
  "${NO_ITEM} ${NO_ITEM}",
  "${NO_ITEM-}",
  "${NO_ITEM:-fallback}",
  "a$NO_ITEM",
  "$NO_ITEM $ALSO_UNKNOWN",
  "$",
  "$1",
  "foo$ bar",
]) {
  generated("dollar", { environment: { KEY: text } });
}
for (const entry of [
  { projectRoots: ["/invalid"] },
  { sharedSource: false },
  { dependencies: "deps.json" },
  { sharedSource: true },
  { sharedSource: true, dependencies: "deps.json" },
]) {
  add(
    "machine-" + tests.length,
    { image: "app", extra_hosts: ["app.test:host-gateway"] },
    {},
    { machine: entry },
  );
}

for (const [name, raw] of Object.entries({
  yaml: "services:\n  app:\n    image: test\n    labels:\n      caddy: demo.hack\n    environment:\n      - ALIAS=$ABSENT\n",
  emptyInput: "",
  noServices: "networks: {}",
  yamlDot: "services:\n  app.web:\n    image: alpine\n",
  doubleInput: "services:\n  app:\n    image: alpine\n",
  wrongStore: "services:\n  app:\n    image: alpine\n",
  yamlBuild:
    "services:\n  test:\n    build: ..\n    command: echo test\n    labels:\n      - hack.service.one-shot=true\n",
}))
  add(
    name,
    valid,
    {},
    {
      raw,
      files:
        name === "doubleInput"
          ? { ".hack/hack.project.json": "{}" }
          : name === "wrongStore"
            ? { ".hack/hack.env.json": "{}" }
            : {},
    },
  );
for (const hosts of [
  { "app.test": "host-gateway" },
  { a: "127.0.0.1" },
  { LOCALHOST: "host-gateway" },
  { "alias.localhost": "host-gateway" },
  { "app.test": "127.0.0.1", "web.test": "host-gateway" },
]) {
  for (const svc of [
    valid,
    { ...valid, extra_hosts: ["app.test:host-gateway"] },
    { ...valid, extra_hosts: ["app.test:1.2.3.4"] },
  ]) {
    add(
      "hostdep-" + tests.length,
      svc,
      {},
      {
        machine: { dependencies: "deps.json" },
        cfg: JSON.stringify({
          name: "hostdep-" + tests.length,
          internal: { extra_hosts: hosts },
        }),
      },
    );
  }
}
for (const svc of [
  { command: "ls -la", depends_on: "db" },
  { healthcheck: true },
  { devices: ["/dev/null"] },
  { networks: ["unknown"] },
  { deploy: {} },
  { privileged: true },
  { labels: { "hack.dependencies": false } },
  { image: "" },
  { image: "@" },
  { ports: ["80:80"], labels: { caddy: "x" } },
]) {
  generated("svc", svc);
}

for (const file of [
  { "api.test": null },
  { "web.test": "host-gateway" },
  { "api.test": "127.0.0.1" },
  {},
  { "api.test": "" },
  "invalid",
]) {
  for (const deps of [true, false]) {
    const name = "local-" + tests.length;
    add(
      name,
      valid,
      {},
      {
        machine: deps ? { dependencies: "deps.json" } : {},
        files: {
          ".hack/.internal/extra-hosts.json":
            typeof file === "string" ? file : JSON.stringify(file),
        },
        cfg: JSON.stringify({
          name,
          internal: { extra_hosts: { "api.test": "host-gateway" } },
        }),
      },
    );
  }
}
for (const extra_hosts of [
  ["APP.TEST.=host-gateway"],
  ["app.test=host-gateway", "app.test:host-gateway"],
  { "app.test": "host-gateway" },
  { "app.test": "127.0.0.1" },
  null,
  ["BROKEN"],
  ["app.test=host-gateway", "BAD:NOPE"],
]) {
  const name = "aliasmap-" + tests.length;
  add(
    name,
    { ...valid, extra_hosts },
    {},
    {
      machine: { dependencies: "deps.json" },
      cfg: JSON.stringify({
        name,
        internal: { extra_hosts: { "app.test": "host-gateway" } },
      }),
    },
  );
}
add("repeated-list", {
  ...valid,
  environment: ["LABEL=$NO_ITEM $NO_ITEM $$ESCAPED ${OTHER:-ok}"],
});
add("repeated-map", {
  ...valid,
  environment: { LABEL: "${NO_ITEM} $ALSO_UNKNOWN $NO_ITEM", UNSET: null },
});

const base = process.env.HOME + "/cases";
mkdirSync(base, { recursive: true });
const matrix = [];
for (const t of tests) {
  const root = base + "/" + t.name;
  const dir = root + "/.hack";
  mkdirSync(dir, { recursive: true });
  writeFileSync(
    dir + "/hack.config.json",
    t.cfg ?? JSON.stringify({ name: t.machine ? t.name : "app" }),
  );
  if (t.machine) {
    const p = process.env.HOME + "/.config/hack/native/" + t.name;
    mkdirSync(p, { recursive: true, mode: 0o700 });
    writeFileSync(
      p + "/settings.json",
      JSON.stringify({ version: 1, projectRoots: [root], ...t.machine }),
      { mode: 0o600 },
    );
  }
  if (t.raw !== null)
    writeFileSync(dir + "/docker-compose.yml", t.raw ?? JSON.stringify(t.doc));
  for (const [name, value] of Object.entries(t.files ?? {})) {
    const p = root + "/" + name;
    mkdirSync(p.slice(0, p.lastIndexOf("/")), { recursive: true });
    writeFileSync(p, value);
  }
  try {
    const r = await collect({
      startDir: root,
      profiles: [],
      runtimeReview: false,
    });

    const m = [
      t.name,
      r.blockers.length,
      r.warnings.length,
      r.consent_needed.length,
    ];
    matrix.push(m);
  } catch (e) {
    if (
      e.constructor.name !== "CliUsageError" ||
      !["authored", "no-yaml", "doubleInput"].includes(t.name)
    )
      throw e;
    matrix.push([t.name, null, null, null]);
  }
}
if (new Set(matrix.map((item) => item[0])).size !== tests.length)
  throw new Error("duplicate case");
console.log(matrix.length + " Native preflight cases");
writeFileSync(base + "/matrix.json", JSON.stringify(matrix));
CHECK
  "${iso[@]}" HACK_TEST_PREFLIGHT_CASES="$home/cases" \
    "$tester" native::preflight::tests::compare_file_checks --exact --ignored \
    --nocapture > "$home/result" || { cat "$home/result"; exit 1; }
  grep 'test result: ok. 1 passed;' "$home/result"
done
