import { afterAll, beforeAll, expect, test } from "bun:test";
import { mkdir, mkdtemp, realpath, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { privateCliEnv } from "./helpers/private-cli-env.ts";

/**
 * HACK-2938: `hack env exec` names the env scope `--service`; `hack host exec`
 * named it only `--scope`, and `--service` failed with an unknown-option error.
 * Both names now work on the host commands and must agree when both are given.
 */
const CLI = resolve(import.meta.dir, "..", "index.ts");
let root = "";
let project = "";

beforeAll(async () => {
  root = await realpath(await mkdtemp(join(tmpdir(), "hack-host-service-")));
  project = join(root, "project");
  await mkdir(join(project, ".hack"), { recursive: true });
  await writeFile(
    join(project, ".hack", "hack.config.json"),
    `${JSON.stringify({ name: "hostsvc", internal: { dns: false, tls: false } })}\n`
  );
  await writeFile(
    join(project, ".hack", "docker-compose.yml"),
    "services:\n  web:\n    image: alpine:3.22\n"
  );
  await writeFile(
    join(project, ".hack", "hack.env.default.yaml"),
    "version: 1\nenvironment: default\nsecretsprovider: project_key\nvalues:\n  global: {}\n  web:\n    GREETING: hello from web\n"
  );
});

afterAll(async () => {
  await rm(root, { recursive: true, force: true });
});

async function hack(args: readonly string[]) {
  const child = Bun.spawn([process.execPath, CLI, ...args], {
    cwd: project,
    env: privateCliEnv({
      root,
      env: { HACK_NO_INTERACTIVE: "1", NO_COLOR: "1" },
    }),
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
  });
  const [code, stdout, stderr] = await Promise.all([
    child.exited,
    new Response(child.stdout).text(),
    new Response(child.stderr).text(),
  ]);
  return { code, stdout, stderr };
}

test("host exec takes --service as well as --scope", async () => {
  for (const flag of ["--service", "--scope"]) {
    const result = await hack([
      "host",
      "exec",
      flag,
      "web",
      "--",
      "printenv",
      "GREETING",
    ]);
    expect({ flag, code: result.code, stdout: result.stdout }).toEqual({
      flag,
      code: 0,
      stdout: "hello from web\n",
    });
  }
}, 60_000);

test("host exec refuses --scope and --service naming different scopes", async () => {
  const result = await hack([
    "host",
    "exec",
    "--scope",
    "web",
    "--service",
    "global",
    "--",
    "true",
  ]);
  expect(result.code).not.toBe(0);
  expect(result.stdout + result.stderr).toContain(
    "--scope and --service name the same env scope"
  );
}, 60_000);
