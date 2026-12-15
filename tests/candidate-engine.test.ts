import { expect, test } from "bun:test";
import {
  chmod,
  mkdir,
  mkdtemp,
  readFile,
  realpath,
  rm,
} from "node:fs/promises";
import { join, resolve } from "node:path";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";
import { Channel } from "../scripts/installer/channel.ts";
import { commandRegistrations } from "../src/cli/project-selector.ts";
import {
  runWithOwnerCheckout,
  selectedRegistration,
} from "../src/cli/selected-checkout.ts";
import { DEFAULT_CADDY_IP, DEFAULT_INGRESS_NETWORK } from "../src/constants.ts";
import { resolveDaemonPaths } from "../src/daemon/paths.ts";
import { quoteShellWord } from "../src/lib/logs.ts";
import { nativeDetachedOwnerArgs } from "../src/lib/native-detached-up.ts";
import { fixtureArchive } from "./helpers/candidate-archive.ts";
import { nativeSetupShellReply } from "./helpers/native-setup-inspection.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";

const manager = resolve(import.meta.dir, "../scripts/installer/channel.ts");
const cli = resolve(import.meta.dir, "helpers/candidate-engine-cli.ts");
const darwinPreload = resolve(
  import.meta.dir,
  "helpers/darwin-platform-preload.ts"
);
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
case "$1" in --internal-timings=*) shift;; esac
${nativeSetupShellReply()}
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
if [ "\${FIXTURE_DARWIN_CLI-}" = 1 ]; then
  exec ${quoteShellWord(process.execPath)} --preload ${quoteShellWord(darwinPreload)} ${quoteShellWord(cli)} "$@"
fi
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
# Existing post-selection handlers inherit ordinary application variables.
# All selection probes below must use the narrower transport environment.
case "$*" in
  "compose "*" ps --all --format json") echo '[]'; exit 0 ;;
  "context show") echo fixture; exit 0 ;;
  "info --format {{.OperatingSystem}}") echo fixture; exit 0 ;;
  "ps -a --no-trunc --filter label=com.docker.compose.project --format json")
    read scenario < "$HOME/scenario"
    if [ "$scenario" = live ]; then
      printf '{"ID":"active-fixture","Names":"example-web-1","State":"running","Status":"Up","Labels":"com.docker.compose.project=example,com.docker.compose.service=web,com.docker.compose.project.working_dir=%s"}\\n' "$HOME/repo/.hack"
    fi
    exit 0 ;;
  "inspect --format "*" active-fixture")
    printf '{"Id":"active-fixture","Config":{"Labels":{"com.docker.compose.project":"example","com.docker.compose.service":"web","com.docker.compose.project.working_dir":"%s"}},"State":{"Status":"running"}}\\n' "$HOME/repo/.hack"
    exit 0 ;;
esac
if [ -n "$APP_FIXTURE_VALUE" ]; then echo leaked >> "$HOME/calls"; exit 97; fi
# Both route reads need the selected Docker client, without application values.
case "$*" in
  "ps -q --filter label=com.docker.compose.project=hack-dev-proxy --filter label=com.docker.compose.service=caddy")
    test "$DOCKER_CONFIG" = "$HOME/docker-client" || exit 98
    echo proxy-fixture
    exit 0 ;;
  "inspect --format {{json .NetworkSettings.Networks}} proxy-fixture")
    test "$DOCKER_CONFIG" = "$HOME/docker-client" || exit 98
    echo '{"${DEFAULT_INGRESS_NETWORK}":{"IPAddress":"${DEFAULT_CADDY_IP}"}}'
    echo proxy-inspected >> "$HOME/calls"
    exit 0 ;;
esac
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
      down:label=com.docker.compose.project=example|live:label=com.docker.compose.project=example) echo '"example"' ;;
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
  readonly human?: boolean;
  readonly darwin?: boolean;
};

