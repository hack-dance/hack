import { expect, test } from "bun:test";
import { chmod, mkdir, mkdtemp, realpath, rm } from "node:fs/promises";
import { join, resolve } from "node:path";
import { resolveDaemonPaths } from "../src/daemon/paths.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";

const selection = resolve(
  import.meta.dir,
  "../src/cli/runtime-engine-selection.ts"
);
const generation = resolve(
  import.meta.dir,
  "../src/lib/native-compose-generation.ts"
);

type Fixture = {
  readonly scenario: string;
  readonly branch?: string;
  readonly project?: string;
  readonly global?: string;
  readonly environment?: string;
  readonly authored?: boolean;
  readonly currentDefault?: boolean;
};

async function run(opts: Fixture) {
  const root = await realpath(await mkdtemp("/tmp/hce-"));
  try {
    const cwd = join(root, "checkout");
    const dir = join(cwd, ".hack");
    await mkdir(dir, { recursive: true, mode: 0o700 });
    await Bun.write(
      join(dir, "hack.config.json"),
      JSON.stringify({
        name: "fixture",
        runtime: { engine: opts.project },
        ...(opts.authored ? { schema_version: 1, services: {} } : {}),
      })
    );
    if (!opts.authored) {
      await Bun.write(
        join(dir, "docker-compose.yml"),
        "name: actual\nservices: {}\nvolumes:\n  db: {}\n"
      );
    }
    const globalPath = join(root, "global.json");
    await Bun.write(
      globalPath,
      JSON.stringify({ runtime: { engine: opts.global } })
    );
    const env = privateCliEnv({
      root,
      env: {
        PATH: root,
        HACK_GLOBAL_CONFIG_PATH: globalPath,
        HACK_RUNTIME_BACKEND: opts.environment,
        HACK_CANDIDATE_ENTRYPOINT: opts.environment ? "hack-next" : undefined,
      },
    });
    const paths = resolveDaemonPaths({ home: env.HOME });
    for (const path of [paths.socketPath, paths.daemonInternalSocketPath]) {
      expect(path.startsWith(root)).toBe(true);
      expect(Buffer.byteLength(path)).toBeLessThan(96);
    }
    if (opts.scenario === "linked") {
      await Bun.write(
        join(root, "git"),
        `#!/bin/sh
case "$*" in
  *--git-common-dir) echo "$HOME/common" ;;
  *--git-dir) echo "$HOME/worktree" ;;
  *--show-current) echo feature/topic ;;
  *) exit 1 ;;
esac
`
      );
      await chmod(join(root, "git"), 0o700);
    }
    await Bun.write(
      join(root, "docker"),
      `#!/bin/sh
echo "$*" >> "$HOME/calls"
case "$1" in
  info)
    case "${opts.scenario}" in
      offline) exit 1 ;;
      changed) if [ -f "$HOME/seen" ]; then echo other; exit; fi ;;
    esac
    echo daemon
    : > "$HOME/seen"
    ;;
  ps)
    case "${opts.scenario}" in
      running|exited) printf '{"ID":"abc","State":"${opts.scenario}","Labels":{"com.docker.compose.project.working_dir":"%s"}}\\n' "$PWD" ;;
      foreign|collision) echo '{"ID":"other","State":"running","Labels":{"com.docker.compose.project.working_dir":"/different/.hack"}}' ;;
      ambiguous) echo '{"ID":"other","State":"running"}' ;;
      malformed) echo invalid ;;
    esac
    ;;
  volume)
    case "${opts.scenario}:$4" in
      down:label=*|collision:label=*) echo '"actual"' ;;
      linked:label=*|branch:label=*) echo '"actual--feature-topic"' ;;
      unlabelled:name=actual_db) echo actual_db ;;
      similar:name=actual_db) echo actual_db_extra ;;
      failure:*) echo "private detail" >&2; exit 1 ;;
      wrong:*) echo '"other"' ;;
    esac
    ;;
  *) exit 99 ;;
esac
`
    );
    await chmod(join(root, "docker"), 0o700);
    const script = `
      import { resolveCliEngine, selectEngineProject } from ${JSON.stringify(selection)};
      if (${opts.scenario === "receipt"}) {
        const { openNativeComposeGenerationStore } = await import(${JSON.stringify(generation)});
        const store = await openNativeComposeGenerationStore({projectRoot:process.cwd(),instance:"topic"});
        await store.close();
      }
      try {
        console.log(JSON.stringify(await resolveCliEngine({
          selectProject: () => selectEngineProject({cwd:process.cwd()}),
          defaultEngine: ${opts.currentDefault ? "undefined" : '"native"'},
          options: ${JSON.stringify({ branch: opts.branch })},
        })));
      } catch (error) {
        if (error.code !== "E_COMPOSE_FAILED") throw error;
        console.log(JSON.stringify({error:error.code,message:error.message}));
      }
    `;
    const child = Bun.spawn([process.execPath, "-e", script], {
      cwd,
      env,
      stdout: "pipe",
      stderr: "pipe",
      stdin: "ignore",
    });
    const [exit, stdout, stderr] = await Promise.all([
      child.exited,
      new Response(child.stdout).text(),
      new Response(child.stderr).text(),
    ]);
    expect(exit, stderr).toBe(0);
    expect(stdout + stderr).not.toContain("private detail");
    const trace = Bun.file(join(root, "user-home", "calls"));
    return {
      ...JSON.parse(stdout),
      calls: (await trace.exists()) ? await trace.text() : "",
    };
  } finally {
    await rm(root, { recursive: true, force: true });
  }
}

