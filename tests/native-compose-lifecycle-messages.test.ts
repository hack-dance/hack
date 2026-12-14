import { afterEach, expect, test } from "bun:test";
import { chmod, mkdtemp, readdir, realpath, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { mkdirOwnedFixture } from "./helpers/owned-fixture.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";
import { requireTestConfigCompiler } from "./helpers/test-config-compiler.ts";

/**
 * What the lifecycle commands say for a native-format project on the Compose
 * backend when they cannot start it or find nothing started (HACK-3015,
 * HACK-3020). Each case runs the source CLI with the real config compiler and
 * a `docker` that records any call and fails, so no engine is reached; every
 * case asserts that `docker` was not called.
 */

const compiler = requireTestConfigCompiler();
const roots: string[] = [];

afterEach(async () => {
  await Promise.all(
    roots.splice(0).map((root) => rm(root, { recursive: true, force: true }))
  );
});

const HTTP_READINESS = {
  kind: "http",
  port: 3000,
  path: "/",
  interval: "1000ms",
  timeout: "2000ms",
  retries: 60,
};

/** A fresh project with this native-format file; `docker` records and fails. */
async function fixture(project: unknown): Promise<string> {
  const root = await realpath(
    await mkdtemp(join(tmpdir(), "native-compose-lifecycle-messages-"))
  );
  roots.push(root);
  await mkdirOwnedFixture(join(root, ".hack"));
  await mkdirOwnedFixture(join(root, "home"));
  await mkdirOwnedFixture(join(root, "bin"));
  await Bun.write(
    join(root, ".hack", "hack.config.json"),
    `${JSON.stringify(project)}\n`
  );
  await Bun.write(
    join(root, "bin", "docker"),
    `#!/bin/sh\necho "$@" >> ${JSON.stringify(join(root, "docker-calls"))}\nexit 97\n`
  );
  await chmod(join(root, "bin", "docker"), 0o700);
  return root;
}

async function hack(
  root: string,
  args: readonly string[]
): Promise<{ readonly exit: number; readonly output: string }> {
  const child = Bun.spawn(
    [
      process.execPath,
      "--no-env-file",
      resolve(import.meta.dir, "../index.ts"),
      ...args,
    ],
    {
      cwd: root,
      env: privateCliEnv({
        root,
        env: {
          PATH: `${join(root, "bin")}:/usr/bin:/bin`,
          HACK_HOME: join(root, "home"),
          HACK_GLOBAL_CONFIG_PATH: join(root, "home", "hack.config.json"),
          HACK_CONFIG_COMPILER_BINARY: compiler,
          HACK_RUNTIME_BACKEND: "compose",
          HACK_NO_INTERACTIVE: "1",
          HACK_LOGGER: "console",
          GIT_DIR: "",
          GIT_WORK_TREE: "",
          GIT_COMMON_DIR: "",
        },
      }),
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
    }
  );
  const [stdout, stderr, exit] = await Promise.all([
    new Response(child.stdout).text(),
    new Response(child.stderr).text(),
    child.exited,
  ]);
  expect(await Bun.file(join(root, "docker-calls")).exists()).toBe(false);
  return { exit, output: stdout + stderr };
}

/** The `--json` error envelope a command printed. */
function jsonError(output: string): {
  readonly code: string;
  readonly message: string;
  readonly detail?: Record<string, unknown>;
} {
  return (JSON.parse(output) as { error: never }).error;
}

const INVALID_FILE = {
  schema_version: 1,
  name: "messages-invalid",
  services: {
    web: {
      image: "fixture/web:1",
      environment: { PORT: { kind: "literal", value: "3000" } },
    },
  },
};
const INVALID_POINTER = '"/services/web/environment/PORT"';

test("up, restart and run print the diagnostics validate prints for an invalid file", async () => {
  const root = await fixture(INVALID_FILE);
  const validate = await hack(root, ["config", "validate"]);
  expect(validate.exit).toBe(1);
  const line = validate.output.trim();
  expect(line).toContain(`invalid_shape ${INVALID_POINTER}`);
  for (const args of [
    ["up", "--detach"],
    ["restart"],
    ["run", "web", "--", "true"],
  ]) {
    const run = await hack(root, args);
    expect(run.exit).toBe(1);
    expect(run.output).toContain(
      "E_CONFIG_INVALID: The project file does not validate, so nothing was started or changed:"
    );
    expect(run.output).toContain(`  ${line}\n`);
    expect(run.output).toContain("check it with hack config validate");
    expect(run.output).not.toContain("prepare a fresh generation");
  }
  const json = await hack(root, ["up", "--detach", "--json"]);
  expect(json.exit).toBe(1);
  const error = jsonError(json.output);
  expect(error.code).toBe("E_CONFIG_INVALID");
  expect(error.detail?.diagnostics).toEqual([
    expect.objectContaining({
      document: "project",
      code: "invalid_shape",
      pointer: "/services/web/environment/PORT",
    }),
  ]);
}, 60_000);

test("ps, down and exec on a never-started project say nothing is running", async () => {
  const valid = await fixture({
    schema_version: 1,
    name: "messages-valid",
    services: { web: { image: "fixture/web:1" } },
  });
  const invalid = await fixture(INVALID_FILE);
  for (const args of [["ps"], ["down"], ["exec", "web", "--", "true"]]) {
    const run = await hack(valid, args);
    expect(run.exit).toBe(1);
    expect(run.output).toContain(
      "E_PROJECT_NOT_FOUND: Nothing is running: this project has not been started on the Compose backend. Run hack up to start it."
    );
    expect(run.output).not.toContain("unsafe");
    const broken = await hack(invalid, args);
    expect(broken.exit).toBe(1);
    expect(broken.output).toContain(
      "Nothing is running: this project has not been started on the Compose backend, and its project file does not validate:"
    );
    expect(broken.output).toContain(`invalid_shape ${INVALID_POINTER}`);
    expect(broken.output).not.toContain("unsafe");
  }
  // Reading the saved state creates nothing in the project.
  expect(await readdir(join(valid, ".hack"))).toEqual(["hack.config.json"]);
  const json = jsonError((await hack(invalid, ["down", "--json"])).output);
  expect(json.code).toBe("E_PROJECT_NOT_FOUND");
  expect(json.detail?.reason).toBe("not_started");
  expect(json.detail?.diagnostics).toEqual([
    expect.objectContaining({ pointer: "/services/web/environment/PORT" }),
  ]);
}, 60_000);

test("http readiness: validate and up name the service and readiness.kind", async () => {
  const root = await fixture({
    schema_version: 1,
    name: "messages-readiness",
    services: { web: { image: "fixture/web:1", readiness: HTTP_READINESS } },
  });
  const validate = await hack(root, ["config", "validate"]);
  expect(validate.exit).toBe(0);
  expect(validate.output).toContain(
    'This project will not start on the Compose backend yet: service web sets readiness.kind "http", which the Compose backend does not run: only "exec" readiness, a command run inside the container, works there. hack up refuses it with E_NATIVE_PROJECT_UNSUPPORTED (E_COMPOSE_READINESS_UNSUPPORTED).'
  );
  const validateJson = JSON.parse(
    (await hack(root, ["config", "validate", "--json"])).output
  ) as { compose_start: Record<string, unknown> };
  expect(validateJson.compose_start).toMatchObject({
    supported: false,
    code: "E_COMPOSE_READINESS_UNSUPPORTED",
    unsupported: [
      {
        code: "E_COMPOSE_READINESS_UNSUPPORTED",
        workload: "web",
        workload_kind: "service",
        pointer: "/services/web/readiness/kind",
        field: "readiness.kind",
        value: "http",
      },
    ],
  });
  const up = await hack(root, ["up", "--detach"]);
  expect(up.exit).toBe(1);
  expect(up.output).toContain(
    'E_NATIVE_PROJECT_UNSUPPORTED: Service web sets readiness.kind "http", which the Compose backend does not run: only "exec" readiness, a command run inside the container, works there. Change /services/web/readiness to an exec check, check it with hack config validate, then run hack up again. No engine operation ran.'
  );
  const json = jsonError(
    (await hack(root, ["up", "--detach", "--json"])).output
  );
  expect(json.code).toBe("E_NATIVE_PROJECT_UNSUPPORTED");
  // `config validate --json` and `up --json` give the same entry.
  expect(json.detail?.native_compose_render_refusal).toEqual(
    (validateJson.compose_start.unsupported as unknown[])[0]
  );
}, 60_000);