async function mcpStatus(
  command: string,
  args: readonly string[],
  cwd: string,
  env: Record<string, string>
) {
  const client = new Client({ name: "candidate-fixture", version: "1" });
  const transport = new StdioClientTransport({
    command,
    args: [...args],
    cwd,
    env,
    stderr: "pipe",
  });
  try {
    await client.connect(transport);
    const response = await client.callTool({
      name: "hack.project.status",
      arguments: {},
    });
    expect(response.isError).not.toBe(true);
    return [0, "", ""] as const;
  } finally {
    await client.close();
  }
}

async function commandResult(
  command: string,
  input: Input,
  cwd: string,
  env: Record<string, string>
) {
  const args = input.args ?? ["config", "get", "runtime.engine"];
  if (args.includes("mcp")) {
    return await mcpStatus(command, args, cwd, env);
  }
  const child = Bun.spawn(
    [command, ...args, ...(input.human ? [] : ["--json"])],
    {
      cwd,
      env,
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
    }
  );
  return await Promise.all([
    child.exited,
    new Response(child.stdout).text(),
    new Response(child.stderr).text(),
  ]);
}

async function fixture(
  root: string,
  managed: boolean,
  opts?: { readonly outsideProject?: boolean }
) {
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
          : input.scenario === "targeted"
            ? "name: example\nservices:\n  web:\n    image: example.invalid/fixture\n"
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
        FIXTURE_DARWIN_CLI: input.darwin ? "1" : undefined,
      },
    });
    const [exit, stdout, stderr] = await commandResult(
      launch,
      input,
      opts?.outsideProject ? root : cwd,
      env
    );
    expect(stdout + stderr).not.toContain("synthetic-fixture-only");
    const calls = await Bun.file(join(root, "calls")).text();
    expect(calls).not.toContain("leaked");
    const outcome = await Bun.file(join(root, "outcome")).text();
    expect(outcome, stderr).not.toBe("");
    const state = JSON.parse(outcome);
    expect(state.pending).toBe(false);
    return {
      exit,
      state,
      calls,
      json: stdout && !input.human ? JSON.parse(stdout) : null,
    };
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
    await checkEntryPoints(root, managed, run);
    if (managed) {
      await checkRegistries(root, run);
    }
  } finally {
    await rm(root, { recursive: true, force: true });
  }
}, 90_000);

async function checkEntryPoints(
  root: string,
  managed: boolean,
  run: Awaited<ReturnType<typeof fixture>>
) {
  const globalConfig = await run({
    scenario: "offline",
    global: "compose",
    args: ["config", "get", "--global", "runtime"],
  });
  expect(globalConfig.json.data.value).toEqual({ engine: "compose" });
  if (managed) {
    await checkGlobalSettings(root, run);
  }
  const init = await run({
    scenario: "down",
    args: ["--no-interactive", "init"],
    human: true,
  });
  expect(init.exit).not.toBe(0);
  expect(init.state).toMatchObject({ backend: "compose", caller: true });
  // Stop at the handler's JSON requirement, before any host status checks.
  const global = await run({
    scenario: "down",
    global: "compose",
    args: ["global", "status", "--observe"],
    human: true,
  });
  expect(global.exit).toBe(2);
  expect(global.state).toMatchObject({ backend: "compose", caller: true });
  expect(global.calls).toBe("");
  const projects = await run({
    scenario: "down",
    args: ["projects", "--observe"],
  });
  expect(projects.exit).toBe(0);
  expect(projects.state).toMatchObject({ backend: "native", owner: managed });
  expect(projects.calls).toBe("");
  // A stable hack on PATH must not receive the candidate's launch envelope.
  await Bun.write(join(root, "hack"), "#!/bin/sh\nexit 99\n");
  await chmod(join(root, "hack"), 0o700);
  const tool = await run({
    scenario: "down",
    args: managed ? ["mcp", "serve"] : ["--no-interactive", "mcp", "serve"],
  });
  expect(tool.state).toMatchObject({
    backend: "compose",
    caller: true,
    clean: true,
  });
  expect(tool.calls).toContain("volume ls --filter label=");
  expect(tool.calls).toContain(" ps --all --format json");
}

