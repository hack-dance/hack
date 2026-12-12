import { expect, test } from "bun:test";
import { chmod, mkdir, mkdtemp, realpath, rm } from "node:fs/promises";
import { join, resolve } from "node:path";
import { Channel } from "../scripts/installer/channel.ts";
import { resolveDaemonPaths } from "../src/daemon/paths.ts";
import { quoteShellWord } from "../src/lib/logs.ts";
import { fixtureArchive } from "./helpers/candidate-archive.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";

const manager = resolve(import.meta.dir, "../scripts/installer/channel.ts");
const cli = resolve(import.meta.dir, "helpers/candidate-engine-cli.ts");
const launcher = resolve(import.meta.dir, "../scripts/hack-v5.sh");

async function install(root: string, legacy = false) {
  const source = join(root, "manager");
  // Exercise the manager's generated bin/hack-next script. Only replace
  // the compiled manager entry and signing with a source fixture.
  const entry = `
    import { Channel } from ${JSON.stringify(manager)};
    const [flag, root, operation, separator, ...args] = Bun.argv.slice(1);
    if (flag !== "--root" || operation !== "run" || separator !== "--") process.exit(98);
    const channel = new Channel(root, root+"/manager", {signatures:()=>{}});
    const unlock = channel.lock(true);
    try { process.exitCode = await channel.run(args); } finally { unlock(); }
  `;
  await Bun.write(
    source,
    `#!/bin/sh
exec ${quoteShellWord(process.execPath)} -e ${quoteShellWord(entry)} -- "$@"
`
  );
  const channel = new Channel(join(root, "channel"), source, {
    signatures: () => {},
    quiescence: () => {},
  });
  channel.initialize();
  channel.validate();
  for (const version of ["5.0.0-next.1", "5.0.0-next.2"]) {
    const archive = fixtureArchive(
      root,
      version,
      `#!/bin/sh
test -z "$HACK_ENV_SECRET_KEY" || exit 96
echo "$2" >> "$HOME/native-calls"
read scenario < "$HOME/scenario"
[ "$scenario" != fail-native ] || exit 70
echo '{"scope":"candidate-state-metadata-only","total_allocated_file_bytes":42,"total_logical_file_bytes":42,"complete":true,"categories":{}}'
`,
      legacy
        ? `#!/bin/sh
set -eu
test "$HACK_RUNTIME_BACKEND" = native
test "$HACK_HOME" = "$HOME/channel/versions/5.0.0-next.1/cli-home"
test "$HACK_NATIVE_HOME" = "$HOME/channel/versions/5.0.0-next.1/native-home"
test -z "\${HACK_CANDIDATE_DEFAULT-}\${HACK_GLOBAL_CONFIG_PATH-}"
exit 23
`
        : await Bun.file(launcher).text(),
      `#!/bin/sh
exec ${quoteShellWord(process.execPath)} ${quoteShellWord(cli)} "$@"
`
    );
    await channel.install(
      version,
      archive.archive,
      archive.checksum,
      version.endsWith(".2")
    );
  }
  return join(channel.root, "versions/5.0.0-next.2/bundle/hack-v5");
}

