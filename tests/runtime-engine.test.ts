import { expect, test } from "bun:test";
import { chmod, mkdir, mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { detectNativeDefaultAvailability } from "../src/lib/native-runtime-availability.ts";
import {
  activeEngineLabel,
  selectRuntimeEngine,
} from "../src/lib/runtime-engine.ts";
import { renderProjectConfigSchemaJson } from "../src/templates.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";

const APPLE_SILICON_BUNDLED = detectNativeDefaultAvailability({
  platform: "darwin",
  arch: "arm64",
  bundledRuntimePresent: true,
});
const APPLE_SILICON_MISSING_BUNDLE = detectNativeDefaultAvailability({
  platform: "darwin",
  arch: "arm64",
  bundledRuntimePresent: false,
});
const INTEL_MAC = detectNativeDefaultAvailability({
  platform: "darwin",
  arch: "x64",
  bundledRuntimePresent: true,
});
const LINUX_ARM64 = detectNativeDefaultAvailability({
  platform: "linux",
  arch: "arm64",
  bundledRuntimePresent: true,
});

test.each([
  [
    { availability: APPLE_SILICON_BUNDLED },
    "native",
    "default-native",
    "apple_silicon_bundled_native",
  ],
  [
    { availability: APPLE_SILICON_MISSING_BUNDLE },
    "compose",
    "default-compose",
    "bundled_native_missing",
  ],
  [
    { availability: INTEL_MAC },
    "compose",
    "default-compose",
    "unsupported_platform",
  ],
  [
    { availability: LINUX_ARM64 },
    "compose",
    "default-compose",
    "unsupported_platform",
  ],
  [
    { global: "compose", availability: APPLE_SILICON_BUNDLED },
    "compose",
    "global",
    "global_config",
  ],
  [
    { global: "native", availability: APPLE_SILICON_MISSING_BUNDLE },
    "native",
    "global",
    "global_config",
  ],
  [
    {
      project: "compose",
      global: "native",
      availability: APPLE_SILICON_BUNDLED,
    },
    "compose",
    "project",
    "project_config",
  ],
  [
    { project: "native", global: "compose", availability: INTEL_MAC },
    "native",
    "project",
    "project_config",
  ],
  [
    {
      environment: "compose",
      project: "native",
      global: "native",
      availability: APPLE_SILICON_BUNDLED,
    },
    "compose",
    "environment",
    "environment_override",
  ],
  [
    {
      environment: "native",
      project: "compose",
      availability: LINUX_ARM64,
    },
    "native",
    "environment",
    "environment_override",
  ],
] as const)("engine precedence for %j", (input, engine, engineSource, engineReason) => {
  expect(selectRuntimeEngine(input)).toEqual({
    engine,
    engine_source: engineSource,
    engine_reason: engineReason,
  });
});

test("HACK_NATIVE_BINARY dev override does not make the implicit default choose native off Apple Silicon", () => {
  const availability = detectNativeDefaultAvailability({
    platform: "linux",
    arch: "x64",
    env: { HACK_NATIVE_BINARY: "/opt/dev/hack-native" },
  });
  expect(availability.platformRefusal).not.toBeNull();
  expect(availability.bundledRuntimePresent).toBe(false);
  expect(selectRuntimeEngine({ availability })).toEqual({
    engine: "compose",
    engine_source: "default-compose",
    engine_reason: "unsupported_platform",
  });
});

test("activeEngineLabel explains default-native and default-compose selections", () => {
  expect(
    activeEngineLabel(
      selectRuntimeEngine({ availability: APPLE_SILICON_BUNDLED })
    )
  ).toBe(
    "Native (preview) (default-native: Apple Silicon macOS with bundled native runtime)"
  );
  expect(
    activeEngineLabel(
      selectRuntimeEngine({ availability: APPLE_SILICON_MISSING_BUNDLE })
    )
  ).toBe("Compose (default-compose: bundled native runtime not installed)");
  expect(
    activeEngineLabel(selectRuntimeEngine({ availability: INTEL_MAC }))
  ).toBe("Compose (default-compose: native requires Apple Silicon macOS)");
});

test("project and global config schema declares the same two engines", () => {
  const schema = JSON.parse(renderProjectConfigSchemaJson());
  expect(schema.properties.runtime.properties.engine.enum).toEqual([
    "compose",
    "native",
  ]);
});

test("default resolves to native on Apple Silicon when bundled hack-native is present", async () => {
  const root = await mkdtemp(join(tmpdir(), "hack-engine-default-"));
  try {
    const project = join(root, "app");
    const hackDir = join(project, ".hack");
    const assetsDir = join(root, "assets");
    await mkdir(hackDir, { recursive: true });
    await mkdir(join(assetsDir, "native"), { recursive: true });
    await Bun.write(join(hackDir, "hack.config.json"), '{"name":"fixture"}\n');
    await Bun.write(join(hackDir, "docker-compose.yml"), "services: {}\n");
    const fakeNative = join(assetsDir, "native", "hack-native");
    await Bun.write(fakeNative, "#!/bin/sh\nexit 0\n");
    await chmod(fakeNative, 0o755);

    const runCli = async (args: string[], extraEnv: Record<string, string>) => {
      const child = Bun.spawn(
        [process.execPath, join(import.meta.dir, "../index.ts"), ...args],
        {
          cwd: project,
          env: privateCliEnv({ root, env: { PATH: root, ...extraEnv } }),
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

    const isAppleSilicon =
      process.platform === "darwin" && process.arch === "arm64";
    const withBundle = await runCli(["version", "--json"], {
      HACK_ASSETS_DIR: assetsDir,
    });
    expect(withBundle).toMatchObject({
      exit: 0,
      output: {
        data: {
          backend: isAppleSilicon ? "native" : "compose",
          engine: isAppleSilicon ? "native" : "compose",
          engine_source: isAppleSilicon ? "default-native" : "default-compose",
          engine_reason: isAppleSilicon
            ? "apple_silicon_bundled_native"
            : "unsupported_platform",
        },
      },
    });

    const withoutBundle = await runCli(["version", "--json"], {
      HACK_ASSETS_DIR: join(root, "missing-assets"),
    });
    expect(withoutBundle).toMatchObject({
      exit: 0,
      output: {
        data: {
          backend: "compose",
          engine: "compose",
          engine_source: "default-compose",
          engine_reason: isAppleSilicon
            ? "bundled_native_missing"
            : "unsupported_platform",
        },
      },
    });
  } finally {
    await rm(root, { recursive: true, force: true });
  }
}, 30_000);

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
          engine_reason: "global_config",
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
          engine_reason: "environment_override",
        },
      },
    });
    expect(await command(["status", "--json"])).toMatchObject({
      exit: 0,
      output: {
        engine: "compose",
        engine_source: "project",
        engine_reason: "project_config",
        provider: null,
      },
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