async function checkGlobalSettings(
  root: string,
  run: Awaited<ReturnType<typeof fixture>>
) {
  const write = await run({
    scenario: "offline",
    args: ["config", "set", "--global", "default_domain", "private.example"],
  });
  expect(write.exit).toBe(0);
  expect(write.state).toMatchObject({ owner: true, privateDomain: true });
  expect(await Bun.file(join(root, "settings.json")).json()).not.toHaveProperty(
    "default_domain"
  );
  const read = await run({
    scenario: "offline",
    args: ["config", "get", "--global", "default_domain"],
  });
  expect(read.json.data.value).toBe("private.example");
  const native = await run({ scenario: "authored", args: ["ps"] });
  expect(native.state).toMatchObject({
    backend: "native",
    privateDomain: true,
  });
  expect(native.calls).toBe("");
  const compose = await run({ scenario: "down", args: ["ps"] });
  expect(compose.state).toMatchObject({
    backend: "compose",
    privateDomain: false,
  });
}

const registerFixture = (
  home: string,
  repoRoot: string,
  automatic = false,
  projectDirName: ".hack" | ".dev" = ".hack"
) =>
  Bun.write(
    join(home, "projects.json"),
    JSON.stringify({
      version: 1,
      projects: [
        {
          id: "fixture",
          name: "fixture",
          repoRoot,
          projectDir: join(repoRoot, projectDirName),
          projectDirName,
          ...(automatic
            ? {
                autostart: {
                  branch: null,
                  paused: false,
                  lastResult: null,
                  lastAttemptBootId: null,
                },
              }
            : {}),
          createdAt: "2026-01-01T00:00:00.000Z",
        },
      ],
    })
  );

async function checkRegistries(
  root: string,
  run: Awaited<ReturnType<typeof fixture>>
) {
  const args = ["ps", "--project", "fixture"];
  await registerFixture(root, join(root, "repo"));
  const retained = await run({ scenario: "down", args });
  expect(retained.state).toMatchObject({ caller: true, backend: "compose" });
  const listing = await run({
    scenario: "down",
    args: ["projects", "--project", "fixture", "--observe", "--runtime"],
  });
  expect(listing.exit).toBe(0);
  expect(listing.state).toMatchObject({ caller: true, backend: "compose" });
  expect(listing.calls).toContain("volume ls --filter label=");
  const home = join(root, "channel/versions/5.0.0-next.1/cli-home");
  await registerFixture(home, join(root, "other"));
  const conflict = await run({ scenario: "down", args });
  expect(conflict.exit).toBe(1);
  expect(conflict.json.error.message).toContain("different checkouts");
  expect(conflict.calls).toBe("");
  await rm(join(root, "projects.json"));
  await registerFixture(home, join(root, "repo"));
  const fresh = await run({ scenario: "authored", args });
  expect(fresh.state).toMatchObject({ owner: true, backend: "native" });
  expect(fresh.calls).toBe("");
}

