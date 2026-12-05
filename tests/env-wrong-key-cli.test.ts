import { afterEach, beforeEach, expect, test } from "bun:test";
import { mkdir, mkdtemp, realpath, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { INVALID_SECURE_ENV_VALUE_HINT } from "../src/lib/project-env-decrypt-error.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";

/**
 * HACK-2938: a project env key that does not open the project's secrets is a
 * closed refusal, not an unexpected error. The CLI prints the fixed message
 * and what to check, never a stack trace or a value.
 */
const CLI = resolve(import.meta.dir, "..", "index.ts");
const SECRET = "synthetic-registry-token-not-real";
const WRONG_KEY = "synthetic-wrong-project-env-key";

let root = "";
let project = "";

beforeEach(async () => {
  root = await realpath(await mkdtemp(join(tmpdir(), "hack-wrong-key-")));
  project = join(root, "project");
  await mkdir(join(project, ".hack"), { recursive: true });
  await writeFile(
    join(project, ".hack", "hack.config.json"),
    `${JSON.stringify({ name: "wrongkey", internal: { dns: false, tls: false } })}\n`
  );
  await writeFile(
    join(project, ".hack", "docker-compose.yml"),
    "services:\n  web:\n    image: alpine:3.22\n"
  );
  // As `hack init` writes it: secrets use the project key, not a keychain.
  await writeFile(
    join(project, ".hack", "hack.env.default.yaml"),
    "version: 1\nenvironment: default\nsecretsprovider: project_key\nvalues:\n  global: {}\n"
  );
});

afterEach(async () => {
  await rm(root, { recursive: true, force: true });
});

async function hack(
  args: readonly string[],
  extra: Record<string, string> = {},
  stdin?: string
) {
  const child = Bun.spawn([process.execPath, CLI, ...args], {
    cwd: project,
    env: privateCliEnv({
      root,
      env: {
        HACK_NO_INTERACTIVE: "1",
        NO_COLOR: "1",
        ...extra,
      },
    }),
    stdin: stdin === undefined ? "ignore" : new Blob([stdin]),
    stdout: "pipe",
    stderr: "pipe",
  });
  const [code, stdout, stderr] = await Promise.all([
    child.exited,
    new Response(child.stdout).text(),
    new Response(child.stderr).text(),
  ]);
  return { code, all: stdout + stderr };
}

test("a wrong project env key gives the fixed refusal and a hint, without a stack", async () => {
  const stored = await hack(
    ["env", "set", "REGISTRY_TOKEN", "--secret", "--value-stdin"],
    {},
    SECRET
  );
  expect(stored.code).toBe(0);
  // Move the real key away and offer a different one through the environment.
  await rm(join(project, ".hack.secret.key"));
  const result = await hack(["env", "exec", "--env", "base", "--", "true"], {
    HACK_ENV_SECRET_KEY: WRONG_KEY,
  });
  expect(result.code).not.toBe(0);
  expect(result.all).toContain("Invalid secure env value.");
  expect(result.all).toContain(INVALID_SECURE_ENV_VALUE_HINT);
  expect(result.all).not.toMatch(/\n\s*(│\s*)?at /);
  expect(result.all).not.toContain(SECRET);
  expect(result.all).not.toContain(WRONG_KEY);
}, 60_000);
