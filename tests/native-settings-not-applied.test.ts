import { afterEach, expect, test } from "bun:test";
import { mkdir, mkdtemp, realpath, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import {
  nativeSettingsNotAppliedLines,
  warnNativeSettingsNotApplied,
} from "../src/lib/native-settings-not-applied.ts";
import { spawnSyncBounded } from "./helpers/bounded-spawn-sync.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";
import { requireTestConfigCompiler } from "./helpers/test-config-compiler.ts";

// HACK-2854: a setting is either applied or reported, never silently ignored.
// Native-format projects do not apply internal or logs yet, and the Compose
// backend does not apply native.startTimeoutSeconds (the native engine does),
// so up, restart and config validate say so.
const CLI_TEST_TIMEOUT_MS = 240_000;
const COMPILER = requireTestConfigCompiler();
const IMAGE = `sha256:${"a".repeat(64)}`;
const SETTINGS = {
  internal: { dns: true, tls: false },
  oauth: { enabled: true, tld: "example.test" },
  logs: { follow_backend: "compose", clear_on_down: true },
  native: { startTimeoutSeconds: 120 },
};
const LINES = [
  "internal is set, not applied by the Compose backend for a native-format project yet.",
  "logs is set, not applied by the Compose backend for a native-format project yet.",
  "native.startTimeoutSeconds is set, not applied by the Compose backend for a native-format project yet.",
];
const roots: string[] = [];
afterEach(async () => {
  for (const root of roots.splice(0)) {
    await rm(root, { recursive: true, force: true });
  }
});

type Format = "legacy" | "hack.config.json" | "hack.project.json";

async function project(
  format: Format,
  settings: Record<string, unknown> = SETTINGS
): Promise<string> {
  const root = await realpath(await mkdtemp(join(tmpdir(), "hack-unapplied-")));
  roots.push(root);
  await mkdir(join(root, ".hack"), { mode: 0o755 });
  if (format === "legacy") {
    await writeFile(
      join(root, ".hack/docker-compose.yml"),
      "services:\n  web:\n    image: acme/web:1\n"
    );
    await writeFile(
      join(root, ".hack/hack.config.json"),
      JSON.stringify({ name: "acme-web", ...settings })
    );
  } else {
    await writeFile(
      join(root, ".hack", format),
      JSON.stringify({
        schema_version: 1,
        name: "acme-web",
        ...settings,
        services: { web: { image: IMAGE } },
      })
    );
  }
  return root;
}

function run(
  root: string,
  argv: readonly string[],
  opts: {
    readonly backend?: string | null;
    readonly env?: Readonly<Record<string, string>>;
  } = {}
) {
  const cli = resolve(import.meta.dir, "../index.ts");
  const result = spawnSyncBounded([process.execPath, cli, ...argv], {
    cwd: root,
    timeout: 60_000,
    env: privateCliEnv({
      root,
      env: {
        HACK_NO_INTERACTIVE: "1",
        HACK_DAEMON_AUTOSTART_DISABLE: "1",
        ...(opts.backend === null
          ? {}
          : { HACK_RUNTIME_BACKEND: opts.backend ?? "compose" }),
        HACK_CONFIG_COMPILER_BINARY: COMPILER,
        ...opts.env,
      },
    }),
  });
  return {
    exit: result.exitCode,
    stdout: result.stdout.toString(),
    stderr: result.stderr.toString(),
  };
}

test(
  "config validate and up report each setting a native-format project does not apply, once",
  async () => {
    for (const format of ["hack.config.json", "hack.project.json"] as const) {
      const root = await project(format);
      const validate = run(root, ["config", "validate"]);
      expect(validate.exit).toBe(0);
      for (const line of LINES) {
        expect(validate.stdout.split(line)).toHaveLength(2);
      }
      const up = run(root, ["up", "--json"]);
      for (const line of LINES) {
        expect(up.stderr.split(line)).toHaveLength(2);
      }
      // Machine output stays as it was: the lines go to human output only.
      const machine = run(root, ["config", "validate", "--json"]);
      expect(machine.exit).toBe(0);
      expect(machine.stdout).not.toContain("not applied by");
    }
  },
  CLI_TEST_TIMEOUT_MS
);

test(
  "a legacy project with the same settings prints nothing new, and a native project without them prints nothing",
  async () => {
    const legacy = await project("legacy");
    for (const argv of [
      ["config", "validate"],
      ["up", "--json"],
    ]) {
      const result = run(legacy, argv);
      expect(result.stdout + result.stderr).not.toContain("not applied by");
    }
    for (const format of ["hack.config.json", "hack.project.json"] as const) {
      const plain = await project(format, {});
      for (const argv of [
        ["config", "validate"],
        ["up", "--json"],
      ]) {
        const result = run(plain, argv);
        expect(result.stdout + result.stderr).not.toContain("not applied by");
      }
    }
  },
  CLI_TEST_TIMEOUT_MS
);

test("the native engine is named when it is the backend", () => {
  expect(
    nativeSettingsNotAppliedLines({
      document: { logs: { clear_on_down: true } },
      backend: "native",
    })
  ).toEqual([
    "logs is set, not applied by the native engine for a native-format project yet.",
  ]);
});

test(
  "an explicit default is still reported: presence comes from the authored document",
  async () => {
    for (const [settings, key] of [
      [{ logs: { clear_on_down: false } }, "logs"],
      [{ internal: {} }, "internal"],
    ] as const) {
      const root = await project("hack.project.json", settings);
      const validate = run(root, ["config", "validate"]);
      expect(validate.exit).toBe(0);
      expect(validate.stdout).toContain(
        `${key} is set, not applied by the Compose backend for a native-format project yet.`
      );
    }
  },
  CLI_TEST_TIMEOUT_MS
);

test(
  "--file validation stays as it was, and a project that selects the native engine is named as such",
  async () => {
    const root = await project("hack.project.json");
    const file = run(root, [
      "config",
      "validate",
      "--file",
      join(root, ".hack/hack.project.json"),
    ]);
    expect(file.exit).toBe(0);
    expect(file.stdout + file.stderr).not.toContain("not applied by");
    const native = await project("hack.project.json", {
      ...SETTINGS,
      runtime: { engine: "native" },
    });
    // The project's own runtime.engine selects the backend when the
    // environment does not (HACK_RUNTIME_BACKEND would win).
    const validate = run(native, ["config", "validate"], { backend: null });
    expect(validate.exit).toBe(0);
    expect(validate.stdout).toContain(
      "logs is set, not applied by the native engine for a native-format project yet."
    );
    expect(validate.stdout).not.toContain("by the Compose backend");
  },
  CLI_TEST_TIMEOUT_MS
);

test("the launcher's report names the native engine once per setting, and is silent for a legacy project", async () => {
  // The native launcher (hack up -d on the native engine) calls this with the
  // selected authored project root; its detached owner stays quiet.
  const native = await project("hack.project.json");
  const lines: string[] = [];
  await warnNativeSettingsNotApplied({
    projectRoot: native,
    backend: "native",
    warn: (line) => lines.push(line),
    env: {},
  });
  // The native engine applies native.startTimeoutSeconds.
  expect(lines).toEqual(
    LINES.filter((line) => !line.startsWith("native.startTimeoutSeconds")).map(
      (line) => line.replace("the Compose backend", "the native engine")
    )
  );
  const legacy: string[] = [];
  await warnNativeSettingsNotApplied({
    projectRoot: await project("legacy"),
    backend: "native",
    warn: (line) => legacy.push(line),
  });
  expect(legacy).toEqual([]);
});

test(
  "oauth is applied now, so it is no longer reported",
  async () => {
    const root = await project("hack.project.json", {
      oauth: { enabled: true },
    });
    const validate = run(root, ["config", "validate"]);
    expect(validate.exit).toBe(0);
    expect(validate.stdout).not.toContain("oauth is set, not applied");
  },
  CLI_TEST_TIMEOUT_MS
);

test(
  "on the native engine native.startTimeoutSeconds is applied: validate names the env override and the 300 s cap",
  async () => {
    const validate = async (
      seconds: number,
      env: Readonly<Record<string, string>> = {}
    ) =>
      run(
        await project("hack.project.json", {
          native: { startTimeoutSeconds: seconds },
          runtime: { engine: "native" },
        }),
        ["config", "validate"],
        { backend: null, env }
      );
    const applied = await validate(120);
    expect(applied.exit).toBe(0);
    expect(applied.stdout).not.toContain("native.startTimeoutSeconds");
    const overridden = await validate(120, {
      HACK_COMPOSE_STARTUP_TIMEOUT_MS: "60000",
    });
    expect(overridden.stdout).toContain(
      "native.startTimeoutSeconds is set, but HACK_COMPOSE_STARTUP_TIMEOUT_MS wins for this invocation."
    );
    const capped = await validate(450);
    expect(capped.exit).toBe(0);
    expect(capped.stdout).toContain(
      "native.startTimeoutSeconds is 450 seconds; a native-format project on the native engine supports at most 300 seconds. hack up refuses it."
    );
    // The Compose backend still reports it as not applied.
    const compose = run(
      await project("hack.project.json", {
        native: { startTimeoutSeconds: 120 },
      }),
      ["config", "validate"]
    );
    expect(compose.stdout).toContain(
      "native.startTimeoutSeconds is set, not applied by the Compose backend for a native-format project yet."
    );
  },
  CLI_TEST_TIMEOUT_MS
);
