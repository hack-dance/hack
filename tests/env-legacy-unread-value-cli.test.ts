/**
 * HACK-2961: a project with no env layers and no legacy env contract.
 * `hack env set` still writes the legacy `.hack/.env` there, and now says
 * that Hack itself will not read the value. `hack env unset` no longer ends
 * in a stack trace when keychain access is switched off.
 * Every value is synthetic.
 */
import { afterEach, beforeEach, expect, test } from "bun:test";
import {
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

const CLI = resolve(import.meta.dir, "..", "index.ts");
const TIMEOUT_MS = 60_000;
const VALUE = "synthetic-plain-value-2961";

let root = "";
let project = "";

beforeEach(async () => {
  root = await realpath(await mkdtemp(join(tmpdir(), "hack-legacy-unread-")));
  project = join(root, "project");
  await mkdir(join(project, ".hack"), { recursive: true });
  await writeFile(
    join(project, ".hack", "docker-compose.yml"),
    "services:\n  api:\n    image: alpine:3.22\n"
  );
  await writeFile(
    join(project, ".hack", "hack.config.json"),
    `${JSON.stringify({ name: "legacyunread", internal: { dns: false, tls: false } })}\n`
  );
});

afterEach(async () => {
  await rm(root, { recursive: true, force: true });
});

async function hack(args: readonly string[]) {
  const child = Bun.spawn([process.execPath, CLI, ...args], {
    cwd: project,
    env: privateCliEnv({
      root,
      env: {
        HACK_GLOBAL_CONFIG_PATH: join(root, "hack-config.json"),
        HACK_HOME: join(root, "hack-home"),
        HACK_NO_INTERACTIVE: "1",
        HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK: "1",
        NO_COLOR: "1",
      },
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
  return { code, all: stdout + stderr };
}

test(
  "env set says when Hack will not read the value it wrote",
  async () => {
    const set = await hack(["env", "set", "PLAIN_KEY", VALUE]);
    expect(set.code).toBe(0);
    expect(await readFile(join(project, ".hack", ".env"), "utf8")).toContain(
      `PLAIN_KEY=${VALUE}`
    );
    expect(set.all).toContain("Hack will not read PLAIN_KEY");
    expect(set.all).toContain("hack env migrate --json");
    // The value itself is never repeated in the message.
    expect(set.all).not.toContain(VALUE);

    // What the message describes: Hack's own readers do not see it.
    const get = await hack(["env", "get", "PLAIN_KEY"]);
    expect(get.code).toBe(1);
    expect(get.all).not.toContain(VALUE);
  },
  TIMEOUT_MS
);

test(
  "env set stays quiet when the legacy contract declares the variable",
  async () => {
    await writeFile(
      join(project, ".hack", "hack.env.json"),
      `${JSON.stringify({
        version: 1,
        vars: [{ key: "PLAIN_KEY", source: "plain_env", required: false }],
      })}\n`
    );
    const set = await hack(["env", "set", "PLAIN_KEY", VALUE]);
    expect({ code: set.code, all: set.all }).toMatchObject({ code: 0 });
    expect(set.all).not.toContain("Hack will not read");
    const get = await hack(["env", "get", "PLAIN_KEY"]);
    expect(get).toMatchObject({ code: 0, all: VALUE });
  },
  TIMEOUT_MS
);

test(
  "env unset is not a success when the contract keeps the variable in the keychain",
  async () => {
    await writeFile(
      join(project, ".hack", "hack.env.json"),
      `${JSON.stringify({
        version: 1,
        vars: [{ key: "KEPT_SECRET", source: "keychain", required: false }],
      })}\n`
    );
    const unset = await hack(["env", "unset", "KEPT_SECRET"]);
    expect(unset.code).toBe(1);
    expect(unset.all).toContain("Secret store not checked");
    expect(unset.all).toContain("its value may still be there");
    expect(unset.all).not.toContain("    at ");
  },
  TIMEOUT_MS
);

test(
  "env unset is not a success when the contract cannot be read",
  async () => {
    await writeFile(join(project, ".hack", "hack.env.json"), "{ not json\n");
    await writeFile(join(project, ".hack", ".env"), `UNKNOWN_KEY=${VALUE}\n`);
    const unset = await hack(["env", "unset", "UNKNOWN_KEY"]);
    expect(unset.code).toBe(1);
    expect(unset.all).not.toContain("    at ");
    expect(unset.all).not.toContain(VALUE);
  },
  TIMEOUT_MS
);

test(
  "env unset is not a success when plaintext is mirrored to the keychain",
  async () => {
    await writeFile(
      join(project, ".hack", "hack.config.json"),
      `${JSON.stringify({
        name: "legacyunread",
        internal: { dns: false, tls: false },
        controlPlane: {
          secrets: { backend: "keychain", storePlaintextInBackend: true },
        },
      })}\n`
    );
    await writeFile(
      join(project, ".hack", "hack.env.json"),
      `${JSON.stringify({
        version: 1,
        vars: [{ key: "MIRRORED", source: "plain_env", required: false }],
      })}\n`
    );
    await writeFile(join(project, ".hack", ".env"), `MIRRORED=${VALUE}\n`);
    const unset = await hack(["env", "unset", "MIRRORED"]);
    expect(unset.code).toBe(1);
    expect(unset.all).toContain("its value may still be there");
    expect(unset.all).not.toContain(VALUE);
    // The file is still cleaned.
    expect(
      await readFile(join(project, ".hack", ".env"), "utf8")
    ).not.toContain("MIRRORED");
  },
  TIMEOUT_MS
);

test(
  "env unset cleans the file and reports an unchecked keychain without a stack trace",
  async () => {
    await writeFile(join(project, ".hack", ".env"), `OLD_KEY=${VALUE}\n`);
    const unset = await hack(["env", "unset", "OLD_KEY"]);
    expect({ code: unset.code, all: unset.all }).toMatchObject({ code: 0 });
    expect(unset.all).toContain("Secret store not checked");
    expect(unset.all).not.toContain("    at ");
    expect(unset.all).not.toContain("Error:");
    expect(
      await readFile(join(project, ".hack", ".env"), "utf8")
    ).not.toContain("OLD_KEY");
  },
  TIMEOUT_MS
);
