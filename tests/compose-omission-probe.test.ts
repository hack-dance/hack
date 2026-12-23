import { afterEach, expect, test } from "bun:test";
import { mkdir, mkdtemp, realpath, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { composeModelUsesOmittedValues } from "../src/lib/compose-omission-probe.ts";
import { OMITTED_ENCRYPTED_PLACEHOLDER } from "../src/lib/project-env-config.ts";

/**
 * HACK-2939: a keyless `down` or `logs` proceeds only when the project's
 * Compose inputs show no use of the omitted values. The check over-approximates
 * (a word scan of the Compose file and `.env`, plus Compose's own variable
 * list for the whole model). Cases that need Compose run the real
 * `docker compose config --variables` (no engine) and skip without it.
 */
const hasCompose =
  Bun.which("docker") !== null &&
  Bun.spawnSync(["docker", "compose", "version"], {
    stdout: "ignore",
    stderr: "ignore",
    timeout: 10_000,
  }).exitCode === 0;

const roots: string[] = [];
afterEach(async () => {
  for (const root of roots.splice(0)) {
    await rm(root, { recursive: true, force: true });
  }
});

async function project(files: Record<string, string>) {
  const root = await realpath(await mkdtemp(join(tmpdir(), "hack-probe-")));
  roots.push(root);
  const dir = join(root, ".hack");
  await mkdir(dir);
  for (const [name, text] of Object.entries(files)) {
    await writeFile(join(dir, name), text);
  }
  return join(dir, "docker-compose.yml");
}

/** The keyless env for one omitted name, as Hack builds it. */
const keyless = (name: string) => ({
  env: { [name]: OMITTED_ENCRYPTED_PLACEHOLDER },
  omitted: [name],
});

const probe = (composeFile: string, name: string) =>
  composeModelUsesOmittedValues({ composeFile, ...keyless(name) });

test("an escaped project name that uses the value is caught", async () => {
  const composeFile = await project({
    "docker-compose.yml":
      'name: "app-\\u0024{STACK_ID:-fallback}"\nservices:\n  web:\n    image: alpine:3.22\n',
  });
  expect(await probe(composeFile, "STACK_ID")).toBe("uses");
});

test("a conditional form in the project name is caught", async () => {
  const composeFile = await project({
    "docker-compose.yml":
      'name: "app-${STACK_ID:+production}"\nservices:\n  web:\n    image: alpine:3.22\n',
  });
  expect(await probe(composeFile, "STACK_ID")).toBe("uses");
});

test("values that cancel out through a dotenv chain are caught", async () => {
  // Review finding: renders with A and B varied together all agree, but the
  // real values (A set, B empty) select another project.
  const composeFile = await project({
    "docker-compose.yml": "services:\n  web:\n    image: alpine:3.22\n",
    ".env":
      "A_ON=${A:+x}\nB_ON=${B:+xx}\nCOMPOSE_PROJECT_NAME=${A_ON:-xx}${B_ON:-x}\n",
  });
  expect(await probe(composeFile, "A")).toBe("uses");
  expect(await probe(composeFile, "B")).toBe("uses");
});

test.each([
  [
    "a quoted key",
    '"include":\n  - other/compose.yml\nservices:\n  web:\n    image: alpine:3.22\n',
  ],
  [
    "a JSON-form file",
    '{"include": ["other/compose.yml"], "services": {"web": {"image": "alpine:3.22"}}}\n',
  ],
  ["a file that does not parse", "services: [\n"],
])("an include written as %s is not clean", async (_label, text) => {
  const composeFile = await project({ "docker-compose.yml": text });
  expect(await probe(composeFile, "API_TOKEN")).toBe("unknown");
});

test("an include is not followed, so it is not clean", async () => {
  const composeFile = await project({
    "docker-compose.yml":
      "include:\n  - other/compose.yml\nservices:\n  web:\n    image: alpine:3.22\n",
  });
  expect(await probe(composeFile, "API_TOKEN")).toBe("unknown");
});

test("a use in a service of an inactive profile is caught", async () => {
  const composeFile = await project({
    "docker-compose.yml":
      "services:\n  web:\n    image: alpine:3.22\n  debug:\n    image: alpine:3.22\n    profiles: [debug]\n    networks: [dbg]\nnetworks:\n  dbg:\n    name: net-${NET_ID}\n",
  });
  expect(await probe(composeFile, "NET_ID")).toBe("uses");
});

test.skipIf(!hasCompose)("a use in an extends file is caught", async () => {
  const composeFile = await project({
    "base.yaml":
      'services:\n  base:\n    image: alpine:3.22\n    labels:\n      x: "${APP_PORT:+on}"\n',
    "docker-compose.yml":
      "services:\n  web:\n    extends:\n      file: base.yaml\n      service: base\n",
  });
  expect(await probe(composeFile, "APP_PORT")).toBe("uses");
});

test.skipIf(!hasCompose)(
  "a $$ escape is not a use, and an unused value is clean",
  async () => {
    const composeFile = await project({
      "docker-compose.yml":
        'services:\n  web:\n    image: alpine:3.22\n    command: ["sh", "-c", "echo $$API_TOKEN"]\n',
    });
    expect(await probe(composeFile, "API_TOKEN")).toBe("clean");
  }
);
