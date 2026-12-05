import { afterEach, beforeEach, expect, test } from "bun:test";
import {
  chmod,
  mkdir,
  mkdtemp,
  readFile,
  realpath,
  rm,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { privateCliEnv } from "./helpers/private-cli-env.ts";

/**
 * HACK-2939: `down` and `logs` pass no env value to a new process, so they work
 * in a checkout without the project env key: encrypted values are left
 * undecrypted. They still need the key when an encrypted value selects the
 * Docker engine, and `down` still needs it when the project has `down` hooks.
 * `up` keeps needing it. A stub `docker` stands in for the engine.
 */
const CLI = resolve(import.meta.dir, "..", "index.ts");
const SECRET = "synthetic-service-secret-not-real";

// `compose config --variables` stands in for Compose listing the model's
// variables: with capture/config.uses naming one, it lists that name;
// otherwise it prints capture/config.out (default: none). It exits with
// capture/config.exit.
const STUB = [
  "#!/bin/sh",
  'cap="${0%/*}/../capture"',
  'printf "%s\\n" "$*" >> "$cap/docker-args.log"',
  'case " $* " in',
  '  *" config "*)',
  '    if [ -f "$cap/config.uses" ]; then n="$(cat "$cap/config.uses")"; printf "{\\"%s\\":{\\"Name\\":\\"%s\\"}}\\n" "$n" "$n";',
  '    elif [ -f "$cap/config.out" ]; then cat "$cap/config.out"; else printf "%s\\n" "{}"; fi',
  '    exit "$(cat "$cap/config.exit" 2>/dev/null || echo 0)" ;;',
  '  *" logs "*) printf "%s\\n" "web-1  | stub log line"; exit 0 ;;',
  "esac",
  "exit 0",
  "",
].join("\n");

let root = "";
let project = "";

beforeEach(async () => {
  root = await realpath(await mkdtemp(join(tmpdir(), "hack-no-key-")));
  project = join(root, "project");
  await mkdir(join(project, ".hack"), { recursive: true });
  await mkdir(join(root, "capture"));
  await mkdir(join(root, "bin"));
  await writeFile(join(root, "bin", "docker"), STUB);
  await chmod(join(root, "bin", "docker"), 0o755);
  await writeConfig({});
  await writeFile(
    join(project, ".hack", "docker-compose.yml"),
    "services:\n  web:\n    image: alpine:3.22\n"
  );
  await writeFile(
    join(project, ".hack", "hack.env.default.yaml"),
    "version: 1\nenvironment: default\nsecretsprovider: project_key\nvalues:\n  global: {}\n"
  );
});

afterEach(async () => {
  await rm(root, { recursive: true, force: true });
});

async function writeConfig(extra: Record<string, unknown>) {
  await writeFile(
    join(project, ".hack", "hack.config.json"),
    `${JSON.stringify({
      name: "nokey",
      internal: { dns: false, tls: false },
      ...extra,
    })}\n`
  );
}

async function hack(
  args: readonly string[],
  opts: { readonly stdin?: string } = {}
) {
  const child = Bun.spawn([process.execPath, CLI, ...args], {
    cwd: project,
    env: privateCliEnv({
      root,
      env: {
        PATH: `${join(root, "bin")}:/usr/bin:/bin`,
        HACK_NO_INTERACTIVE: "1",
        NO_COLOR: "1",
      },
    }),
    stdin: opts.stdin === undefined ? "ignore" : new Blob([opts.stdin]),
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

/** Store a secret, creating the project key on first use. */
async function storeSecret(name: string, scope: string, value = SECRET) {
  const stored = await hack(
    ["env", "set", name, "--secret", "--value-stdin", "--service", scope],
    { stdin: value }
  );
  expect(stored.code).toBe(0);
}

/** Store a secret with a fresh key, then remove the key from the checkout. */
async function storeSecretThenDropKey(name: string, scope: string) {
  await storeSecret(name, scope);
  await rm(join(project, ".hack.secret.key"));
}

async function composeCalls(word: string): Promise<string[]> {
  const log = await readFile(
    join(root, "capture", "docker-args.log"),
    "utf8"
  ).catch(() => "");
  return log.split("\n").filter((line) => line.includes(` ${word}`));
}

test("down and logs work without the key when secrets are service-scoped", async () => {
  await storeSecretThenDropKey("API_TOKEN", "web");
  const logs = await hack(["logs", "--no-follow", "web"]);
  expect({ code: logs.code, all: logs.all }).toMatchObject({ code: 0 });
  expect(logs.all).toContain("stub log line");
  expect(logs.all).not.toContain("E_ENV_KEY_MISSING");
  const down = await hack(["down", "--json"]);
  expect(down.all).not.toContain("E_ENV_KEY_MISSING");
  expect(down.code).toBe(0);
  expect((await composeCalls("down")).length).toBeGreaterThan(0);
  expect(`${logs.all}${down.all}`).not.toContain(SECRET);
}, 60_000);

test("up still needs the key", async () => {
  await storeSecretThenDropKey("API_TOKEN", "web");
  const up = await hack(["up", "--detach", "--json"]);
  expect(up.code).not.toBe(0);
  expect(up.all).toContain("E_ENV_KEY_MISSING");
}, 60_000);

test("down and logs still need the key when an encrypted value selects the engine", async () => {
  await storeSecretThenDropKey("DOCKER_HOST", "global");
  for (const args of [["down"], ["logs", "--no-follow", "web"]]) {
    const result = await hack(args);
    expect(result.code).not.toBe(0);
    expect(result.all).toContain("DOCKER_HOST is encrypted");
    expect(result.all).not.toContain(SECRET);
  }
  expect(await composeCalls("down")).toEqual([]);
}, 60_000);

test("down still needs the key when the project has down hooks", async () => {
  await storeSecretThenDropKey("API_TOKEN", "web");
  await writeConfig({
    lifecycle: { down: { before: [{ name: "notify", command: "true" }] } },
  });
  const down = await hack(["down"]);
  expect(down.code).not.toBe(0);
  expect(down.all).toContain("E_ENV_KEY_MISSING");
}, 60_000);

test("with the key present, an encrypted DOCKER_HOST is decrypted as before", async () => {
  // A stub engine accepts any DOCKER_HOST; what matters is that the key is
  // used instead of refusing (review finding on #1428).
  await storeSecret("DOCKER_HOST", "global", "unix:///synthetic/docker.sock");
  const logs = await hack(["logs", "--no-follow", "web"]);
  expect(logs.code).toBe(0);
  expect(logs.all).not.toContain("E_ENV_KEY_MISSING");
}, 60_000);

test.each([
  "CONTAINER_HOST",
  "COMPOSE_ENV_FILES",
])("without the key, an encrypted %s is refused", async (name) => {
  await storeSecretThenDropKey(name, "global");
  const logs = await hack(["logs", "--no-follow", "web"]);
  expect(logs.code).not.toBe(0);
  expect(logs.all).toContain(`${name} is encrypted`);
}, 60_000);

test("a service-only encrypted DOCKER_HOST does not block down or logs", async () => {
  await storeSecretThenDropKey("DOCKER_HOST", "web");
  const logs = await hack(["logs", "--no-follow", "web"]);
  expect(logs.code).toBe(0);
  const down = await hack(["down"]);
  expect(down.code).toBe(0);
}, 60_000);

test("without the key, a global secret the Compose model never uses does not block", async () => {
  await storeSecretThenDropKey("API_TOKEN", "global");
  const down = await hack(["down"]);
  expect(down.code).toBe(0);
  expect((await composeCalls("down")).length).toBeGreaterThan(0);
}, 60_000);

test("without the key, a Compose model whose variables include an omitted value is refused", async () => {
  await storeSecretThenDropKey("STACK_ID", "global");
  await writeFile(join(root, "capture", "config.uses"), "STACK_ID");
  const down = await hack(["down"]);
  expect(down.code).not.toBe(0);
  expect(down.all).toContain("Compose files use an encrypted value");
  expect(await composeCalls("down")).toEqual([]);
}, 60_000);

test("without the key, a Compose model whose variables cannot be listed is refused", async () => {
  await storeSecretThenDropKey("APP_PORT", "global");
  await writeFile(join(root, "capture", "config.out"), "");
  await writeFile(join(root, "capture", "config.exit"), "15");
  const logs = await hack(["logs", "--no-follow", "web"]);
  expect(logs.code).not.toBe(0);
  expect(logs.all).toContain("could not confirm");
}, 60_000);

test("without the key, COMPOSE_ENV_FILES pointing elsewhere refuses", async () => {
  await writeFile(
    join(project, ".hack", "hack.env.default.yaml"),
    "version: 1\nenvironment: default\nsecretsprovider: project_key\nvalues:\n  global:\n    COMPOSE_ENV_FILES: other.env\n"
  );
  await storeSecretThenDropKey("API_TOKEN", "global");
  const down = await hack(["down"]);
  expect(down.code).not.toBe(0);
  expect(down.all).toContain("COMPOSE_ENV_FILES or COMPOSE_FILE");
}, 60_000);