test("down left only a labelled volume, with no saved launch or containers", async () => {
  const result = await run({ scenario: "down" });
  expect(result.calls).toContain(
    "ps --all --no-trunc --filter label=com.docker.compose.project=actual "
  );
  expect(result.calls).toContain(
    "volume ls --filter label=com.docker.compose.project=actual "
  );
  expect(result.engine).toBe("compose");
}, 15_000);

test.each([
  "running",
  "exited",
])("preserve this checkout's container in state %s", async (scenario) => {
  const result = await run({ scenario });
  expect(result.engine).toBe("compose");
  expect(result.calls).not.toContain("volume ls");
}, 15_000);

test.each([
  "new",
  "foreign",
  "similar",
])("no evidence for this checkout (%s)", async (scenario) => {
  const result = await run({ scenario });
  expect(result.calls).toContain("volume ls --filter name=actual_db ");
  expect(result.engine).toBe("native");
}, 15_000);

test.each([
  "offline",
  "changed",
  "collision",
  "ambiguous",
  "malformed",
  "failure",
  "wrong",
  "unlabelled",
])("inconclusive evidence cannot authorize implicit native (%s)", async (scenario) => {
  const result = await run({ scenario });
  if (scenario === "offline") {
    expect(result.calls).toContain("info --format");
  } else if (scenario === "changed") {
    expect(result.calls.match(/info --format/g)).toHaveLength(2);
  } else if (scenario === "malformed" || scenario === "ambiguous") {
    expect(result.calls).toContain("ps --all");
  } else {
    expect(result.calls).toContain("volume ls --filter");
  }
  expect(result.error).toBe("E_COMPOSE_FAILED");
}, 15_000);

test.each([
  "linked",
  "branch",
])("check the exact %s instance", async (scenario) => {
  const result = await run({
    scenario,
    branch: scenario === "branch" ? "feature/topic" : undefined,
  });
  expect(result.calls).toContain(
    "volume ls --filter label=com.docker.compose.project=actual--feature-topic "
  );
  expect(result.engine).toBe("compose");
}, 15_000);

test("authored projects select only their own saved Compose instance without Docker", async () => {
  for (const [scenario, branch, engine] of [
    ["new", undefined, "native"],
    ["receipt", "topic", "compose"],
    ["receipt", "other", "native"],
  ] as const) {
    expect(await run({ scenario, authored: true, branch })).toMatchObject({
      engine,
      calls: "",
    });
  }
}, 15_000);

test("current default and explicit settings never probe", async () => {
  for (const [options, engine, source] of [
    [{ currentDefault: true }, "compose", "default"],
    [{ global: "compose" }, "compose", "global"],
    [{ global: "native" }, "native", "global"],
    [{ project: "native", global: "compose" }, "native", "project"],
    [{ project: "compose", global: "native" }, "compose", "project"],
    [{ environment: "compose", project: "native" }, "compose", "environment"],
    [{ environment: "native", project: "compose" }, "native", "environment"],
  ] as const) {
    expect(await run({ scenario: "offline", ...options })).toEqual({
      engine,
      engine_source: source,
      calls: "",
    });
  }
}, 15_000);
