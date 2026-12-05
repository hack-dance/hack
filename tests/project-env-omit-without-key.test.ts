import { afterEach, expect, test } from "bun:test";
import { mkdir, mkdtemp, realpath, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import {
  OMITTED_ENCRYPTED_PLACEHOLDER,
  resolveProjectEnvConfig,
} from "../src/lib/project-env-config.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";

/**
 * HACK-2939: `encrypted: "omit-without-key"` decrypts as usual when a key is
 * found, and otherwise resolves encrypted entries to a fixed, non-empty
 * placeholder (so `${NAME:?}` in a Compose file still parses), reporting
 * only the global and host-global names.
 */
const CLI = resolve(import.meta.dir, "..", "index.ts");
const roots: string[] = [];
afterEach(async () => {
  for (const root of roots.splice(0)) {
    await rm(root, { recursive: true, force: true });
  }
});

async function projectWithSecrets() {
  const root = await realpath(await mkdtemp(join(tmpdir(), "hack-omit-")));
  roots.push(root);
  const project = join(root, "project");
  await mkdir(join(project, ".hack"), { recursive: true });
  await writeFile(
    join(project, ".hack", "hack.config.json"),
    `${JSON.stringify({ name: "omit", internal: { dns: false, tls: false } })}\n`
  );
  await writeFile(
    join(project, ".hack", "docker-compose.yml"),
    "services:\n  web:\n    image: alpine:3.22\n"
  );
  await writeFile(
    join(project, ".hack", "hack.env.default.yaml"),
    "version: 1\nenvironment: default\nsecretsprovider: project_key\nvalues:\n  global: {}\n"
  );
  for (const [name, scope] of [
    ["API_TOKEN", "global"],
    ["DB_PASSWORD", "web"],
  ] as const) {
    const child = Bun.spawn(
      [
        process.execPath,
        CLI,
        "env",
        "set",
        name,
        "--secret",
        "--value-stdin",
        "--service",
        scope,
      ],
      {
        cwd: project,
        env: privateCliEnv({ root, env: { HACK_NO_INTERACTIVE: "1" } }),
        stdin: new Blob(["synthetic-value"]),
        stdout: "ignore",
        stderr: "ignore",
      }
    );
    expect(await child.exited).toBe(0);
  }
  return {
    project,
    read: async () =>
      await resolveProjectEnvConfig({
        projectRoot: project,
        projectDir: join(project, ".hack"),
        serviceNames: ["web"],
        encrypted: "omit-without-key",
      }),
  };
}

test("with a key, omit-without-key decrypts like the default", async () => {
  const fixture = await projectWithSecrets();
  const resolved = await fixture.read();
  expect(resolved?.globalEnv.API_TOKEN).toBe("synthetic-value");
  expect(resolved?.serviceEnv.web?.DB_PASSWORD).toBe("synthetic-value");
  expect(resolved?.omittedEncrypted).toEqual([]);
});

test("without a key, encrypted values become the placeholder and only target-selecting scopes are reported", async () => {
  const fixture = await projectWithSecrets();
  await rm(join(fixture.project, ".hack.secret.key"));
  const resolved = await fixture.read();
  expect(OMITTED_ENCRYPTED_PLACEHOLDER.length).toBeGreaterThan(0);
  expect(resolved?.globalEnv.API_TOKEN).toBe(OMITTED_ENCRYPTED_PLACEHOLDER);
  expect(resolved?.serviceEnv.web?.DB_PASSWORD).toBe(
    OMITTED_ENCRYPTED_PLACEHOLDER
  );
  // The service-only DB_PASSWORD never selects Hack's engine or project.
  expect(resolved?.omittedEncrypted).toEqual(["API_TOKEN"]);
});
