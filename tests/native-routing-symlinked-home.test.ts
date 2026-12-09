import { afterEach, beforeEach, expect, test } from "bun:test";
import { mkdir, mkdtemp, realpath, rm, symlink } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { privateCliEnv } from "./helpers/private-cli-env.ts";
import { requireTestConfigCompiler } from "./helpers/test-config-compiler.ts";

/**
 * HACK-2932: a routed native-format project validates when the global Hack
 * directory is reached through a symbolic link, with and without a global
 * file. The CLI runs the real compiler with a temporary HOME; nothing reaches
 * a runtime or the real home directory.
 */
const root = resolve(import.meta.dir, "..");
const CLI_TIMEOUT_MS = 30_000;
const compiler = requireTestConfigCompiler();
let directory = "";

beforeEach(async () => {
  directory = await realpath(
    await mkdtemp(join(tmpdir(), "hack-routing-linked-home-"))
  );
  await mkdir(join(directory, "project/.hack"), { recursive: true });
  await Bun.write(
    join(directory, "project/.hack/hack.config.json"),
    JSON.stringify({
      schema_version: 1,
      name: "linked-home",
      services: {
        web: {
          image: `sha256:${"d".repeat(64)}`,
          command: { exec: ["/bin/true"] },
        },
      },
      routes: {
        http: { web: { service: "web", port: 80, hostname: "project" } },
      },
    })
  );
  // The global directory is only ever named through the link.
  await mkdir(join(directory, "real-global"));
  await symlink(join(directory, "real-global"), join(directory, "global"));
});
afterEach(async () => {
  await rm(directory, { recursive: true, force: true });
});

async function validate(globalPath: string) {
  const child = Bun.spawn(
    [process.execPath, join(root, "index.ts"), "config", "validate", "--json"],
    {
      cwd: join(directory, "project"),
      env: privateCliEnv({
        root: directory,
        env: {
          PATH: "/usr/bin:/bin",
          HACK_LOGGER: "console",
          HACK_CONFIG_COMPILER_BINARY: compiler,
          HACK_GLOBAL_CONFIG_PATH: globalPath,
        },
      }),
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
    }
  );
  const [stdout, exit] = await Promise.all([
    new Response(child.stdout).text(),
    child.exited,
  ]);
  return { exit, value: JSON.parse(stdout) };
}

test(
  "a routed project validates with the global directory behind a symbolic link",
  async () => {
    const globalPath = join(directory, "global/hack.config.json");
    // No global file: the default domain.
    const absent = await validate(globalPath);
    expect(absent.exit).toBe(0);
    expect(absent.value.routing_resolution.project_origin).toBe(
      "https://linked-home.hack.local"
    );
    // A global file behind the link is read.
    await Bun.write(
      join(directory, "real-global/hack.config.json"),
      JSON.stringify({ default_domain: "linked.test" })
    );
    const present = await validate(globalPath);
    expect(present.exit).toBe(0);
    expect(present.value.routing_resolution.project_origin).toBe(
      "https://linked-home.linked.test"
    );
    expect(present.value.routing_resolution.domain_origin).toBe("global");
  },
  CLI_TIMEOUT_MS
);

test(
  "a refusal that remains names its cause and the configured path",
  async () => {
    const globalPath = join(directory, "global/hack.config.json");
    await Bun.write(join(directory, "real-global/hack.config.json"), "[]");
    const refused = await validate(globalPath);
    expect(refused.exit).toBe(1);
    expect(refused.value.error).toEqual({
      code: "E_CONFIG_INPUT",
      message: `Cannot read the global Hack configuration at ${JSON.stringify(globalPath)} for native routing: it must be a JSON object, and default_domain must be a string when set; values omitted.`,
    });
  },
  CLI_TIMEOUT_MS
);