test("managed engine writes keep the private registration and reject conflicts", async () => {
  const root = await realpath(await mkdtemp("/tmp/hcl-"));
  try {
    const run = await fixture(root, true, { outsideProject: true });
    const home = join(root, "channel/versions/5.0.0-next.1/cli-home");
    const repo = join(root, "repo");
    const config = Bun.file(join(repo, ".hack/hack.config.json"));
    const managed = Bun.file(join(home, "projects.json"));
    const caller = Bun.file(join(root, "projects.json"));
    const args = [
      "config",
      "set",
      "runtime.engine",
      "compose",
      "--project",
      "fixture",
    ];
    await registerFixture(home, repo, true);
    const before = await managed.text();
    const write = await run({ scenario: "offline", args });
    expect(write.exit, write.json?.error?.message).toBe(0);
    expect(write.json.data).toMatchObject({
      engine: "compose",
      engine_source: "project",
      configured: "compose",
      changed: true,
    });
    expect(await config.json()).toEqual({
      name: "fixture",
      runtime: { engine: "compose" },
    });
    expect(write.calls).toBe("");
    expect(await caller.exists()).toBe(false);
    expect(await managed.text()).toBe(before);

    await registerFixture(root, join(root, "unrelated"));
    const other = await caller.text();
    const conflict = await run({ scenario: "offline", args });
    expect(conflict.exit).toBe(1);
    expect(conflict.json.error.message).toContain("different checkouts");
    expect(conflict.calls).toBe("");
    expect(await config.json()).toEqual({ name: "fixture", runtime: {} });
    expect(await managed.text()).toBe(before);
    expect(await caller.text()).toBe(other);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
}, 30_000);

test("engine writes recheck the registered directory without falling back to .hack", async () => {
  const root = await realpath(await mkdtemp("/tmp/hcl-"));
  try {
    const run = await fixture(root, true, { outsideProject: true });
    const home = join(root, "channel/versions/5.0.0-next.1/cli-home");
    const repo = join(root, "repo");
    const args = [
      "config",
      "set",
      "runtime.engine",
      "compose",
      "--project",
      "fixture",
    ];
    const dir = join(repo, ".dev");
    await registerFixture(home, repo, false, ".dev");
    const decoy = Bun.file(join(repo, ".hack/hack.config.json"));
    const missing = await run({ scenario: "offline", args });
    expect(missing.exit).toBe(1);
    expect(missing.json.error.message).toContain('Unknown project "fixture"');
    expect(await decoy.json()).toEqual({ name: "fixture", runtime: {} });
    expect(await Bun.file(join(dir, "hack.config.json")).exists()).toBe(false);

    await mkdir(dir);
    await Bun.write(join(dir, "docker-compose.yml"), "services: {}\n");
    const uninitialized = await run({ scenario: "offline", args });
    expect(uninitialized.exit).toBe(1);
    expect(uninitialized.json.error.message).toContain(
      "Missing hack.config.json"
    );
    expect(await decoy.json()).toEqual({ name: "fixture", runtime: {} });
    expect(await Bun.file(join(dir, "hack.config.json")).exists()).toBe(false);
    await Bun.write(join(dir, "hack.config.json"), '{"name":"fixture"}');
    const write = await run({ scenario: "offline", args });
    expect(write.exit, write.json?.error?.message).toBe(0);
    expect(write.json.data).toMatchObject({
      configured: "compose",
      changed: true,
    });
    expect(await Bun.file(join(dir, "hack.config.json")).json()).toEqual({
      name: "fixture",
      runtime: { engine: "compose" },
    });
    expect(await decoy.json()).toEqual({ name: "fixture", runtime: {} });
    expect(write.calls).toBe("");
    expect(await Bun.file(join(root, "projects.json")).exists()).toBe(false);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
}, 30_000);

// Both ps and status reach the authored ps observer. Check the real
// platform refusal first, then exercise the Mac dispatch in a child on
// every host. The manager, launcher and registry lookup stay unchanged.
async function namedAuthoredObserver(
  run: Awaited<ReturnType<typeof fixture>>,
  args: readonly string[]
) {
  const input = { scenario: "authored", args };
  const actual = await run(input);
  if (process.platform === "darwin") {
    return actual;
  }
  expect(actual.exit).toBe(1);
  expect(actual.state).toMatchObject({ owner: true, backend: "native" });
  expect(actual.calls).toBe("");
  expect(actual.json.error.code).toBe("E_NATIVE_PROJECT_UNSUPPORTED");
  expect(actual.json.error.message).toContain(
    "a native-format project runs on the native engine on macOS only"
  );
  return await run({ ...input, darwin: true });
}

test("managed commands keep the named checkout after the runtime home changes", async () => {
  const root = await realpath(await mkdtemp("/tmp/hcl-"));
  try {
    const run = await fixture(root, true, { outsideProject: true });
    const home = join(root, "channel/versions/5.0.0-next.1/cli-home");
    const repo = join(root, "repo");
    const args = ["ps", "--project", "fixture"];
    const status = ["status", "--project", "fixture"];
    const listing = [
      "projects",
      "--project",
      "fixture",
      "--observe",
      "--runtime",
    ];
    const callerRegistry = join(root, "projects.json");
    const managedRegistry = join(home, "projects.json");

    // Only the caller owns the registration. Authored input selects native.
    await registerFixture(root, repo, true);
    const original = await readFile(callerRegistry, "utf8");
    const native = await namedAuthoredObserver(run, args);
    expect(native.state).toMatchObject({ owner: true, backend: "native" });
    expect(native.calls).toBe("");
    expect(native.exit, native.json?.error?.code).toBe(0);
    const nativeProjects = await run({ scenario: "authored", args: listing });
    expect(nativeProjects.exit, nativeProjects.json?.error?.code).toBe(0);
    expect(nativeProjects.json.data.projects).toMatchObject([
      {
        name: "fixture",
        repo_root: repo,
        project_id: "fixture",
        autostart: { enabled: false, state: "off" },
      },
    ]);
    const nativeStatus = await namedAuthoredObserver(run, status);
    expect(nativeStatus.exit, nativeStatus.json?.error?.code).toBe(0);
    expect(nativeStatus.json.data).toMatchObject({
      engine: "native",
      autostart: { enabled: false, state: "off" },
    });
    expect(nativeStatus.calls).toBe("");
    expect(await Bun.file(managedRegistry).exists()).toBe(false);
    expect(await readFile(callerRegistry, "utf8")).toBe(original);

    // A different registration must still refuse before any Docker query.
    await registerFixture(home, join(root, "unrelated"));
    const conflict = await run({ scenario: "down", args });
    expect(conflict.exit).toBe(1);
    expect(conflict.json.error.message).toContain("different checkouts");
    expect(conflict.calls).toBe("");

    // Only the private home owns the registration. A retained volume selects Compose.
    await rm(join(root, "projects.json"));
    await registerFixture(home, repo, true);
    const compose = await run({ scenario: "down", args });
    expect(compose.state).toMatchObject({ caller: true, backend: "compose" });
    expect(compose.exit, compose.json?.error?.code).toBe(0);
    expect(compose.calls).toContain(
      "volume ls --filter label=com.docker.compose.project=example "
    );
    expect(compose.calls).toContain("ps --all --format json");
    const composeProjects = await run({ scenario: "down", args: listing });
    expect(composeProjects.exit, composeProjects.json?.error?.code).toBe(0);
    expect(composeProjects.json.data.projects).toMatchObject([
      {
        name: "fixture",
        repo_root: repo,
        project_id: "fixture",
        autostart: { enabled: false, state: "off" },
      },
    ]);
    const composeStatus = await run({ scenario: "down", args: status });
    expect(composeStatus.exit, composeStatus.json?.error?.code).toBe(0);
    expect(composeStatus.calls).toContain("proxy-inspected");
    expect(composeStatus.json).toMatchObject({
      engine: "compose",
      projects: [
        {
          project_id: "fixture",
          repo_root: repo,
          autostart: { enabled: false, state: "off" },
        },
      ],
    });
    expect(await Bun.file(callerRegistry).exists()).toBe(false);
    expect(await readFile(managedRegistry, "utf8")).toBe(original);

    const live = await run({ scenario: "live", args: status });
    expect(live.exit, live.json?.error?.code).toBe(0);
    expect(live.json.projects).toMatchObject([
      {
        project_id: "fixture",
        repo_root: repo,
        runtime: { services: [{ containers: [{ id: "active-fixture" }] }] },
        autostart: { enabled: false, state: "off" },
      },
    ]);
    expect(await Bun.file(callerRegistry).exists()).toBe(false);
    expect(await readFile(managedRegistry, "utf8")).toBe(original);

    // A usage refusal after Compose resolves the checkout must not register it.
    const refused = await run({
      scenario: "down",
      args: ["up", "--project", "fixture", "--use", "db=local", "web"],
    });
    expect(refused.state).toMatchObject({ caller: true, backend: "compose" });
    expect(refused.exit).toBe(1);
    expect(refused.json.error.message).toContain(
      "--use requires whole-project up"
    );
    expect(await Bun.file(callerRegistry).exists()).toBe(false);
    expect(await readFile(managedRegistry, "utf8")).toBe(original);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
}, 60_000);

test.each([
  "native",
  "compose",
] as const)("a borrowed name cannot enable automatic start in the %s home", async (engine) => {
  const root = await realpath(await mkdtemp("/tmp/hcl-"));
  try {
    const run = await fixture(root, true, { outsideProject: true });
    const home = join(root, "channel/versions/5.0.0-next.1/cli-home");
    const source = engine === "native" ? root : home;
    const target = engine === "native" ? home : root;
    await registerFixture(source, join(root, "repo"));
    const registry = join(source, "projects.json");
    const before = await readFile(registry, "utf8");
    const result = await run({
      scenario: engine === "native" ? "targeted" : "down",
      args: ["up", "--always", "--project", "fixture", "missing"],
    });
    expect(result.state.backend).toBe(engine);
    expect(await Bun.file(join(target, "projects.json")).exists()).toBe(false);
    expect(await readFile(registry, "utf8")).toBe(before);
    expect(result.exit).toBe(1);
    expect(result.json.error.code).toBe("E_USAGE");
    expect(result.json.error.message).toContain("--always");
    expect(result.json.error.message).toContain("--path");
    expect(await Bun.file(join(root, "native-calls")).exists()).toBe(false);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
}, 30_000);

test("a detached native owner can resolve a checkout named only in the caller home", async () => {
  const root = await realpath(await mkdtemp("/tmp/hcl-"));
  try {
    const run = await fixture(root, true, { outsideProject: true });
    const home = join(root, "channel/versions/5.0.0-next.1/cli-home");
    await registerFixture(root, join(root, "repo"), true);
    const original = await readFile(join(root, "projects.json"), "utf8");
    // The real child must reach the project's service check before any start.
    const result = await run({
      scenario: "targeted",
      args: ["up", "--project", "fixture", "missing"],
    });
    expect(result.state).toMatchObject({ owner: true, backend: "native" });
    expect(result.exit).toBe(1);
    expect(result.json.error.code, result.json.error.message).toBe(
      "E_SERVICE_NOT_FOUND"
    );
    expect(await Bun.file(join(root, "native-calls")).exists()).toBe(false);
    expect(await Bun.file(join(home, "projects.json")).exists()).toBe(false);
    expect(await readFile(join(root, "projects.json"), "utf8")).toBe(original);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
}, 30_000);

test("detached restart keeps the exact registered directory and refuses a different owner", async () => {
  const project = {
    name: "two-words",
    id: "fixture-id",
    repoRoot: "/fixture/parent/nested repo",
    projectDirName: ".dev",
    projectDir: "/fixture/parent/nested repo/.dev",
    createdAt: "2026-01-01T00:00:00.000Z",
    autostart: {
      branch: null,
      paused: false,
      lastResult: null,
      lastAttemptBootId: null,
    },
  } as const;
  const options = { project: "Two_Words", branch: "topic", env: "qa" };
  const ordinary = nativeDetachedOwnerArgs({ action: "restart", options });
  const args = selectedRegistration.run(
    { name: project.name, project, missingFrom: "native" },
    () => nativeDetachedOwnerArgs({ action: "restart", options })
  );
  expect(selectedRegistration.getStore()).toBeUndefined();
  expect(args).not.toContain(project.id);
  expect(
    await runWithOwnerCheckout(args, async (argv) => {
      expect(argv).toEqual(ordinary);
      expect(selectedRegistration.getStore()).toEqual({
        name: project.name,
        project: { repoRoot: project.repoRoot, projectDirName: ".dev" },
      });
      for (const other of [
        { ...project, repoRoot: "/fixture/parent" },
        { ...project, projectDirName: ".hack" as const },
      ]) {
        expect(() => commandRegistrations([other], project.name)).toThrow(
          "registered checkout changed"
        );
      }
      return 17;
    })
  ).toBe(17);
  expect(selectedRegistration.getStore()).toBeUndefined();
});
