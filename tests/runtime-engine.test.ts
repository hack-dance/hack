import { expect, test } from "bun:test";
import { mkdir, mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { selectRuntimeEngine } from "../src/lib/runtime-engine.ts";
import { renderProjectConfigSchemaJson } from "../src/templates.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";

test.each([
  [{}, "compose", "default"],
  [{ global: "native" }, "native", "global"],
  [{ project: "compose", global: "native" }, "compose", "project"],
  [{ project: "native", global: "compose" }, "native", "project"],
  [
    { environment: "compose", project: "native", global: "native" },
    "compose",
    "environment",
  ],
  [{ environment: "native", project: "compose" }, "native", "environment"],
] as const)("engine precedence for %j", (input, engine, engineSource) => {
  expect(selectRuntimeEngine(input)).toEqual({
    engine,
    engine_source: engineSource,
  });
});

test("project and global config schema declares the same two engines", () => {
  const schema = JSON.parse(renderProjectConfigSchemaJson());
  expect(schema.properties.runtime.properties.engine.enum).toEqual([
    "compose",
    "native",
  ]);
});

test("config JSON and status select the requested project's engine", async () => {
  const root = await mkdtemp(join(tmpdir(), "hack-engine-"));
  try {
    const project = join(root, "app");
    const hackDir = join(project, ".hack");
    await mkdir(hackDir, { recursive: true });
    await Bun.write(
      join(hackDir, "hack.config.json"),
      '{"name":"fixture","runtime":{"engine":"compose"}}\n'
    );
    await Bun.write(join(hackDir, "docker-compose.yml"), "services: {}\n");
    const globalPath = join(root, "global.json");
    await Bun.write(globalPath, '{"runtime":{"engine":"native"}}\n');
    const env = privateCliEnv({
      root,
      env: { HACK_GLOBAL_CONFIG_PATH: globalPath, PATH: root },
    });
    const command = async (args: string[], override?: "compose" | "native") => {
      const child = Bun.spawn(
        [process.execPath, join(import.meta.dir, "../index.ts"), ...args],
        {
          cwd: project,
          env: {
            ...env,
            ...(override ? { HACK_RUNTIME_BACKEND: override } : {}),
          },
          stdout: "pipe",
          stderr: "pipe",
          stdin: "ignore",
        }
      );
      const [exit, stdout] = await Promise.all([
        child.exited,
        new Response(child.stdout).text(),
      ]);
      return { exit, output: JSON.parse(stdout) };
    };
    expect(
      await command(["config", "get", "--global", "runtime.engine", "--json"])
    ).toMatchObject({
      exit: 0,
      output: {
        data: {
          configured: "native",
          engine: "native",
          engine_source: "global",
        },
      },
    });
    expect(
      await command(["config", "get", "runtime.engine", "--json"], "native")
    ).toMatchObject({
      exit: 0,
      output: {
        data: {
          configured: "compose",
          engine: "native",
          engine_source: "environment",
        },
      },
    });
    expect(await command(["status", "--json"])).toMatchObject({
      exit: 0,
      output: { engine: "compose", engine_source: "project", provider: null },
    });
    expect(
      await command(["config", "set", "runtime.engine", "docker", "--json"])
    ).toMatchObject({ exit: 1, output: { error: { code: "E_USAGE" } } });
    expect(
      await command([
        "config",
        "set",
        "--global",
        "runtime.engine",
        "compose",
        "--json",
      ])
    ).toMatchObject({
      exit: 0,
      output: {
        data: {
          changed: true,
          engine: "compose",
          notice: expect.stringContaining("separate data"),
        },
      },
    });
    expect(await Bun.file(globalPath).json()).toEqual({
      runtime: { engine: "compose" },
    });
    await Bun.write(
      join(hackDir, "hack.config.json"),
      '{"name":"fixture","runtime":{"engine":"native"}}\n'
    );
    for (const args of [["up"], ["down"]]) {
      const result = await command([...args, "--path", project, "--json"]);
      expect(result).toMatchObject({
        exit: 1,
        output: {
          error: { message: expect.stringContaining("Apple Silicon macOS") },
        },
      });
    }
    for (const args of [
      ["export"],
      ["import", "fixture"],
      ["cleanup", "--nonce", "fixture"],
    ]) {
      expect(await command(["data", ...args, "--json"])).toMatchObject({
        exit: 1,
        output: { error: { code: "E_NATIVE_PROJECT_UNSUPPORTED" } },
      });
    }
  } finally {
    await rm(root, { recursive: true });
  }
}, 30_000);
