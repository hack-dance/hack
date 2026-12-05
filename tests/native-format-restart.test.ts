import { afterEach, expect, test } from "bun:test";
import {
  chmod,
  mkdir,
  mkdtemp,
  realpath,
  rm,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { NATIVE_TARGETED_RESTART_MESSAGE } from "../src/lib/native-compose-command.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";
import { requireTestConfigCompiler } from "./helpers/test-config-compiler.ts";

// HACK-2927: `hack restart <service>` on a native-format project refuses with
// a sentence naming the unsupported targeted restart, before any input or
// runtime work, instead of a generic or legacy-reader refusal.
const CLI = resolve(import.meta.dir, "..", "index.ts");
const COMPILER = requireTestConfigCompiler();
const roots: string[] = [];
afterEach(async () => {
  for (const root of roots.splice(0)) {
    await rm(root, { recursive: true, force: true });
  }
});

async function nativeProject(): Promise<string> {
  const outer = await realpath(
    await mkdtemp(join(tmpdir(), "hack-restart-native-"))
  );
  roots.push(outer);
  const root = join(outer, "acme-web");
  await mkdir(join(root, ".hack"), { recursive: true, mode: 0o700 });
  await chmod(root, 0o700);
  await writeFile(
    join(root, ".hack/hack.config.json"),
    JSON.stringify({
      schema_version: 1,
      name: "acme-web",
      services: { web: { image: `sha256:${"a".repeat(64)}` } },
    })
  );
  return root;
}

for (const backend of ["compose", "native"] as const) {
  test(`restart <service> names the unsupported targeted restart (${backend} backend)`, async () => {
    const root = await nativeProject();
    const child = Bun.spawn(
      [process.execPath, CLI, "restart", "web", "--path", root],
      {
        cwd: join(root, ".."),
        env: privateCliEnv({
          root,
          env: {
            HACK_NO_INTERACTIVE: "1",
            HACK_DAEMON_AUTOSTART_DISABLE: "1",
            HACK_RUNTIME_BACKEND: backend,
            HACK_CONFIG_COMPILER_BINARY: COMPILER,
          },
        }),
        stdin: "ignore",
        stdout: "pipe",
        stderr: "pipe",
      }
    );
    const [exit, stdout, stderr] = await Promise.all([
      child.exited,
      new Response(child.stdout).text(),
      new Response(child.stderr).text(),
    ]);
    expect(exit).not.toBe(0);
    expect(stdout + stderr).toContain(NATIVE_TARGETED_RESTART_MESSAGE);
    expect(stdout + stderr).not.toContain("No .hack/");
  }, 120_000);
}