test("a manager launching an older bundle supplies its original selected homes", async () => {
  const root = await realpath(await mkdtemp("/tmp/hcl-"));
  try {
    await install(root, true);
    const child = Bun.spawn([join(root, "channel/bin/hack-next"), "ps"], {
      env: privateCliEnv({
        root,
        home: root,
        env: {
          HACK_GLOBAL_CONFIG_PATH: join(root, "settings.json"),
          HACK_CANDIDATE_DEFAULT: "native",
        },
      }),
    });
    expect(await child.exited).toBe(23);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
}, 15_000);

const fakeDocker = `#!/bin/sh
echo "$*" >> "$HOME/calls"
if [ -n "$HACK_ENV_SECRET_KEY$HACK_CANDIDATE_DEFAULT$HACK_CANDIDATE_NATIVE_HOME$HACK_CANDIDATE_CLI_HOME" ]; then
  echo leaked >> "$HOME/calls"
  exit 97
fi
# Only the selected Compose handler needs the project's interpolation env.
case "$*" in
  "compose "*" ps --all --format json") echo '[]'; exit 0 ;;
esac
if [ -n "$APP_FIXTURE_VALUE" ]; then echo leaked >> "$HOME/calls"; exit 97; fi
read scenario < "$HOME/scenario"
case "$1" in
  info) [ "$scenario" != offline ] || exit 1; echo daemon ;;
  ps)
    case "$scenario" in
      foreign) echo '{"ID":"elsewhere","State":"exited","Labels":{"com.docker.compose.project.working_dir":"/other/.hack"}}' ;;
      ambiguous) echo '{"ID":"unknown","State":"running"}' ;;
    esac ;;
  volume)
    case "$scenario:$4" in
      down:label=com.docker.compose.project=example) echo '"example"' ;;
      branch:label=com.docker.compose.project=example--feature-api) echo '"example--feature-api"' ;;
      override:name=other_db) echo other_db ;;
    esac ;;
  *) exit 99 ;;
esac
`;

type Input = {
  readonly scenario: string;
  readonly args?: readonly string[];
  readonly project?: string;
  readonly global?: string;
  readonly environment?: string;
  readonly override?: string;
};

async function fixture(root: string, managed: boolean) {
  const script = await install(root);
  const cwd = join(root, "repo");
  const dir = join(cwd, ".hack");
  await mkdir(dir, { recursive: true, mode: 0o700 });
  await Bun.write(join(root, "fixture"), "yes");
  await Bun.write(join(root, "docker"), fakeDocker);
  await chmod(join(root, "docker"), 0o700);
  const launch = managed ? join(root, "channel/bin/hack-next") : script;
  for (const home of [
    join(root, "caller"),
    join(root, "channel/versions/5.0.0-next.1/cli-home"),
  ]) {
    const paths = resolveDaemonPaths({ home });
    expect(paths.socketPath.startsWith(root)).toBe(true);
    expect(Buffer.byteLength(paths.daemonInternalSocketPath)).toBeLessThan(100);
  }
  return async (input: Input) => {
    const config = join(dir, "hack.config.json");
    const compose = join(dir, "docker-compose.yml");
    const extra = join(dir, "docker-compose.override.yml");
    if (input.scenario === "override") {
      await Bun.write(extra, "volumes:\n  db:\n    name: other_db\n");
    } else {
      await rm(extra, { force: true });
    }
    const authored = input.scenario === "authored";
    if (authored) {
      await rm(compose, { force: true });
    } else {
      await Bun.write(
        compose,
        input.scenario === "dynamic"
          ? "name: $APP_FIXTURE_VALUE\nservices: {}\n"
          : "name: example\nservices: {}\nvolumes:\n  db: {}\n"
      );
    }
    await Bun.write(
      config,
      JSON.stringify({
        name: "fixture",
        runtime: { engine: input.project },
        ...(authored ? { schema_version: 1, services: {} } : {}),
      })
    );
    const globalPath = join(root, "settings.json");
    await Bun.write(
      globalPath,
      JSON.stringify({ runtime: { engine: input.global } })
    );
    await Bun.write(join(root, "scenario"), `${input.scenario}\n`);
    await Bun.write(join(root, "calls"), "");
    await Bun.write(join(root, "outcome"), "");
    const env = privateCliEnv({
      root,
      home: root,
      env: {
        PATH: `${root}:/usr/bin:/bin`,
        HACK_HOME: join(root, "caller"),
        HACK_GLOBAL_CONFIG_PATH: globalPath,
        HACK_RUNTIME_BACKEND: input.environment,
        HACK_NATIVE_HOME: input.override,
        HACK_ENV_SECRET_KEY: "synthetic-fixture-only",
        APP_FIXTURE_VALUE: "synthetic-fixture-only",
      },
    });
    const child = Bun.spawn(
      [
        launch,
        ...(input.args ?? ["config", "get", "runtime.engine"]),
        "--json",
      ],
      { cwd, env, stdin: "ignore", stdout: "pipe", stderr: "pipe" }
    );
    const [exit, stdout, stderr] = await Promise.all([
      child.exited,
      new Response(child.stdout).text(),
      new Response(child.stderr).text(),
    ]);
    expect(stdout + stderr).not.toContain("synthetic-fixture-only");
    const calls = await Bun.file(join(root, "calls")).text();
    expect(calls).not.toContain("leaked");
    const outcome = await Bun.file(join(root, "outcome")).text();
    expect(outcome, stderr).not.toBe("");
    const state = JSON.parse(outcome);
    expect(state.pending).toBe(false);
    return { exit, state, calls, json: stdout ? JSON.parse(stdout) : null };
  };
}

test.each([
  "direct",
  "managed",
])("%s candidate home and engine selection", async (launcherKind) => {
  const managed = launcherKind === "managed";
  const root = await realpath(await mkdtemp("/tmp/hcl-"));
  try {
    const run = await fixture(root, managed);
    for (const [scenario, engine] of [
      ["down", "compose"],
      ["foreign", "native"],
      ["authored", "native"],
    ] as const) {
      const result = await run({ scenario });
      expect(result.json).toMatchObject({
        ok: true,
        data: { engine, engine_source: "default" },
      });
      if (scenario === "authored") {
        expect(result.calls).toBe("");
      } else {
        expect(result.calls).toContain(
          "volume ls --filter label=com.docker.compose.project=example "
        );
      }
    }
    for (const scenario of ["offline", "ambiguous", "override", "dynamic"]) {
      const failure = await run({ scenario, args: ["up"] });
      expect(failure.exit).toBe(1);
      expect(failure.json.error.code).toBe("E_COMPOSE_FAILED");
      expect(failure.state).toMatchObject({ caller: true, clean: true });
      if (scenario === "override") {
        expect(failure.calls).toContain("volume ls --filter label=");
      } else if (scenario === "dynamic") {
        expect(failure.calls).toBe("");
      }
      expect(await Bun.file(join(root, "native-calls")).exists()).toBe(false);
    }
    for (const [choices, engine, source] of [
      [{ global: "compose" }, "compose", "global"],
      [{ project: "native", global: "compose" }, "native", "project"],
      [{ project: "compose", global: "native" }, "compose", "project"],
      [{ environment: "native", project: "compose" }, "native", "environment"],
      [{ environment: "compose", project: "native" }, "compose", "environment"],
    ] as const) {
      const result = await run({ scenario: "offline", ...choices });
      expect(result.json.data).toMatchObject({ engine, engine_source: source });
      expect(result.calls).toBe("");
    }
    const configured = await run({
      scenario: "offline",
      args: ["config", "get", "runtime.engine", "--global"],
      environment: "native",
      global: "compose",
    });
    expect(configured.json.data).toMatchObject({
      configured: "compose",
      engine: "native",
    });
    expect(configured.calls).toBe("");
    const down = await run({ scenario: "down", args: ["ps"] });
    expect(down.exit).toBe(0);
    expect(down.calls).toContain(" ps --all --format json");
    expect(down.calls).toContain(
      "volume ls --filter label=com.docker.compose.project=example "
    );
    expect(down.state).toMatchObject({
      backend: "compose",
      caller: true,
      global: true,
      clean: true,
    });
    const branch = await run({
      scenario: "branch",
      args: ["ps", "--branch", "feature/api"],
    });
    expect(branch.calls).toContain(
      "label=com.docker.compose.project=example--feature-api "
    );
    expect(branch.state).toMatchObject({
      backend: "compose",
      caller: true,
      global: true,
      clean: true,
    });
    const fresh = await run({ scenario: "authored", args: ["ps"] });
    expect(fresh.calls).toBe("");
    expect(fresh.state).toMatchObject({
      backend: "native",
      owner: managed,
      native: managed,
      direct: !managed,
      global: !managed,
    });
    const compose = await run({
      scenario: "offline",
      project: "compose",
      args: ["ps"],
      override: "relative",
    });
    expect(compose.state).toMatchObject({
      backend: "compose",
      caller: true,
      global: true,
      clean: true,
    });
    const invalid = await run({
      scenario: "authored",
      args: ["ps"],
      override: "relative",
    });
    expect(invalid.exit).toBe(1);
    expect(invalid.json.error.message).toContain(
      managed ? "receipt-owned" : "absolute"
    );
    expect(invalid.calls).toBe("");
    const failed = await run({
      scenario: "fail-native",
      args: ["native", "disk-usage"],
    });
    expect(failed.exit).toBe(1);
    expect(failed.calls).toBe("");
    expect(
      (await Bun.file(join(root, "native-calls")).text()).trim().split("\n")
    ).toHaveLength(1);
    const explicit = await run({
      scenario: "offline",
      environment: "compose",
      args: ["native", "disk-usage"],
    });
    expect(explicit.json).toMatchObject({
      ok: true,
      data: { allocatedBytes: 42 },
    });
    expect(explicit.state).toMatchObject({
      backend: "native",
      owner: managed,
      native: managed,
      direct: !managed,
    });
    expect(explicit.calls).toBe("");
    if (managed) {
      await checkRegistries(root, run);
    }
  } finally {
    await rm(root, { recursive: true, force: true });
  }
}, 90_000);

async function checkRegistries(
  root: string,
  run: Awaited<ReturnType<typeof fixture>>
) {
  const register = (home: string, repoRoot: string) =>
    Bun.write(
      join(home, "projects.json"),
      JSON.stringify({
        version: 1,
        projects: [
          {
            id: "fixture",
            name: "fixture",
            repoRoot,
            projectDir: join(repoRoot, ".hack"),
            projectDirName: ".hack",
            createdAt: "2026-01-01T00:00:00.000Z",
          },
        ],
      })
    );
  const args = ["ps", "--project", "fixture"];
  await register(root, join(root, "repo"));
  const retained = await run({ scenario: "down", args });
  expect(retained.state).toMatchObject({ caller: true, backend: "compose" });
  const home = join(root, "channel/versions/5.0.0-next.1/cli-home");
  await register(home, join(root, "other"));
  const conflict = await run({ scenario: "down", args });
  expect(conflict.exit).toBe(1);
  expect(conflict.json.error.message).toContain("different checkouts");
  expect(conflict.calls).toBe("");
  await rm(join(root, "projects.json"));
  await register(home, join(root, "repo"));
  const fresh = await run({ scenario: "authored", args });
  expect(fresh.state).toMatchObject({ owner: true, backend: "native" });
  expect(fresh.calls).toBe("");
}
