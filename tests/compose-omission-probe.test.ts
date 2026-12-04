import { afterEach, expect, test } from "bun:test";
import { mkdir, mkdtemp, realpath, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { composeModelUsesOmittedValues } from "../src/lib/compose-omission-probe.ts";
import { OMITTED_ENCRYPTED_PLACEHOLDER } from "../src/lib/project-env-config.ts";

/**
 * HACK-2939: whether the project's Compose model uses a value Hack left
 * undecrypted is Compose's own answer, so its rules for `extends`, YAML
 * escapes, `$$`, dotenv names and typed fields apply. These cases run the real
 * `docker compose config` (no engine needed) and skip where Compose is absent.
 */
const hasCompose =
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

test.skipIf(!hasCompose)(
  "an escaped project name that uses the value is caught",
  async () => {
    const composeFile = await project({
      "docker-compose.yml":
        'name: "app-\\u0024{STACK_ID:-fallback}"\nservices:\n  web:\n    image: alpine:3.22\n',
    });
    expect(
      await composeModelUsesOmittedValues({
        composeFile,
        ...keyless("STACK_ID"),
      })
    ).toBe("uses");
  }
);

test.skipIf(!hasCompose)(
  "a dotenv project name that uses the value is caught",
  async () => {
    const composeFile = await project({
      "docker-compose.yml": "services:\n  web:\n    image: alpine:3.22\n",
      ".env": "COMPOSE_PROJECT_NAME=app-${STACK_ID:-fallback}\n",
    });
    expect(
      await composeModelUsesOmittedValues({
        composeFile,
        ...keyless("STACK_ID"),
      })
    ).not.toBe("clean");
  }
);

test.skipIf(!hasCompose)(
  "a typed field reached through extends is caught",
  async () => {
    const composeFile = await project({
      "base.yaml":
        'services:\n  base:\n    image: alpine:3.22\n    ports: ["${APP_PORT}:80"]\n',
      "docker-compose.yml":
        "services:\n  web:\n    extends:\n      file: base.yaml\n      service: base\n",
    });
    expect(
      await composeModelUsesOmittedValues({
        composeFile,
        ...keyless("APP_PORT"),
      })
    ).not.toBe("clean");
  }
);

test.skipIf(!hasCompose)(
  "a $$ escape is not a use, and an unused value is clean",
  async () => {
    const composeFile = await project({
      "docker-compose.yml":
        'services:\n  web:\n    image: alpine:3.22\n    command: ["sh", "-c", "echo $$API_TOKEN"]\n',
    });
    expect(
      await composeModelUsesOmittedValues({
        composeFile,
        ...keyless("API_TOKEN"),
      })
    ).toBe("clean");
  }
);

test.skipIf(!hasCompose)(
  "a conditional form that consumes the value is caught",
  async () => {
    // `${NAME:+x}` never prints the value but depends on whether it is empty.
    const composeFile = await project({
      "docker-compose.yml":
        'name: "app-${STACK_ID:+production}"\nservices:\n  web:\n    image: alpine:3.22\n',
    });
    expect(
      await composeModelUsesOmittedValues({
        composeFile,
        ...keyless("STACK_ID"),
      })
    ).toBe("uses");
  }
);

test.skipIf(!hasCompose)(
  "a use in a service of an inactive profile is caught",
  async () => {
    const composeFile = await project({
      "docker-compose.yml":
        "services:\n  web:\n    image: alpine:3.22\n  debug:\n    image: alpine:3.22\n    profiles: [debug]\n    networks: [dbg]\nnetworks:\n  dbg:\n    name: net-${NET_ID}\n",
    });
    expect(
      await composeModelUsesOmittedValues({ composeFile, ...keyless("NET_ID") })
    ).toBe("uses");
  }
);
